//! Pitch of a single voice over time with SwiftF0 (Lars Nieradzik, MIT) through ONNX Runtime,
//! and the step from a pitch curve to notes.
//!
//! The model file is built into the app (`models/swift_f0.onnx`, 135 kB). It takes mono
//! audio at 16 kHz and gives a pitch and a voicing confidence per 16 ms. Windowing follows
//! `swift_f0.core.SwiftF0.detect`.

use anyhow::{Result, anyhow, bail};
use ort::session::Session;
use ort::value::TensorRef;
use stem_core::store::Note;
use stem_separation::demucs::load_session_from_memory;

static MODEL: &[u8] = include_bytes!("../models/swift_f0.onnx");

/// Sample rate the model expects (mono).
pub const SAMPLE_RATE: u32 = 16000;
const HOP: usize = 256;
/// Lowest and highest pitch the model can report at [`SAMPLE_RATE`].
pub const FMIN: f32 = 46.875;
pub const FMAX: f32 = 2093.75;
/// Frames per model run, and the context a window needs on either side.
const WINDOW_FRAMES: usize = 1875;
const LEFT_FRAMES: usize = 11;
const LOOKAHEAD_FRAMES: usize = 10;
/// Frames whose audio peaks below this are silence; the model answers silence with noise.
const SILENCE_PEAK: f32 = 1e-3;
/// A frame is voiced from this confidence on (the model is calibrated for it).
const VOICED: f32 = 0.5;

/// Pitch per frame. Frame `i` covers the audio from `i * hop_s` on.
#[derive(Clone, Debug, Default)]
pub struct PitchTrack {
    pub hop_s: f64,
    pub pitch_hz: Vec<f32>,
    /// 0 to 1; voiced from 0.5.
    pub confidence: Vec<f32>,
    /// Level of each frame's audio in dB.
    pub level_db: Vec<f32>,
}

pub struct PitchTracker {
    session: Session,
}

impl PitchTracker {
    pub fn new() -> Result<Self> {
        Ok(Self {
            session: load_session_from_memory(MODEL)?,
        })
    }

    fn run(&mut self, audio: &[f32]) -> Result<(Vec<f32>, Vec<f32>)> {
        let (fmin, fmax) = ([FMIN], [FMAX]);
        let scalar: [usize; 0] = [];
        let outputs = self
            .session
            .run(ort::inputs![
                "audio" => TensorRef::from_array_view(([1usize, audio.len()], audio)).map_err(|e| anyhow!("{e}"))?,
                "fmin" => TensorRef::from_array_view((scalar, &fmin[..])).map_err(|e| anyhow!("{e}"))?,
                "fmax" => TensorRef::from_array_view((scalar, &fmax[..])).map_err(|e| anyhow!("{e}"))?,
            ])
            .map_err(|e| anyhow!("pitch inference failed: {e}"))?;
        // The model reports in double precision; accept single as well.
        let read = |name: &str| -> Result<Vec<f32>> {
            let value = &outputs[name];
            if let Ok((_, data)) = value.try_extract_tensor::<f64>() {
                return Ok(data.iter().map(|v| *v as f32).collect());
            }
            let (_, data) = value
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
            Ok(data.to_vec())
        };
        let (pitch, confidence) = (read("pitch")?, read("confidence")?);
        Ok((pitch, confidence))
    }

    /// Tracks the pitch of mono audio at [`SAMPLE_RATE`]. `progress` is called after every
    /// window; returning `false` cancels.
    #[profiling::function]
    pub fn track(
        &mut self,
        audio: &[f32],
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<PitchTrack> {
        let n = audio.len() / HOP;
        let mut out = PitchTrack {
            hop_s: HOP as f64 / SAMPLE_RATE as f64,
            ..Default::default()
        };
        let mut start = 0;
        while start < n {
            let end = (start + WINDOW_FRAMES).min(n);
            let left = start.saturating_sub(LEFT_FRAMES);
            let window = if end < n {
                &audio[left * HOP..(end + LOOKAHEAD_FRAMES) * HOP]
            } else {
                &audio[left * HOP..]
            };
            let (pitch, confidence) = self.run(window)?;
            if pitch.len() < end - left || confidence.len() < end - left {
                bail!("unexpected pitch model output length");
            }
            out.pitch_hz
                .extend_from_slice(&pitch[start - left..end - left]);
            out.confidence
                .extend_from_slice(&confidence[start - left..end - left]);
            if !progress(end as f32 / n as f32) {
                bail!("cancelled");
            }
            start = end;
        }
        for (i, hop) in audio.as_chunks::<HOP>().0.iter().take(n).enumerate() {
            let peak = hop.iter().fold(0f32, |m, v| m.max(v.abs()));
            if peak < SILENCE_PEAK {
                out.confidence[i] = 0.0;
            }
            let power = hop.iter().map(|v| v * v).sum::<f32>() / HOP as f32;
            out.level_db.push(10.0 * power.max(1e-12).log10());
        }
        Ok(out)
    }

    /// Like [`Self::track`] for audio at half of [`SAMPLE_RATE`]. To the model everything then
    /// sounds an octave higher, which brings the lowest notes of a bass (below [`FMIN`]) into
    /// its range: the result reaches down to 23 Hz, at the price of 32 ms per frame.
    #[profiling::function]
    pub fn track_octave_down(
        &mut self,
        audio_half_rate: &[f32],
        progress: impl FnMut(f32) -> bool,
    ) -> Result<PitchTrack> {
        let mut t = self.track(audio_half_rate, progress)?;
        t.hop_s *= 2.0;
        t.pitch_hz.iter_mut().for_each(|p| *p *= 0.5);
        Ok(t)
    }
}

/// Deviation of a note from its centre, in semitones, up to which a frame still belongs to it.
const SAME_NOTE: f32 = 0.8;
/// Unvoiced frames a note may contain, in seconds.
const MAX_GAP_S: f64 = 0.04;
const MIN_NOTE_S: f64 = 0.09;
/// A rise in level by this much within a held pitch is a new attack of the same note.
const REATTACK_DB: f32 = 8.0;
const REATTACK_LOOKBACK_S: f64 = 0.06;

fn median(values: &[f32]) -> f32 {
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Cuts a pitch curve into notes: runs of voiced frames that stay within [`SAME_NOTE`] of
/// their median pitch, split where the level jumps up again (the same note played twice).
/// A piece shorter than [`MIN_NOTE_S`] inside a longer voiced passage is a slide or a wobble
/// of the voice and goes to the neighbouring note that is closer in pitch; a voiced passage
/// that is that short as a whole is dropped. `tuning_cents` is the song's deviation from
/// A = 440 Hz.
#[profiling::function]
pub fn notes_from_pitch(track: &PitchTrack, tuning_cents: f64, stem: &str) -> Vec<Note> {
    struct Piece {
        start: usize,
        last: usize,
        /// Pitches that decide the note; those of pieces merged into it are left out.
        pitches: Vec<f32>,
        level: f32,
        level_frames: usize,
    }
    impl Piece {
        fn frames(&self) -> usize {
            self.last + 1 - self.start
        }
        fn centre(&self) -> f32 {
            median(&self.pitches).round()
        }
    }
    let hop = track.hop_s;
    let max_gap = (MAX_GAP_S / hop).round().max(1.0) as usize;
    let lookback = (REATTACK_LOOKBACK_S / hop).round().max(1.0) as usize;
    let min_frames = (MIN_NOTE_S / hop - 1e-9).ceil() as usize;
    let mut notes = Vec::new();
    // Ends a voiced passage: short pieces join a neighbour, the rest become notes.
    let flush = |mut pieces: Vec<Piece>, notes: &mut Vec<Note>| {
        while let Some(k) = (0..pieces.len())
            .filter(|k| pieces[*k].frames() < min_frames)
            .min_by_key(|k| pieces[*k].frames())
        {
            if pieces.len() == 1 {
                return;
            }
            let centre = pieces[k].centre();
            let distance = |j: usize| (pieces[j].centre() - centre).abs();
            let to = match (k.checked_sub(1), (k + 1 < pieces.len()).then_some(k + 1)) {
                (Some(a), Some(b)) if distance(b) < distance(a) => b,
                (Some(a), _) => a,
                (None, Some(b)) => b,
                (None, None) => unreachable!(),
            };
            let short = pieces.remove(k);
            let into = &mut pieces[if to > k { to - 1 } else { to }];
            into.start = into.start.min(short.start);
            into.last = into.last.max(short.last);
            into.level += short.level;
            into.level_frames += short.level_frames;
        }
        for p in pieces {
            let level = p.level / p.level_frames as f32;
            notes.push(Note {
                stem: stem.to_string(),
                start_s: p.start as f64 * hop,
                end_s: (p.last + 1) as f64 * hop,
                pitch: p.centre().clamp(0.0, 127.0) as u8,
                // -40 dB and below is as quiet as a note gets, -10 dB and above is full.
                velocity: (((level + 40.0) / 30.0).clamp(0.0, 1.0) * 0.8 + 0.2) as f64,
            });
        }
    };
    // The pieces of the voiced passage that is being read.
    let mut pieces: Vec<Piece> = Vec::new();
    for i in 0..track.pitch_hz.len() {
        let f = track.pitch_hz[i];
        let voiced = track.confidence[i] >= VOICED && f > 0.0;
        if !voiced {
            if pieces.last().is_some_and(|p| i - p.last > max_gap) {
                flush(std::mem::take(&mut pieces), &mut notes);
            }
            continue;
        }
        let p = 69.0 + 12.0 * (f / 440.0).log2() - tuning_cents as f32 / 100.0;
        let level = track.level_db[i];
        let continues = pieces.last().is_some_and(|o| {
            let before = track.level_db[i.saturating_sub(lookback)..i]
                .iter()
                .fold(f32::INFINITY, |m, v| m.min(*v));
            let reattack = i - o.start >= min_frames && level - before >= REATTACK_DB;
            (p - o.centre()).abs() <= SAME_NOTE && !reattack
        });
        if continues {
            let o = pieces.last_mut().unwrap();
            o.last = i;
            o.pitches.push(p);
            o.level += level;
            o.level_frames += 1;
        } else {
            // The new piece starts here; the one before ends where it was last heard.
            if let Some(o) = pieces.last_mut() {
                o.last = o.last.min(i - 1);
            }
            pieces.push(Piece {
                start: i,
                last: i,
                pitches: vec![p],
                level,
                level_frames: 1,
            });
        }
    }
    flush(pieces, &mut notes);
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track_of(frames: &[(f32, f32, f32)]) -> PitchTrack {
        PitchTrack {
            hop_s: 0.016,
            pitch_hz: frames.iter().map(|f| f.0).collect(),
            confidence: frames.iter().map(|f| f.1).collect(),
            level_db: frames.iter().map(|f| f.2).collect(),
        }
    }

    fn hz(midi: f32) -> f32 {
        440.0 * 2f32.powf((midi - 69.0) / 12.0)
    }

    #[test]
    fn pitch_curve_becomes_notes() {
        let mut frames = Vec::new();
        // A2 for 20 frames with a little vibrato, 2 unvoiced frames inside
        for i in 0..20 {
            let conf = if i == 9 || i == 10 { 0.1 } else { 0.9 };
            frames.push((hz(45.0 + 0.2 * (i as f32).sin()), conf, -20.0));
        }
        // straight on to C3 for 15 frames
        frames.extend(std::iter::repeat_n((hz(48.0), 0.9, -20.0), 15));
        // silence, then a blip that is too short to count
        frames.extend(std::iter::repeat_n((0.0, 0.0, -90.0), 10));
        frames.extend(std::iter::repeat_n((hz(52.0), 0.9, -20.0), 3));
        frames.extend(std::iter::repeat_n((0.0, 0.0, -90.0), 10));
        // E3 played twice without a pause: the level drops and jumps back up
        frames.extend(std::iter::repeat_n((hz(52.0), 0.9, -15.0), 10));
        frames.extend(std::iter::repeat_n((hz(52.0), 0.9, -30.0), 4));
        frames.extend(std::iter::repeat_n((hz(52.0), 0.9, -15.0), 10));
        let notes = notes_from_pitch(&track_of(&frames), 0.0, "bass");
        let got: Vec<(u8, usize, usize)> = notes
            .iter()
            .map(|n| {
                (
                    n.pitch,
                    (n.start_s / 0.016).round() as usize,
                    (n.end_s / 0.016).round() as usize,
                )
            })
            .collect();
        assert_eq!(got, [(45, 0, 20), (48, 20, 35), (52, 58, 72), (52, 72, 82)]);
        assert!(notes.iter().all(|n| n.stem == "bass" && n.velocity > 0.2));
    }

    #[test]
    fn a_slide_between_two_notes_belongs_to_one_of_them() {
        // A3 for 12 frames, 4 frames sliding down, G3 for 12 frames: two notes, no hole.
        let mut frames = vec![(hz(57.0), 0.9, -20.0); 12];
        frames.extend([56.6, 56.2, 55.8, 55.4].map(|m| (hz(m), 0.9, -20.0)));
        frames.extend(std::iter::repeat_n((hz(55.0), 0.9, -20.0), 12));
        let notes = notes_from_pitch(&track_of(&frames), 0.0, "vocals");
        let pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        assert_eq!(pitches, [57, 55]);
        assert!((notes[0].end_s - notes[1].start_s).abs() < 1e-9);
        assert!((notes[1].end_s - 28.0 * 0.016).abs() < 1e-9);
        // A wobble through three pitches, each too short to be a note, is still sung.
        let frames: Vec<_> = [50.0, 50.0, 50.0, 52.0, 52.0, 52.0, 54.0, 54.0, 54.0]
            .map(|m| (hz(m), 0.9, -20.0))
            .to_vec();
        assert_eq!(notes_from_pitch(&track_of(&frames), 0.0, "vocals").len(), 1);
    }

    #[test]
    fn tuning_offset_moves_the_note_boundaries() {
        // 40 cents sharp of A2: with the song tuned 40 cents sharp it is a plain A2.
        let frames = vec![(hz(45.4), 0.9, -20.0); 12];
        let notes = notes_from_pitch(&track_of(&frames), 40.0, "bass");
        assert_eq!(notes[0].pitch, 45);
        let frames = vec![(hz(45.6), 0.9, -20.0); 12];
        assert_eq!(
            notes_from_pitch(&track_of(&frames), 0.0, "bass")[0].pitch,
            46
        );
    }

    fn sine(freq: f32, seconds: f32, rate: u32) -> Vec<f32> {
        (0..(seconds * rate as f32) as usize)
            .map(|n| 0.4 * (2.0 * std::f32::consts::PI * freq * n as f32 / rate as f32).sin())
            .collect()
    }

    #[test]
    fn model_finds_the_pitch_of_a_tone() {
        let mut tracker = PitchTracker::new().unwrap();
        // 31 s, so that the audio spans more than one model window.
        let mut audio = sine(220.0, 16.0, SAMPLE_RATE);
        audio.extend(sine(330.0, 15.0, SAMPLE_RATE));
        let t = tracker.track(&audio, |_| true).unwrap();
        assert_eq!(t.pitch_hz.len(), audio.len() / HOP);
        let at = |s: f64| (s / t.hop_s) as usize;
        for (s, want) in [(1.0, 220.0), (15.0, 220.0), (17.0, 330.0), (30.0, 330.0)] {
            let i = at(s);
            assert!(t.confidence[i] >= VOICED, "unvoiced at {s}s");
            assert!(
                (t.pitch_hz[i] - want).abs() < want * 0.01,
                "{} at {s}s",
                t.pitch_hz[i]
            );
        }
        // Low E of a bass (41.2 Hz) is below the model's range; an octave up it is found.
        let low: Vec<f32> = (0..3 * SAMPLE_RATE as usize / 2)
            .map(|n| {
                let t = n as f32 / (SAMPLE_RATE / 2) as f32;
                let w = 2.0 * std::f32::consts::PI * 41.2 * t;
                0.3 * w.sin() + 0.15 * (2.0 * w).sin() + 0.08 * (3.0 * w).sin()
            })
            .collect();
        let t = tracker.track_octave_down(&low, |_| true).unwrap();
        let i = (1.5 / t.hop_s) as usize;
        assert!(
            t.confidence[i] >= VOICED,
            "{} Hz, confidence {}",
            t.pitch_hz[i],
            t.confidence[i]
        );
        assert!((t.pitch_hz[i] - 41.2).abs() < 0.5, "{}", t.pitch_hz[i]);
    }
}
