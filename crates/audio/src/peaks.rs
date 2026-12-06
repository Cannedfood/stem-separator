//! Multi-resolution min/max waveform summaries.

use crate::AudioBuffer;

/// Frames summarised by one entry of the finest level.
pub const BASE_BLOCK: usize = 256;

#[derive(Clone, Debug, Default)]
pub struct Peaks {
    /// `levels[i]` summarises `BASE_BLOCK << i` frames per entry as `(min, max)`.
    pub levels: Vec<Vec<(f32, f32)>>,
    pub frames: usize,
}

impl Peaks {
    pub fn compute(audio: &AudioBuffer) -> Self {
        let ch = audio.channels;
        let mut base = Vec::with_capacity(audio.frames() / BASE_BLOCK + 1);
        for block in audio.samples.chunks(BASE_BLOCK * ch) {
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for s in block {
                lo = lo.min(*s);
                hi = hi.max(*s);
            }
            base.push((lo, hi));
        }
        let mut levels = vec![base];
        while levels.last().unwrap().len() > 64 {
            let prev = levels.last().unwrap();
            let next = prev
                .chunks(2)
                .map(|c| (c.iter().map(|p| p.0).fold(f32::MAX, f32::min), c.iter().map(|p| p.1).fold(f32::MIN, f32::max)))
                .collect();
            levels.push(next);
        }
        Self { levels, frames: audio.frames() }
    }

    /// Min/max over the frame range `[start, end)`, using the coarsest level that still
    /// resolves `frames_per_pixel`.
    pub fn range(&self, start: f64, end: f64, frames_per_pixel: f64) -> Option<(f32, f32)> {
        if self.levels.is_empty() || end <= 0.0 || start >= self.frames as f64 {
            return None;
        }
        let mut level = 0;
        while level + 1 < self.levels.len() && ((BASE_BLOCK << (level + 1)) as f64) <= frames_per_pixel {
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
}
