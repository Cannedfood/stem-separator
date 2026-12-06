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

/// Resamples to `target_rate`. Returns the input unchanged if the rate already matches.
pub fn resample(input: AudioBuffer, target_rate: u32) -> AudioBuffer {
    if input.sample_rate == target_rate || input.samples.is_empty() {
        return input;
    }
    let ch = input.channels;
    let in_frames = input.frames();
    let ratio = target_rate as f64 / input.sample_rate as f64;
    let out_frames = (in_frames as f64 * ratio).round() as usize;
    // Low-pass at the lower of the two Nyquist frequencies (slightly below, for the transition band).
    let cutoff = ratio.min(1.0) * 0.96;
    let beta = 9.0;
    let i0_beta = bessel_i0(beta);
    let taps = HALF_TAPS * 2;

    // table[phase][tap]; phase = fractional position in 1/PHASES steps (PHASES + 1 rows for interpolation).
    let mut table = vec![0f32; (PHASES + 1) * taps];
    for p in 0..=PHASES {
        let frac = p as f64 / PHASES as f64;
        for t in 0..taps {
            // distance from the tap's input sample to the output position
            let d = (t as f64 - (HALF_TAPS as f64 - 1.0)) - frac;
            let x = d * cutoff;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            let w = d / HALF_TAPS as f64;
            let win = if w.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - w * w).sqrt()) / i0_beta };
            table[p * taps + t] = (sinc * win * cutoff) as f32;
        }
    }

    let mut out = vec![0f32; out_frames * ch];
    let step = 1.0 / ratio;
    for n in 0..out_frames {
        let pos = n as f64 * step;
        let base = pos.floor();
        let frac = pos - base;
        let pf = frac * PHASES as f64;
        let p0 = pf as usize;
        let a = (pf - p0 as f64) as f32;
        let row0 = &table[p0 * taps..(p0 + 1) * taps];
        let row1 = &table[(p0 + 1) * taps..(p0 + 2) * taps];
        let first = base as isize - (HALF_TAPS as isize - 1);
        for t in 0..taps {
            let idx = first + t as isize;
            if idx < 0 || idx as usize >= in_frames {
                continue;
            }
            let c = row0[t] + (row1[t] - row0[t]) * a;
            let src = idx as usize * ch;
            for k in 0..ch {
                out[n * ch + k] += input.samples[src + k] * c;
            }
        }
    }
    AudioBuffer::new(target_rate, ch, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_survives_resampling() {
        let sr = 48000u32;
        let f = 1000.0f64;
        let samples: Vec<f32> =
            (0..sr).map(|n| (2.0 * std::f64::consts::PI * f * n as f64 / sr as f64).sin() as f32).collect();
        let out = resample(AudioBuffer::new(sr, 1, samples), 44100);
        assert_eq!(out.frames(), 44100);
        let mut max_err = 0f32;
        for n in 1000..43000 {
            let expect = (2.0 * std::f64::consts::PI * f * n as f64 / 44100.0).sin() as f32;
            max_err = max_err.max((out.samples[n] - expect).abs());
        }
        assert!(max_err < 1e-3, "max err {max_err}");
    }
}
