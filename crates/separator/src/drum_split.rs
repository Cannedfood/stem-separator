//! Splits a drum stem into the pieces of the kit (kick, snare, toms, hi-hat, ride, crash)
//! with the DrumSep model (MDX23C, by aufr33 and jarredou) through ONNX Runtime. The song
//! analysis finds the drum hits in those pieces.
//!
//! The exported graph holds the whole model, its STFT included (see
//! `tools/export/export_drumsep.py`): a stretch of stereo audio in, that stretch of each
//! piece out.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::value::TensorRef;
use stem_audio::AudioBuffer;

use crate::demucs::{Device, load_session_on};
use crate::models::ModelManifest;

pub const MODEL_NAME: &str = "drumsep";

pub struct DrumSplit {
    pub manifest: ModelManifest,
    session: Session,
    device: Device,
}

impl DrumSplit {
    /// Loads the model. With `Device::Auto` a GPU that fails to initialise is not an error;
    /// [`DrumSplit::device`] says where the model ended up.
    #[profiling::function]
    pub fn load(models_dir: &Path, device: Device) -> Result<Self> {
        let manifest = ModelManifest::load(models_dir, MODEL_NAME)?;
        if manifest.channels != 2 {
            bail!("only stereo models are supported");
        }
        let path = manifest
            .file_paths(models_dir)
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("the model has no file"))?;
        let (session, device) = match device {
            Device::Cpu => (load_session_on(&path, false)?, Device::Cpu),
            Device::Gpu => (
                load_session_on(&path, true)
                    .context("the GPU cannot be used for splitting the drums")?,
                Device::Gpu,
            ),
            Device::Auto => match load_session_on(&path, true) {
                Ok(session) => (session, Device::Gpu),
                Err(_) => (load_session_on(&path, false)?, Device::Cpu),
            },
        };
        Ok(Self {
            manifest,
            session,
            device,
        })
    }

    /// The device the model runs on: `Cpu` or `Gpu`, never `Auto`.
    pub fn device(&self) -> Device {
        self.device
    }

    /// The names of the pieces, in the order [`DrumSplit::split`] returns them.
    pub fn pieces(&self) -> &[String] {
        &self.manifest.sources
    }

    /// Splits the drums of a whole song. `audio` must be stereo at the model's sample rate.
    /// Returns each piece in mono at that rate. The song is run in stretches that overlap
    /// by half and are faded into each other. `progress` is called after every stretch;
    /// returning `false` cancels.
    #[profiling::function]
    pub fn split(
        &mut self,
        audio: &AudioBuffer,
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<Vec<Vec<f32>>> {
        if audio.channels != 2 || audio.sample_rate != self.manifest.sample_rate {
            bail!("input must be stereo at {} Hz", self.manifest.sample_rate);
        }
        let len = audio.frames();
        if len == 0 {
            bail!("empty input");
        }
        let seg = self.manifest.segment_samples;
        let pieces = self.manifest.sources.len();
        let step = seg / 2;
        // A Hann window that never quite reaches zero, so the first and last samples of
        // the song, which only one stretch covers, can be divided by it.
        let window: Vec<f32> = (0..seg)
            .map(|i| {
                let phase = 2.0 * std::f64::consts::PI * i as f64 / seg as f64;
                (0.5 - 0.5 * phase.cos()) as f32 + 1e-3
            })
            .collect();

        let stretches = (len + step).div_ceil(step);
        let mut acc = vec![vec![0f32; len]; pieces];
        let mut wsum = vec![0f32; len];
        let mut chunk = vec![0f32; 2 * seg];
        for k in 0..stretches {
            // The first stretch starts half a stretch before the song.
            let start = (k * step) as isize - step as isize;
            for i in 0..seg {
                let src = start + i as isize;
                let (l, r) = if src >= 0 && (src as usize) < len {
                    let s = src as usize * 2;
                    (audio.samples[s], audio.samples[s + 1])
                } else {
                    (0.0, 0.0)
                };
                chunk[i] = l;
                chunk[seg + i] = r;
            }
            let outputs = self
                .session
                .run(ort::inputs![
                    "mix" => TensorRef::from_array_view(([1usize, 2, seg], &chunk[..])).map_err(|e| anyhow!("{e}"))?,
                ])
                .map_err(|e| anyhow!("inference failed in stretch {k}: {e}"))?;
            let (_, out) = outputs["pieces"]
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("{e}"))?;
            if out.len() != pieces * 2 * seg {
                bail!("unexpected model output shape");
            }
            let from = (-start).max(0) as usize;
            let to = seg.min((len as isize - start).max(0) as usize);
            for (p, acc) in acc.iter_mut().enumerate() {
                let (left, right) = (&out[p * 2 * seg..], &out[(p * 2 + 1) * seg..]);
                for i in from..to {
                    acc[(start + i as isize) as usize] += 0.5 * (left[i] + right[i]) * window[i];
                }
            }
            for i in from..to {
                wsum[(start + i as isize) as usize] += window[i];
            }
            if !progress((k + 1) as f32 / stretches as f32) {
                bail!("cancelled");
            }
        }
        for acc in &mut acc {
            for (x, w) in acc.iter_mut().zip(&wsum) {
                *x /= w;
            }
        }
        Ok(acc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the exported model in `<repo>/models`; skipped when it is not there.
    #[test]
    fn the_pieces_of_silence_are_silent_and_as_long_as_the_song() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        if !ModelManifest::is_installed(&dir, MODEL_NAME) {
            eprintln!("skipped: no exported model");
            return;
        }
        let mut model = DrumSplit::load(&dir, Device::Cpu).unwrap();
        // A little more than one stretch, so that stretches are faded into each other.
        let frames = model.manifest.segment_samples + 1000;
        let audio = AudioBuffer::new(model.manifest.sample_rate, 2, vec![0.0; 2 * frames]);
        let pieces = model.split(&audio, |_| true).unwrap();
        assert_eq!(pieces.len(), model.pieces().len());
        for piece in &pieces {
            assert_eq!(piece.len(), frames);
            assert!(piece.iter().all(|x| x.abs() < 1e-3));
        }
    }
}
