//! The steps of the song analysis. Each reads what it needs (the song, its stems, results of
//! earlier steps from the database), stores its own results and nothing else, and can so be
//! run, cancelled and repeated on its own; [`crate::analyze_track`] runs them in order.
//!
//! What a step needs from other steps:
//!
//! | Step | Needs |
//! |---|---|
//! | [`beats`] | the beat model; works on the song itself, not on the stems |
//! | [`levels`] | nothing |
//! | [`key`], [`chords`], [`key_changes`], [`sections`] | [`beats`]: the beats and the bar grid |
//! | [`notes`] of bass and vocals | [`key`]: the tuning |
//! | [`notes`] of the drums (the hits and the beats they are close to; with the model that splits drums, if it is there) | [`beats`]: the bar grid |
//! | [`notes`] of other stems | nothing |
//!
//! All but [`beats`] work on the stems where the song has some, so they also need the
//! separation to be finished.
//!
//! Key, chords, key changes and sections each work out the harmony of the song again. That
//! is the price of running them separately; it takes a fraction of the time the models need.

use super::*;

/// The song itself, decoded.
struct Mix {
    duration_s: f64,
    /// Mono, at [`ANALYSIS_RATE`].
    mono: Vec<f32>,
}

#[profiling::function]
fn decode_mix(store: &Store, track_id: i64) -> Result<AudioBuffer> {
    let track = store
        .track(track_id)?
        .ok_or_else(|| anyhow!("track not found"))?;
    let mix = decode::decode_file(&track.path)
        .with_context(|| format!("decoding {}", track.path.display()))?;
    if mix.duration_s() < 1.0 {
        bail!("the file is too short to analyse");
    }
    Ok(mix)
}

#[profiling::function]
fn read_mix(store: &Store, track_id: i64) -> Result<Mix> {
    let mix = decode_mix(store, track_id)?;
    Ok(Mix {
        duration_s: mix.duration_s(),
        mono: to_analysis_rate(mono(&mix), mix.sample_rate),
    })
}

/// The stems of the song's separation (none if it has not been separated). `seen` gets every
/// stem as it was decoded. A stem that cannot be read is left out, with a warning.
#[profiling::function]
fn read_stems(
    store: &Store,
    track_id: i64,
    job: &JobHandle,
    warnings: &mut Vec<String>,
    mut seen: impl FnMut(&AudioBuffer, &str),
) -> Result<Vec<StemSignal>> {
    let mut stems: Vec<StemSignal> = Vec::new();
    if let Some(separation) = store.separation_for_track(track_id)? {
        for stem in &separation.stems {
            match decode::decode_file(&stem.path) {
                Ok(audio) => {
                    seen(&audio, &stem.name);
                    let samples = to_analysis_rate(mono(&audio), audio.sample_rate);
                    stems.push(StemSignal {
                        name: stem.name.clone(),
                        envelope: envelope(&samples),
                        samples,
                    });
                }
                Err(e) => warnings.push(format!("stem '{}' could not be read: {e:#}", stem.name)),
            }
            job.check_cancelled()?;
        }
    }
    Ok(stems)
}

fn stem_activity(stems: &[StemSignal], duration_s: f64) -> Vec<StemActivity> {
    stems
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
        .collect()
}

/// What the harmonic steps work on.
struct Harmony {
    mix: Mix,
    stems: Vec<StemSignal>,
    tuning_cents: f64,
    /// Everything pitched: all stems but the drums, or the song where it has no stems.
    chroma: Chroma,
    /// What plays the chords: the same without the singing, which is often on notes that
    /// are not in the chord. The same as `chroma` where there is nothing else.
    accompaniment: Option<Chroma>,
}

impl Harmony {
    /// The chords of the song as they are detected now (not as they are stored: those may
    /// have been edited, or be from an earlier run), one per beat at the finest: on the
    /// detected beats, without those on the beats of the tempo map, without either in
    /// half-second steps.
    #[profiling::function]
    fn chords(&self, store: &Store, track_id: i64) -> Result<Vec<chords::ChordSpan>> {
        let bass = self.stems.iter().find(|s| s.name == "bass").map(|s| {
            let spec = spectral::spectrogram(&s.samples, ANALYSIS_RATE, 8192, 1024);
            spectral::chroma(&spec, 40.0, 300.0, self.tuning_cents)
        });
        let beat_times: Vec<f64> = store.beats(track_id)?.iter().map(|b| b.time_s).collect();
        let boundaries = chord_boundaries(
            &beat_times,
            grid(store, track_id)?.as_ref(),
            self.mix.duration_s,
        );
        Ok(chords::detect_chords(
            self.accompaniment.as_ref().unwrap_or(&self.chroma),
            bass.as_ref(),
            &boundaries,
        ))
    }
}

#[profiling::function]
fn read_harmony(
    store: &Store,
    track_id: i64,
    job: &JobHandle,
    warnings: &mut Vec<String>,
) -> Result<Harmony> {
    job.set_message("Reading the song");
    job.set_fraction(0.0);
    let mix = read_mix(store, track_id)?;
    job.check_cancelled()?;
    job.set_fraction(0.2);
    let stems = read_stems(store, track_id, job, warnings, |_, _| {})?;
    job.set_fraction(0.6);
    // Drums only add noise to the pitch content; leave them out when there are stems.
    let pitched: Vec<&StemSignal> = stems.iter().filter(|s| s.name != "drums").collect();
    let summed: Vec<f32>;
    let signal: &[f32] = if pitched.is_empty() {
        &mix.mono
    } else {
        let len = pitched.iter().map(|s| s.samples.len()).max().unwrap_or(0);
        let mut sum = vec![0f32; len];
        for s in &pitched {
            sum.iter_mut().zip(&s.samples).for_each(|(o, v)| *o += v);
        }
        summed = sum;
        &summed
    };
    let spec = spectral::spectrogram(signal, ANALYSIS_RATE, 4096, 1024);
    let tuning_cents = spectral::estimate_tuning(&spec, 100.0, 2000.0);
    let chroma = spectral::chroma(&spec, 100.0, 2000.0, tuning_cents);
    job.check_cancelled()?;
    // Without the singing, where something else is left that is not next to silent.
    let playing: Vec<&StemSignal> = pitched
        .iter()
        .copied()
        .filter(|s| s.name != "vocals")
        .collect();
    let power = |stems: &[&StemSignal]| -> f32 {
        stems.iter().map(|s| s.envelope.iter().sum::<f32>()).sum()
    };
    let accompaniment = (playing.len() < pitched.len() && power(&playing) > 0.01 * power(&pitched))
        .then(|| {
            let len = playing.iter().map(|s| s.samples.len()).max().unwrap_or(0);
            let mut sum = vec![0f32; len];
            for s in &playing {
                sum.iter_mut().zip(&s.samples).for_each(|(o, v)| *o += v);
            }
            let spec = spectral::spectrogram(&sum, ANALYSIS_RATE, 4096, 1024);
            spectral::chroma(&spec, 100.0, 2000.0, tuning_cents)
        });
    job.check_cancelled()?;
    job.set_fraction(0.8);
    Ok(Harmony {
        mix,
        stems,
        tuning_cents,
        chroma,
        accompaniment,
    })
}

/// The bar grid the song has now, if any.
fn grid(store: &Store, track_id: i64) -> Result<Option<TempoMap>> {
    Ok(if store.has_tempo_map(track_id)? {
        Some(store.load_tempo_map(track_id)?)
    } else {
        None
    })
}

fn done(job: &JobHandle) {
    job.set_fraction(1.0);
    job.set_message("Done");
}

/// What [`beats`] found and wrote.
#[derive(Clone, Debug, Default)]
pub struct BeatsFound {
    pub beats: usize,
    pub downbeats: usize,
    pub bpm: Option<f64>,
    /// False if the track already had a tempo map and it was not to be overwritten, or no
    /// tempo map could be fitted.
    pub tempo_written: bool,
    pub tempo_events: usize,
    pub warnings: Vec<String>,
}

/// Detects the beats and fits a tempo map with time signatures to them. The beat model has
/// to be installed.
///
/// The tempo map is only written if the track has none yet, or with `overwrite.tempo`: then
/// the detected one replaces all of it.
#[profiling::function]
pub fn beats(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    overwrite: Overwrite,
    job: &JobHandle,
) -> Result<BeatsFound> {
    let mut warnings = Vec::new();
    job.set_message("Reading the song");
    job.set_fraction(0.0);
    // The first step of an analysis, and the one that does not wait for stems: the song's
    // folder is made here if there is none. What this and the later steps find is stored
    // only while it is still there.
    store.create_song_folder(track_id)?;
    let mix = read_mix(store, track_id)?;
    job.check_cancelled()?;

    job.set_message("Loading the beat model");
    let mut tracker = BeatTracker::load(&settings.models_dir())?;
    job.set_message("Detecting beats");
    let detected = tracker.track(&mix.mono, |f| {
        job.set_fraction(0.05 + 0.9 * f);
        !job.is_cancelled()
    })?;
    job.check_cancelled()?;

    let fit = tempo_fit::fit_tempo_map(&detected.beats, &detected.downbeats);
    if fit.is_none() && !detected.beats.is_empty() {
        warnings.push("too few beats for a tempo map".to_string());
    }

    job.set_message("Saving");
    let rows: Vec<Beat> = detected
        .beats
        .iter()
        .map(|t| Beat {
            time_s: *t,
            downbeat: detected.downbeats.iter().any(|d| (d - t).abs() < 1e-6),
        })
        .collect();
    let bpm = fit.as_ref().map(|f| f.main_bpm);
    job.check_cancelled()?;
    store.save_beats(track_id, &rows, bpm)?;
    let tempo_written = store_tempo(store, track_id, overwrite, fit.as_ref().map(|f| &f.map))?;
    done(job);
    Ok(BeatsFound {
        beats: detected.beats.len(),
        downbeats: detected.downbeats.len(),
        bpm,
        tempo_written,
        tempo_events: fit.as_ref().map(|f| f.map.tempos().len()).unwrap_or(0),
        warnings,
    })
}

/// What [`levels`] found.
#[derive(Clone, Debug, Default)]
pub struct LevelsFound {
    /// Findings of the quality checks.
    pub checks: usize,
    pub warnings: Vec<String>,
}

/// Measures loudness and true peak of the song, finds where each stem plays, and checks the song
/// and the stems for clipping, silence and bleed.
#[profiling::function]
pub fn levels(store: &Store, track_id: i64, job: &JobHandle) -> Result<LevelsFound> {
    let mut warnings = Vec::new();
    job.set_message("Reading the song");
    job.set_fraction(0.0);
    let mix = decode_mix(store, track_id)?;
    let duration_s = mix.duration_s();
    job.set_message("Measuring loudness");
    let loudness = loudness::measure(&mix);
    let mut found: Vec<Check> = Vec::new();
    found.extend(checks::clipping_check(&mix, ""));
    drop(mix);
    job.check_cancelled()?;

    job.set_message("Checking the stems");
    job.set_fraction(0.3);
    let mut clipped: Vec<Check> = Vec::new();
    let stems = read_stems(store, track_id, job, &mut warnings, |audio, name| {
        clipped.extend(checks::clipping_check(audio, name))
    })?;
    found.extend(clipped);
    job.set_fraction(0.9);
    let activity = stem_activity(&stems, duration_s);
    for s in &stems {
        let regions: Vec<(f64, f64)> = activity
            .iter()
            .filter(|a| a.stem == s.name)
            .map(|a| (a.start_s, a.end_s))
            .collect();
        found.extend(checks::silence_check(&s.name, &regions));
    }
    let envelopes: Vec<(&str, &[f32])> = stems
        .iter()
        .map(|s| (s.name.as_str(), &s.envelope[..]))
        .collect();
    found.extend(checks::bleed_checks(&envelopes, ENVELOPE_HOP_S));

    job.check_cancelled()?;
    store.save_levels(
        track_id,
        loudness.integrated_lufs,
        loudness.true_peak_db,
        &activity,
        &found,
    )?;
    // Notes of stems the song had under another model belong to nothing any more.
    let names: Vec<String> = stems.iter().map(|s| s.name.clone()).collect();
    store.delete_notes_except(track_id, &names)?;
    done(job);
    Ok(LevelsFound {
        checks: found.len(),
        warnings,
    })
}

/// Detects the key of the song and how far its tuning is from A = 440 Hz. Returns warnings.
#[profiling::function]
pub fn key(store: &Store, track_id: i64, job: &JobHandle) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let harmony = read_harmony(store, track_id, job, &mut warnings)?;
    job.set_message("Detecting the key");
    let chords = harmony.chords(store, track_id)?;
    let detected = key::detect_key_with_chords(&harmony.chroma, &chords, harmony.mix.duration_s);
    job.check_cancelled()?;
    store.save_key(
        track_id,
        &detected.map(|k| k.name()).unwrap_or_default(),
        detected.map(|k| k.confidence as f64).unwrap_or(0.0),
        harmony.tuning_cents,
    )?;
    done(job);
    Ok(warnings)
}

/// What [`chords`] found and wrote.
#[derive(Clone, Debug, Default)]
pub struct ChordsFound {
    pub chords: usize,
    /// False if the song had chords and they were not to be overwritten.
    pub written: bool,
    pub warnings: Vec<String>,
}

/// Detects the chords (see [`Harmony::chords`]).
///
/// Chords are only written if the song has none yet, or with `overwrite.chords`: then the
/// detected ones replace all of them.
#[profiling::function]
pub fn chords(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    job: &JobHandle,
) -> Result<ChordsFound> {
    let mut warnings = Vec::new();
    let harmony = read_harmony(store, track_id, job, &mut warnings)?;
    job.set_message("Detecting chords");
    let chords: Vec<Chord> = harmony
        .chords(store, track_id)?
        .into_iter()
        .map(|c| Chord {
            id: 0,
            start_s: c.start_s,
            end_s: c.end_s,
            label: c.label,
        })
        .collect();
    job.check_cancelled()?;
    let written = store_chords(store, track_id, overwrite, &chords)?;
    done(job);
    Ok(ChordsFound {
        chords: chords.len(),
        written,
        warnings,
    })
}

/// Finds the stretches of the song in different keys, bar by bar. Without a bar grid there
/// are none. Returns how many there are (0 if the song stays in one key), and warnings.
#[profiling::function]
pub fn key_changes(store: &Store, track_id: i64, job: &JobHandle) -> Result<(usize, Vec<String>)> {
    let mut warnings = Vec::new();
    let harmony = read_harmony(store, track_id, job, &mut warnings)?;
    job.set_message("Looking for key changes");
    let duration_s = harmony.mix.duration_s;
    let key_changes: Vec<KeyChange> = match grid(store, track_id)? {
        Some(map) => {
            let lines = bar_lines(&map, duration_s);
            let bars: Vec<(f64, f64)> = (0..lines.len())
                .map(|i| (lines[i], lines.get(i + 1).copied().unwrap_or(duration_s)))
                .collect();
            let chords = harmony.chords(store, track_id)?;
            // The key of the whole song, as the `key` step finds it.
            let song_key = key::detect_key_with_chords(&harmony.chroma, &chords, duration_s);
            key::detect_key_changes(&bars, &harmony.chroma, &chords, song_key)
                .into_iter()
                .map(|(bar, k)| KeyChange {
                    start_s: if bar == 0 { 0.0 } else { lines[bar] },
                    key: k.name(),
                })
                .collect()
        }
        None => {
            warnings.push("key changes skipped: the song has no bar grid".to_string());
            Vec::new()
        }
    };
    job.check_cancelled()?;
    store.save_key_changes(track_id, &key_changes)?;
    done(job);
    Ok((key_changes.len(), warnings))
}

/// What [`sections`] found and wrote.
#[derive(Clone, Debug, Default)]
pub struct SectionsFound {
    pub sections: usize,
    /// False if the song had sections and they were not to be overwritten, or none were found.
    pub written: bool,
    pub warnings: Vec<String>,
}

/// Detects the sections of the song from its bars and names them. Without a bar grid there
/// are none.
///
/// Sections are only written if the song has none yet, or with `overwrite.sections`: then
/// the detected ones replace all of them.
#[profiling::function]
pub fn sections(
    store: &Store,
    track_id: i64,
    overwrite: Overwrite,
    job: &JobHandle,
) -> Result<SectionsFound> {
    let mut warnings = Vec::new();
    let harmony = read_harmony(store, track_id, job, &mut warnings)?;
    job.set_message("Detecting sections");
    let duration_s = harmony.mix.duration_s;
    let stems = &harmony.stems;
    let mix_envelope = envelope(&harmony.mix.mono);
    let mut auto_sections: Vec<AutoSection> = Vec::new();
    match grid(store, track_id)? {
        Some(map) => {
            let lines = bar_lines(&map, duration_s);
            let envelopes: Vec<&[f32]> = if stems.is_empty() {
                vec![&mix_envelope[..]]
            } else {
                stems.iter().map(|s| &s.envelope[..]).collect()
            };
            let features = bar_features(&lines, duration_s, &harmony.chroma, &envelopes);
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
            let activity = stem_activity(stems, duration_s);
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
        }
        None => warnings.push("sections skipped: the song has no bar grid".to_string()),
    }
    job.check_cancelled()?;
    let written = store_sections(store, track_id, overwrite, &auto_sections)?;
    done(job);
    Ok(SectionsFound {
        sections: auto_sections.len(),
        written,
        warnings,
    })
}

/// Detects the notes of one stem, or the hits of the drum stem, and stores them in place of
/// the stem's earlier ones. A stem that is nearly silent gets none. Returns how many were
/// found.
///
/// Bass and vocals are followed as one voice (SwiftF0) and use the tuning the [`key`] step
/// stored (0 if it did not run); the other pitched stems go through Basic Pitch.
#[profiling::function]
pub fn notes(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    stem: &str,
    job: &JobHandle,
) -> Result<usize> {
    job.set_message("Reading the stem");
    job.set_fraction(0.0);
    let separation = store
        .separation_for_track(track_id)?
        .ok_or_else(|| anyhow!("the song has no stems"))?;
    let file = separation
        .stems
        .iter()
        .find(|s| s.name == stem)
        .ok_or_else(|| anyhow!("the song has no stem '{stem}'"))?;
    let audio = decode::decode_file(&file.path)
        .with_context(|| format!("decoding {}", file.path.display()))?;
    let duration_s = audio.duration_s();
    let samples = to_analysis_rate(mono(&audio), audio.sample_rate);
    // The drums are split into the pieces of the kit where the model for that is there.
    let drums_in_stereo = (stem == "drums" && drums_are_split(settings)).then(|| audio.clone());
    drop(audio);
    job.check_cancelled()?;

    let regions: Vec<(f64, f64)> = activity::active_regions(&envelope(&samples), ENVELOPE_HOP_S)
        .into_iter()
        .map(|(a, b)| (a, b.min(duration_s)))
        .collect();
    if checks::silence_check(stem, &regions).is_some() {
        store.save_stem_notes(track_id, stem, &[])?;
        done(job);
        return Ok(0);
    }

    job.set_message(if stem == "drums" {
        "Detecting drum hits"
    } else {
        "Detecting notes"
    });
    let progress = |f: f32| {
        job.set_fraction(0.05 + 0.9 * f);
        !job.is_cancelled()
    };
    let at_rate = |rate: u32| {
        resample::resample(AudioBuffer::new(ANALYSIS_RATE, 1, samples.clone()), rate).samples
    };
    let tuning_cents = || -> Result<f64> {
        Ok(store
            .analysis(track_id)?
            .map(|a| a.tuning_cents)
            .unwrap_or(0.0))
    };
    let found: Vec<Note> = match stem {
        "drums" => match drums_in_stereo {
            Some(audio) => {
                job.set_message("Splitting the drums");
                let mut model = DrumSplit::load(
                    &settings.models_dir(),
                    Device::from_setting(&settings.separation.device),
                )?;
                let audio = resample::resample(audio.into_stereo(), model.manifest.sample_rate);
                let pieces = model.split(&audio, progress)?;
                job.set_message("Detecting drum hits");
                let rate = model.manifest.sample_rate;
                let pieces: Vec<(&str, &[f32])> = model
                    .pieces()
                    .iter()
                    .map(String::as_str)
                    .zip(pieces.iter().map(Vec::as_slice))
                    .collect();
                drums::hits_from_pieces(&pieces, rate, stem)
            }
            None => drums::detect_hits(&samples, ANALYSIS_RATE, stem),
        },
        // One voice at a time: follow its pitch. The bass is tracked an octave up,
        // because its lowest notes are below the range of the model.
        "bass" => {
            let track = pitch::PitchTracker::new()?
                .track_octave_down(&at_rate(pitch::SAMPLE_RATE / 2), progress)?;
            pitch::notes_from_pitch(&track, tuning_cents()?, stem)
        }
        "vocals" => {
            let track =
                pitch::PitchTracker::new()?.track(&at_rate(pitch::SAMPLE_RATE), progress)?;
            pitch::notes_from_pitch(&track, tuning_cents()?, stem)
        }
        // Several notes at once.
        _ => basic_pitch::BasicPitch::new()?.notes(
            &at_rate(basic_pitch::SAMPLE_RATE),
            stem,
            progress,
        )?,
    };
    job.check_cancelled()?;
    store.save_stem_notes(track_id, stem, &found)?;
    if stem == "drums" {
        // The beats the drums are close to; without a bar grid there is nothing to lay
        // them on.
        let beats = match grid(store, track_id)? {
            Some(map) => {
                let lines = bar_lines(&map, duration_s);
                let bars: Vec<(f64, f64, bool)> = (0..lines.len())
                    .map(|i| {
                        let end = lines.get(i + 1).copied().unwrap_or(duration_s);
                        let bar = map.bar_at((lines[i] + end) / 2.0).floor() as i64;
                        (lines[i], end, map.signature_at_bar(bar).numerator == 4)
                    })
                    .collect();
                drum_beats::name_beats(&found, &bars)
            }
            None => Vec::new(),
        };
        let beats: Vec<DrumBeat> = beats
            .into_iter()
            .map(|b| DrumBeat {
                start_s: b.start_s,
                end_s: b.end_s,
                name: b.name,
                similarity: b.similarity as f64,
            })
            .collect();
        store.save_drum_beats(track_id, &beats)?;
    }
    done(job);
    Ok(found.len())
}

/// True if the model that splits the drums into the pieces of the kit is installed: the
/// drum hits are then found in those pieces, and finding them is heavy work.
pub fn drums_are_split(settings: &Settings) -> bool {
    ModelManifest::is_installed(
        &settings.models_dir(),
        stem_separation::drum_split::MODEL_NAME,
    )
}

/// True if the notes of this stem need the tuning from the [`key`] step.
pub fn notes_need_tuning(stem: &str) -> bool {
    matches!(stem, "bass" | "vocals")
}
