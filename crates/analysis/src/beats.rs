//! Beat and downbeat tracking with the Beat This! model (CPJKU, MIT) through ONNX Runtime.
//!
//! Mirrors `beat_this.inference.Audio2Beats`: log-mel spectrogram → model on 30 s chunks →
//! peak picking ("minimal" post-processing, no DBN). The spectrogram is computed here because
//! it is left out of the exported graph (see `tools/export/export_beat_this.py`).

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use ort::session::Session;
use ort::value::TensorRef;
use realfft::RealFftPlanner;
use stem_separation::ModelManifest;
use stem_separation::demucs::load_session;

pub const MODEL_NAME: &str = "beat_this";
/// Sample rate the model expects (mono).
pub const SAMPLE_RATE: u32 = 22050;
const NFFT: usize = 1024;
const HOP: usize = 441;
const MELS: usize = 128;
const F_MIN: f64 = 30.0;
const F_MAX: f64 = 11000.0;
const LOG_MULTIPLIER: f32 = 1000.0;
/// Frames per second of the spectrogram and of the model output.
pub const FPS: f64 = SAMPLE_RATE as f64 / HOP as f64;
/// Frames at each chunk edge whose predictions are discarded.
const BORDER: usize = 6;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Beats {
    /// Beat times in seconds, ascending. Downbeats are included.
    pub beats: Vec<f64>,
    /// The subset of `beats` that start a bar.
    pub downbeats: Vec<f64>,
}

fn hz_to_mel(f: f64) -> f64 {
    // Slaney scale: linear below 1 kHz, logarithmic above.
    let f_sp = 200.0 / 3.0;
    if f >= 1000.0 {
        1000.0 / f_sp + (f / 1000.0).ln() / (6.4f64.ln() / 27.0)
    } else {
        f / f_sp
    }
}

fn mel_to_hz(m: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_mel = 1000.0 / f_sp;
    if m >= min_log_mel {
        1000.0 * ((6.4f64.ln() / 27.0) * (m - min_log_mel)).exp()
    } else {
        m * f_sp
    }
}

/// Triangular mel filters as `torchaudio.functional.melscale_fbanks(norm=None, mel_scale="slaney")`
/// builds them: per filter, the first FFT bin it covers and its weights.
fn mel_filters() -> Vec<(usize, Vec<f32>)> {
    let bins = NFFT / 2 + 1;
    let (m_lo, m_hi) = (hz_to_mel(F_MIN), hz_to_mel(F_MAX));
    let points: Vec<f64> = (0..MELS + 2)
        .map(|i| mel_to_hz(m_lo + (m_hi - m_lo) * i as f64 / (MELS + 1) as f64))
        .collect();
    let nyquist = (SAMPLE_RATE / 2) as f64;
    (0..MELS)
        .map(|m| {
            let (lo, mid, hi) = (points[m], points[m + 1], points[m + 2]);
            let mut start = None;
            let mut weights = Vec::new();
            for k in 0..bins {
                let f = nyquist * k as f64 / (bins - 1) as f64;
                let w = ((f - lo) / (mid - lo)).min((hi - f) / (hi - mid)).max(0.0);
                if w > 0.0 {
                    start.get_or_insert(k);
                    weights.push(w as f32);
                } else if start.is_some() {
                    break;
                }
            }
            (start.unwrap_or(0), weights)
        })
        .collect()
}

fn reflect(i: isize, len: usize) -> usize {
    let n = len as isize;
    if n <= 1 {
        return 0;
    }
    let period = 2 * (n - 1);
    let mut i = i.rem_euclid(period);
    if i >= n {
        i = period - i;
    }
    i as usize
}

/// Log-mel spectrogram of mono audio at [`SAMPLE_RATE`], laid out `[frame][mel]`.
/// Equals `beat_this.preprocessing.LogMelSpect`.
#[profiling::function]
pub fn log_mel(audio: &[f32]) -> Vec<f32> {
    if audio.is_empty() {
        return Vec::new();
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(NFFT);
    let window: Vec<f32> = (0..NFFT)
        .map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / NFFT as f32).cos())
        .collect();
    let filters = mel_filters();
    let frames = audio.len() / HOP + 1;
    let scale = 1.0 / (NFFT as f32).sqrt();
    let mut out = vec![0f32; frames * MELS];
    let mut buf = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let mut mag = vec![0f32; NFFT / 2 + 1];
    for t in 0..frames {
        let start = (t * HOP) as isize - (NFFT / 2) as isize;
        for n in 0..NFFT {
            buf[n] = audio[reflect(start + n as isize, audio.len())] * window[n];
        }
        fft.process_with_scratch(&mut buf, &mut spec, &mut scratch)
            .unwrap();
        for (m, c) in mag.iter_mut().zip(&spec) {
            *m = c.norm() * scale;
        }
        for (m, (first, weights)) in filters.iter().enumerate() {
            let sum: f32 = weights.iter().zip(&mag[*first..]).map(|(w, x)| w * x).sum();
            out[t * MELS + m] = (LOG_MULTIPLIER * sum).ln_1p();
        }
    }
    out
}

/// Chunk start frames as `beat_this.inference.split_piece` picks them (may be negative).
fn chunk_starts(frames: usize, chunk: usize) -> Vec<isize> {
    let stride = chunk - 2 * BORDER;
    let mut starts: Vec<isize> = (0..)
        .map(|k| k as isize * stride as isize - BORDER as isize)
        .take_while(|s| *s < frames as isize - BORDER as isize)
        .collect();
    if starts.is_empty() {
        starts.push(-(BORDER as isize));
    }
    if frames > stride {
        *starts.last_mut().unwrap() = frames as isize - (chunk - BORDER) as isize;
    }
    starts
}

pub struct BeatTracker {
    session: Session,
    chunk: usize,
}

impl BeatTracker {
    pub fn is_installed(models_dir: &Path) -> bool {
        ModelManifest::is_installed(models_dir, MODEL_NAME)
    }

    #[profiling::function]
    pub fn load(models_dir: &Path) -> Result<Self> {
        let manifest = ModelManifest::load(models_dir, MODEL_NAME)?;
        if manifest.sample_rate != SAMPLE_RATE || manifest.nfft != NFFT || manifest.hop != HOP {
            bail!("unexpected beat model parameters");
        }
        let path = manifest
            .file_paths(models_dir)
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("beat model has no file"))?;
        Ok(Self {
            session: load_session(&path)?,
            chunk: manifest.segment_samples,
        })
    }

    /// Beat and downbeat logits per frame for a spectrogram from [`log_mel`].
    /// `progress` is called after every chunk; returning `false` cancels.
    #[profiling::function]
    pub fn logits(
        &mut self,
        mel: &[f32],
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<(Vec<f32>, Vec<f32>)> {
        let frames = mel.len() / MELS;
        let chunk = self.chunk;
        let starts = chunk_starts(frames, chunk);
        let mut preds = Vec::with_capacity(starts.len());
        let mut input = vec![0f32; chunk * MELS];
        for (k, &start) in starts.iter().enumerate() {
            input.fill(0.0);
            for i in 0..chunk {
                let src = start + i as isize;
                if src >= 0 && (src as usize) < frames {
                    let src = src as usize;
                    input[i * MELS..(i + 1) * MELS]
                        .copy_from_slice(&mel[src * MELS..(src + 1) * MELS]);
                }
            }
            let outputs = self
                .session
                .run(ort::inputs![
                    "spectrogram" => TensorRef::from_array_view(([1usize, chunk, MELS], &input[..])).map_err(|e| anyhow!("{e}"))?,
                ])
                .map_err(|e| anyhow!("beat inference failed: {e}"))?;
            let (_, beat) = outputs["beat"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
            let (_, down) = outputs["downbeat"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
            if beat.len() != chunk || down.len() != chunk {
                bail!("unexpected beat model output shape");
            }
            preds.push((beat.to_vec(), down.to_vec()));
            if !progress((k + 1) as f32 / starts.len() as f32) {
                bail!("cancelled");
            }
        }
        // Later chunks first, so that where chunks overlap the earlier one wins.
        let mut beat = vec![-1000f32; frames];
        let mut down = vec![-1000f32; frames];
        for (&start, (b, d)) in starts.iter().zip(&preds).rev() {
            for i in BORDER..chunk - BORDER {
                let dst = start + i as isize;
                if dst >= 0 && (dst as usize) < frames {
                    beat[dst as usize] = b[i];
                    down[dst as usize] = d[i];
                }
            }
        }
        Ok((beat, down))
    }

    /// Tracks beats in mono audio at [`SAMPLE_RATE`].
    #[profiling::function]
    pub fn track(&mut self, audio: &[f32], progress: impl FnMut(f32) -> bool) -> Result<Beats> {
        let mel = log_mel(audio);
        let (beat, down) = self.logits(&mel, progress)?;
        Ok(pick_beats(&beat, &down))
    }
}

/// Frames that are the maximum within ±3 frames (±60 ms) and have a probability above 0.5,
/// with runs of adjacent peaks merged into their mean.
fn peaks(logits: &[f32]) -> Vec<f64> {
    let n = logits.len();
    let mut frames: Vec<usize> = Vec::new();
    for i in 0..n {
        let v = logits[i];
        if v > 0.0
            && logits[i.saturating_sub(3)..(i + 4).min(n)]
                .iter()
                .all(|x| *x <= v)
        {
            frames.push(i);
        }
    }
    let mut out: Vec<f64> = Vec::new();
    let mut run: Option<(usize, f64, usize)> = None; // (last frame, running mean, count)
    for f in frames {
        run = match run {
            Some((last, mean, count)) if f - last <= 1 => {
                let count = count + 1;
                Some((f, mean + (f as f64 - mean) / count as f64, count))
            }
            Some((_, mean, _)) => {
                out.push(mean);
                Some((f, f as f64, 1))
            }
            None => Some((f, f as f64, 1)),
        };
    }
    if let Some((_, mean, _)) = run {
        out.push(mean);
    }
    out
}

/// Turns frame logits into beat times; downbeats are moved onto the nearest beat.
#[profiling::function]
pub fn pick_beats(beat_logits: &[f32], downbeat_logits: &[f32]) -> Beats {
    let beats: Vec<f64> = peaks(beat_logits).into_iter().map(|f| f / FPS).collect();
    let mut downbeats: Vec<f64> = peaks(downbeat_logits)
        .into_iter()
        .map(|f| f / FPS)
        .collect();
    if !beats.is_empty() {
        for d in downbeats.iter_mut() {
            let i = beats.partition_point(|b| b < d);
            let after = beats.get(i).copied();
            let before = i.checked_sub(1).map(|j| beats[j]);
            *d = match (before, after) {
                (Some(a), Some(b)) => {
                    if *d - a <= b - *d {
                        a
                    } else {
                        b
                    }
                }
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => *d,
            };
        }
        downbeats.dedup();
    }
    Beats { beats, downbeats }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_f32(path: &Path) -> Option<Vec<f32>> {
        let bytes = std::fs::read(path).ok()?;
        Some(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
        )
    }

    fn models_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models")
    }

    #[test]
    fn chunking_matches_the_reference_implementation() {
        assert_eq!(chunk_starts(1000, 1500), [-6]);
        assert_eq!(chunk_starts(1488, 1500), [-6]);
        assert_eq!(chunk_starts(1489, 1500), [-6, -5]);
        assert_eq!(chunk_starts(3751, 1500), [-6, 1482, 2257]);
    }

    #[test]
    fn peak_picking() {
        let mut beat = vec![-5f32; 200];
        let mut down = vec![-5f32; 200];
        for f in [10, 60, 110, 160] {
            beat[f] = 3.0;
        }
        beat[61] = 3.0; // plateau: merged to 60.5
        beat[30] = -0.5; // below threshold
        beat[112] = 2.0; // within 3 frames of a higher peak
        down[11] = 2.0; // snaps to the beat at frame 10
        down[108] = 2.0;
        let b = pick_beats(&beat, &down);
        let frames: Vec<f64> = b
            .beats
            .iter()
            .map(|t| (t * FPS * 10.0).round() / 10.0)
            .collect();
        assert_eq!(frames, [10.0, 60.5, 110.0, 160.0]);
        let frames: Vec<f64> = b
            .downbeats
            .iter()
            .map(|t| (t * FPS * 10.0).round() / 10.0)
            .collect();
        assert_eq!(frames, [10.0, 110.0]);
    }

    /// Needs `tools/export/export_beat_this.py --reference`; skipped when its output is not there.
    #[test]
    fn spectrogram_matches_the_python_reference() {
        let dir = models_dir().join("reference");
        let (Some(audio), Some(reference)) = (
            read_f32(&dir.join("beat_this_audio.f32")),
            read_f32(&dir.join("beat_this_mel.f32")),
        ) else {
            eprintln!("skipped: no reference tensors");
            return;
        };
        let mel = log_mel(&audio);
        assert_eq!(mel.len(), reference.len());
        let err = mel
            .iter()
            .zip(&reference)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 2e-3, "max abs err {err}");
    }

    /// Whole pipeline against PyTorch, on a 112 BPM click track in 4/4.
    #[test]
    fn logits_and_beats_match_the_python_reference() {
        let dir = models_dir();
        let reference = dir.join("reference");
        let (Some(audio), Some(ref_beat), Some(ref_down)) = (
            read_f32(&reference.join("beat_this_audio.f32")),
            read_f32(&reference.join("beat_this_beat.f32")),
            read_f32(&reference.join("beat_this_downbeat.f32")),
        ) else {
            eprintln!("skipped: no reference tensors");
            return;
        };
        if !BeatTracker::is_installed(&dir) {
            eprintln!("skipped: no exported model");
            return;
        }
        let mut tracker = BeatTracker::load(&dir).unwrap();
        let (beat, down) = tracker.logits(&log_mel(&audio), |_| true).unwrap();
        assert_eq!(beat.len(), ref_beat.len());
        let err = |a: &[f32], b: &[f32]| {
            a.iter()
                .zip(b)
                .map(|(x, y)| (x - y).abs())
                .fold(0.0, f32::max)
        };
        assert!(
            err(&beat, &ref_beat) < 0.05,
            "beat logits differ by {}",
            err(&beat, &ref_beat)
        );
        assert!(
            err(&down, &ref_down) < 0.05,
            "downbeat logits differ by {}",
            err(&down, &ref_down)
        );

        let found = pick_beats(&beat, &down);
        let period = 60.0 / 112.0;
        let expected = ((audio.len() as f64 / SAMPLE_RATE as f64 - 0.6) / period) as usize;
        assert!(
            found.beats.len().abs_diff(expected) <= 3,
            "{} beats, expected about {expected}",
            found.beats.len()
        );
        for b in &found.beats {
            let phase = ((b - 0.4) / period).rem_euclid(1.0);
            assert!(
                phase.min(1.0 - phase) * period < 0.04,
                "beat at {b:.3} s is off the click"
            );
        }
    }
}
