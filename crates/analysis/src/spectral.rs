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

/// A spectrogram on a pitch axis, in decibels, laid out `[frame][band]` with the lowest band
/// first: band `j` is centred on MIDI pitch `low + j / per_semitone`. Frame `t` is centred on
/// `t * hop_s`.
///
/// Every semitone gets the same share of the picture, as on a piano roll, so that notes can
/// be laid over it: an octave of bass takes as much room as an octave of cymbals.
pub struct PitchSpectrogram {
    pub low: f64,
    pub per_semitone: usize,
    pub bands: usize,
    pub frames: usize,
    pub hop_s: f64,
    pub db: Vec<f32>,
}

impl PitchSpectrogram {
    pub fn frame(&self, t: usize) -> &[f32] {
        &self.db[t * self.bands..(t + 1) * self.bands]
    }

    /// The loudest value, for scaling the picture.
    pub fn max_db(&self) -> f32 {
        self.db.iter().copied().fold(f32::MIN, f32::max)
    }
}

/// The spectrogram of `x` on a pitch axis (see [`PitchSpectrogram`]) from MIDI pitch `low` to
/// `high`, `per_semitone` bands to a semitone, a frame every `hop_s` seconds over a window
/// of about `window_s` seconds. A short window keeps drum hits apart in time; a long one
/// tells low notes apart in pitch: no window does both.
#[profiling::function]
pub fn pitch_spectrogram(
    x: &[f32],
    sample_rate: u32,
    hop_s: f64,
    window_s: f64,
    (low, high): (f64, f64),
    per_semitone: usize,
) -> PitchSpectrogram {
    let nfft = ((sample_rate as f64 * window_s) as usize)
        .next_power_of_two()
        .max(256);
    let hop = ((sample_rate as f64 * hop_s).round() as usize).max(1);
    let spec = spectrogram(x, sample_rate, nfft, hop);
    let step = 1.0 / per_semitone as f64;
    let nyquist = midi(sample_rate as f64 / 2.0);
    let bands = (((high.min(nyquist) - low) / step).floor() as usize + 1).max(1);
    // In bins: band j spans the centres of its neighbours and peaks at its own.
    let bin = |pitch: f64| 440.0 * 2f64.powf((pitch - 69.0) / 12.0) / spec.bin_hz;
    let filters: Vec<Vec<(usize, f32)>> = (0..bands)
        .map(|j| {
            let centre_pitch = low + j as f64 * step;
            let (left, centre, right) = (
                bin(centre_pitch - step),
                bin(centre_pitch),
                bin(centre_pitch + step),
            );
            let mut weights: Vec<(usize, f32)> = (left.ceil() as usize..=right.floor() as usize)
                .filter(|k| *k < spec.bins)
                .filter_map(|k| {
                    let f = k as f64;
                    let w = if f <= centre {
                        (f - left) / (centre - left)
                    } else {
                        (right - f) / (right - centre)
                    };
                    (w > 0.0).then_some((k, w as f32))
                })
                .collect();
            // A band narrower than a bin (the low ones) takes the two bins around its
            // centre instead, so that it is not left empty.
            if weights.is_empty() {
                let k = (centre.floor() as usize).min(spec.bins - 2);
                let frac = (centre - k as f64).clamp(0.0, 1.0) as f32;
                weights = vec![(k, 1.0 - frac), (k + 1, frac)];
            }
            weights
        })
        .collect();
    let mut db = Vec::with_capacity(spec.frames * bands);
    for t in 0..spec.frames {
        let frame = spec.frame(t);
        for weights in &filters {
            let (sum, total) = weights.iter().fold((0f32, 0f32), |(s, w), (k, wk)| {
                (s + frame[*k] * frame[*k] * wk, w + wk)
            });
            db.push(power_to_db(sum / total.max(1e-9)));
        }
    }
    PitchSpectrogram {
        low,
        per_semitone,
        bands,
        frames: spec.frames,
        hop_s: spec.hop_s,
        db,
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
    fn a_tone_lights_up_the_band_of_its_pitch() {
        // A2, A4 and A6, each loudest in the band of its pitch, the low one included.
        for (pitch, window_s) in [(45.0, 0.093), (69.0, 0.023), (93.0, 0.023)] {
            let x = testing::tones(&[pitch], 1.0, 44100, 0.0);
            let spec = pitch_spectrogram(&x, 44100, 0.01, window_s, (24.0, 132.0), 2);
            let frame = spec.frame(spec.frames / 2);
            let loudest = (0..frame.len())
                .max_by(|a, b| frame[*a].total_cmp(&frame[*b]))
                .unwrap();
            let got = spec.low + loudest as f64 / spec.per_semitone as f64;
            assert!((got - pitch).abs() <= 0.5, "{pitch} came out as {got}");
            assert!((spec.frames as f64 * spec.hop_s - 1.0).abs() < 0.02);
            assert!(spec.db.iter().all(|v| v.is_finite()));
        }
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
