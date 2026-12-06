//! Loads the stems of a song for playback, one thread per stem.
//!
//! The song is handed out right away with silent buffers that the threads fill in from the
//! start, so the waveform can be drawn and the song played while the rest is still decoding.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Result, anyhow};

use crate::decode::Decoder;
use crate::engine::{SharedSamples, Song};
use crate::peaks::{Peaks, PeaksBuilder};
use crate::resample::Resampler;

/// Input frames decoded between two updates of the shared state.
const STEP_FRAMES: usize = 1 << 16;

pub struct LoadedSong {
    pub song: Arc<Song>,
    /// One per stem.
    pub peaks: Vec<Arc<Peaks>>,
}

/// A song whose stems are being decoded in the background.
pub struct SongLoad {
    pub song: Arc<Song>,
    stems: Vec<StemLoad>,
    remaining: AtomicUsize,
    cancelled: AtomicBool,
    error: Mutex<Option<String>>,
}

struct StemLoad {
    /// Frames of the song (at the song's rate) that hold audio already.
    loaded: AtomicUsize,
    peaks: Mutex<Arc<Peaks>>,
    /// Bumped whenever `peaks` is replaced.
    peaks_version: AtomicUsize,
}

impl SongLoad {
    pub fn stem_count(&self) -> usize {
        self.stems.len()
    }

    /// Frames of stem `i` that are loaded.
    pub fn loaded_frames(&self, i: usize) -> usize {
        self.stems[i].loaded.load(Ordering::Relaxed)
    }

    /// Loaded share of the whole song, 0 to 1.
    pub fn fraction(&self) -> f32 {
        let total = self.song.frames * self.stems.len();
        if total == 0 {
            return 1.0;
        }
        (0..self.stems.len())
            .map(|i| self.loaded_frames(i))
            .sum::<usize>() as f32
            / total as f32
    }

    /// The peaks of stem `i` so far: complete from the start when they were cached, growing
    /// with the decoded audio otherwise.
    pub fn peaks(&self, i: usize) -> Arc<Peaks> {
        self.stems[i].peaks.lock().unwrap().clone()
    }

    /// Changes whenever [`SongLoad::peaks`] would return something new for stem `i`.
    pub fn peaks_version(&self, i: usize) -> usize {
        self.stems[i].peaks_version.load(Ordering::Relaxed)
    }

    pub fn is_done(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// Stops the loader threads; the song keeps whatever was loaded.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn set_peaks(&self, i: usize, peaks: Peaks) {
        *self.stems[i].peaks.lock().unwrap() = Arc::new(peaks);
        self.stems[i].peaks_version.fetch_add(1, Ordering::Relaxed);
    }
}

/// One stem being read: its decoder and everything decoded so far, as stereo.
struct Source {
    path: PathBuf,
    decoder: Decoder,
    input: Vec<f32>,
    scratch: Vec<f32>,
    total_in: usize,
    cached_peaks: bool,
}

impl Source {
    /// Decodes about `STEP_FRAMES` more frames. `false` once the file is exhausted.
    fn advance(&mut self) -> Result<bool> {
        let target = self.input.len() / 2 + STEP_FRAMES;
        while self.input.len() / 2 < target {
            self.scratch.clear();
            if !self.decoder.next_chunk(&mut self.scratch)? {
                return Ok(false);
            }
            match self.decoder.channels {
                0 => return Err(anyhow!("no channels")),
                1 => self
                    .input
                    .extend(self.scratch.iter().flat_map(|s| [*s, *s])),
                2 => self.input.extend_from_slice(&self.scratch),
                n => self
                    .input
                    .extend(self.scratch.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
            }
        }
        Ok(true)
    }
}

/// Opens the stems and starts decoding them. Returns as soon as the lengths are known.
pub fn start_load(paths: &[PathBuf], sample_rate: u32) -> Result<Arc<SongLoad>> {
    if paths.is_empty() {
        return Err(anyhow!("no stems"));
    }
    let mut sources = Vec::new();
    for path in paths {
        let mut decoder = Decoder::open(path)?;
        let mut input = Vec::new();
        let mut source_rate_known = decoder.sample_rate != 0 && decoder.channels != 0;
        let total_in = match decoder.total_frames.filter(|_| source_rate_known) {
            Some(n) => n as usize,
            None => {
                // The container does not state its length: decode everything first.
                let mut all = Source {
                    path: path.clone(),
                    decoder,
                    input,
                    scratch: Vec::new(),
                    total_in: 0,
                    cached_peaks: false,
                };
                while all.advance()? {}
                source_rate_known = all.decoder.sample_rate != 0;
                (decoder, input) = (all.decoder, all.input);
                input.len() / 2
            }
        };
        if !source_rate_known || total_in == 0 {
            return Err(anyhow!("{} contains no audio", path.display()));
        }
        sources.push(Source {
            path: path.clone(),
            decoder,
            input,
            scratch: Vec::new(),
            total_in,
            cached_peaks: false,
        });
    }

    let resamplers: Vec<Resampler> = sources
        .iter()
        .map(|s| Resampler::new(s.decoder.sample_rate, sample_rate))
        .collect();
    let frames = sources
        .iter()
        .zip(&resamplers)
        .map(|(s, r)| r.out_frames(s.total_in))
        .min()
        .unwrap_or(0);
    let song = Arc::new(Song {
        sample_rate,
        frames,
        stems: sources
            .iter()
            .map(|_| SharedSamples::silent(frames * 2))
            .collect(),
    });

    let stems = sources
        .iter_mut()
        .map(|s| {
            let cached = Peaks::load_cache(&s.path);
            s.cached_peaks = cached.is_some();
            StemLoad {
                loaded: AtomicUsize::new(0),
                peaks: Mutex::new(Arc::new(cached.unwrap_or_default())),
                peaks_version: AtomicUsize::new(0),
            }
        })
        .collect();
    let load = Arc::new(SongLoad {
        song,
        stems,
        remaining: AtomicUsize::new(sources.len()),
        cancelled: AtomicBool::new(false),
        error: Mutex::new(None),
    });

    for (i, (source, resampler)) in sources.into_iter().zip(resamplers).enumerate() {
        let load = load.clone();
        std::thread::Builder::new()
            .name(format!("stem-loader-{i}"))
            .spawn(move || {
                if let Err(e) = load_stem(&load, i, source, &resampler) {
                    load.error.lock().unwrap().get_or_insert(format!("{e:#}"));
                    load.cancel();
                }
                load.remaining.fetch_sub(1, Ordering::AcqRel);
            })?;
    }
    Ok(load)
}

fn load_stem(load: &SongLoad, i: usize, mut source: Source, resampler: &Resampler) -> Result<()> {
    let frames = load.song.frames;
    let same_rate = source.decoder.sample_rate == load.song.sample_rate;
    let mut builder =
        (!source.cached_peaks).then(|| PeaksBuilder::new(source.decoder.sample_rate, 2));
    let (mut written, mut peaked) = (0usize, 0usize);
    let mut out = Vec::new();
    loop {
        if load.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        let more = source.advance()?;
        let known = source.input.len() / 2;
        let ready = if !more {
            frames
        } else if same_rate {
            known.min(frames)
        } else {
            resampler.ready_frames(known).min(frames)
        };
        if ready > written {
            if same_rate {
                // Past the end of a short file there is nothing to copy; it stays silent.
                let end = (ready * 2).min(source.input.len());
                load.song.stems[i].write(written * 2, &source.input[(written * 2).min(end)..end]);
            } else {
                out.resize((ready - written) * 2, 0.0);
                resampler.render(&source.input, 2, written, &mut out);
                load.song.stems[i].write(written * 2, &out);
            }
            written = ready;
        }
        if let Some(builder) = &mut builder {
            builder.push(&source.input[peaked * 2..]);
            peaked = known;
            load.set_peaks(i, builder.snapshot());
        }
        load.stems[i].loaded.store(written, Ordering::Relaxed);
        if !more {
            break;
        }
    }
    if let Some(builder) = builder {
        // Failing to cache only costs time on the next load.
        builder.snapshot().save_cache(&source.path).ok();
    }
    Ok(())
}

/// Loads a song completely before returning.
pub fn load_song(paths: &[PathBuf], sample_rate: u32) -> Result<LoadedSong> {
    let load = start_load(paths, sample_rate)?;
    while !load.is_done() {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    if let Some(e) = load.error() {
        return Err(anyhow!(e));
    }
    Ok(LoadedSong {
        song: load.song.clone(),
        peaks: (0..load.stem_count()).map(|i| load.peaks(i)).collect(),
    })
}

/// Computes and caches the peaks of an audio buffer that was just written to `path`.
pub fn cache_peaks(path: &Path, audio: &crate::AudioBuffer) -> std::io::Result<()> {
    Peaks::compute(audio).save_cache(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBuffer;
    use crate::{decode, encode, resample};

    /// The incremental loader must produce what decoding and resampling in one go does, and
    /// leave a peaks cache behind that the next load picks up.
    #[test]
    fn incremental_load_matches_one_shot() {
        let dir = std::env::temp_dir().join(format!("stemsep-loader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stem.flac");
        let samples: Vec<f32> = (0..2 * 200_000u64)
            .map(|n| (((n * 7919) % 2001) as f32 / 2001.0 - 0.5) * 0.8)
            .collect();
        encode::write_flac(&path, &AudioBuffer::new(44100, 2, samples)).unwrap();

        for rate in [44100, 48000] {
            let expect =
                resample::resample(decode::decode_file(&path).unwrap().into_stereo(), rate);
            let loaded = load_song(std::slice::from_ref(&path), rate).unwrap();
            assert_eq!(loaded.song.frames, expect.frames());
            assert_eq!(loaded.song.stems[0].to_vec(), expect.samples);
            assert!(loaded.peaks[0].frames > 0);
        }
        let cached = Peaks::load_cache(&path).expect("peaks are cached after the first load");
        let load = start_load(std::slice::from_ref(&path), 48000).unwrap();
        // Cached peaks are there before any audio is.
        assert_eq!(load.peaks(0).levels, cached.levels);
        load.cancel();
        std::fs::remove_dir_all(&dir).ok();
    }
}
