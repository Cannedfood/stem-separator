//! Automatic analysis of a song: beats and tempo map, key (and key changes) and tuning,
//! chords, sections, loudness, where each stem plays, the notes of each stem, drum hits and
//! quality checks; separately, the lyrics. No UI dependencies.
//!
//! Three steps use a model through ONNX Runtime: beat tracking (Beat This!, installed like a
//! separation model) and the notes (SwiftF0 for bass and vocals, Basic Pitch for the other
//! pitched stems; both are small enough to be built into the app). The lyrics use Whisper,
//! through ONNX Runtime as well. Everything else is signal processing on the mix and, where a
//! separation exists, on the stems.

pub mod activity;
pub mod basic_pitch;
pub mod beats;
pub mod checks;
pub mod chords;
pub mod drum_beats;
pub mod drums;
pub mod key;
pub mod loudness;
pub mod lyrics;
pub mod midi;
pub mod pitch;
pub mod sections;
pub mod spectral;
pub mod steps;
pub mod tempo_fit;
pub mod whisper_onnx;

use anyhow::{Context, Result, anyhow, bail};
use stem_audio::{AudioBuffer, decode, resample};
use stem_core::jobs::JobHandle;
use stem_core::store::{
    Analysis, AutoSection, Beat, Check, Chord, DrumBeat, KeyChange, Note, StemActivity,
};
use stem_core::tempo::TempoMap;
use stem_core::{Settings, Store};
use stem_separation::pipeline::ensure_model;
use stem_separation::{Device, DrumSplit, ModelManifest};

use crate::beats::BeatTracker;
use crate::spectral::{Chroma, l2_normalize, mono, power_envelope, power_to_db};

/// Sample rate the harmonic analysis runs at.
const ANALYSIS_RATE: u32 = 22050;
/// Level envelopes have one value per this many seconds.
const ENVELOPE_HOP_S: f64 = 0.05;

/// Which kinds of data an analysis may replace when the song already has them.
///
/// These are the kinds that can be edited by hand. Each is written when the song has none of
/// it; where it has some, it is left completely alone unless its flag is set, and then all
/// of it is replaced by what was detected. Everything else an analysis finds (key and key
/// changes, beats, notes, drum hits, loudness, where stems play, checks) cannot be edited
/// and is replaced by every run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overwrite {
    /// The tempo map: where bar 1 is, tempo and time signature markers.
    pub tempo: bool,
    pub sections: bool,
    pub chords: bool,
}

impl Overwrite {
    pub const NONE: Self = Self {
        tempo: false,
        sections: false,
        chords: false,
    };
    pub const ALL: Self = Self {
        tempo: true,
        sections: true,
        chords: true,
    };
    /// Names of the kinds, as the command line takes them.
    pub const KINDS: [&str; 3] = ["tempo", "sections", "chords"];

    /// From a comma-separated list of [`Self::KINDS`], such as `tempo,chords`.
    pub fn parse(list: &str) -> Result<Self> {
        let mut out = Self::NONE;
        for kind in list.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            match kind {
                "tempo" => out.tempo = true,
                "sections" => out.sections = true,
                "chords" => out.chords = true,
                other => bail!(
                    "unknown kind '{other}' to overwrite; known: {}",
                    Self::KINDS.join(", ")
                ),
            }
        }
        Ok(out)
    }
}

/// Which of the kinds in [`Overwrite`] a run stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub tempo: bool,
    pub sections: bool,
    pub chords: bool,
}

// What was detected of the kinds that can be edited by hand is stored by the three functions
// below, one per kind, by the same rule: a kind the song has none of is stored, and so is a
// kind that is to be overwritten, which is then replaced as a whole. A kind the song already
// has is otherwise not touched at all. Nothing detected (`None`, or no sections) never
// removes what is there. Each returns whether it stored anything.

/// The detected tempo map; a detected map that replaces the song's replaces all of it, time
/// signatures included.
fn store_tempo(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    tempo: Option<&TempoMap>,
) -> Result<bool> {
    if let Some(map) = tempo
        && (overwrite.tempo || !store.has_tempo_map(track_id)?)
    {
        store.save_detected_tempo_map(track_id, map)?;
        return Ok(true);
    }
    Ok(false)
}

fn store_sections(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    sections: &[AutoSection],
) -> Result<bool> {
    if !sections.is_empty() && (overwrite.sections || store.sections(track_id)?.is_empty()) {
        store.replace_sections(track_id, sections)?;
        return Ok(true);
    }
    Ok(false)
}

fn store_chords(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    chords: &[Chord],
) -> Result<bool> {
    if overwrite.chords || store.chords(track_id)?.is_empty() {
        store.save_chords(track_id, chords)?;
        return Ok(true);
    }
    Ok(false)
}

/// All three kinds at once.
#[cfg(test)]
fn store_editable(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    tempo: Option<&TempoMap>,
    sections: &[AutoSection],
    chords: &[Chord],
) -> Result<Written> {
    Ok(Written {
        tempo: store_tempo(store, track_id, overwrite, tempo)?,
        sections: store_sections(store, track_id, overwrite, sections)?,
        chords: store_chords(store, track_id, overwrite, chords)?,
    })
}

/// What an analysis run found and what it wrote.
#[derive(Clone, Debug)]
pub struct Report {
    pub analysis: Analysis,
    pub beats: usize,
    pub downbeats: usize,
    /// False if the track already had a tempo map and it was not to be overwritten, or no beats were found.
    pub tempo_written: bool,
    pub tempo_events: usize,
    pub chords: usize,
    /// False if the song had chords and they were not to be overwritten.
    pub chords_written: bool,
    pub sections: usize,
    /// False if the song had sections and they were not to be overwritten, or none were found.
    pub sections_written: bool,
    /// Detected notes and drum hits, over all stems.
    pub notes: usize,
    /// Stretches in different keys; 0 if the song stays in one key.
    pub key_changes: usize,
    /// Findings of the quality checks.
    pub checks: usize,
    /// Steps that were skipped, with the reason.
    pub warnings: Vec<String>,
}

struct StemSignal {
    name: String,
    /// Mono, at [`ANALYSIS_RATE`].
    samples: Vec<f32>,
    /// Mean power per [`ENVELOPE_HOP_S`].
    envelope: Vec<f32>,
}

fn to_analysis_rate(samples: Vec<f32>, sample_rate: u32) -> Vec<f32> {
    resample::resample(AudioBuffer::new(sample_rate, 1, samples), ANALYSIS_RATE).samples
}

fn envelope(samples: &[f32]) -> Vec<f32> {
    power_envelope(samples, (ANALYSIS_RATE as f64 * ENVELOPE_HOP_S) as usize)
}

/// Mean level in dB of an envelope between two times.
fn level_db(envelope: &[f32], start_s: f64, end_s: f64) -> f32 {
    let a = ((start_s / ENVELOPE_HOP_S) as usize).min(envelope.len());
    let b = ((end_s / ENVELOPE_HOP_S).ceil() as usize).clamp(a, envelope.len());
    if a == b {
        return -120.0;
    }
    power_to_db(envelope[a..b].iter().sum::<f32>() / (b - a) as f32)
}

/// Beat times covering the whole song: the detected beats, continued at both ends; without
/// detected beats the tempo map's beats; without either, half-second steps.
fn chord_boundaries(beats: &[f64], map: Option<&TempoMap>, duration_s: f64) -> Vec<f64> {
    if beats.len() >= 8 {
        let mut out = beats.to_vec();
        let first_step = (beats[1] - beats[0]).max(0.1);
        while out[0] - first_step > -1e-6 {
            out.insert(0, out[0] - first_step);
        }
        let last_step = (beats[beats.len() - 1] - beats[beats.len() - 2]).max(0.1);
        while out[out.len() - 1] + last_step < duration_s {
            out.push(out[out.len() - 1] + last_step);
        }
        out.push(duration_s);
        return out;
    }
    if let Some(map) = map {
        let mut out: Vec<f64> = Vec::new();
        let mut bar = map.bar_at(0.0).floor();
        loop {
            let sig = map.signature_at_bar(bar as i64);
            for beat in 0..sig.numerator {
                let t = map.time_of_bar(bar + beat as f64 / sig.numerator as f64);
                if t >= duration_s {
                    out.push(duration_s);
                    return out;
                }
                if t >= 0.0 {
                    out.push(t);
                }
            }
            bar += 1.0;
        }
    }
    let mut out: Vec<f64> = (0..)
        .map(|k| k as f64 * 0.5)
        .take_while(|t| *t < duration_s)
        .collect();
    out.push(duration_s);
    out
}

/// Bar lines within the song, starting with the first bar that begins at (or a hair before) 0.
fn bar_lines(map: &TempoMap, duration_s: f64) -> Vec<f64> {
    let mut out = Vec::new();
    let mut bar = map.bar_at(-0.05).ceil();
    loop {
        let t = map.time_of_bar(bar);
        if t >= duration_s || out.len() > 100_000 {
            break;
        }
        out.push(t.max(0.0));
        bar += 1.0;
    }
    out
}

/// One feature vector per bar: its harmony and how loud each stem is.
#[profiling::function]
fn bar_features(
    lines: &[f64],
    duration_s: f64,
    harmony: &Chroma,
    envelopes: &[&[f32]],
) -> Vec<Vec<f32>> {
    (0..lines.len())
        .map(|i| {
            let (start, end) = (lines[i], lines.get(i + 1).copied().unwrap_or(duration_s));
            let mut c = harmony.sum(start, end);
            l2_normalize(&mut c);
            let mut f = c.to_vec();
            for env in envelopes {
                // -60 dB and below counts as silent; loud stems reach about 1.
                f.push(((level_db(env, start, end) + 60.0) / 45.0).clamp(0.0, 1.5));
            }
            f
        })
        .collect()
}

/// Analyses one track and stores the results.
///
/// The tempo map, the sections and the chords are each only written if the song has none
/// yet, or if `overwrite` says so: then the detected ones replace all of that kind. See
/// [`Overwrite`].
#[profiling::function]
pub fn analyze_track(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    overwrite: Overwrite,
    job: &JobHandle,
) -> Result<Report> {
    let mut warnings = Vec::new();

    // Without the beat model everything else still runs; chords then follow the tempo map
    // the song has, and sections need one.
    let found_beats = match ensure_model(settings, beats::MODEL_NAME, &job.part(0.0, 0.05))
        .and_then(|_| steps::beats(store, settings, track_id, overwrite, &job.part(0.05, 0.45)))
    {
        Ok(found) => found,
        Err(e) => {
            job.check_cancelled()?;
            warnings.push(format!("beat detection skipped: {e:#}"));
            steps::BeatsFound::default()
        }
    };
    warnings.extend(found_beats.warnings.iter().cloned());

    let levels = steps::levels(store, track_id, &job.part(0.45, 0.5))?;
    warnings.extend(levels.warnings);
    // The later steps read the same stems; a stem that cannot be read was reported above.
    steps::key(store, track_id, &job.part(0.5, 0.55))?;
    let chords = steps::chords(store, track_id, overwrite, &job.part(0.55, 0.6))?;

    let mut notes = 0;
    let stems: Vec<String> = store
        .separation_for_track(track_id)?
        .map(|s| s.stems.into_iter().map(|s| s.name).collect())
        .unwrap_or_default();
    for (k, stem) in stems.iter().enumerate() {
        let share = 0.3 / stems.len() as f32;
        let part = job.part(0.6 + share * k as f32, 0.6 + share * (k + 1) as f32);
        match steps::notes(store, settings, track_id, stem, &part) {
            Ok(found) => notes += found,
            Err(e) => {
                job.check_cancelled()?;
                warnings.push(format!("notes of '{stem}' skipped: {e:#}"));
            }
        }
    }

    let sections = steps::sections(store, track_id, overwrite, &job.part(0.9, 0.95))?;
    let (key_changes, _) = steps::key_changes(store, track_id, &job.part(0.95, 1.0))?;
    warnings.extend(sections.warnings);
    job.set_fraction(1.0);
    job.set_message("Done");

    Ok(Report {
        analysis: store
            .analysis(track_id)?
            .ok_or_else(|| anyhow!("the analysis was not saved"))?,
        beats: found_beats.beats,
        downbeats: found_beats.downbeats,
        tempo_written: found_beats.tempo_written,
        tempo_events: found_beats.tempo_events,
        chords: chords.chords,
        chords_written: chords.written,
        sections: sections.sections,
        sections_written: sections.written,
        notes,
        key_changes,
        checks: levels.checks,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song in the store with a tempo map, two sections and two chords, as an analysis or
    /// the user left them.
    fn song_with_everything() -> (Store, i64) {
        let store = Store::open_in_memory().unwrap();
        let id = store
            .upsert_track(&stem_core::store::NewTrack {
                path: "/music/a.mp3".into(),
                title: "A".into(),
                ..Default::default()
            })
            .unwrap();
        // The analysis stores its results only for a song whose folder is there.
        store.create_song_folder(id).unwrap();
        let written = store_editable(
            &store,
            id,
            Overwrite::NONE,
            Some(&TempoMap::new(0.5, 100.0, 3, 4)),
            &sections(&["Mine 1", "Mine 2"]),
            &chords(&["Am", "F"]),
        )
        .unwrap();
        // A song that has none of a kind gets it without being asked.
        assert_eq!(
            written,
            Written {
                tempo: true,
                sections: true,
                chords: true
            }
        );
        (store, id)
    }

    fn sections(names: &[&str]) -> Vec<AutoSection> {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                (
                    n.to_string(),
                    i as f64 * 8.0,
                    (i + 1) as f64 * 8.0,
                    i as u32,
                )
            })
            .collect()
    }

    fn chords(labels: &[&str]) -> Vec<Chord> {
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| Chord {
                start_s: i as f64 * 2.0,
                end_s: (i + 1) as f64 * 2.0,
                label: l.to_string(),
                ..Default::default()
            })
            .collect()
    }

    /// What the store holds of the three kinds: first tempo, section names, chord labels.
    fn stored(store: &Store, id: i64) -> (f64, Vec<String>, Vec<String>) {
        (
            store.load_tempo_map(id).unwrap().tempos()[0].bpm,
            store
                .sections(id)
                .unwrap()
                .into_iter()
                .map(|s| s.name)
                .collect(),
            store
                .chords(id)
                .unwrap()
                .into_iter()
                .map(|c| c.label)
                .collect(),
        )
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn analysing_again_keeps_what_the_song_has() {
        let (store, id) = song_with_everything();
        // Edits make no difference to the rule, and neither does a click that edits nothing.
        let mut first = store.sections(id).unwrap()[0].clone();
        store.update_section(&first).unwrap();
        first.name = "Intro".into();
        store.update_section(&first).unwrap();

        let detected_map = TempoMap::new(0.1, 140.0, 4, 4);
        let written = store_editable(
            &store,
            id,
            Overwrite::NONE,
            Some(&detected_map),
            &sections(&["A", "B", "C"]),
            &chords(&["C", "G", "D"]),
        )
        .unwrap();
        assert_eq!(written, Written::default());
        assert_eq!(
            stored(&store, id),
            (100.0, names(&["Intro", "Mine 2"]), names(&["Am", "F"]))
        );
        assert_eq!(
            store
                .load_tempo_map(id)
                .unwrap()
                .signature_at_bar(0)
                .numerator,
            3
        );
    }

    #[test]
    fn analysing_again_replaces_exactly_the_kinds_asked_for() {
        let detected_map = TempoMap::new(0.1, 140.0, 4, 4);
        let run = |overwrite: Overwrite| {
            let (store, id) = song_with_everything();
            let written = store_editable(
                &store,
                id,
                overwrite,
                Some(&detected_map),
                &sections(&["A", "B", "C"]),
                &chords(&["C", "G", "D"]),
            )
            .unwrap();
            (written, stored(&store, id))
        };
        let (old_sections, old_chords) = (names(&["Mine 1", "Mine 2"]), names(&["Am", "F"]));
        let (new_sections, new_chords) = (names(&["A", "B", "C"]), names(&["C", "G", "D"]));

        let (written, got) = run(Overwrite::parse("tempo").unwrap());
        assert!(written.tempo && !written.sections && !written.chords);
        assert_eq!(got, (140.0, old_sections.clone(), old_chords.clone()));

        let (written, got) = run(Overwrite::parse("sections").unwrap());
        assert!(!written.tempo && written.sections && !written.chords);
        assert_eq!(got, (100.0, new_sections.clone(), old_chords.clone()));

        let (written, got) = run(Overwrite::parse("chords").unwrap());
        assert!(!written.tempo && !written.sections && written.chords);
        assert_eq!(got, (100.0, old_sections.clone(), new_chords.clone()));

        let (_, got) = run(Overwrite::ALL);
        assert_eq!(got, (140.0, new_sections, new_chords));
    }

    #[test]
    fn nothing_detected_removes_nothing() {
        let (store, id) = song_with_everything();
        // No tempo could be fitted and no sections were found: both stay, even when they
        // were to be overwritten. Chords were looked for and none found: those go.
        let written = store_editable(&store, id, Overwrite::ALL, None, &[], &[]).unwrap();
        assert!(!written.tempo && !written.sections && written.chords);
        assert_eq!(
            stored(&store, id),
            (100.0, names(&["Mine 1", "Mine 2"]), Vec::<String>::new())
        );
    }

    #[test]
    fn overwrite_kinds_from_the_command_line() {
        assert_eq!(Overwrite::parse("").unwrap(), Overwrite::NONE);
        assert_eq!(
            Overwrite::parse("tempo,sections,chords").unwrap(),
            Overwrite::ALL
        );
        let some = Overwrite::parse("chords, tempo").unwrap();
        assert!(some.tempo && some.chords && !some.sections);
        assert!(Overwrite::parse("lyrics").is_err());
    }

    #[test]
    fn chord_boundaries_cover_the_song() {
        let beats: Vec<f64> = (0..20).map(|k| 1.1 + k as f64 * 0.5).collect();
        let b = chord_boundaries(&beats, None, 12.0);
        assert!((b[0] - 0.1).abs() < 1e-9, "{b:?}");
        assert_eq!(*b.last().unwrap(), 12.0);
        assert!(b.windows(2).all(|w| w[1] > w[0]));

        let map = TempoMap::new(0.5, 120.0, 4, 4);
        let b = chord_boundaries(&[], Some(&map), 3.2);
        assert_eq!(b, [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.2]);

        assert_eq!(chord_boundaries(&[], None, 1.2), [0.0, 0.5, 1.0, 1.2]);
    }

    #[test]
    fn bar_lines_start_inside_the_song() {
        let map = TempoMap::new(0.5, 120.0, 4, 4);
        assert_eq!(bar_lines(&map, 7.0), [0.5, 2.5, 4.5, 6.5]);
        let map = TempoMap::new(-0.01, 120.0, 4, 4);
        assert_eq!(bar_lines(&map, 3.0), [0.0, 1.99]);
    }
}
