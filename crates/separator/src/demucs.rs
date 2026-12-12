use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::ep::WebGPU;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use stem_audio::AudioBuffer;

use crate::models::ModelManifest;
use crate::stft::Stft;

/// Overlap between consecutive segments, as a fraction of the segment length (Demucs default).
const OVERLAP: f64 = 0.25;

/// Where inference runs. `Gpu` is ONNX Runtime's WebGPU provider (Vulkan on Linux, D3D12 on
/// Windows, Metal on macOS), which needs a working graphics driver but no vendor toolkit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// GPU if a session can be created on it, otherwise CPU.
    Auto,
    Cpu,
    /// GPU, or an error.
    Gpu,
}

impl Device {
    /// Parses the `separation.device` setting; anything unknown means `Auto`.
    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "cpu" => Self::Cpu,
            "gpu" => Self::Gpu,
            _ => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
        }
    }
}

pub struct Demucs {
    pub manifest: ModelManifest,
    sessions: Vec<Session>,
    stft: Stft,
    device: Device,
}

/// ONNX Runtime allows one environment per process; it is created on first use and shared.
fn environment() -> ort::Result<&'static ort::environment::Environment> {
    static ENV: std::sync::OnceLock<std::result::Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    ENV.get_or_init(|| ort::init().build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| ort::Error::new(format!("onnxruntime init: {e}")))
}

#[profiling::function]
fn build_session(path: &Path, gpu: bool) -> ort::Result<Session> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let mut builder = Session::builder(environment()?)?
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_intra_threads(threads)?;
    if gpu {
        // Without `error_on_failure` a provider that cannot start is skipped silently.
        builder =
            builder.with_execution_providers([WebGPU::default().build().error_on_failure()])?;
    }
    builder.commit_from_file(path)
}

/// Opens an inference session for one `.onnx` file on the CPU, using all cores.
pub fn load_session(path: &Path) -> Result<Session> {
    build_session(path, false).map_err(|e| anyhow!("loading {}: {e}", path.display()))
}

/// Opens an inference session for one `.onnx` file on the graphics card (`gpu`) or the CPU.
pub fn load_session_on(path: &Path, gpu: bool) -> Result<Session> {
    build_session(path, gpu).map_err(|e| anyhow!("loading {}: {e}", path.display()))
}

/// Opens an inference session on the CPU for a model held in memory: the small analysis
/// models that are built into the app. A few threads are plenty for them.
#[profiling::function]
pub fn load_session_from_memory(bytes: &[u8]) -> Result<Session> {
    let build = || -> ort::Result<Session> {
        Session::builder(environment()?)?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_intra_threads(4)?
            .commit_from_memory(bytes)
    };
    build().map_err(|e| anyhow!("loading a built-in model: {e}"))
}

impl Demucs {
    /// Loads a model. With `Device::Auto` a GPU that fails to initialise is not an error; check
    /// [`Demucs::device`] for where the model ended up.
    #[profiling::function]
    pub fn load(models_dir: &Path, name: &str, device: Device) -> Result<Self> {
        let manifest = ModelManifest::load(models_dir, name)?;
        if manifest.channels != 2 {
            bail!("only stereo models are supported");
        }
        let load_on = |gpu: bool| -> Result<Vec<Session>> {
            manifest
                .file_paths(models_dir)
                .iter()
                .map(|path| {
                    build_session(path, gpu).map_err(|e| anyhow!("loading {}: {e}", path.display()))
                })
                .collect()
        };
        let (sessions, device) = match device {
            Device::Cpu => (load_on(false)?, Device::Cpu),
            Device::Gpu => (
                load_on(true).context("the GPU cannot be used for separation")?,
                Device::Gpu,
            ),
            Device::Auto => match load_on(true) {
                Ok(sessions) => (sessions, Device::Gpu),
                Err(_) => (load_on(false)?, Device::Cpu),
            },
        };
        let stft = Stft::new(manifest.nfft, manifest.hop);
        Ok(Self {
            manifest,
            sessions,
            stft,
            device,
        })
    }

    /// The device the model actually runs on: `Cpu` or `Gpu`, never `Auto`.
    pub fn device(&self) -> Device {
        self.device
    }

    pub fn sources(&self) -> &[String] {
        &self.manifest.sources
    }

    /// Runs the network on exactly one segment (`segment_samples` stereo frames, planar
    /// `[left..., right...]`). Returns one planar stereo buffer per source.
    #[profiling::function]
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
            .map(|s| {
                self.manifest
                    .files
                    .iter()
                    .map(|f| f.weights[s])
                    .sum::<f32>()
            })
            .collect();

        for (i, session) in self.sessions.iter_mut().enumerate() {
            let outputs = session
                .run(ort::inputs![
                    "mix" => TensorRef::from_array_view(([1usize, 2, seg], mix)).map_err(|e| anyhow!("{e}"))?,
                    "mag" => TensorRef::from_array_view(([1usize, 4, bins, frames], &mag[..])).map_err(|e| anyhow!("{e}"))?,
                ])
                .map_err(|e| anyhow!("inference failed: {e}"))?;
            let (_, spec) = outputs["spec"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
            let (_, wave) = outputs["wave"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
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
    #[profiling::function]
    pub fn separate(
        &mut self,
        audio: &AudioBuffer,
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<Vec<AudioBuffer>> {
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
        let mono: Vec<f32> = audio
            .samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| (f[0] + f[1]) * 0.5)
            .collect();
        let mean = mono.iter().map(|x| *x as f64).sum::<f64>() / len as f64;
        let var =
            mono.iter().map(|x| (*x as f64 - mean).powi(2)).sum::<f64>() / (len.max(2) - 1) as f64;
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
            let outs = self
                .run_segment(&chunk)
                .with_context(|| format!("segment {k}"))?;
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
                for (i, f) in samples.as_chunks_mut::<2>().0.iter_mut().enumerate() {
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
        let first = Demucs::load(&dir, "htdemucs", Device::Cpu).unwrap();
        drop(first);
        let mut second = Demucs::load(&dir, "htdemucs", Device::Cpu).unwrap();
        let seg = second.manifest.segment_samples;
        let out = second.run_segment(&vec![0.0; 2 * seg]).unwrap();
        assert_eq!(out.len(), 4);
    }

    /// `Auto` must always end up on a concrete device, whether or not this machine has a GPU,
    /// and both devices must agree on the result.
    #[test]
    fn auto_resolves_to_a_device_that_matches_the_cpu() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        if !ModelManifest::is_installed(&dir, "htdemucs") {
            eprintln!("skipped: no exported model");
            return;
        }
        let mut auto = Demucs::load(&dir, "htdemucs", Device::Auto).unwrap();
        assert_ne!(auto.device(), Device::Auto);
        let mut cpu = Demucs::load(&dir, "htdemucs", Device::Cpu).unwrap();
        let seg = cpu.manifest.segment_samples;
        let mix: Vec<f32> = (0..2 * seg)
            .map(|i| ((i % 441) as f32 / 441.0 - 0.5) * 0.4)
            .collect();
        let (a, b) = (
            auto.run_segment(&mix).unwrap(),
            cpu.run_segment(&mix).unwrap(),
        );
        let err = a
            .iter()
            .flatten()
            .zip(b.iter().flatten())
            .map(|(x, y)| (x - y).abs())
            .fold(0f32, f32::max);
        assert!(
            err < 2e-3,
            "{} differs from the CPU by {err}",
            auto.device().label()
        );
    }

    #[test]
    fn device_setting_is_parsed_leniently() {
        assert_eq!(Device::from_setting("cpu"), Device::Cpu);
        assert_eq!(Device::from_setting(" GPU "), Device::Gpu);
        assert_eq!(Device::from_setting("auto"), Device::Auto);
        assert_eq!(Device::from_setting("cuda"), Device::Auto);
    }
}
