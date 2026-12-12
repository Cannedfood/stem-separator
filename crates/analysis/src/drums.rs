//! Drum hits without a model: sudden rises of energy in the drum stem, told apart by where
//! in the spectrum they happen.
//!
//! A kick is a rise in the lows, a snare a rise in the low mids together with noise in the
//! upper mids, a hi-hat or cymbal a rise at the very top with no snare under it. This is a
//! rough sorting: toms land with the kick or the snare, and a hi-hat that falls on a snare is
//! not reported.

use stem_core::store::{DRUM_HAT, DRUM_KICK, DRUM_SNARE, Note};

use crate::spectral::{Spectrogram, spectrogram};

const NFFT: usize = 1024;
const HOP: usize = 256;
/// Hits of the same drum are at least this far apart.
const MIN_DISTANCE_S: f64 = 0.05;
/// How long a hit is drawn and exported.
const HIT_LENGTH_S: f64 = 0.05;
/// Two onsets within this time belong to the same stroke.
const SAME_STROKE_S: f64 = 0.03;

/// Positive change of the compressed magnitudes between `lo_hz` and `hi_hz`, per frame,
/// scaled so that a strong hit is about 1.
fn flux(spec: &Spectrogram, lo_hz: f64, hi_hz: f64) -> Vec<f32> {
    let lo = ((lo_hz / spec.bin_hz).round() as usize).clamp(1, spec.bins - 1);
    let hi = ((hi_hz / spec.bin_hz).round() as usize).clamp(lo + 1, spec.bins);
    let mut out = vec![0f32; spec.frames];
    for (t, rise) in out.iter_mut().enumerate().skip(1) {
        let (now, before) = (spec.frame(t), spec.frame(t - 1));
        *rise = (lo..hi)
            .map(|k| ((1.0 + 1000.0 * now[k]).ln() - (1.0 + 1000.0 * before[k]).ln()).max(0.0))
            .sum::<f32>();
    }
    let mut sorted = out.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let strong = sorted[(sorted.len() as f64 * 0.99) as usize].max(1e-6);
    // A band in which nothing ever happens must not be scaled up to look like hits.
    let quiet = strong < 0.02 * (hi - lo) as f32;
    out.iter_mut()
        .for_each(|v| *v = if quiet { 0.0 } else { *v / strong });
    out
}

/// Frames that stand out from their surroundings: `(frame, strength)`.
fn peaks(flux: &[f32], hop_s: f64) -> Vec<(usize, f32)> {
    let n = flux.len();
    let reach = (MIN_DISTANCE_S / hop_s).ceil() as usize;
    let around = (0.5 / hop_s) as usize;
    let mut out: Vec<(usize, f32)> = Vec::new();
    for t in 1..n {
        let v = flux[t];
        if v < 0.15 {
            continue;
        }
        let near = &flux[t.saturating_sub(reach)..(t + reach + 1).min(n)];
        if near.iter().any(|x| *x > v) {
            continue;
        }
        let wide = &flux[t.saturating_sub(around)..(t + around + 1).min(n)];
        let mean = wide.iter().sum::<f32>() / wide.len() as f32;
        if v < 2.5 * mean {
            continue;
        }
        if out.last().is_none_or(|(last, _)| t - last >= reach) {
            out.push((t, v));
        }
    }
    out
}

/// Strongest value of `flux` within `reach` frames of `t`.
fn near(flux: &[f32], t: usize, reach: usize) -> f32 {
    flux[t.saturating_sub(reach)..(t + reach + 1).min(flux.len())]
        .iter()
        .fold(0f32, |m, v| m.max(*v))
}

/// Energy between `lo_hz` and `hi_hz` in the few frames from `t` on.
fn energy(spec: &Spectrogram, t: usize, lo_hz: f64, hi_hz: f64) -> f32 {
    let lo = ((lo_hz / spec.bin_hz).round() as usize).clamp(1, spec.bins - 1);
    let hi = ((hi_hz / spec.bin_hz).round() as usize).clamp(lo + 1, spec.bins);
    (t..(t + 4).min(spec.frames))
        .map(|u| spec.frame(u)[lo..hi].iter().map(|m| m * m).sum::<f32>())
        .sum()
}

/// Kick, snare and hi-hat hits in the drum stem (mono). Notes carry the General MIDI drum
/// numbers and are ordered by time.
#[profiling::function]
pub fn detect_hits(samples: &[f32], sample_rate: u32, stem: &str) -> Vec<Note> {
    if samples.len() < NFFT * 4 {
        return Vec::new();
    }
    let spec = spectrogram(samples, sample_rate, NFFT, HOP);
    let hop_s = spec.hop_s;
    let reach = (SAME_STROKE_S / hop_s).ceil() as usize;
    let low = flux(&spec, 30.0, 130.0);
    let body = flux(&spec, 160.0, 600.0);
    let noise = flux(&spec, 2000.0, 7000.0);
    let top = flux(&spec, 7500.0, 11000.0);

    // Every stroke moves the whole spectrum a little. What tells a kick from a snare is
    // where the energy is: below the body of the snare, or in it.
    let low_heavy = |t: usize| energy(&spec, t, 30.0, 130.0) > energy(&spec, t, 160.0, 600.0);
    let mut hits: Vec<(usize, u8, f32)> = Vec::new();
    for (t, v) in peaks(&low, hop_s) {
        if low_heavy(t) {
            hits.push((t, DRUM_KICK, v));
        }
    }
    let mut snares: Vec<usize> = Vec::new();
    for (t, v) in peaks(&body, hop_s) {
        let rattle = near(&noise, t, reach);
        // A kick also moves the low mids; it is a snare only if the noise is there and the
        // lows do not outweigh the body.
        if rattle >= 0.3 && !low_heavy(t) {
            snares.push(t);
            hits.push((t, DRUM_SNARE, v.max(rattle)));
        }
    }
    for (t, v) in peaks(&top, hop_s) {
        if !snares.iter().any(|s| s.abs_diff(t) <= reach) {
            hits.push((t, DRUM_HAT, v));
        }
    }
    hits.sort_by_key(|h| (h.0, h.1));
    hits.into_iter()
        .map(|(t, pitch, strength)| Note {
            stem: stem.to_string(),
            start_s: t as f64 * hop_s,
            end_s: t as f64 * hop_s + HIT_LENGTH_S,
            pitch,
            velocity: (strength.clamp(0.0, 1.0) * 0.7 + 0.3) as f64,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 22050;

    fn noise(state: &mut u32) -> f32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*state >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    }

    /// One-pole filters, enough to shape test noise.
    fn band(x: &[f32], low_cut: f32, high_cut: f32) -> Vec<f32> {
        let a_hi = (-2.0 * std::f32::consts::PI * high_cut / RATE as f32).exp();
        let a_lo = (-2.0 * std::f32::consts::PI * low_cut / RATE as f32).exp();
        let (mut lp, mut hp_state) = (0f32, 0f32);
        x.iter()
            .map(|v| {
                lp = a_hi * lp + (1.0 - a_hi) * v;
                hp_state = a_lo * hp_state + (1.0 - a_lo) * lp;
                lp - hp_state
            })
            .collect()
    }

    fn add(out: &mut [f32], at_s: f64, sound: &[f32]) {
        let start = (at_s * RATE as f64) as usize;
        for (o, v) in out[start..].iter_mut().zip(sound) {
            *o += v;
        }
    }

    #[test]
    fn sorts_kick_snare_and_hat() {
        let mut state = 7u32;
        let len = (0.25 * RATE as f32) as usize;
        let t = |k: usize| k as f32 / RATE as f32;
        let kick: Vec<f32> = (0..len)
            .map(|k| 0.8 * (-18.0 * t(k)).exp() * (2.0 * std::f32::consts::PI * 60.0 * t(k)).sin())
            .collect();
        let raw: Vec<f32> = (0..len).map(|_| noise(&mut state)).collect();
        let rattle = band(&raw, 1500.0, 6000.0);
        let snare: Vec<f32> = (0..len)
            .map(|k| {
                (-25.0 * t(k)).exp()
                    * (0.5 * (2.0 * std::f32::consts::PI * 220.0 * t(k)).sin() + 1.2 * rattle[k])
            })
            .collect();
        let raw: Vec<f32> = (0..len).map(|_| noise(&mut state)).collect();
        let hiss = band(&raw, 8000.0, 11000.0);
        let hat: Vec<f32> = (0..len)
            .map(|k| 1.5 * (-60.0 * t(k)).exp() * hiss[k])
            .collect();

        let mut audio = vec![0f32; RATE as usize * 4];
        let (kicks, snares, hats) = ([0.5, 1.5, 2.5], [1.0, 2.0, 3.0], [0.75, 1.25, 1.75, 2.25]);
        kicks.iter().for_each(|s| add(&mut audio, *s, &kick));
        snares.iter().for_each(|s| add(&mut audio, *s, &snare));
        hats.iter().for_each(|s| add(&mut audio, *s, &hat));

        let hits = detect_hits(&audio, RATE, "drums");
        let times = |pitch: u8| -> Vec<f64> {
            hits.iter()
                .filter(|h| h.pitch == pitch)
                .map(|h| (h.start_s * 20.0).round() / 20.0)
                .collect()
        };
        assert_eq!(times(DRUM_KICK), kicks, "{hits:?}");
        assert_eq!(times(DRUM_SNARE), snares, "{hits:?}");
        assert_eq!(times(DRUM_HAT), hats, "{hits:?}");
    }

    #[test]
    fn silence_has_no_hits() {
        assert!(detect_hits(&vec![0.0; RATE as usize * 2], RATE, "drums").is_empty());
        assert!(detect_hits(&[0.0; 100], RATE, "drums").is_empty());
    }
}
