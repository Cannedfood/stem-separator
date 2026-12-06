use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use stemsep_audio::AudioBuffer;

use crate::models::ModelManifest;
use crate::stft::Stft;

/// Overlap between consecutive segments, as a fraction of the segment length (Demucs default).
const OVERLAP: f64 = 0.25;

pub struct Demucs {
    pub manifest: ModelManifest,
    sessions: Vec<Session>,
    stft: Stft,
}

/// ONNX Runtime allows one environment per process; it is created on first use and shared.
pub fn environment() -> Result<&'static ort::environment::Environment> {
    static ENV: std::sync::OnceLock<std::result::Result<ort::environment::Environment, String>> = std::sync::OnceLock::new();
    ENV.get_or_init(|| ort::init().build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| anyhow!("onnxruntime init: {e}"))
}

/// Opens an inference session for one `.onnx` file, using all CPU cores.
pub fn load_session(path: &Path) -> Result<Session> {
    let env = environment()?;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    Session::builder(env)
        .and_then(|b| b.with_optimization_level(GraphOptimizationLevel::Level3).map_err(Into::into))
        .and_then(|b| b.with_intra_threads(threads).map_err(Into::into))
        .and_then(|mut b| b.commit_from_file(path))
        .map_err(|e| anyhow!("loading {}: {e}", path.display()))
}

impl Demucs {
    pub fn load(models_dir: &Path, name: &str) -> Result<Self> {
        let manifest = ModelManifest::load(models_dir, name)?;
        if manifest.channels != 2 {
            bail!("only stereo models are supported");
        }
        let mut sessions = Vec::new();
        for path in manifest.file_paths(models_dir) {
            sessions.push(load_session(&path)?);
        }
        let stft = Stft::new(manifest.nfft, manifest.hop);
        Ok(Self { manifest, sessions, stft })
    }

    pub fn sources(&self) -> &[String] {
        &self.manifest.sources
    }

    /// Runs the network on exactly one segment (`segment_samples` stereo frames, planar
    /// `[left..., right...]`). Returns one planar stereo buffer per source.
    pub fn run_segment(&mut self, mix: &[f32]) -> Result<Vec<Vec<f32>>> {
        let seg = self.manifest.segment_samples;
        assert_eq!(mix.len(), 2 * seg);
        let bins = self.stft.bins();
        let frames = self.stft.frames_for(seg);
        let plane = bins * frames;

        // Complex-as-channels spectrogram: [L re, L im, R re, R im].
        let mut mag = vec![0f32; 4 * plane];
        for c in 0..2 {
            let (re, im) = mag[c * 2 * plane..(c * 2 + 2) * plane].split_at_mut(plane);
            self.stft.forward(&mix[c * seg..(c + 1) * seg], re, im);
        }

        let n_src = self.manifest.sources.len();
        let mut out = vec![vec![0f32; 2 * seg]; n_src];
        let weight_sum: Vec<f32> = (0..n_src)
            .map(|s| self.manifest.files.iter().map(|f| f.weights[s]).sum::<f32>())
            .collect();

        for (i, session) in self.sessions.iter_mut().enumerate() {
            let outputs = session
                .run(ort::inputs![
                    "mix" => TensorRef::from_array_view(([1usize, 2, seg], mix)).map_err(|e| anyhow!("{e}"))?,
                    "mag" => TensorRef::from_array_view(([1usize, 4, bins, frames], &mag[..])).map_err(|e| anyhow!("{e}"))?,
                ])
                .map_err(|e| anyhow!("inference failed: {e}"))?;
            let (_, spec) = outputs["spec"].try_extract_tensor::<f32>().map_err(|e| anyhow!("{e}"))?;
            let (_, wave) = outputs["wave"].try_extract_tensor::<f32>().map_err(|e| anyhow!("{e}"))?;
            if spec.len() != n_src * 4 * plane || wave.len() != n_src * 2 * seg {
                bail!("unexpected model output shape");
            }
            for s in 0..n_src {
                let w = self.manifest.files[i].weights[s] / weight_sum[s];
                if w == 0.0 {
                    continue;
                }
                for c in 0..2 {
                    let base = (s * 4 + c * 2) * plane;
                    let re = &spec[base..base + plane];
                    let im = &spec[base + plane..base + 2 * plane];
                    let dst = &mut out[s][c * seg..(c + 1) * seg];
                    self.stft.inverse_add(re, im, dst, w);
                    let wsrc = &wave[(s * 2 + c) * seg..(s * 2 + c + 1) * seg];
                    for (d, x) in dst.iter_mut().zip(wsrc) {
                        *d += x * w;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Separates a whole song. `audio` must be stereo at the model's sample rate.
    /// Mirrors `demucs.apply.apply_model(split=True, overlap=0.25, shifts=0)`.
    /// `progress` is called after every segment; returning `false` cancels.
    pub fn separate(&mut self, audio: &AudioBuffer, mut progress: impl FnMut(f32) -> bool) -> Result<Vec<AudioBuffer>> {
        if audio.channels != 2 || audio.sample_rate != self.manifest.sample_rate {
            bail!("input must be stereo at {} Hz", self.manifest.sample_rate);
        }
        let len = audio.frames();
        if len == 0 {
            bail!("empty input");
        }
        let seg = self.manifest.segment_samples;
        let n_src = self.manifest.sources.len();

        // Normalise by the mono mixdown statistics, as demucs.separate does.
        let mono: Vec<f32> = audio.samples.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5).collect();
        let mean = mono.iter().map(|x| *x as f64).sum::<f64>() / len as f64;
        let var = mono.iter().map(|x| (*x as f64 - mean).powi(2)).sum::<f64>() / (len.max(2) - 1) as f64;
        let std = var.sqrt().max(1e-8);
        let norm = |x: f32| ((x as f64 - mean) / std) as f32;

        // Triangular cross-fade weights.
        let weight: Vec<f32> = {
            let half = seg / 2;
            let max = (seg - half) as f32;
            (0..seg)
                .map(|i| if i < half { (i + 1) as f32 } else { (seg - i) as f32 } / max)
                .collect()
        };

        let stride = ((1.0 - OVERLAP) * seg as f64) as usize;
        let offsets: Vec<usize> = (0..len).step_by(stride).collect();
        let mut acc = vec![vec![0f32; 2 * len]; n_src]; // interleaved
        let mut wsum = vec![0f32; len];
        let mut chunk = vec![0f32; 2 * seg];

        for (k, &offset) in offsets.iter().enumerate() {
            let chunk_len = seg.min(len - offset);
            // A short (last) chunk is centred in the segment and padded with real context / zeros.
            let delta = seg - chunk_len;
            let start = offset as isize - (delta / 2) as isize;
            for i in 0..seg {
                let src = start + i as isize;
                let (l, r) = if src >= 0 && (src as usize) < len {
                    let s = src as usize * 2;
                    (norm(audio.samples[s]), norm(audio.samples[s + 1]))
                } else {
                    (0.0, 0.0)
                };
                chunk[i] = l;
                chunk[seg + i] = r;
            }
            let outs = self.run_segment(&chunk).with_context(|| format!("segment {k}"))?;
            let trim = delta / 2;
            for (s, o) in outs.iter().enumerate() {
                for i in 0..chunk_len {
                    let w = weight[i];
                    acc[s][(offset + i) * 2] += o[trim + i] * w;
                    acc[s][(offset + i) * 2 + 1] += o[seg + trim + i] * w;
                }
            }
            for i in 0..chunk_len {
                wsum[offset + i] += weight[i];
            }
            if !progress((k + 1) as f32 / offsets.len() as f32) {
                bail!("cancelled");
            }
        }

        Ok(acc
            .into_iter()
            .map(|mut samples| {
                for (i, f) in samples.chunks_exact_mut(2).enumerate() {
                    let w = wsum[i];
                    f[0] = ((f[0] / w) as f64 * std + mean) as f32;
                    f[1] = ((f[1] / w) as f64 * std + mean) as f32;
                }
                AudioBuffer::new(audio.sample_rate, 2, samples)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the exported model in `<repo>/models`; skipped when it is not there.
    #[test]
    fn model_can_be_loaded_more_than_once_per_process() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        if !ModelManifest::is_installed(&dir, "htdemucs") {
            eprintln!("skipped: no exported model");
            return;
        }
        let first = Demucs::load(&dir, "htdemucs").unwrap();
        drop(first);
        let mut second = Demucs::load(&dir, "htdemucs").unwrap();
        let seg = second.manifest.segment_samples;
        let out = second.run_segment(&vec![0.0; 2 * seg]).unwrap();
        assert_eq!(out.len(), 4);
    }
}
