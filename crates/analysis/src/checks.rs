//! Quality checks on a song and its stems: clipping, stems with nothing in them, and one
//! stem leaking into another.

use stem_audio::AudioBuffer;
use stem_core::store::Check;

use crate::spectral::power_to_db;

/// Samples at or above this count as full scale.
const FULL_SCALE: f32 = 0.999;
/// Consecutive full-scale samples that make a clipped peak.
const MIN_RUN: usize = 3;
/// Clipped peaks closer together than this are one place.
const SAME_PLACE_S: f64 = 0.25;
/// A stem that plays for less than this in total is nearly silent.
const SILENT_BELOW_S: f64 = 1.0;

fn time_label(seconds: f64) -> String {
    format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60)
}

/// Places where the audio is flat at full scale: `(count, time of the first)`.
#[profiling::function]
pub fn clipping(audio: &AudioBuffer) -> Option<(usize, f64)> {
    let ch = audio.channels.max(1);
    let mut places: Vec<f64> = Vec::new();
    let mut runs = vec![0usize; ch];
    for (frame, samples) in audio.samples.chunks_exact(ch).enumerate() {
        for (c, v) in samples.iter().enumerate() {
            if v.abs() >= FULL_SCALE {
                runs[c] += 1;
                if runs[c] == MIN_RUN {
                    let t = frame as f64 / audio.sample_rate as f64;
                    if places.last().is_none_or(|last| t - last > SAME_PLACE_S) {
                        places.push(t);
                    }
                }
            } else {
                runs[c] = 0;
            }
        }
    }
    places.first().map(|first| (places.len(), *first))
}

/// A finding for clipped audio, if any. `stem` is empty for the song itself.
pub fn clipping_check(audio: &AudioBuffer, stem: &str) -> Option<Check> {
    clipping(audio).map(|(count, first)| Check {
        stem: stem.to_string(),
        kind: "clipping".to_string(),
        message: if count == 1 {
            format!("Clipped at {}", time_label(first))
        } else {
            format!("Clipped in {count} places, first at {}", time_label(first))
        },
    })
}

/// A finding for a stem whose active regions add up to almost nothing.
pub fn silence_check(stem: &str, active: &[(f64, f64)]) -> Option<Check> {
    let total: f64 = active.iter().map(|(a, b)| b - a).sum();
    (total < SILENT_BELOW_S).then(|| Check {
        stem: stem.to_string(),
        kind: "silent".to_string(),
        message: "Nearly silent throughout".to_string(),
    })
}

/// Seconds of "quiet here, loud there" needed before bleed is judged at all.
const BLEED_MIN_S: f64 = 15.0;
/// How closely the quiet stem has to follow the loud one.
const BLEED_CORRELATION: f32 = 0.75;

fn percentile(db: &[f32], p: f64) -> f32 {
    let mut v = db.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p) as usize]
}

/// Findings for stems whose quiet passages rise and fall with another stem: a sign that the
/// other stem leaks in. `stems` are `(name, power envelope)` with one value per `hop_s`.
/// Only a hint: instruments that play together follow each other too.
#[profiling::function]
pub fn bleed_checks(stems: &[(&str, &[f32])], hop_s: f64) -> Vec<Check> {
    let db: Vec<Vec<f32>> = stems
        .iter()
        .map(|(_, env)| env.iter().map(|p| power_to_db(*p)).collect())
        .collect();
    let loud: Vec<f32> = db
        .iter()
        .map(|d| {
            if d.is_empty() {
                -120.0
            } else {
                percentile(d, 0.95)
            }
        })
        .collect();
    let mut out = Vec::new();
    for a in 0..stems.len() {
        if loud[a] < -50.0 {
            continue; // silent stems have their own finding
        }
        let mut worst: Option<(f32, usize)> = None;
        for b in 0..stems.len() {
            if a == b || loud[b] < -50.0 {
                continue;
            }
            // Frames in which `a` is far below its own level (but not digital silence)
            // while `b` plays.
            let pairs: Vec<(f32, f32)> = db[a]
                .iter()
                .zip(&db[b])
                .filter(|(x, y)| **x < loud[a] - 25.0 && **x > -80.0 && **y > loud[b] - 15.0)
                .map(|(x, y)| (*x, *y))
                .collect();
            if (pairs.len() as f64) * hop_s < BLEED_MIN_S {
                continue;
            }
            let n = pairs.len() as f32;
            let (mx, my) = (
                pairs.iter().map(|p| p.0).sum::<f32>() / n,
                pairs.iter().map(|p| p.1).sum::<f32>() / n,
            );
            let (mut num, mut dx, mut dy) = (0f32, 0f32, 0f32);
            for (x, y) in &pairs {
                num += (x - mx) * (y - my);
                dx += (x - mx).powi(2);
                dy += (y - my).powi(2);
            }
            if dx <= 0.0 || dy <= 0.0 {
                continue;
            }
            let r = num / (dx * dy).sqrt();
            if r >= BLEED_CORRELATION && worst.is_none_or(|(best, _)| r > best) {
                worst = Some((r, b));
            }
        }
        if let Some((_, b)) = worst {
            out.push(Check {
                stem: stems[a].0.to_string(),
                kind: "bleed".to_string(),
                message: format!(
                    "Its quiet passages follow the {}: possibly bleed",
                    stems[b].0
                ),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_flat_tops() {
        let rate = 1000;
        let mut samples: Vec<f32> = (0..4000).map(|n| 0.5 * (n as f32 * 0.05).sin()).collect();
        assert!(clipping(&AudioBuffer::new(rate, 1, samples.clone())).is_none());
        samples[1500] = 1.0; // a single full-scale sample is not clipping
        for i in [2000, 2001, 2002, 2003, 2100, 2101, 2102, 3500, 3501, 3502] {
            samples[i] = if i < 3000 { 1.0 } else { -1.0 };
        }
        let audio = AudioBuffer::new(rate, 1, samples);
        // 2.0 s and 2.1 s are one place, 3.5 s another.
        assert_eq!(clipping(&audio), Some((2, 2.002)));
        let check = clipping_check(&audio, "").unwrap();
        assert_eq!(check.message, "Clipped in 2 places, first at 0:02");
    }

    #[test]
    fn silent_stems() {
        assert!(silence_check("piano", &[]).is_some());
        assert!(silence_check("piano", &[(10.0, 10.4)]).is_some());
        assert!(silence_check("piano", &[(10.0, 30.0)]).is_none());
    }

    #[test]
    fn bleed_follows_the_other_stem() {
        let hop_s = 0.05;
        let n = 2400; // two minutes
        // Drums: loud throughout, level moving in a slow pattern.
        let drums: Vec<f32> = (0..n)
            .map(|i| 0.05 * (1.0 + 0.9 * (i as f32 * 0.21).sin()).powi(2) + 0.002)
            .collect();
        // Bass: plays in the first half; in the second only a faint copy of the drums.
        let leaking: Vec<f32> = (0..n)
            .map(|i| if i < n / 2 { 0.05 } else { drums[i] * 1e-4 })
            .collect();
        // Vocals: play in the first half, then a steady hiss unrelated to anything.
        let clean: Vec<f32> = (0..n)
            .map(|i| {
                if i < n / 2 {
                    0.05
                } else {
                    3e-6 * (1.0 + 0.5 * ((i * 7919 % 13) as f32 / 13.0))
                }
            })
            .collect();
        let found = bleed_checks(
            &[("drums", &drums), ("bass", &leaking), ("vocals", &clean)],
            hop_s,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].stem, "bass");
        assert!(found[0].message.contains("drums"));
    }
}
