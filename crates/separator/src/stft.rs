//! STFT / iSTFT exactly as Demucs' `HTDemucs._spec` / `_ispec` compute them
//! (torch.stft with a periodic Hann window, `normalized=True`, `center=True`, reflect padding,
//! plus Demucs' own re-padding so that `frames == ceil(len / hop)`).

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

pub struct Stft {
    nfft: usize,
    hop: usize,
    window: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

fn reflect(i: isize, len: usize) -> usize {
    // Reflect without repeating the edge sample, as torch's 'reflect' mode does.
    let n = len as isize;
    if n == 1 {
        return 0;
    }
    let period = 2 * (n - 1);
    let mut i = i.rem_euclid(period);
    if i >= n {
        i = period - i;
    }
    i as usize
}

impl Stft {
    pub fn new(nfft: usize, hop: usize) -> Self {
        assert_eq!(hop * 4, nfft);
        let mut planner = RealFftPlanner::<f32>::new();
        let window = (0..nfft)
            .map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / nfft as f32).cos())
            .collect();
        Self {
            nfft,
            hop,
            window,
            fwd: planner.plan_fft_forward(nfft),
            inv: planner.plan_fft_inverse(nfft),
        }
    }

    /// Number of frequency bins kept (the Nyquist bin is dropped).
    pub fn bins(&self) -> usize {
        self.nfft / 2
    }

    pub fn frames_for(&self, len: usize) -> usize {
        len.div_ceil(self.hop)
    }

    /// Forward transform of one channel. Writes `bins * frames` values into `re` / `im`,
    /// laid out `[bin][frame]` (row-major, frequency first).
    #[profiling::function]
    pub fn forward(&self, x: &[f32], re: &mut [f32], im: &mut [f32]) {
        let (nfft, hop) = (self.nfft, self.hop);
        let frames = self.frames_for(x.len());
        let bins = self.bins();
        assert_eq!(re.len(), bins * frames);
        assert_eq!(im.len(), bins * frames);

        // Demucs pads by `pad` on the left and up to a hop multiple (+ pad) on the right (reflect),
        // then torch.stft pads by nfft/2 on both sides (reflect of the already padded signal).
        let pad = hop / 2 * 3;
        let padded_len = pad + frames * hop + pad;
        let demucs_padded = |i: isize| -> f32 {
            // index into the demucs-padded signal -> original sample
            x[reflect(i - pad as isize, x.len())]
        };
        let sample = |i: isize| -> f32 {
            // index into the torch-padded signal
            let j = reflect(i - (nfft / 2) as isize, padded_len);
            demucs_padded(j as isize)
        };

        let scale = 1.0 / (nfft as f32).sqrt();
        let mut buf = self.fwd.make_input_vec();
        let mut spec = self.fwd.make_output_vec();
        let mut scratch = self.fwd.make_scratch_vec();
        for t in 0..frames {
            // Demucs drops the first two and trailing frames of the torch output.
            let start = ((t + 2) * hop) as isize;
            for n in 0..nfft {
                buf[n] = sample(start + n as isize) * self.window[n];
            }
            self.fwd
                .process_with_scratch(&mut buf, &mut spec, &mut scratch)
                .unwrap();
            for f in 0..bins {
                re[f * frames + t] = spec[f].re * scale;
                im[f * frames + t] = spec[f].im * scale;
            }
        }
    }

    /// Inverse transform of one channel, `re`/`im` laid out `[bin][frame]`. Adds the result
    /// into `out` (length = signal length) multiplied by `gain`.
    #[profiling::function]
    pub fn inverse_add(&self, re: &[f32], im: &[f32], out: &mut [f32], gain: f32) {
        let (nfft, hop) = (self.nfft, self.hop);
        let bins = self.bins();
        let frames = re.len() / bins;
        let pad = hop / 2 * 3;
        // Sample `t` of the output sits at index `t + offset` of the overlap-add buffer.
        let offset = pad + nfft / 2 - 2 * hop;
        // The squared Hann window overlap-adds to a constant 1.5 at hop = nfft / 4, and every
        // output sample is covered by four frames (two of them may be the zero padding frames).
        let norm = gain / (1.5 * (nfft as f32).sqrt());

        let mut spec: Vec<Complex32> = self.inv.make_input_vec();
        let mut buf = self.inv.make_output_vec();
        let mut scratch = self.inv.make_scratch_vec();
        for t in 0..frames {
            for f in 0..bins {
                spec[f] = Complex32::new(re[f * frames + t], im[f * frames + t]);
            }
            spec[0].im = 0.0;
            spec[bins] = Complex32::new(0.0, 0.0);
            self.inv
                .process_with_scratch(&mut spec, &mut buf, &mut scratch)
                .unwrap();
            let start = (t * hop) as isize - offset as isize;
            for n in 0..nfft {
                let idx = start + n as isize;
                if idx >= 0 && (idx as usize) < out.len() {
                    out[idx as usize] += buf[n] * self.window[n] * norm;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_reconstructs_signal() {
        let stft = Stft::new(4096, 1024);
        let len = 1024 * 40;
        let x: Vec<f32> = (0..len)
            .map(|n| ((n as f32) * 0.01).sin() * 0.5 + ((n as f32) * 0.37).cos() * 0.2)
            .collect();
        let frames = stft.frames_for(len);
        let mut re = vec![0.0; stft.bins() * frames];
        let mut im = vec![0.0; stft.bins() * frames];
        stft.forward(&x, &mut re, &mut im);
        let mut y = vec![0.0; len];
        stft.inverse_add(&re, &im, &mut y, 1.0);
        // The edges are not reconstructed (Demucs drops the outermost frames), and the Nyquist
        // bin is dropped, so compare the interior with a tolerance.
        let err = x[4096..len - 4096]
            .iter()
            .zip(&y[4096..len - 4096])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1e-2, "max err {err}");
    }
}
