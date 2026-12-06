use std::path::Path;

use anyhow::{Result, anyhow};
use flacenc::component::BitRepr;
use flacenc::error::Verify;

use crate::AudioBuffer;

/// Writes a 16-bit FLAC file. Samples are clipped to [-1, 1].
pub fn write_flac(path: &Path, audio: &AudioBuffer) -> Result<()> {
    let pcm: Vec<i32> =
        audio.samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32).collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| anyhow!("flac config: {e:?}"))?;
    let source =
        flacenc::source::MemSource::from_samples(&pcm, audio.channels, 16, audio.sample_rate as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("flac encode: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).map_err(|e| anyhow!("flac write: {e:?}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, sink.as_slice())?;
    Ok(())
}
