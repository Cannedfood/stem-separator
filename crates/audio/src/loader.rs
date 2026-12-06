//! Loads the stems of a song for playback (decode + resample + peaks), one thread per stem.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, anyhow};

use crate::engine::Song;
use crate::peaks::Peaks;
use crate::{decode, resample};

pub struct LoadedSong {
    pub song: Arc<Song>,
    /// One per stem, computed at the song's sample rate.
    pub peaks: Vec<Arc<Peaks>>,
}

pub fn load_song(paths: &[PathBuf], sample_rate: u32) -> Result<LoadedSong> {
    if paths.is_empty() {
        return Err(anyhow!("no stems"));
    }
    let results: Vec<Result<crate::AudioBuffer>> = std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .iter()
            .map(|p| scope.spawn(move || Ok(resample::resample(decode::decode_file(p)?.into_stereo(), sample_rate))))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("stem loader panicked")))).collect()
    });
    let mut buffers = Vec::new();
    for r in results {
        buffers.push(r?);
    }
    let frames = buffers.iter().map(|b| b.frames()).min().unwrap_or(0);
    let mut peaks = Vec::new();
    let mut stems = Vec::new();
    for mut b in buffers {
        b.samples.truncate(frames * 2);
        peaks.push(Arc::new(Peaks::compute(&b)));
        stems.push(b.samples);
    }
    Ok(LoadedSong { song: Arc::new(Song { sample_rate, frames, stems }), peaks })
}
