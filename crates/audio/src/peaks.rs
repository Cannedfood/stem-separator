//! Multi-resolution min/max waveform summaries.

use std::path::{Path, PathBuf};

use crate::AudioBuffer;

/// Frames summarised by one entry of the finest level.
pub const BASE_BLOCK: usize = 256;

#[derive(Clone, Debug, Default)]
pub struct Peaks {
    /// `levels[i]` summarises `BASE_BLOCK << i` frames per entry as `(min, max)`.
    pub levels: Vec<Vec<(f32, f32)>>,
    pub frames: usize,
    /// Rate of the audio the peaks were computed from; `frames` counts at this rate.
    pub sample_rate: u32,
}

/// Collects the finest level while audio arrives in pieces.
#[derive(Default)]
pub struct PeaksBuilder {
    channels: usize,
    sample_rate: u32,
    base: Vec<(f32, f32)>,
    /// Min/max and sample count of the block that is not full yet.
    open: (f32, f32, usize),
    frames: usize,
}

impl PeaksBuilder {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            sample_rate,
            base: Vec::new(),
            open: (f32::MAX, f32::MIN, 0),
            frames: 0,
        }
    }

    /// Adds interleaved samples (whole frames).
    pub fn push(&mut self, samples: &[f32]) {
        let block = BASE_BLOCK * self.channels;
        for s in samples {
            self.open.0 = self.open.0.min(*s);
            self.open.1 = self.open.1.max(*s);
            self.open.2 += 1;
            if self.open.2 == block {
                self.base.push((self.open.0, self.open.1));
                self.open = (f32::MAX, f32::MIN, 0);
            }
        }
        self.frames += samples.len() / self.channels;
    }

    /// The peaks of everything pushed so far.
    #[profiling::function]
    pub fn snapshot(&self) -> Peaks {
        let mut base = self.base.clone();
        if self.open.2 > 0 {
            base.push((self.open.0, self.open.1));
        }
        Peaks::from_base(base, self.frames, self.sample_rate)
    }
}

const CACHE_MAGIC: &[u8; 8] = b"SSPEAKS1";

/// Size and modification time of the audio file a peaks cache belongs to.
fn source_stamp(audio: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(audio).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((meta.len(), mtime))
}

/// Where the cached peaks of an audio file live: next to it, with the extension `peaks`.
pub fn cache_path(audio: &Path) -> PathBuf {
    audio.with_extension("peaks")
}

impl Peaks {
    #[profiling::function]
    pub fn compute(audio: &AudioBuffer) -> Self {
        let mut builder = PeaksBuilder::new(audio.sample_rate, audio.channels);
        builder.push(&audio.samples);
        builder.snapshot()
    }

    fn from_base(base: Vec<(f32, f32)>, frames: usize, sample_rate: u32) -> Self {
        let mut levels = vec![base];
        while levels.last().unwrap().len() > 64 {
            let prev = levels.last().unwrap();
            let next = prev
                .chunks(2)
                .map(|c| {
                    (
                        c.iter().map(|p| p.0).fold(f32::MAX, f32::min),
                        c.iter().map(|p| p.1).fold(f32::MIN, f32::max),
                    )
                })
                .collect();
            levels.push(next);
        }
        Self {
            levels,
            frames,
            sample_rate,
        }
    }

    /// Writes the peaks next to `audio` so the waveform can be shown before the audio is decoded.
    #[profiling::function]
    pub fn save_cache(&self, audio: &Path) -> std::io::Result<()> {
        self.save_cache_at(audio, &cache_path(audio))
    }

    /// Writes the peaks of `audio` to `cache`: for audio whose folder is not the app's to
    /// write into (the user's music file).
    #[profiling::function]
    pub fn save_cache_at(&self, audio: &Path, cache: &Path) -> std::io::Result<()> {
        let (len, mtime) =
            source_stamp(audio).ok_or_else(|| std::io::Error::other("audio file is missing"))?;
        let base = self.levels.first().map(|l| l.as_slice()).unwrap_or(&[]);
        let mut out = Vec::with_capacity(48 + base.len() * 8);
        out.extend_from_slice(CACHE_MAGIC);
        for v in [
            len,
            mtime,
            self.frames as u64,
            self.sample_rate as u64,
            base.len() as u64,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for (lo, hi) in base {
            out.extend_from_slice(&lo.to_le_bytes());
            out.extend_from_slice(&hi.to_le_bytes());
        }
        // Write to a temporary name first so a half-written cache is never read.
        let tmp = cache.with_extension("peaks.tmp");
        std::fs::write(&tmp, out)?;
        std::fs::rename(tmp, cache)
    }

    /// Reads the cache written by [`Peaks::save_cache`]; `None` if there is none or the audio
    /// file changed since.
    #[profiling::function]
    pub fn load_cache(audio: &Path) -> Option<Self> {
        Self::load_cache_at(audio, &cache_path(audio))
    }

    /// Reads the cache written by [`Peaks::save_cache_at`]; `None` if there is none or the
    /// audio file changed since.
    #[profiling::function]
    pub fn load_cache_at(audio: &Path, cache: &Path) -> Option<Self> {
        let bytes = std::fs::read(cache).ok()?;
        let (magic, rest) = bytes.split_at_checked(8)?;
        if magic != CACHE_MAGIC {
            return None;
        }
        let (header, data) = rest.split_at_checked(40)?;
        let field = |i: usize| u64::from_le_bytes(header[i * 8..i * 8 + 8].try_into().unwrap());
        if (field(0), field(1)) != source_stamp(audio)?
            || data.len() as u64 != field(4).checked_mul(8)?
        {
            return None;
        }
        let base = data
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                (
                    f32::from_le_bytes(c[..4].try_into().unwrap()),
                    f32::from_le_bytes(c[4..].try_into().unwrap()),
                )
            })
            .collect();
        Some(Self::from_base(base, field(2) as usize, field(3) as u32))
    }

    /// Min/max over the frame range `[start, end)`, using the coarsest level that still
    /// resolves `frames_per_pixel`.
    pub fn range(&self, start: f64, end: f64, frames_per_pixel: f64) -> Option<(f32, f32)> {
        if self.levels.is_empty() || end <= 0.0 || start >= self.frames as f64 {
            return None;
        }
        let mut level = 0;
        while level + 1 < self.levels.len()
            && ((BASE_BLOCK << (level + 1)) as f64) <= frames_per_pixel
        {
            level += 1;
        }
        let block = (BASE_BLOCK << level) as f64;
        let data = &self.levels[level];
        let i0 = ((start.max(0.0) / block).floor() as usize).min(data.len().saturating_sub(1));
        let i1 = ((end / block).ceil() as usize).clamp(i0 + 1, data.len());
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for p in &data[i0..i1] {
            lo = lo.min(p.0);
            hi = hi.max(p.1);
        }
        Some((lo, hi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pyramid_keeps_extremes() {
        let mut samples = vec![0.0f32; 100_000];
        samples[70_000] = 0.9;
        samples[10] = -0.5;
        let p = Peaks::compute(&AudioBuffer::new(44100, 1, samples));
        assert!(p.levels.len() > 1);
        let (lo, hi) = p.range(0.0, 100_000.0, 4096.0).unwrap();
        assert_eq!((lo, hi), (-0.5, 0.9));
        let (lo, hi) = p.range(20_000.0, 30_000.0, 300.0).unwrap();
        assert_eq!((lo, hi), (0.0, 0.0));
    }

    #[test]
    fn pieces_and_cache_give_the_same_peaks() {
        let samples: Vec<f32> = (0..50_000)
            .map(|n| ((n * 31 % 997) as f32 / 997.0) - 0.5)
            .collect();
        let whole = Peaks::compute(&AudioBuffer::new(44100, 2, samples.clone()));
        let mut builder = PeaksBuilder::new(44100, 2);
        for piece in samples.chunks(1234 * 2) {
            builder.push(piece);
        }
        let pieces = builder.snapshot();
        assert_eq!(pieces.levels, whole.levels);
        assert_eq!(pieces.frames, 25_000);

        let dir = std::env::temp_dir().join(format!("stem-peaks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("stem.flac");
        std::fs::write(&audio, b"not really audio").unwrap();
        assert!(Peaks::load_cache(&audio).is_none());
        whole.save_cache(&audio).unwrap();
        let cached = Peaks::load_cache(&audio).unwrap();
        assert_eq!(
            (cached.levels, cached.frames, cached.sample_rate),
            (whole.levels.clone(), 25_000, 44100)
        );
        // A changed audio file invalidates the cache.
        std::fs::write(&audio, b"something else entirely").unwrap();
        assert!(Peaks::load_cache(&audio).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
