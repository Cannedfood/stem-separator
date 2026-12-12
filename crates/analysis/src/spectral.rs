//! Shared signal helpers: mono mixdown, level envelopes, magnitude spectrograms and chroma.

use realfft::RealFftPlanner;
use stem_audio::AudioBuffer;

/// Averages all channels into one.
pub fn mono(audio: &AudioBuffer) -> Vec<f32> {
    let ch = audio.channels.max(1);
    if ch == 1 {
        return audio.samples.clone();
    }
    audio
        .samples
        .chunks_exact(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect()
}

/// Mean power per window of `hop` samples (non-overlapping).
pub fn power_envelope(x: &[f32], hop: usize) -> Vec<f32> {
    x.chunks(hop.max(1))
        .map(|c| c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32)
        .collect()
}

pub fn power_to_db(p: f32) -> f32 {
    10.0 * p.max(1e-12).log10()
}

/// Magnitude spectrogram, laid out `[frame][bin]`. Frame `t` is centred on sample `t * hop`.
pub struct Spectrogram {
    pub bins: usize,
    pub frames: usize,
    pub hop_s: f64,
    pub bin_hz: f64,
    pub mag: Vec<f32>,
}

impl Spectrogram {
    pub fn frame(&self, t: usize) -> &[f32] {
        &self.mag[t * self.bins..(t + 1) * self.bins]
    }
}

/// Hann-windowed STFT magnitudes; the signal is zero-padded at both ends.
#[profiling::function]
pub fn spectrogram(x: &[f32], sample_rate: u32, nfft: usize, hop: usize) -> Spectrogram {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(nfft);
    let window: Vec<f32> = (0..nfft)
        .map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / nfft as f32).cos())
        .collect();
    let bins = nfft / 2 + 1;
    let frames = x.len() / hop + 1;
    let mut mag = vec![0f32; frames * bins];
    let mut buf = fft.make_input_vec();
    let mut out = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let scale = 2.0 / nfft as f32;
    for t in 0..frames {
        let start = (t * hop) as isize - (nfft / 2) as isize;
        for n in 0..nfft {
            let i = start + n as isize;
            buf[n] = if i >= 0 && (i as usize) < x.len() {
                x[i as usize] * window[n]
            } else {
                0.0
            };
        }
        fft.process_with_scratch(&mut buf, &mut out, &mut scratch)
            .unwrap();
        for (m, c) in mag[t * bins..(t + 1) * bins].iter_mut().zip(&out) {
            *m = c.norm() * scale;
        }
    }
    Spectrogram {
        bins,
        frames,
        hop_s: hop as f64 / sample_rate as f64,
        bin_hz: sample_rate as f64 / nfft as f64,
        mag,
    }
}

/// Spectral peaks of one frame within `[fmin, fmax]`: `(frequency in Hz, magnitude)`, with the
/// frequency refined by parabolic interpolation.
fn peaks(spec: &Spectrogram, t: usize, fmin: f64, fmax: f64, out: &mut Vec<(f64, f32)>) {
    out.clear();
    let frame = spec.frame(t);
    let lo = ((fmin / spec.bin_hz).ceil() as usize).max(1);
    let hi = ((fmax / spec.bin_hz).floor() as usize).min(spec.bins - 2);
    if lo >= hi {
        return;
    }
    let max = frame[lo..=hi].iter().copied().fold(0.0, f32::max);
    if max <= 1e-6 {
        return;
    }
    for k in lo..=hi {
        let (a, b, c) = (frame[k - 1], frame[k], frame[k + 1]);
        if b > a && b >= c && b > max * 0.05 {
            let denom = a - 2.0 * b + c;
            let shift = if denom.abs() > 1e-12 {
                (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            out.push(((k as f64 + shift as f64) * spec.bin_hz, b));
        }
    }
}

fn midi(freq: f64) -> f64 {
    69.0 + 12.0 * (freq / 440.0).log2()
}

/// How far the music is tuned away from A = 440 Hz, in cents (−50 … +50).
#[profiling::function]
pub fn estimate_tuning(spec: &Spectrogram, fmin: f64, fmax: f64) -> f64 {
    let (mut re, mut im) = (0f64, 0f64);
    let mut found = Vec::new();
    for t in 0..spec.frames {
        peaks(spec, t, fmin, fmax, &mut found);
        for &(f, m) in &found {
            let p = midi(f);
            let angle = 2.0 * std::f64::consts::PI * (p - p.round());
            re += angle.cos() * m as f64;
            im += angle.sin() * m as f64;
        }
    }
    if re == 0.0 && im == 0.0 {
        return 0.0;
    }
    im.atan2(re) / (2.0 * std::f64::consts::PI) * 100.0
}

/// Energy per pitch class (C = 0) over time.
pub struct Chroma {
    pub hop_s: f64,
    pub frames: Vec<[f32; 12]>,
}

impl Chroma {
    /// Sum of the frames whose centre lies in `[start_s, end_s)`.
    pub fn sum(&self, start_s: f64, end_s: f64) -> [f32; 12] {
        let a = ((start_s / self.hop_s).ceil().max(0.0) as usize).min(self.frames.len());
        let b = ((end_s / self.hop_s).ceil().max(0.0) as usize).min(self.frames.len());
        let mut out = [0f32; 12];
        for f in &self.frames[a..b.max(a)] {
            for (o, v) in out.iter_mut().zip(f) {
                *o += v;
            }
        }
        out
    }
}

/// Chroma from spectral peaks between `fmin` and `fmax`, corrected by `tuning_cents`.
#[profiling::function]
pub fn chroma(spec: &Spectrogram, fmin: f64, fmax: f64, tuning_cents: f64) -> Chroma {
    let mut frames = Vec::with_capacity(spec.frames);
    let mut found = Vec::new();
    for t in 0..spec.frames {
        peaks(spec, t, fmin, fmax, &mut found);
        let mut c = [0f32; 12];
        for &(f, m) in &found {
            let p = midi(f) - tuning_cents / 100.0;
            let nearest = p.round();
            let w = (std::f64::consts::PI * (p - nearest)).cos().powi(2) as f32;
            c[(nearest as i64).rem_euclid(12) as usize] += m * w;
        }
        frames.push(c);
    }
    Chroma {
        hop_s: spec.hop_s,
        frames,
    }
}

pub fn l2_normalize(v: &mut [f32]) -> f32 {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-9 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
    norm
}

#[cfg(test)]
pub(crate) mod testing {
    /// Sum of sines with three harmonics each, at MIDI note numbers `notes`.
    pub fn tones(notes: &[f64], seconds: f64, sample_rate: u32, detune_cents: f64) -> Vec<f32> {
        let n = (seconds * sample_rate as f64) as usize;
        let mut out = vec![0f32; n];
        for &note in notes {
            let f0 = 440.0 * 2f64.powf((note - 69.0 + detune_cents / 100.0) / 12.0);
            for (h, amp) in [(1.0, 0.25), (2.0, 0.12), (3.0, 0.06)] {
                let w = 2.0 * std::f64::consts::PI * f0 * h / sample_rate as f64;
                for (i, o) in out.iter_mut().enumerate() {
                    *o += ((w * i as f64).sin() * amp) as f32;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chroma_finds_the_notes_of_a_chord() {
        let x = testing::tones(&[60.0, 64.0, 67.0], 2.0, 22050, 0.0); // C major
        let spec = spectrogram(&x, 22050, 4096, 1024);
        let c = chroma(&spec, 100.0, 2000.0, 0.0).sum(0.5, 1.5);
        let mut order: Vec<usize> = (0..12).collect();
        order.sort_by(|a, b| c[*b].total_cmp(&c[*a]));
        let mut top = order[..3].to_vec();
        top.sort();
        assert_eq!(top, [0, 4, 7]);
    }

    #[test]
    fn tuning_offset_is_measured() {
        for cents in [-30.0, 0.0, 20.0] {
            let x = testing::tones(&[57.0, 64.0], 2.0, 22050, cents);
            let spec = spectrogram(&x, 22050, 4096, 1024);
            let got = estimate_tuning(&spec, 100.0, 2000.0);
            assert!((got - cents).abs() < 6.0, "expected {cents}, got {got}");
        }
    }
}
