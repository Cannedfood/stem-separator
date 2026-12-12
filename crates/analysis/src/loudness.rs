//! Integrated loudness after ITU-R BS.1770 / EBU R 128 (K-weighting, gated), and sample peak.

use stem_audio::AudioBuffer;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// Integrated loudness in LUFS; `None` if the whole file is below the absolute gate (silence).
    pub integrated_lufs: Option<f64>,
    /// Highest absolute sample value in dBFS (not a true-peak measurement).
    pub peak_db: f64,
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

#[profiling::function]
pub fn measure(audio: &AudioBuffer) -> Loudness {
    let ch = audio.channels.max(1);
    let frames = audio.frames();
    let peak = audio.samples.iter().fold(0f32, |m, x| m.max(x.abs()));
    let peak_db = 20.0 * (peak.max(1e-9) as f64).log10();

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
            peak_db,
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
        peak_db,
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
            assert!((l.peak_db + 23.0).abs() < 0.05);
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

    #[test]
    fn silence_has_no_loudness() {
        let a = AudioBuffer::new(44100, 2, vec![0.0; 44100 * 4]);
        assert_eq!(measure(&a).integrated_lufs, None);
    }
}
