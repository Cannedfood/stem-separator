//! Offline band-limited resampling (Kaiser-windowed sinc, polyphase table).

use crate::AudioBuffer;

const HALF_TAPS: usize = 32;
const PHASES: usize = 512;

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut k = 1.0;
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

/// A fixed-ratio resampler that can render any range of its output, so a file can be
/// resampled while it is still being decoded.
pub struct Resampler {
    ratio: f64,
    table: Vec<f32>,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let ratio = out_rate as f64 / in_rate as f64;
        // Low-pass at the lower of the two Nyquist frequencies (slightly below, for the transition band).
        let cutoff = ratio.min(1.0) * 0.96;
        let beta = 9.0;
        let i0_beta = bessel_i0(beta);
        let taps = HALF_TAPS * 2;
        // table[phase][tap]; phase = fractional position in 1/PHASES steps (PHASES + 1 rows for interpolation).
        let mut table = vec![0f32; (PHASES + 2) * taps];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            for t in 0..taps {
                // distance from the tap's input sample to the output position
                let d = (t as f64 - (HALF_TAPS as f64 - 1.0)) - frac;
                let x = d * cutoff;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let w = d / HALF_TAPS as f64;
                let win = if w.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(beta * (1.0 - w * w).sqrt()) / i0_beta
                };
                table[p * taps + t] = (sinc * win * cutoff) as f32;
            }
        }
        Self { ratio, table }
    }

    /// Output length for an input of `in_frames`.
    pub fn out_frames(&self, in_frames: usize) -> usize {
        (in_frames as f64 * self.ratio).round() as usize
    }

    /// The input frames `(first, end)` that the output frames `[start, start + len)` are
    /// made of.
    pub fn input_range(&self, start: usize, len: usize) -> (usize, usize) {
        let step = 1.0 / self.ratio;
        let first = (start as f64 * step).floor() as usize;
        let last = ((start + len.max(1) - 1) as f64 * step).floor() as usize;
        (first.saturating_sub(HALF_TAPS - 1), last + HALF_TAPS + 1)
    }

    /// Renders output frames `[start, start + out.len() / ch)` from `input` (interleaved, `ch`
    /// channels). Input beyond the end of the slice counts as silence.
    pub fn render(&self, input: &[f32], ch: usize, start: usize, out: &mut [f32]) {
        self.render_at(input, 0, ch, start, out);
    }

    /// `render` from a part of the input: `input` begins at input frame `offset`. Input
    /// outside the slice counts as silence, so the slice must hold `input_range` of what
    /// is rendered, as far as the file goes.
    pub fn render_at(
        &self,
        input: &[f32],
        offset: usize,
        ch: usize,
        start: usize,
        out: &mut [f32],
    ) {
        let taps = HALF_TAPS * 2;
        let in_frames = input.len() / ch;
        let step = 1.0 / self.ratio;
        out.fill(0.0);
        for (i, frame) in out.chunks_exact_mut(ch).enumerate() {
            let pos = (start + i) as f64 * step;
            let base = pos.floor();
            let pf = (pos - base) * PHASES as f64;
            let p0 = pf as usize;
            let a = (pf - p0 as f64) as f32;
            let row0 = &self.table[p0 * taps..(p0 + 1) * taps];
            let row1 = &self.table[(p0 + 1) * taps..(p0 + 2) * taps];
            let first = base as isize - (HALF_TAPS as isize - 1) - offset as isize;
            for t in 0..taps {
                let idx = first + t as isize;
                if idx < 0 || idx as usize >= in_frames {
                    continue;
                }
                let c = row0[t] + (row1[t] - row0[t]) * a;
                let src = idx as usize * ch;
                for k in 0..ch {
                    frame[k] += input[src + k] * c;
                }
            }
        }
    }
}

/// Resamples to `target_rate`. Returns the input unchanged if the rate already matches.
#[profiling::function]
pub fn resample(input: AudioBuffer, target_rate: u32) -> AudioBuffer {
    if input.sample_rate == target_rate || input.samples.is_empty() {
        return input;
    }
    let ch = input.channels;
    let resampler = Resampler::new(input.sample_rate, target_rate);
    let mut out = vec![0f32; resampler.out_frames(input.frames()) * ch];
    resampler.render(&input.samples, ch, 0, &mut out);
    AudioBuffer::new(target_rate, ch, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_survives_resampling() {
        let sr = 48000u32;
        let f = 1000.0f64;
        let samples: Vec<f32> = (0..sr)
            .map(|n| (2.0 * std::f64::consts::PI * f * n as f64 / sr as f64).sin() as f32)
            .collect();
        let out = resample(AudioBuffer::new(sr, 1, samples), 44100);
        assert_eq!(out.frames(), 44100);
        let mut max_err = 0f32;
        for (n, sample) in out.samples.iter().enumerate().take(43000).skip(1000) {
            let expect = (2.0 * std::f64::consts::PI * f * n as f64 / 44100.0).sin() as f32;
            max_err = max_err.max((sample - expect).abs());
        }
        assert!(max_err < 1e-3, "max err {max_err}");
    }

    /// Rendering any part from just the input it needs, as the loader does, gives exactly
    /// the one-shot result.
    #[test]
    fn rendering_in_pieces_matches_one_shot() {
        let input: Vec<f32> = (0..20_000)
            .map(|n| ((n * 37 % 211) as f32 / 211.0) - 0.5)
            .collect();
        let in_frames = input.len() / 2;
        for rate in [48000, 22050] {
            let whole = resample(AudioBuffer::new(44100, 2, input.clone()), rate);
            let r = Resampler::new(44100, rate);
            let total = r.out_frames(in_frames);
            let mut pieces = vec![0f32; total * 2];
            // Back to front, in pieces of uneven length.
            let mut end = total;
            let mut len = 700;
            while end > 0 {
                let start = end.saturating_sub(len);
                let (first, last) = r.input_range(start, end - start);
                let last = last.min(in_frames);
                r.render_at(
                    &input[first * 2..last * 2],
                    first,
                    2,
                    start,
                    &mut pieces[start * 2..end * 2],
                );
                end = start;
                len += 333;
            }
            assert_eq!(pieces, whole.samples);
        }
    }
}
