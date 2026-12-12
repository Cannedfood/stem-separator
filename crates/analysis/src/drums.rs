//! Drum hits: sudden rises of energy in the drum stem.
//!
//! Where a model has split the drums into the pieces of the kit
//! (`stem_separation::DrumSplit`), the hits of each piece are found in its own recording
//! ([`hits_from_pieces`]): kick, snare, toms, hi-hat (closed or open by how long it rings),
//! ride and crash. On recordings whose hits people wrote down this finds about four of
//! five hits and is right about nine times of ten; toms, rides, crashes and open hi-hats
//! are missed more often than kick, snare and closed hi-hat, and brushes and ghost notes
//! mostly (`examples/score.rs` measures it).
//!
//! Without the model ([`detect_hits`]) they are told apart by where in the spectrum they
//! happen, which is a good deal worse and knows no toms and no ride:
//!
//! A kick is a rise in the lows; a snare a rise in the mids that lasts a moment, together
//! with its body below; a hi-hat or cymbal a rise at the very top, told apart by how long
//! it rings (closed hi-hat, open hi-hat, crash). Drums hit together are each reported,
//! except a hi-hat on a snare. This is a rough sorting: toms land with the kick or the
//! snare, and a ride is a hi-hat.

use stem_core::store::{
    DRUM_CRASH, DRUM_HAT, DRUM_KICK, DRUM_OPEN_HAT, DRUM_RIDE, DRUM_SNARE, DRUM_TOM, Note,
};

use stem_audio::{AudioBuffer, resample};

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

/// How much louder a band is in the few frames after `t` than in those before it, in the
/// units of [`flux`] before scaling (summed over the bins from `lo_hz` to `hi_hz`).
fn lasting_rise(spec: &Spectrogram, t: usize, lo_hz: f64, hi_hz: f64) -> f32 {
    let lo = ((lo_hz / spec.bin_hz).round() as usize).clamp(1, spec.bins - 1);
    let hi = ((hi_hz / spec.bin_hz).round() as usize).clamp(lo + 1, spec.bins);
    let level = |from: usize, to: usize| -> f32 {
        let (from, to) = (from.min(spec.frames), to.min(spec.frames));
        if from >= to {
            return 0.0;
        }
        (from..to)
            .map(|u| {
                spec.frame(u)[lo..hi]
                    .iter()
                    .map(|m| (1.0 + 1000.0 * m).ln())
                    .sum::<f32>()
            })
            .sum::<f32>()
            / (to - from) as f32
    };
    (level(t + 2, t + 7) - level(t.saturating_sub(6), t.saturating_sub(1))) / (hi - lo) as f32
}

/// How long the band from `lo_hz` up stays loud after a hit at `t`: the time until its
/// energy has fallen to a fifth of what it was right after the hit, in seconds.
fn ring_s(spec: &Spectrogram, t: usize, lo_hz: f64, hi_hz: f64) -> f64 {
    let lo = ((lo_hz / spec.bin_hz).round() as usize).clamp(1, spec.bins - 1);
    let hi = ((hi_hz / spec.bin_hz).round() as usize).clamp(lo + 1, spec.bins);
    let at = |u: usize| -> f32 { spec.frame(u)[lo..hi].iter().map(|m| m * m).sum() };
    let start = (t + 1).min(spec.frames - 1);
    let peak = at(start).max(at(t));
    let longest = (1.5 / spec.hop_s) as usize;
    let mut u = start;
    while u + 1 < spec.frames && u - start < longest && at(u) > 0.2 * peak {
        u += 1;
    }
    (u - start) as f64 * spec.hop_s
}

/// A hit in the recording of one piece of a drum kit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Onset {
    pub time_s: f64,
    /// 0 to 1, against the strong hits of the recording.
    pub strength: f32,
    /// How long it rings above 3 kHz (see [`OPEN_HAT_S`]).
    pub ring_s: f64,
}

/// The hits in a recording of one piece of a drum kit alone (mono), as a model that splits
/// the drums makes them. What is left of the other pieces in such a recording is quiet:
/// a hit counts only if it reaches `floor` (as a sample value) within 50 ms.
#[profiling::function]
pub fn onsets(samples: &[f32], sample_rate: u32, floor: f32) -> Vec<Onset> {
    let spec = spectrogram(samples, sample_rate, NFFT, HOP);
    if spec.frames < 4 {
        return Vec::new();
    }
    let top_hz = sample_rate as f64 / 2.0;
    let reach = (0.05 * sample_rate as f64) as usize;
    peaks(&flux(&spec, 40.0, top_hz), spec.hop_s)
        .into_iter()
        .filter_map(|(t, v)| {
            let at = t * HOP;
            let from = at.saturating_sub(HOP).min(samples.len());
            let to = (at + reach).min(samples.len());
            let peak = samples[from..to].iter().fold(0f32, |m, x| m.max(x.abs()));
            (peak >= floor).then(|| Onset {
                time_s: t as f64 * spec.hop_s,
                strength: v.min(1.0),
                ring_s: ring_s(&spec, t, 3000.0, top_hz),
            })
        })
        .collect()
}

/// A hit in a piece counts if it reaches this share of the loudest sample of all pieces:
/// what is left of the other pieces in a recording is quieter than that. (Half or double
/// of this scores about the same on the test recordings; so do other thresholds for what
/// counts as a peak.)
const PIECE_FLOOR: f32 = 0.025;
/// The sample rate the hits in a piece are found at.
const PIECE_RATE: u32 = 22050;

/// The General MIDI drum number of a piece of the kit as the model that splits the drums
/// names it; `None` for a piece this does not know.
fn pitch_of_piece(name: &str) -> Option<u8> {
    Some(match name {
        "kick" => DRUM_KICK,
        "snare" => DRUM_SNARE,
        "toms" => DRUM_TOM,
        "hh" => DRUM_HAT,
        "ride" => DRUM_RIDE,
        "crash" => DRUM_CRASH,
        _ => return None,
    })
}

/// The drum hits in the pieces of a kit, each given with its name and its recording
/// (mono, all of one length). Notes are ordered by time.
#[profiling::function]
pub fn hits_from_pieces(pieces: &[(&str, &[f32])], sample_rate: u32, stem: &str) -> Vec<Note> {
    let loudest = pieces
        .iter()
        .flat_map(|(_, samples)| samples.iter())
        .fold(0f32, |m, x| m.max(x.abs()));
    let mut out = Vec::new();
    for (name, samples) in pieces {
        let Some(pitch) = pitch_of_piece(name) else {
            continue;
        };
        // The hits are found at the rate the thresholds were set at.
        let samples = if sample_rate == PIECE_RATE {
            samples.to_vec()
        } else {
            resample::resample(
                AudioBuffer::new(sample_rate, 1, samples.to_vec()),
                PIECE_RATE,
            )
            .samples
        };
        for onset in onsets(&samples, PIECE_RATE, PIECE_FLOOR * loudest) {
            // An open hi-hat is told from a closed one by how long it rings.
            let pitch = if pitch == DRUM_HAT && onset.ring_s >= OPEN_HAT_S {
                DRUM_OPEN_HAT
            } else {
                pitch
            };
            out.push(Note {
                stem: stem.to_string(),
                start_s: onset.time_s,
                end_s: onset.time_s + HIT_LENGTH_S,
                pitch,
                velocity: onset.strength.clamp(0.1, 1.0) as f64,
            });
        }
    }
    out.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
    out
}

/// A snare sounds for a moment in the mids, where a kick only clicks and a hi-hat is not.
const SNARE_MIDS_HZ: (f64, f64) = (700.0, 3000.0);
/// A hi-hat that rings at least this long is an open one; a cymbal that rings this long
/// and reaches down into the mids is a crash.
pub const OPEN_HAT_S: f64 = 0.16;
const CRASH_S: f64 = 0.45;

/// Kick, snare, hi-hat (closed and open) and crash hits in the drum stem (mono). Notes
/// carry the General MIDI drum numbers and are ordered by time. Drums that are hit together
/// are each reported.
#[profiling::function]
pub fn detect_hits(samples: &[f32], sample_rate: u32, stem: &str) -> Vec<Note> {
    if samples.len() < NFFT * 4 {
        return Vec::new();
    }
    let spec = spectrogram(samples, sample_rate, NFFT, HOP);
    let hop_s = spec.hop_s;
    let reach = (SAME_STROKE_S / hop_s).ceil() as usize;
    let low = flux(&spec, 30.0, 130.0);
    let body = flux(&spec, 150.0, 400.0);
    let mids = flux(&spec, SNARE_MIDS_HZ.0, SNARE_MIDS_HZ.1);
    let top = flux(&spec, 7500.0, 11000.0);

    // Every stroke moves the whole spectrum a little. A kick is where the lows rise and
    // outweigh the body of a snare or tom right above them.
    let low_heavy = |t: usize| energy(&spec, t, 30.0, 130.0) > energy(&spec, t, 160.0, 600.0);
    let mut hits: Vec<(usize, u8, f32)> = Vec::new();
    for (t, v) in peaks(&low, hop_s) {
        if low_heavy(t) {
            hits.push((t, DRUM_KICK, v));
        }
    }
    // A snare is where the mids rise together with its body below them, and stay up for a
    // moment: the click of a kick is over at once, and a hi-hat has no body. How much the
    // mids have to stay up is judged against the strongest hits of the song.
    let candidates = peaks(&mids, hop_s);
    let mut rises: Vec<f32> = candidates
        .iter()
        .map(|(t, _)| lasting_rise(&spec, *t, SNARE_MIDS_HZ.0, SNARE_MIDS_HZ.1))
        .collect();
    rises.sort_by(|a, b| a.total_cmp(b));
    let strong_rise = rises
        .get((rises.len() as f64 * 0.9) as usize)
        .copied()
        .unwrap_or(0.0);
    let mut snares: Vec<usize> = Vec::new();
    for (t, v) in candidates {
        let lasts = lasting_rise(&spec, t, SNARE_MIDS_HZ.0, SNARE_MIDS_HZ.1);
        if near(&body, t, reach) >= 0.25 && lasts > 0.0 && lasts >= 0.35 * strong_rise {
            snares.push(t);
            hits.push((t, DRUM_SNARE, v));
        }
    }
    for (t, v) in peaks(&top, hop_s) {
        let on_snare = snares.iter().any(|s| s.abs_diff(t) <= reach);
        let rings = ring_s(&spec, t, 7500.0, 11000.0);
        if rings >= CRASH_S && ring_s(&spec, t, 3000.0, 7000.0) >= CRASH_S && v >= 0.5 {
            hits.push((t, DRUM_CRASH, v));
        } else if !on_snare {
            // The top of a snare is not a hi-hat; one played with it cannot be told.
            let pitch = if rings >= OPEN_HAT_S {
                DRUM_OPEN_HAT
            } else {
                DRUM_HAT
            };
            hits.push((t, pitch, v));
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
    fn finds_the_hits_of_each_piece_and_not_what_is_left_of_the_others() {
        let mut state = 3u32;
        let t = |k: usize| k as f32 / RATE as f32;
        let len = (0.25 * RATE as f32) as usize;
        let kick: Vec<f32> = (0..len)
            .map(|k| 0.8 * (-18.0 * t(k)).exp() * (2.0 * std::f32::consts::PI * 60.0 * t(k)).sin())
            .collect();
        let hiss = |state: &mut u32, decay: f32, len_s: f32| -> Vec<f32> {
            let len = (len_s * RATE as f32) as usize;
            let raw: Vec<f32> = (0..len).map(|_| noise(state)).collect();
            let high = band(&raw, 5000.0, 11000.0);
            (0..len)
                .map(|k| 1.5 * (-decay * t(k)).exp() * high[k])
                .collect()
        };
        let closed = hiss(&mut state, 60.0, 0.25);
        let open = hiss(&mut state, 4.0, 0.8);

        let silence = vec![0f32; RATE as usize * 4];
        let (mut kicks, mut hats, mut toms) = (silence.clone(), silence.clone(), silence.clone());
        [0.5, 1.5, 2.5]
            .iter()
            .for_each(|s| add(&mut kicks, *s, &kick));
        [0.5, 1.0, 1.5]
            .iter()
            .for_each(|s| add(&mut hats, *s, &closed));
        add(&mut hats, 2.5, &open);
        // What the model left of the kick in the recording of the toms: far too quiet.
        let faint: Vec<f32> = kick.iter().map(|v| v * 0.01).collect();
        [0.5, 1.5, 2.5]
            .iter()
            .for_each(|s| add(&mut toms, *s, &faint));

        let hits = hits_from_pieces(
            &[
                ("kick", &kicks),
                ("hh", &hats),
                ("toms", &toms),
                ("ride", &silence),
                ("something else", &kicks),
            ],
            RATE,
            "drums",
        );
        let times = |pitch: u8| -> Vec<f64> {
            hits.iter()
                .filter(|n| n.pitch == pitch)
                .map(|n| (n.start_s * 20.0).round() / 20.0)
                .collect()
        };
        assert_eq!(times(DRUM_KICK), [0.5, 1.5, 2.5]);
        assert_eq!(times(DRUM_HAT), [0.5, 1.0, 1.5]);
        assert_eq!(times(DRUM_OPEN_HAT), [2.5]);
        assert_eq!(hits.len(), 7, "{hits:?}");
        assert!(hits.windows(2).all(|w| w[0].start_s <= w[1].start_s));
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
