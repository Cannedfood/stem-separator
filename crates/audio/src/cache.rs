//! The audio of one stem as the playback engine reads it: cut into chunks, of which only
//! some need to be in memory. A loader thread fills in the chunks around where the song is
//! played (`loader.rs`) and takes away those far from it, so a long song with many stems
//! does not have to fit into memory.
//!
//! The audio thread only reads atomics here: a table that says which buffer holds a chunk,
//! and the samples as bit patterns of `f32`. A chunk that is not there reads as `None`, and
//! the mixer waits for it. A buffer is never freed while the song lives, only given to
//! another chunk; a reader that still looks at it in that instant hears a few wrong
//! samples, nothing worse.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const SHIFT: usize = 16;
/// Frames in a chunk: about a second and a half.
pub const CHUNK_FRAMES: usize = 1 << SHIFT;
/// Memory one chunk takes: stereo, four bytes a sample.
pub const CHUNK_BYTES: usize = CHUNK_FRAMES * 2 * 4;
const EMPTY: u32 = u32::MAX;

pub struct StemCache {
    frames: usize,
    /// For each chunk of the stem: the buffer that holds it, or `EMPTY`.
    slots: Box<[AtomicU32]>,
    /// The buffers, allocated when first used.
    buffers: Box<[OnceLock<Box<[AtomicU32]>>]>,
}

impl StemCache {
    /// A stem of `frames` stereo frames with nothing loaded, and room for `capacity`
    /// chunks at a time.
    pub fn new(frames: usize, capacity: usize) -> Self {
        let chunks = frames.div_ceil(CHUNK_FRAMES);
        Self {
            frames,
            slots: (0..chunks).map(|_| AtomicU32::new(EMPTY)).collect(),
            buffers: (0..capacity.min(chunks)).map(|_| OnceLock::new()).collect(),
        }
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// How many chunks the stem has.
    pub fn chunks(&self) -> usize {
        self.slots.len()
    }

    /// How many of them can be in memory at once.
    pub fn capacity(&self) -> usize {
        self.buffers.len()
    }

    pub fn has(&self, chunk: usize) -> bool {
        self.slots
            .get(chunk)
            .is_some_and(|slot| slot.load(Ordering::Acquire) != EMPTY)
    }

    /// Whether the frames `first..=last` are all in memory. What lies past the end of the
    /// stem counts as there.
    pub fn has_frames(&self, first: usize, last: usize) -> bool {
        let Some(end) = self.chunks().checked_sub(1) else {
            return true;
        };
        ((first >> SHIFT).min(end)..=(last >> SHIFT).min(end)).all(|chunk| self.has(chunk))
    }

    /// Whether every chunk is in memory.
    pub fn is_complete(&self) -> bool {
        (0..self.chunks()).all(|chunk| self.has(chunk))
    }

    /// The frame at `index`, or `None` if its chunk is not in memory (or past the end).
    #[inline]
    pub fn frame(&self, index: usize) -> Option<[f32; 2]> {
        let slot = self.slots.get(index >> SHIFT)?.load(Ordering::Acquire);
        if slot == EMPTY {
            return None;
        }
        let buffer = self.buffers[slot as usize].get()?;
        let at = (index & (CHUNK_FRAMES - 1)) * 2;
        Some([
            f32::from_bits(buffer[at].load(Ordering::Relaxed)),
            f32::from_bits(buffer[at + 1].load(Ordering::Relaxed)),
        ])
    }

    /// Puts the samples of `chunk` (interleaved; silence where they end early) into
    /// `buffer` and makes them readable. For the one thread that loads this stem, which
    /// keeps track of what each buffer holds.
    pub fn put(&self, buffer: usize, chunk: usize, samples: &[f32]) {
        let data = self.buffers[buffer].get_or_init(|| {
            (0..CHUNK_FRAMES * 2)
                .map(|_| AtomicU32::new(0f32.to_bits()))
                .collect()
        });
        for (i, slot) in data.iter().enumerate() {
            let sample = samples.get(i).copied().unwrap_or(0.0);
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.slots[chunk].store(buffer as u32, Ordering::Release);
    }

    /// Takes `chunk` out of memory; its buffer can be given to another.
    pub fn release(&self, chunk: usize) {
        self.slots[chunk].store(EMPTY, Ordering::Release);
    }

    /// Everything, with silence for what is not in memory.
    pub fn to_vec(&self) -> Vec<f32> {
        (0..self.frames)
            .flat_map(|i| self.frame(i).unwrap_or([0.0; 2]))
            .collect()
    }
}

/// A stem that is in memory as a whole (interleaved stereo).
impl From<Vec<f32>> for StemCache {
    fn from(samples: Vec<f32>) -> Self {
        let cache = Self::new(samples.len() / 2, usize::MAX);
        for (chunk, part) in samples.chunks(CHUNK_FRAMES * 2).enumerate() {
            cache.put(chunk, chunk, part);
        }
        cache
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_come_and_go() {
        let frames = CHUNK_FRAMES * 2 + 100;
        let cache = StemCache::new(frames, 2);
        assert_eq!((cache.chunks(), cache.capacity()), (3, 2));
        assert_eq!(cache.frame(5), None);
        assert!(!cache.has_frames(0, 10));

        let ramp = |chunk: usize, len: usize| -> Vec<f32> {
            (0..len)
                .flat_map(|i| [(chunk * CHUNK_FRAMES + i) as f32, -1.0])
                .collect()
        };
        cache.put(0, 0, &ramp(0, CHUNK_FRAMES));
        cache.put(1, 2, &ramp(2, 100));
        assert_eq!(cache.frame(5), Some([5.0, -1.0]));
        assert_eq!(cache.frame(CHUNK_FRAMES), None);
        assert_eq!(
            cache.frame(CHUNK_FRAMES * 2 + 99),
            Some([(CHUNK_FRAMES * 2 + 99) as f32, -1.0])
        );
        assert!(cache.has_frames(0, CHUNK_FRAMES - 1));
        assert!(!cache.has_frames(0, CHUNK_FRAMES));
        // Past the end counts as the last chunk.
        assert!(cache.has_frames(frames - 1, frames + 5000));
        assert!(!cache.is_complete());

        // The first buffer goes to the middle chunk.
        cache.release(0);
        cache.put(0, 1, &ramp(1, CHUNK_FRAMES));
        assert_eq!(cache.frame(5), None);
        assert_eq!(
            cache.frame(CHUNK_FRAMES + 7),
            Some([(CHUNK_FRAMES + 7) as f32, -1.0])
        );

        let whole: StemCache = vec![1.0, 2.0, 3.0, 4.0].into();
        assert!(whole.is_complete());
        assert_eq!(whole.to_vec(), [1.0, 2.0, 3.0, 4.0]);
    }
}
