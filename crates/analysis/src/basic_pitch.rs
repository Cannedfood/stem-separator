//! Notes of an instrument that plays several at once, with Basic Pitch (Spotify, Apache-2.0)
//! through ONNX Runtime.
//!
//! The model file is built into the app (`models/basic_pitch.onnx`, 230 kB; the `nmp.onnx`
//! that the `basic-pitch` package ships). Windowing follows `basic_pitch.inference`, the step
//! from the model's activations to notes `basic_pitch.note_creation.output_to_notes_polyphonic`.
//! Pitch bends are left out.

use anyhow::{Result, anyhow, bail};
use ort::session::Session;
use ort::value::TensorRef;
use stem_core::store::Note;
use stem_separation::demucs::load_session_from_memory;

static MODEL: &[u8] = include_bytes!("../models/basic_pitch.onnx");

/// Sample rate the model expects (mono).
pub const SAMPLE_RATE: u32 = 22050;
const FFT_HOP: usize = 256;
/// Samples and output frames of one model window (2 s).
const WINDOW_SAMPLES: usize = SAMPLE_RATE as usize * 2 - FFT_HOP;
const WINDOW_FRAMES: usize = 172;
const OVERLAP_FRAMES: usize = 30;
/// Piano keys: the model reports A0 (MIDI 21) to C8.
const PITCHES: usize = 88;
const MIDI_OFFSET: usize = 21;

const ONSET_THRESHOLD: f32 = 0.5;
const FRAME_THRESHOLD: f32 = 0.3;
/// Shortest note, in frames (about 128 ms).
const MIN_NOTE_FRAMES: usize = 11;
/// Frames below the threshold that end a note.
const ENERGY_TOLERANCE: usize = 11;

/// The model's activations, `[frame][pitch]`.
pub struct Activations {
    pub frames: usize,
    pub note: Vec<f32>,
    pub onset: Vec<f32>,
}

pub struct BasicPitch {
    session: Session,
}

impl BasicPitch {
    pub fn new() -> Result<Self> {
        Ok(Self {
            session: load_session_from_memory(MODEL)?,
        })
    }

    /// Runs the model over mono audio at [`SAMPLE_RATE`]. `progress` is called after every
    /// window; returning `false` cancels.
    #[profiling::function]
    pub fn activations(
        &mut self,
        audio: &[f32],
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<Activations> {
        let overlap = OVERLAP_FRAMES * FFT_HOP;
        let hop = WINDOW_SAMPLES - overlap;
        // Half an overlap of silence in front, as the reference does.
        let mut padded = vec![0f32; overlap / 2];
        padded.extend_from_slice(audio);
        let keep = WINDOW_FRAMES - OVERLAP_FRAMES;
        let (mut note, mut onset) = (Vec::new(), Vec::new());
        let mut window = vec![0f32; WINDOW_SAMPLES];
        let mut start = 0;
        while start < padded.len() {
            let end = (start + WINDOW_SAMPLES).min(padded.len());
            window.fill(0.0);
            window[..end - start].copy_from_slice(&padded[start..end]);
            let outputs = self
                .session
                .run(ort::inputs![
                    "serving_default_input_2:0" => TensorRef::from_array_view(([1usize, WINDOW_SAMPLES, 1], &window[..])).map_err(|e| anyhow!("{e}"))?,
                ])
                .map_err(|e| anyhow!("note inference failed: {e}"))?;
            for (name, out) in [
                ("StatefulPartitionedCall:1", &mut note),
                ("StatefulPartitionedCall:2", &mut onset),
            ] {
                let (_, data) = outputs[name]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| anyhow!("{e}"))?;
                if data.len() != WINDOW_FRAMES * PITCHES {
                    bail!("unexpected note model output shape");
                }
                // Half of the overlap is dropped at either end of every window.
                let skip = OVERLAP_FRAMES / 2 * PITCHES;
                out.extend_from_slice(&data[skip..skip + keep * PITCHES]);
            }
            start += hop;
            if !progress((start as f32 / padded.len() as f32).min(1.0)) {
                bail!("cancelled");
            }
        }
        let frames =
            ((audio.len() as f64 / hop as f64 * keep as f64) as usize).min(note.len() / PITCHES);
        note.truncate(frames * PITCHES);
        onset.truncate(frames * PITCHES);
        Ok(Activations {
            frames,
            note,
            onset,
        })
    }

    /// Notes of mono audio at [`SAMPLE_RATE`].
    #[profiling::function]
    pub fn notes(
        &mut self,
        audio: &[f32],
        stem: &str,
        progress: impl FnMut(f32) -> bool,
    ) -> Result<Vec<Note>> {
        let act = self.activations(audio, progress)?;
        Ok(notes_from_activations(&act, stem))
    }
}

/// Time of an output frame, as `basic_pitch.note_creation.model_frames_to_time` has it.
fn frame_time(frame: usize) -> f64 {
    let hop_s = FFT_HOP as f64 / SAMPLE_RATE as f64;
    let window_offset =
        hop_s * (WINDOW_FRAMES as f64 - WINDOW_SAMPLES as f64 / FFT_HOP as f64) + 0.0018;
    frame as f64 * hop_s - window_offset * (frame / WINDOW_FRAMES) as f64
}

/// Turns activations into notes: a note starts at a peak of the onset activation and lasts
/// while the note activation holds; what is left over and still strong becomes notes too
/// (the reference calls this the "melodia trick").
#[profiling::function]
pub fn notes_from_activations(act: &Activations, stem: &str) -> Vec<Note> {
    let n = act.frames;
    if n < 3 {
        return Vec::new();
    }
    let at = |t: usize, p: usize| t * PITCHES + p;
    let frames = &act.note;

    // Onsets the model reported, plus onsets inferred from jumps in the note activation.
    let mut onsets = act.onset[..n * PITCHES].to_vec();
    let max_onset = onsets.iter().fold(0f32, |m, v| m.max(*v));
    let mut diff = vec![0f32; n * PITCHES];
    let mut max_diff = 0f32;
    for t in 2..n {
        for p in 0..PITCHES {
            let d1 = frames[at(t, p)] - frames[at(t - 1, p)];
            let d2 = frames[at(t, p)] - frames[at(t - 2, p)];
            let d = d1.min(d2).max(0.0);
            diff[at(t, p)] = d;
            max_diff = max_diff.max(d);
        }
    }
    if max_diff > 0.0 {
        for (o, d) in onsets.iter_mut().zip(&diff) {
            *o = o.max(max_onset * d / max_diff);
        }
    }

    let mut remaining = frames[..n * PITCHES].to_vec();
    let mut found: Vec<(usize, usize, usize, f32)> = Vec::new(); // start, end, pitch index, amplitude
    let amplitude = |start: usize, end: usize, p: usize| {
        (start..end).map(|t| frames[at(t, p)]).sum::<f32>() / (end - start).max(1) as f32
    };

    // Peaks of the onset activation over time, latest first.
    for t in (1..n - 1).rev() {
        for p in (0..PITCHES).rev() {
            let o = onsets[at(t, p)];
            if o < ONSET_THRESHOLD || o <= onsets[at(t - 1, p)] || o <= onsets[at(t + 1, p)] {
                continue;
            }
            let mut i = t + 1;
            let mut below = 0;
            while i < n - 1 && below < ENERGY_TOLERANCE {
                if remaining[at(i, p)] < FRAME_THRESHOLD {
                    below += 1;
                } else {
                    below = 0;
                }
                i += 1;
            }
            i -= below;
            if i - t <= MIN_NOTE_FRAMES {
                continue;
            }
            for u in t..i {
                remaining[at(u, p)] = 0.0;
                if p + 1 < PITCHES {
                    remaining[at(u, p + 1)] = 0.0;
                }
                if p > 0 {
                    remaining[at(u, p - 1)] = 0.0;
                }
            }
            found.push((t, i, p, amplitude(t, i, p)));
        }
    }

    // What is left, strongest first. Cells are only ever cleared, so visiting them in
    // descending order of their original value equals looking for the maximum again and again.
    let mut rest: Vec<(f32, usize)> = remaining
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > FRAME_THRESHOLD)
        .map(|(i, v)| (*v, i))
        .collect();
    rest.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, cell) in rest {
        if remaining[cell] <= FRAME_THRESHOLD {
            continue;
        }
        let (mid, p) = (cell / PITCHES, cell % PITCHES);
        remaining[cell] = 0.0;
        let clear = |remaining: &mut [f32], t: usize| {
            remaining[at(t, p)] = 0.0;
            if p + 1 < PITCHES {
                remaining[at(t, p + 1)] = 0.0;
            }
            if p > 0 {
                remaining[at(t, p - 1)] = 0.0;
            }
        };
        let mut i = mid + 1;
        let mut below = 0;
        while i < n - 1 && below < ENERGY_TOLERANCE {
            if remaining[at(i, p)] < FRAME_THRESHOLD {
                below += 1;
            } else {
                below = 0;
            }
            clear(&mut remaining, i);
            i += 1;
        }
        let end = i as isize - 1 - below as isize;
        let mut i = mid as isize - 1;
        let mut below = 0;
        while i > 0 && below < ENERGY_TOLERANCE {
            if remaining[at(i as usize, p)] < FRAME_THRESHOLD {
                below += 1;
            } else {
                below = 0;
            }
            clear(&mut remaining, i as usize);
            i -= 1;
        }
        let start = i + 1 + below as isize;
        if end - start <= MIN_NOTE_FRAMES as isize {
            continue;
        }
        let (start, end) = (start as usize, end as usize);
        found.push((start, end, p, amplitude(start, end, p)));
    }

    let mut notes: Vec<Note> = found
        .into_iter()
        .map(|(start, end, p, amplitude)| Note {
            stem: stem.to_string(),
            start_s: frame_time(start).max(0.0),
            end_s: frame_time(end),
            pitch: (p + MIDI_OFFSET) as u8,
            velocity: amplitude.clamp(0.0, 1.0) as f64,
        })
        .collect();
    notes.sort_by(|a, b| a.start_s.total_cmp(&b.start_s).then(a.pitch.cmp(&b.pitch)));
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activations_become_notes() {
        let n = 200;
        let mut act = Activations {
            frames: n,
            note: vec![0.0; n * PITCHES],
            onset: vec![0.0; n * PITCHES],
        };
        // A4 (index 48) from frame 20 to 80 with a reported onset.
        for t in 20..80 {
            act.note[t * PITCHES + 48] = 0.8;
        }
        act.onset[20 * PITCHES + 48] = 0.9;
        // C5 (index 51) from 100 to 150 that fades in: no onset, found from what is left.
        for t in 100..150 {
            act.note[t * PITCHES + 51] = 0.35 + 0.004 * (t - 100) as f32;
        }
        // Too short to be a note.
        for t in 160..165 {
            act.note[t * PITCHES + 30] = 0.9;
        }
        let notes = notes_from_activations(&act, "piano");
        let got: Vec<(u8, i64, i64)> = notes
            .iter()
            .map(|x| {
                (
                    x.pitch,
                    (x.start_s * 86.13).round() as i64,
                    (x.end_s * 86.13).round() as i64,
                )
            })
            .collect();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, 69);
        assert!(
            (got[0].1 - 20).abs() <= 1 && (got[0].2 - 80).abs() <= 1,
            "{got:?}"
        );
        assert_eq!(got[1].0, 72);
        assert!(
            (got[1].1 - 100).abs() <= 2 && (got[1].2 - 149).abs() <= 2,
            "{got:?}"
        );
    }

    #[test]
    fn model_hears_a_chord() {
        // C4, E4 and G4 as decaying tones with a few overtones, twice.
        let rate = SAMPLE_RATE as f32;
        let mut audio = vec![0f32; (rate * 4.0) as usize];
        for start in [0.5f32, 2.2] {
            for midi in [60.0f32, 64.0, 67.0] {
                let f = 440.0 * 2f32.powf((midi - 69.0) / 12.0);
                for k in 0..(rate * 1.2) as usize {
                    let t = k as f32 / rate;
                    let env = (-2.5 * t).exp() * (t * 200.0).min(1.0);
                    let i = (start * rate) as usize + k;
                    for (h, a) in [(1.0, 0.2), (2.0, 0.08), (3.0, 0.04)] {
                        audio[i] += env * a * (2.0 * std::f32::consts::PI * f * h * t).sin();
                    }
                }
            }
        }
        let notes = BasicPitch::new()
            .unwrap()
            .notes(&audio, "piano", |_| true)
            .unwrap();
        for start in [0.5, 2.2] {
            for pitch in [60u8, 64, 67] {
                assert!(
                    notes
                        .iter()
                        .any(|n| n.pitch == pitch && (n.start_s - start).abs() < 0.08),
                    "no {pitch} at {start}: {notes:?}"
                );
            }
        }
    }
}
