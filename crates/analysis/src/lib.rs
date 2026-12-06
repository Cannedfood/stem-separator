//! Automatic analysis of a song: beats and tempo map, key (and key changes) and tuning,
//! chords, sections, loudness, where each stem plays, the notes of each stem, drum hits and
//! quality checks; separately, the lyrics. No UI dependencies.
//!
//! Three steps use a model through ONNX Runtime: beat tracking (Beat This!, installed like a
//! separation model) and the notes (SwiftF0 for bass and vocals, Basic Pitch for the other
//! pitched stems; both are small enough to be built into the app). The lyrics use Whisper
//! through whisper.cpp. Everything else is signal processing on the mix and, where a
//! separation exists, on the stems.

pub mod activity;
pub mod basic_pitch;
pub mod beats;
pub mod checks;
pub mod chords;
pub mod drums;
pub mod key;
pub mod loudness;
pub mod lyrics;
pub mod midi;
pub mod pitch;
pub mod sections;
pub mod spectral;
pub mod tempo_fit;

use anyhow::{Context, Result, anyhow, bail};
use stemsep_audio::{AudioBuffer, decode, resample};
use stemsep_core::jobs::JobHandle;
use stemsep_core::store::{
    Analysis, AutoSection, Beat, Check, Chord, KeyChange, Note, StemActivity,
};
use stemsep_core::tempo::TempoMap;
use stemsep_core::{Settings, Store};
use stemsep_separator::pipeline::ensure_model;

use crate::beats::BeatTracker;
use crate::spectral::{Chroma, l2_normalize, mono, power_envelope, power_to_db};

/// Sample rate the harmonic analysis runs at.
const ANALYSIS_RATE: u32 = 22050;
/// Level envelopes have one value per this many seconds.
const ENVELOPE_HOP_S: f64 = 0.05;

/// What an analysis run found and what it wrote.
#[derive(Clone, Debug)]
pub struct Report {
    pub analysis: Analysis,
    pub beats: usize,
    pub downbeats: usize,
    /// False if the track already had a tempo map and `overwrite` was off, or no beats were found.
    pub tempo_written: bool,
    pub tempo_events: usize,
    pub chords: usize,
    pub sections: usize,
    /// False if the user's own sections were kept instead.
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
/// The detected tempo map is only written if the track has none yet, or with `overwrite`.
/// Detected sections never replace sections the user made or edited.
pub fn analyze_track(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    overwrite: bool,
    job: &JobHandle,
) -> Result<Report> {
    let track = store
        .track(track_id)?
        .ok_or_else(|| anyhow!("track not found"))?;
    let mut warnings = Vec::new();
    let check_cancelled = || {
        if job.is_cancelled() {
            Err(anyhow!("cancelled"))
        } else {
            Ok(())
        }
    };

    job.set_message("Decoding audio");
    job.set_fraction(0.0);
    let mix = decode::decode_file(&track.path)
        .with_context(|| format!("decoding {}", track.path.display()))?;
    let duration_s = mix.duration_s();
    if duration_s < 1.0 {
        bail!("the file is too short to analyse");
    }
    let loudness = loudness::measure(&mix);
    let mut found: Vec<Check> = Vec::new();
    found.extend(checks::clipping_check(&mix, ""));
    let mix_mono = to_analysis_rate(mono(&mix), mix.sample_rate);
    drop(mix);
    check_cancelled()?;

    // ---- beats and tempo map ----
    job.set_message("Detecting beats");
    job.set_fraction(0.1);
    let models_dir = settings.models_dir();
    let detected = match ensure_model(settings, beats::MODEL_NAME, job)
        .and_then(|_| BeatTracker::load(&models_dir))
    {
        Ok(mut tracker) => {
            job.set_message("Detecting beats");
            tracker.track(&mix_mono, |f| {
                job.set_fraction(0.1 + 0.4 * f);
                !job.is_cancelled()
            })?
        }
        Err(e) => {
            warnings.push(format!("beat detection skipped: {e:#}"));
            beats::Beats::default()
        }
    };
    check_cancelled()?;

    let fit = tempo_fit::fit_tempo_map(&detected.beats, &detected.downbeats);
    if fit.is_none() && !detected.beats.is_empty() {
        warnings.push("too few beats for a tempo map".to_string());
    }
    let had_map = store.has_tempo_map(track_id)?;
    let tempo_written = fit.is_some() && (overwrite || !had_map);
    let grid: Option<TempoMap> = match &fit {
        Some(f) if tempo_written => Some(f.map.clone()),
        _ if had_map => Some(store.load_tempo_map(track_id)?),
        _ => None,
    };

    // ---- stems ----
    job.set_message("Reading stems");
    job.set_fraction(0.5);
    let mut stems: Vec<StemSignal> = Vec::new();
    if let Some(separation) = store.separation_for_track(track_id)? {
        for stem in &separation.stems {
            match decode::decode_file(&stem.path) {
                Ok(audio) => {
                    found.extend(checks::clipping_check(&audio, &stem.name));
                    let samples = to_analysis_rate(mono(&audio), audio.sample_rate);
                    stems.push(StemSignal {
                        name: stem.name.clone(),
                        envelope: envelope(&samples),
                        samples,
                    });
                }
                Err(e) => warnings.push(format!("stem '{}' could not be read: {e:#}", stem.name)),
            }
            check_cancelled()?;
        }
    }
    let activity: Vec<StemActivity> = stems
        .iter()
        .flat_map(|s| {
            activity::active_regions(&s.envelope, ENVELOPE_HOP_S)
                .into_iter()
                .map(|(start_s, end_s)| StemActivity {
                    stem: s.name.clone(),
                    start_s,
                    end_s: end_s.min(duration_s),
                })
        })
        .collect();

    let silent: Vec<&str> = stems
        .iter()
        .filter(|s| {
            let regions: Vec<(f64, f64)> = activity
                .iter()
                .filter(|a| a.stem == s.name)
                .map(|a| (a.start_s, a.end_s))
                .collect();
            match checks::silence_check(&s.name, &regions) {
                Some(check) => {
                    found.push(check);
                    true
                }
                None => false,
            }
        })
        .map(|s| s.name.as_str())
        .collect();
    let envelopes: Vec<(&str, &[f32])> = stems
        .iter()
        .map(|s| (s.name.as_str(), &s.envelope[..]))
        .collect();
    found.extend(checks::bleed_checks(&envelopes, ENVELOPE_HOP_S));

    // ---- harmony: key, tuning, chords ----
    job.set_message("Detecting key and chords");
    job.set_fraction(0.56);
    // Drums only add noise to the pitch content; leave them out when there are stems.
    let pitched: Vec<&StemSignal> = stems.iter().filter(|s| s.name != "drums").collect();
    let harmony_signal: Vec<f32> = if pitched.is_empty() {
        mix_mono.clone()
    } else {
        let len = pitched.iter().map(|s| s.samples.len()).max().unwrap_or(0);
        let mut sum = vec![0f32; len];
        for s in &pitched {
            sum.iter_mut().zip(&s.samples).for_each(|(o, v)| *o += v);
        }
        sum
    };
    let spec = spectral::spectrogram(&harmony_signal, ANALYSIS_RATE, 4096, 1024);
    let tuning_cents = spectral::estimate_tuning(&spec, 100.0, 2000.0);
    let harmony = spectral::chroma(&spec, 100.0, 2000.0, tuning_cents);
    drop(spec);
    let bass = stems.iter().find(|s| s.name == "bass").map(|s| {
        let spec = spectral::spectrogram(&s.samples, ANALYSIS_RATE, 8192, 1024);
        spectral::chroma(&spec, 40.0, 300.0, tuning_cents)
    });
    check_cancelled()?;

    let detected_key = key::detect_key(&harmony.sum(0.0, duration_s));
    let boundaries = chord_boundaries(&detected.beats, grid.as_ref(), duration_s);
    let chords: Vec<Chord> = chords::detect_chords(&harmony, bass.as_ref(), &boundaries)
        .into_iter()
        .map(|c| Chord {
            start_s: c.start_s,
            end_s: c.end_s,
            label: c.label,
        })
        .collect();

    // ---- notes and drum hits ----
    job.set_message("Detecting notes");
    job.set_fraction(0.6);
    let mut notes: Vec<Note> = Vec::new();
    let playing: Vec<&StemSignal> = stems
        .iter()
        .filter(|s| !silent.contains(&s.name.as_str()))
        .collect();
    for (k, stem) in playing.iter().enumerate() {
        let (from, share) = (
            0.6 + 0.3 * k as f32 / playing.len() as f32,
            0.3 / playing.len() as f32,
        );
        let progress = |f: f32| {
            job.set_fraction(from + share * f);
            !job.is_cancelled()
        };
        let at_rate = |rate: u32| {
            resample::resample(
                AudioBuffer::new(ANALYSIS_RATE, 1, stem.samples.clone()),
                rate,
            )
            .samples
        };
        let result: Result<Vec<Note>> = match stem.name.as_str() {
            "drums" => Ok(drums::detect_hits(&stem.samples, ANALYSIS_RATE, &stem.name)),
            // One voice at a time: follow its pitch. The bass is tracked an octave up,
            // because its lowest notes are below the range of the model.
            "bass" => pitch::PitchTracker::new().and_then(|mut t| {
                let track = t.track_octave_down(&at_rate(pitch::SAMPLE_RATE / 2), progress)?;
                Ok(pitch::notes_from_pitch(&track, tuning_cents, &stem.name))
            }),
            "vocals" => pitch::PitchTracker::new().and_then(|mut t| {
                let track = t.track(&at_rate(pitch::SAMPLE_RATE), progress)?;
                Ok(pitch::notes_from_pitch(&track, tuning_cents, &stem.name))
            }),
            // Several notes at once.
            _ => basic_pitch::BasicPitch::new().and_then(|mut m| {
                m.notes(&at_rate(basic_pitch::SAMPLE_RATE), &stem.name, progress)
            }),
        };
        check_cancelled()?;
        match result {
            Ok(found) => notes.extend(found),
            Err(e) => warnings.push(format!("notes of '{}' skipped: {e:#}", stem.name)),
        }
    }

    // ---- sections and key changes ----
    job.set_message("Detecting sections");
    job.set_fraction(0.92);
    let mix_envelope = envelope(&mix_mono);
    let mut key_changes: Vec<KeyChange> = Vec::new();
    let mut auto_sections: Vec<AutoSection> = Vec::new();
    match &grid {
        Some(map) => {
            let lines = bar_lines(map, duration_s);
            let envelopes: Vec<&[f32]> = if stems.is_empty() {
                vec![&mix_envelope[..]]
            } else {
                stems.iter().map(|s| &s.envelope[..]).collect()
            };
            let features = bar_features(&lines, duration_s, &harmony, &envelopes);
            let spans = sections::detect_sections(&features);
            let times: Vec<(f64, f64)> = spans
                .iter()
                .map(|s| {
                    let start_s = if s.start_bar == 0 {
                        0.0
                    } else {
                        lines[s.start_bar]
                    };
                    (start_s, lines.get(s.end_bar).copied().unwrap_or(duration_s))
                })
                .collect();
            // Where the vocals are heard decides most of the names.
            let has_vocals = stems.iter().any(|s| s.name == "vocals");
            let facts: Vec<sections::SectionFacts> = spans
                .iter()
                .zip(&times)
                .map(|(s, (start_s, end_s))| sections::SectionFacts {
                    group: s.group,
                    bars: s.end_bar - s.start_bar,
                    level_db: level_db(&mix_envelope, *start_s, *end_s),
                    vocals: has_vocals.then(|| {
                        let sung: f64 = activity
                            .iter()
                            .filter(|a| a.stem == "vocals")
                            .map(|a| (a.end_s.min(*end_s) - a.start_s.max(*start_s)).max(0.0))
                            .sum();
                        (sung / (end_s - start_s).max(1e-6)) as f32
                    }),
                })
                .collect();
            for ((s, (start_s, end_s)), name) in spans
                .iter()
                .zip(&times)
                .zip(sections::name_sections(&facts))
            {
                auto_sections.push((name, *start_s, *end_s, s.group as u32));
            }

            let bars: Vec<[f32; 12]> = (0..lines.len())
                .map(|i| harmony.sum(lines[i], lines.get(i + 1).copied().unwrap_or(duration_s)))
                .collect();
            key_changes = key::detect_key_changes(&bars, detected_key)
                .into_iter()
                .map(|(bar, k)| KeyChange {
                    start_s: if bar == 0 { 0.0 } else { lines[bar] },
                    key: k.name(),
                })
                .collect();
        }
        None => warnings.push("sections skipped: the song has no bar grid".to_string()),
    }
    check_cancelled()?;

    // ---- store ----
    job.set_message("Saving");
    let analysis = Analysis {
        key: detected_key.map(|k| k.name()).unwrap_or_default(),
        key_confidence: detected_key.map(|k| k.confidence as f64).unwrap_or(0.0),
        tuning_cents,
        loudness_lufs: loudness.integrated_lufs,
        peak_db: loudness.peak_db,
        bpm: fit.as_ref().map(|f| f.main_bpm),
    };
    let beat_rows: Vec<Beat> = detected
        .beats
        .iter()
        .map(|t| Beat {
            time_s: *t,
            downbeat: detected.downbeats.iter().any(|d| (d - t).abs() < 1e-6),
        })
        .collect();
    store.save_analysis(track_id, &analysis, &beat_rows, &chords, &activity)?;
    store.save_analysis_details(track_id, &notes, &key_changes, &found)?;
    if tempo_written && let Some(f) = &fit {
        store.save_tempo_map(track_id, &f.map)?;
    }
    // Without `overwrite`, sections are only filled in for a song that has none at all.
    let sections_written =
        if !auto_sections.is_empty() && (overwrite || store.sections(track_id)?.is_empty()) {
            store.replace_auto_sections(track_id, &auto_sections)?
        } else {
            false
        };
    job.set_fraction(1.0);
    job.set_message("Done");

    Ok(Report {
        analysis,
        beats: detected.beats.len(),
        downbeats: detected.downbeats.len(),
        tempo_written,
        tempo_events: fit.as_ref().map(|f| f.map.tempos().len()).unwrap_or(0),
        chords: chords.len(),
        sections: auto_sections.len(),
        sections_written,
        notes: notes.len(),
        key_changes: key_changes.len(),
        checks: found.len(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
