use std::path::Path;

use anyhow::{Result, anyhow};
use flacenc::component::BitRepr;
use flacenc::error::Verify;

use crate::AudioBuffer;

/// Writes a 16-bit FLAC file. Samples are clipped to [-1, 1].
///
/// The audio is padded with silence to a whole number of FLAC blocks (at most 4095 extra
/// frames): symphonia, which reads the files back, rejects flacenc streams that end in a
/// short block.
pub fn write_flac(path: &Path, audio: &AudioBuffer) -> Result<()> {
    let mut pcm: Vec<i32> = audio
        .samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32)
        .collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| anyhow!("flac config: {e:?}"))?;
    let block = config.block_size * audio.channels;
    pcm.resize(pcm.len().div_ceil(block) * block, 0);
    let source = flacenc::source::MemSource::from_samples(
        &pcm,
        audio.channels,
        16,
        audio.sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("flac encode: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| anyhow!("flac write: {e:?}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, sink.as_slice())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_roundtrip_through_decoder() {
        let frames = 10_000;
        let samples: Vec<f32> = (0..frames)
            .flat_map(|i| {
                [
                    (i as f32 * 0.01).sin() * 0.5,
                    (i as f32 * 0.02).cos() * 0.25,
                ]
            })
            .collect();
        let audio = AudioBuffer::new(44100, 2, samples);
        let path = std::env::temp_dir().join(format!("stemsep-flac-{}.flac", std::process::id()));
        write_flac(&path, &audio).unwrap();
        let back = crate::decode::decode_file(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!((back.sample_rate, back.channels), (44100, 2));
        assert!(back.frames() >= frames && back.frames() < frames + 4096);
        let err = audio
            .samples
            .iter()
            .zip(&back.samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1.0 / 16000.0, "max err {err}");
        assert!(back.samples[frames * 2..].iter().all(|s| *s == 0.0));
    }
}
