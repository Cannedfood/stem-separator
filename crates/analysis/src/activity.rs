//! Where a stem actually plays: regions in which its level is above a threshold.

use crate::spectral::power_to_db;

/// Never count anything below this as playing (separation leaves quiet bleed in every stem).
const FLOOR_DB: f32 = -50.0;
/// A stem counts as playing within this many dB of its own loud level.
const RANGE_DB: f32 = 30.0;
const MIN_GAP_S: f64 = 0.4;
const MIN_REGION_S: f64 = 0.25;

/// Active regions `(start_s, end_s)` from a power envelope with one value per `hop_s` seconds.
pub fn active_regions(power: &[f32], hop_s: f64) -> Vec<(f64, f64)> {
    if power.is_empty() {
        return Vec::new();
    }
    let db: Vec<f32> = power.iter().map(|p| power_to_db(*p)).collect();
    let mut sorted = db.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let loud = sorted[(sorted.len() as f64 * 0.95) as usize];
    let threshold = (loud - RANGE_DB).max(FLOOR_DB);

    let mut regions: Vec<(f64, f64)> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, v) in db.iter().enumerate() {
        match (start, *v > threshold) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                regions.push((s as f64 * hop_s, i as f64 * hop_s));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        regions.push((s as f64 * hop_s, db.len() as f64 * hop_s));
    }

    // Close short gaps, then drop blips.
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for r in regions {
        match merged.last_mut() {
            Some(last) if r.0 - last.1 < MIN_GAP_S => last.1 = r.1,
            _ => merged.push(r),
        }
    }
    merged.retain(|(a, b)| b - a >= MIN_REGION_S);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_regions_and_ignores_bleed_gaps_and_blips() {
        let hop = 0.05;
        let mut p = vec![1e-7f32; 400]; // -70 dB bleed, 20 s
        p[20..100].fill(0.01); // 1.0 .. 5.0 s
        p[104..160].fill(0.01); // gap of 0.2 s: merged -> .. 8.0 s
        p[200..202].fill(0.01); // 0.1 s blip: dropped
        p[300..400].fill(0.0005); // quieter but within range: 15 .. 20 s
        let r = active_regions(&p, hop);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!((r[0].0 - 1.0).abs() < 1e-9 && (r[0].1 - 8.0).abs() < 1e-9);
        assert!((r[1].0 - 15.0).abs() < 1e-9 && (r[1].1 - 20.0).abs() < 1e-9);
    }

    #[test]
    fn a_silent_stem_has_no_regions() {
        assert!(active_regions(&vec![1e-9; 100], 0.05).is_empty());
    }
}
