/// Interleaved 32-bit float audio.
#[derive(Clone, Debug, Default)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: usize,
    /// Interleaved samples, `frames * channels` long.
    pub samples: Vec<f32>,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, channels: usize, samples: Vec<f32>) -> Self {
        debug_assert!(channels > 0 && samples.len().is_multiple_of(channels));
        Self {
            sample_rate,
            channels,
            samples,
        }
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Converts to stereo: mono is duplicated, extra channels are dropped.
    pub fn into_stereo(self) -> Self {
        match self.channels {
            2 => self,
            1 => {
                let mut out = Vec::with_capacity(self.samples.len() * 2);
                for s in &self.samples {
                    out.push(*s);
                    out.push(*s);
                }
                Self::new(self.sample_rate, 2, out)
            }
            n => {
                let mut out = Vec::with_capacity(self.frames() * 2);
                for f in self.samples.chunks_exact(n) {
                    out.push(f[0]);
                    out.push(f[1]);
                }
                Self::new(self.sample_rate, 2, out)
            }
        }
    }
}
