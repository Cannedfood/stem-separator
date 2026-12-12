//! Integrated loudness after ITU-R BS.1770 / EBU R 128 (K-weighting, gated), and true peak
//! (annex 2 of the same recommendation).

use stem_audio::AudioBuffer;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// Integrated loudness in LUFS; `None` if the whole file is below the absolute gate (silence).
    pub integrated_lufs: Option<f64>,
    /// True peak in dBTP: the highest absolute value of the signal between the samples as well
    /// as on them, over all channels (see [`true_peak`]).
    pub true_peak_db: f64,
}

struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting stages for an arbitrary sample rate (coefficients as derived in libebur128).
fn k_weighting(sample_rate: f64) -> [Biquad; 2] {
    let shelf = {
        let k = (std::f64::consts::PI * 1681.974450955533 / sample_rate).tan();
        let q = 0.7071752369554196;
        let vh = 10f64.powf(3.999843853973347 / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b: [
                (vh + vb * k / q + k * k) / a0,
                2.0 * (k * k - vh) / a0,
                (vh - vb * k / q + k * k) / a0,
            ],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            z: [0.0; 2],
        }
    };
    let highpass = {
        let k = (std::f64::consts::PI * 38.13547087602444 / sample_rate).tan();
        let q = 0.5003270373238773;
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b: [1.0, -2.0, 1.0],
            a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
            z: [0.0; 2],
        }
    };
    [shelf, highpass]
}

/// Input samples on each side of an interpolated value that the interpolation filter reads.
const TRUE_PEAK_HALF_TAPS: usize = 16;
/// Samples that are judged at once whether a higher peak can lie among them.
const TRUE_PEAK_BLOCK: usize = 256;

/// By how much the signal is oversampled to find its true peak: to 176.4 kHz or more, which is
/// four times at 44.1 and 48 kHz as ITU-R BS.1770 asks.
fn oversampling(sample_rate: u32) -> usize {
    match sample_rate {
        0..88_200 => 4,
        88_200..176_400 => 2,
        _ => 1,
    }
}

/// The interpolation filter, one set of `2 * TRUE_PEAK_HALF_TAPS` taps for each position
/// between two samples: a sinc under a Blackman window, flat up to about 0.4 of the sample
/// rate. Tap `j` of a set weighs the sample `j - (TRUE_PEAK_HALF_TAPS - 1)` after the one
/// before the interpolated position.
fn interpolation_taps(factor: usize) -> Vec<Vec<f32>> {
    use std::f64::consts::PI;
    let half = TRUE_PEAK_HALF_TAPS as f64;
    (1..factor)
        .map(|phase| {
            let offset = phase as f64 / factor as f64;
            let taps: Vec<f64> = (0..2 * TRUE_PEAK_HALF_TAPS)
                .map(|j| {
                    let t = j as f64 - (half - 1.0) - offset;
                    let window =
                        0.42 + 0.5 * (PI * t / half).cos() + 0.08 * (2.0 * PI * t / half).cos();
                    (PI * t).sin() / (PI * t) * window
                })
                .collect();
            // A constant signal stays what it is.
            let sum: f64 = taps.iter().sum();
            taps.iter().map(|t| (t / sum) as f32).collect()
        })
        .collect()
}

/// The true peak of the audio as a linear value (1.0 is full scale): the highest absolute
/// value the signal reaches on or between its samples, in any channel. Between the samples the
/// signal is estimated by oversampling as ITU-R BS.1770 annex 2 describes it, so the result is
/// never below the sample peak and can lie above 1.0.
///
/// Only the parts of the audio that can hold a higher peak than the highest found so far are
/// oversampled, which is what keeps this fast: most of a song is too quiet for that.
#[profiling::function]
pub fn true_peak(audio: &AudioBuffer) -> f32 {
    let mut peak = audio
        .samples
        .iter()
        .fold(0f32, |m, x| if x.is_finite() { m.max(x.abs()) } else { m });
    let factor = oversampling(audio.sample_rate);
    if factor == 1 || peak == 0.0 {
        return peak;
    }
    let taps = interpolation_taps(factor);
    // No interpolated value is further from zero than this times the highest sample it is
    // made from.
    let gain = taps
        .iter()
        .map(|t| t.iter().map(|x| x.abs()).sum::<f32>())
        .fold(1f32, f32::max);
    let half = TRUE_PEAK_HALF_TAPS;
    let ch = audio.channels.max(1);
    let frames = audio.samples.len() / ch;
    // One channel with silence before and after it, so that every interpolated value has all
    // its samples.
    let mut x = vec![0f32; frames + 2 * half];
    for c in 0..ch {
        for (i, v) in x[half..half + frames].iter_mut().enumerate() {
            let s = audio.samples[i * ch + c];
            *v = if s.is_finite() { s } else { 0.0 };
        }
        // The value `phase / factor` after sample `i` is made from `x[i + 1..i + 1 + 2 * half]`.
        // The positions before the first sample are judged as well (`i` of -1 is `start` of 0).
        for start in (0..=frames).step_by(TRUE_PEAK_BLOCK) {
            let end = (start + TRUE_PEAK_BLOCK).min(frames + 1);
            let highest = x[start..end + 2 * half - 1]
                .iter()
                .fold(0f32, |m, v| m.max(v.abs()));
            if highest * gain <= peak {
                continue;
            }
            for i in start..end {
                let window = &x[i..i + 2 * half];
                for t in &taps {
                    let v: f32 = window.iter().zip(t).map(|(a, b)| a * b).sum();
                    peak = peak.max(v.abs());
                }
            }
        }
    }
    peak
}

#[profiling::function]
pub fn measure(audio: &AudioBuffer) -> Loudness {
    let ch = audio.channels.max(1);
    let frames = audio.frames();
    let true_peak_db = 20.0 * (true_peak(audio).max(1e-9) as f64).log10();

    // Mean square per 100 ms step, summed over channels (front channels weigh 1.0).
    let step = (audio.sample_rate as usize / 10).max(1);
    let n_steps = frames / step;
    let mut step_power = vec![0f64; n_steps];
    for c in 0..ch.min(2) {
        let mut filters = k_weighting(audio.sample_rate as f64);
        for (s, power) in step_power.iter_mut().enumerate() {
            let mut sum = 0f64;
            for i in s * step..(s + 1) * step {
                let mut x = audio.samples[i * ch + c] as f64;
                for f in filters.iter_mut() {
                    x = f.run(x);
                }
                sum += x * x;
            }
            *power += sum / step as f64;
        }
    }
    if ch == 1 {
        // A mono file plays from both speakers.
        step_power.iter_mut().for_each(|p| *p *= 2.0);
    }

    // 400 ms blocks with 75 % overlap.
    let blocks: Vec<f64> = step_power
        .windows(4)
        .map(|w| w.iter().sum::<f64>() / 4.0)
        .collect();
    let lufs = |power: f64| -0.691 + 10.0 * power.log10();
    let above_absolute: Vec<f64> = blocks
        .into_iter()
        .filter(|p| *p > 0.0 && lufs(*p) > -70.0)
        .collect();
    if above_absolute.is_empty() {
        return Loudness {
            integrated_lufs: None,
            true_peak_db,
        };
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let relative_gate = lufs(mean(&above_absolute)) - 10.0;
    let gated: Vec<f64> = above_absolute
        .into_iter()
        .filter(|p| lufs(*p) > relative_gate)
        .collect();
    let integrated_lufs = (!gated.is_empty()).then(|| lufs(mean(&gated)));
    Loudness {
        integrated_lufs,
        true_peak_db,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(
        sample_rate: u32,
        freq: f64,
        peak_db: f64,
        seconds: f64,
        channels: usize,
    ) -> AudioBuffer {
        let amp = 10f64.powf(peak_db / 20.0);
        let n = (seconds * sample_rate as f64) as usize;
        let mut samples = Vec::with_capacity(n * channels);
        for i in 0..n {
            let v = (amp
                * (2.0 * std::f64::consts::PI * freq * i as f64 / sample_rate as f64).sin())
                as f32;
            for _ in 0..channels {
                samples.push(v);
            }
        }
        AudioBuffer::new(sample_rate, channels, samples)
    }

    /// EBU Tech 3341, case 1: a stereo 1 kHz sine at −23 dBFS reads −23.0 LUFS.
    #[test]
    fn reference_tone_reads_minus_23() {
        for rate in [44100, 48000] {
            let l = measure(&sine(rate, 1000.0, -23.0, 20.0, 2));
            let lufs = l.integrated_lufs.unwrap();
            assert!((lufs + 23.0).abs() < 0.1, "{rate} Hz: {lufs}");
            assert!((l.true_peak_db + 23.0).abs() < 0.05);
        }
    }

    /// Quiet passages are gated out: loud part at −23, a long part 20 dB below it.
    #[test]
    fn relative_gate_ignores_quiet_parts() {
        let mut a = sine(48000, 1000.0, -23.0, 10.0, 2);
        a.samples
            .extend(sine(48000, 1000.0, -43.0, 30.0, 2).samples);
        let lufs = measure(&a).integrated_lufs.unwrap();
        assert!((lufs + 23.0).abs() < 0.2, "{lufs}");
    }

    /// A sine at a quarter of the sample rate with the given phase at the first sample.
    fn quarter_rate_sine(
        sample_rate: u32,
        phase: f64,
        frames: usize,
        channels: usize,
    ) -> AudioBuffer {
        let mut samples = Vec::new();
        for i in 0..frames {
            // Faded in and out: a sine that starts at once overshoots between its first samples.
            let fade = (i.min(frames - 1 - i) as f64 / 200.0).min(1.0);
            let v = (fade * (std::f64::consts::FRAC_PI_2 * i as f64 + phase).sin()) as f32;
            samples.extend(std::iter::repeat_n(v, channels));
        }
        AudioBuffer::new(sample_rate, channels, samples)
    }

    fn db(linear: f32) -> f64 {
        20.0 * (linear as f64).log10()
    }

    fn sample_peak(audio: &AudioBuffer) -> f32 {
        audio.samples.iter().fold(0f32, |m, x| m.max(x.abs()))
    }

    /// The textbook case: every sample of this full-scale sine is 3 dB below its crest.
    #[test]
    fn true_peak_between_the_samples() {
        for rate in [44100, 48000] {
            let a = quarter_rate_sine(rate, std::f64::consts::FRAC_PI_4, 4000, 2);
            assert!((db(sample_peak(&a)) + 3.01).abs() < 0.01);
            let tp = db(true_peak(&a));
            assert!(tp.abs() < 0.05, "{rate} Hz: {tp}");
            assert!((measure(&a).true_peak_db - tp).abs() < 1e-9);
        }
    }

    /// The same sine with its crests on the samples reads the same either way.
    #[test]
    fn true_peak_on_the_samples() {
        let a = quarter_rate_sine(44100, 0.0, 4000, 2);
        assert!(db(sample_peak(&a)).abs() < 1e-6);
        assert!(db(true_peak(&a)).abs() < 0.01, "{}", db(true_peak(&a)));
    }

    /// The loudest channel counts, wherever in the song its peak is.
    #[test]
    fn true_peak_of_the_loudest_channel() {
        let mut a = sine(48000, 440.0, -20.0, 2.0, 2);
        let loud = quarter_rate_sine(48000, std::f64::consts::FRAC_PI_4, 4000, 1);
        let at = 70_001;
        for (i, v) in loud.samples.iter().enumerate() {
            a.samples[(at + i) * 2 + 1] = *v * 0.5;
        }
        let tp = db(true_peak(&a));
        assert!((tp + 6.02).abs() < 0.05, "{tp}");
    }

    /// Skipping the quiet parts changes nothing: the result is that of oversampling it all.
    #[test]
    fn true_peak_skips_only_what_cannot_matter() {
        let mut state = 1u32;
        let samples: Vec<f32> = (0..20_000)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                noise * (0.2 + 0.8 * (i as f32 / 3000.0).sin().abs())
            })
            .collect();
        let a = AudioBuffer::new(44100, 2, samples);
        let taps = interpolation_taps(4);
        let mut all = sample_peak(&a);
        for c in 0..2 {
            let x: Vec<f32> = a.samples.iter().skip(c).step_by(2).copied().collect();
            let at = |i: isize| {
                if i < 0 || i as usize >= x.len() {
                    0.0
                } else {
                    x[i as usize]
                }
            };
            for i in -1..x.len() as isize {
                for t in &taps {
                    let v: f32 = (0..t.len())
                        .map(|j| at(i + j as isize - (TRUE_PEAK_HALF_TAPS as isize - 1)) * t[j])
                        .sum();
                    all = all.max(v.abs());
                }
            }
        }
        assert!(all > sample_peak(&a));
        assert!(
            (true_peak(&a) - all).abs() < 1e-6,
            "{} {all}",
            true_peak(&a)
        );
    }

    #[test]
    fn true_peak_of_silence_and_short_inputs() {
        assert_eq!(true_peak(&AudioBuffer::new(44100, 2, vec![])), 0.0);
        assert_eq!(true_peak(&AudioBuffer::new(44100, 2, vec![0.0; 1000])), 0.0);
        let empty = measure(&AudioBuffer::new(44100, 2, vec![]));
        assert!((empty.true_peak_db + 180.0).abs() < 1e-3);
        assert_eq!(empty.integrated_lufs, None);
        for frames in 1..40 {
            for channels in 1..=2 {
                let a = AudioBuffer::new(48000, channels, vec![0.5; frames * channels]);
                let tp = true_peak(&a);
                assert!((0.5..0.75).contains(&tp), "{frames} frames: {tp}");
            }
        }
        // High sample rates are oversampled less, or not at all.
        let a = quarter_rate_sine(96000, std::f64::consts::FRAC_PI_4, 4000, 1);
        assert!(db(true_peak(&a)).abs() < 0.05);
        let a = quarter_rate_sine(192000, std::f64::consts::FRAC_PI_4, 4000, 1);
        assert_eq!(true_peak(&a), sample_peak(&a));
        // Samples that are no numbers are left out.
        let a = AudioBuffer::new(44100, 1, vec![0.25, f32::NAN, f32::INFINITY, -0.25]);
        assert!(true_peak(&a).is_finite());
    }

    /// Not a check: says how long a four-minute song takes (`--ignored --nocapture`).
    #[test]
    #[ignore]
    fn true_peak_timing() {
        let mut a = sine(44100, 220.0, -6.0, 240.0, 2);
        for (i, v) in a.samples.iter_mut().enumerate() {
            *v *= 0.3 + 0.7 * (i as f32 / 500_000.0).sin().abs();
        }
        let t = std::time::Instant::now();
        let tp = true_peak(&a);
        println!("true peak {:.2} dBTP in {:?}", db(tp), t.elapsed());
        let t = std::time::Instant::now();
        measure(&a);
        println!("loudness and true peak in {:?}", t.elapsed());
    }

    #[test]
    fn silence_has_no_loudness() {
        let a = AudioBuffer::new(44100, 2, vec![0.0; 44100 * 4]);
        assert_eq!(measure(&a).integrated_lufs, None);
    }
}
