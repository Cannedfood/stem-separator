//! Turns detected beats and downbeats into a [`TempoMap`].
//!
//! The map only knows constant tempi that change on bar lines, so the detected bar lines are
//! approximated piecewise: a tempo is kept for as many bars as it predicts every bar line
//! within [`TOLERANCE_S`], then a new tempo event starts. A steady studio recording becomes
//! one event; a band that drifts gets an event every few bars.

use stem_core::tempo::TempoMap;

/// How far a grid line may be from the detected bar line. Detection itself has a 20 ms raster.
const TOLERANCE_S: f64 = 0.04;

#[derive(Clone, Debug, PartialEq)]
pub struct TempoFit {
    pub map: TempoMap,
    /// The tempo that covers the most bars.
    pub main_bpm: f64,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// How many following downbeats must agree before a shifted downbeat is believed.
const CONFIRMATIONS: usize = 3;

/// Inserts beats where the detector skipped one to three (a gap of a whole multiple of the
/// local beat length).
fn fill_gaps(beats: &[f64]) -> Vec<f64> {
    let intervals: Vec<f64> = beats.windows(2).map(|w| w[1] - w[0]).collect();
    let mut out = vec![beats[0]];
    for (i, gap) in intervals.iter().enumerate() {
        let lo = i.saturating_sub(8);
        let hi = (i + 9).min(intervals.len());
        let local = median(intervals[lo..hi].to_vec());
        let k = (gap / local).round();
        if (2.0..=4.0).contains(&k) && (gap / k - local).abs() < 0.15 * local {
            for j in 1..k as usize {
                out.push(beats[i] + gap * j as f64 / k);
            }
        }
        out.push(beats[i + 1]);
    }
    out
}

/// Bar lines `(time, beats in the bar that starts here)`; the last entry only closes the last bar.
///
/// Bars are counted off in beats. Downbeats decide where the count starts, and a downbeat
/// that falls off the count only moves it (an odd bar) if the downbeats after it agree, so a
/// single misdetected downbeat changes nothing.
fn bars(beats: &[f64], downbeats: &[f64]) -> (Vec<(f64, u32)>, u32) {
    let beats = fill_gaps(beats);
    // Downbeats as beat indices.
    let mut down: Vec<usize> = downbeats
        .iter()
        .map(|d| {
            let i = beats.partition_point(|b| b < d);
            if i > 0 && (i == beats.len() || d - beats[i - 1] < beats[i] - d) {
                i - 1
            } else {
                i
            }
        })
        .collect();
    down.dedup();

    // Time signature: the most common distance between downbeats.
    let mut histogram = [0u32; 13];
    for w in down.windows(2) {
        if (2..=12).contains(&(w[1] - w[0])) {
            histogram[w[1] - w[0]] += 1;
        }
    }
    let num = (2..=12usize)
        .max_by_key(|n| (histogram[*n], std::cmp::Reverse(*n)))
        .filter(|n| histogram[*n] > 0)
        .unwrap_or(4);

    // Is the count starting at downbeat `i` confirmed by the downbeats that follow?
    let confirmed = |i: usize| {
        let following = &down[i + 1..(i + 1 + CONFIRMATIONS).min(down.len())];
        following.len() >= CONFIRMATIONS.min(2)
            && following.iter().all(|d| (d - down[i]).is_multiple_of(num))
    };
    let first = (0..down.len()).find(|i| confirmed(*i));
    let anchor = first.map(|i| down[i]).unwrap_or(0);

    let mut starts: Vec<usize> = vec![anchor];
    // Count backwards over the beats before it, as long as they keep the pace; a loose intro
    // is left to the grid instead of getting bars of its own.
    while starts[0] >= num && starts[0] + num < beats.len() {
        let first = starts[0];
        let (before, after) = (
            beats[first] - beats[first - num],
            beats[first + num] - beats[first],
        );
        if (before - after).abs() > 0.15 * after {
            break;
        }
        starts.insert(0, first - num);
    }
    let mut current = anchor;
    for (i, &d) in down
        .iter()
        .enumerate()
        .skip(first.map(|i| i + 1).unwrap_or(down.len()))
    {
        let (full, rest) = ((d - current) / num, (d - current) % num);
        if rest != 0 && !confirmed(i) {
            continue;
        }
        // Whole bars up to the remainder; a short remainder lengthens the bar before it.
        let absorb = rest != 0 && rest <= num / 2 && full >= 1;
        let whole_bars = if rest == 0 || absorb { full } else { full + 1 };
        for k in 1..whole_bars {
            starts.push(current + k * num);
        }
        starts.push(d);
        current = d;
    }
    while current + num < beats.len() {
        current += num;
        starts.push(current);
    }

    let mut lines: Vec<(f64, u32)> = starts
        .iter()
        .enumerate()
        .map(|(j, &i)| {
            (
                beats[i],
                starts
                    .get(j + 1)
                    .map(|n| (n - i) as u32)
                    .unwrap_or(num as u32),
            )
        })
        .collect();

    // Count bars from the start of the song: extend the grid backwards over an intro
    // without detected beats.
    if lines.len() >= 2 && lines[0].1 == num as u32 {
        let bar = lines[1].0 - lines[0].0;
        let extra = ((lines[0].0 + 0.02) / bar).floor() as usize;
        let first = lines[0].0;
        for k in 1..=extra {
            lines.insert(0, (first - bar * k as f64, num as u32));
        }
    }
    (lines, num as u32)
}

/// Least-squares beat length for bar lines `s..=e`. With `start` the line through bar `s` is
/// pinned to that time; without, the start time is fitted too. Returns `(start time, beat length)`.
fn fit_segment(x: &[f64], y: &[f64], s: usize, e: usize, start: Option<f64>) -> (f64, f64) {
    match start {
        Some(t) => {
            let num: f64 = (s + 1..=e).map(|j| (x[j] - x[s]) * (y[j] - t)).sum();
            let den: f64 = (s + 1..=e).map(|j| (x[j] - x[s]).powi(2)).sum();
            (t, num / den)
        }
        None => {
            let n = (e - s + 1) as f64;
            let mx = (s..=e).map(|j| x[j] - x[s]).sum::<f64>() / n;
            let my = (s..=e).map(|j| y[j]).sum::<f64>() / n;
            let num: f64 = (s..=e).map(|j| (x[j] - x[s] - mx) * (y[j] - my)).sum();
            let den: f64 = (s..=e).map(|j| (x[j] - x[s] - mx).powi(2)).sum();
            let beat = num / den;
            (my - beat * mx, beat)
        }
    }
}

/// Best start time for a given beat length (the pinned one, or the mean residual).
fn start_for(x: &[f64], y: &[f64], s: usize, e: usize, start: Option<f64>, beat_s: f64) -> f64 {
    start.unwrap_or_else(|| {
        (s..=e).map(|j| y[j] - beat_s * (x[j] - x[s])).sum::<f64>() / (e - s + 1) as f64
    })
}

/// Largest deviation between detected bar lines `s..=e` and a constant beat length from `t_start`.
fn max_error(x: &[f64], y: &[f64], s: usize, e: usize, t_start: f64, beat_s: f64) -> f64 {
    (s..=e)
        .map(|j| (t_start + beat_s * (x[j] - x[s]) - y[j]).abs())
        .fold(0.0, f64::max)
}

/// `None` if there are too few beats to say anything.
#[profiling::function]
pub fn fit_tempo_map(beats: &[f64], downbeats: &[f64]) -> Option<TempoFit> {
    if beats.len() < 8 {
        return None;
    }
    let (lines, numerator) = bars(beats, downbeats);
    if lines.len() < 2 {
        return None;
    }
    // x: beats elapsed at each bar line, y: its detected time.
    let y: Vec<f64> = lines.iter().map(|l| l.0).collect();
    let mut x = vec![0f64; lines.len()];
    for j in 1..lines.len() {
        x[j] = x[j - 1] + lines[j - 1].1 as f64;
    }
    let last = lines.len() - 1;

    let mut events: Vec<(u32, f64)> = Vec::new();
    let mut coverage: Vec<(f64, usize)> = Vec::new();
    let mut first_downbeat = y[0];
    let mut s = 0;
    // Where the grid, as built so far, puts bar `s`. Free for the first segment.
    let mut pinned: Option<f64> = None;
    while s < last {
        // Extend the segment while one tempo still explains all its bar lines.
        let mut end = s + 1;
        let (_, mut beat_s) = fit_segment(&x, &y, s, end, pinned);
        for e in s + 2..=last {
            let (t, candidate) = fit_segment(&x, &y, s, e, pinned);
            if max_error(&x, &y, s, e, t, candidate) > TOLERANCE_S {
                break;
            }
            end = e;
            beat_s = candidate;
        }
        if !(beat_s.is_finite() && beat_s > 0.0) {
            return None;
        }
        // Prefer a round tempo if it fits about as well.
        let exact = 60.0 / beat_s;
        let bpm = [1.0, 0.5, 0.1, 0.01]
            .iter()
            .map(|step| (exact / step).round() * step)
            .find(|bpm| {
                let t = start_for(&x, &y, s, end, pinned, 60.0 / bpm);
                max_error(&x, &y, s, end, t, 60.0 / bpm) <= TOLERANCE_S * 1.25
            })
            .unwrap_or((exact * 100.0).round() / 100.0);
        let t_start = start_for(&x, &y, s, end, pinned, 60.0 / bpm);
        if s == 0 {
            first_downbeat = t_start;
        }
        if events.last().map(|e| e.1) != Some(bpm) {
            events.push((s as u32, bpm));
        }
        match coverage.iter_mut().find(|(b, _)| *b == bpm) {
            Some(c) => c.1 += end - s,
            None => coverage.push((bpm, end - s)),
        }
        pinned = Some(t_start + 60.0 / bpm * (x[end] - x[s]));
        s = end;
    }

    let mut map = TempoMap::new(first_downbeat, events[0].1, numerator, 4);
    for (bar, bpm) in &events[1..] {
        map.set_tempo(*bar, *bpm);
    }
    // Bars with a different number of beats become signature changes.
    let mut current = numerator;
    for (j, line) in lines.iter().enumerate() {
        if line.1 != current {
            map.set_signature(j as u32, line.1, 4);
            current = line.1;
        }
    }

    let main_bpm = coverage.iter().max_by_key(|c| c.1).map(|c| c.0)?;
    Some(TempoFit { map, main_bpm })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Beats on a 20 ms raster, like the detector's output.
    fn raster(t: f64) -> f64 {
        (t * 50.0).round() / 50.0
    }

    /// `(bars, beats per bar, bpm)` sections played back to back from `start`.
    fn play(start: f64, parts: &[(u32, u32, f64)]) -> (Vec<f64>, Vec<f64>) {
        let (mut beats, mut downbeats) = (Vec::new(), Vec::new());
        let mut t = start;
        for &(bars, per_bar, bpm) in parts {
            for _ in 0..bars {
                downbeats.push(raster(t));
                for _ in 0..per_bar {
                    beats.push(raster(t));
                    t += 60.0 / bpm;
                }
            }
        }
        (beats, downbeats)
    }

    #[test]
    fn steady_song_becomes_one_round_tempo() {
        let (beats, downbeats) = play(0.5, &[(60, 4, 128.0)]);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert_eq!(fit.map.tempos().len(), 1);
        assert_eq!(fit.map.tempos()[0].bpm, 128.0);
        assert_eq!(fit.main_bpm, 128.0);
        assert_eq!(fit.map.signatures().len(), 1);
        assert_eq!(fit.map.signatures()[0].numerator, 4);
        assert!((fit.map.first_downbeat_s() - 0.5).abs() < 0.011);
        // the grid stays on the beat to the end
        assert!((fit.map.time_of_bar(59.0) - (0.5 + 59.0 * 4.0 * 60.0 / 128.0)).abs() < 0.03);
    }

    #[test]
    fn grid_is_extended_back_over_an_intro() {
        // First detected downbeat after 4 bars of 2 s.
        let (beats, downbeats) = play(8.3, &[(40, 4, 120.0)]);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert!(
            (fit.map.first_downbeat_s() - 0.3).abs() < 0.03,
            "{}",
            fit.map.first_downbeat_s()
        );
        assert_eq!(fit.map.tempos().len(), 1);
        assert_eq!(fit.map.tempos()[0].bpm, 120.0);
    }

    #[test]
    fn tempo_change_and_waltz() {
        let (beats, downbeats) = play(1.0, &[(24, 3, 90.0), (24, 3, 140.0)]);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert_eq!(fit.map.signatures()[0].numerator, 3);
        // Counted from the song start, so the first detected bar may not be bar 0.
        let change = fit
            .map
            .tempos()
            .iter()
            .find(|e| (e.bpm - 140.0).abs() < 1.0)
            .expect("no tempo event near 140");
        let change_time = fit.map.time_of_bar(change.bar as f64);
        assert!(
            (change_time - (1.0 + 24.0 * 3.0 * 60.0 / 90.0)).abs() < 0.05,
            "{change_time}"
        );
        assert!(fit.map.tempos().iter().any(|e| (e.bpm - 90.0).abs() < 0.5));
        assert!(fit.map.tempos().len() <= 3, "{:?}", fit.map.tempos());
        // every detected downbeat is close to a bar line
        for d in &downbeats {
            let bar = fit.map.bar_at(*d);
            let on_grid = fit.map.time_of_bar(bar.round());
            assert!(
                (on_grid - d).abs() < 0.06,
                "downbeat {d} is {} s off",
                on_grid - d
            );
        }
    }

    #[test]
    fn odd_bar_becomes_a_signature_change() {
        let (beats, downbeats) = play(0.0, &[(8, 4, 100.0), (1, 2, 100.0), (8, 4, 100.0)]);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        let sigs: Vec<(u32, u32)> = fit
            .map
            .signatures()
            .iter()
            .map(|s| (s.bar, s.numerator))
            .collect();
        assert_eq!(sigs, [(0, 4), (8, 2), (9, 4)]);
        assert_eq!(fit.map.tempos().len(), 1);
    }

    #[test]
    fn missed_downbeats_and_missing_downbeats() {
        let (beats, mut downbeats) = play(0.0, &[(20, 4, 110.0)]);
        downbeats.remove(7);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert_eq!(fit.map.signatures().len(), 1);
        assert_eq!(fit.map.tempos().len(), 1);
        assert_eq!(fit.map.tempos()[0].bpm, 110.0);

        let fit = fit_tempo_map(&beats, &[]).unwrap();
        assert_eq!(fit.map.tempos()[0].bpm, 110.0);
        assert!(fit_tempo_map(&beats[..5], &[]).is_none());
    }

    #[test]
    fn stray_downbeats_and_skipped_beats_change_nothing() {
        let (mut beats, mut downbeats) = play(0.4, &[(40, 4, 145.0)]);
        // The detector puts downbeats on beats 2 and 3 of some bars, and skips two beats.
        downbeats.push(beats[4 * 10 + 1]);
        downbeats.push(beats[4 * 20 + 2]);
        downbeats.sort_by(|a, b| a.total_cmp(b));
        beats.remove(4 * 15 + 1);
        beats.remove(4 * 15 + 1);
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert_eq!(fit.map.signatures().len(), 1, "{:?}", fit.map.signatures());
        assert_eq!(fit.map.tempos().len(), 1, "{:?}", fit.map.tempos());
        assert_eq!(fit.map.tempos()[0].bpm, 145.0);
        assert!((fit.map.first_downbeat_s() - 0.4).abs() < 0.03);
    }

    #[test]
    fn messy_intro_does_not_start_the_count() {
        // Three isolated downbeats that do not fit the bar count, then a steady song.
        let (mut beats, mut downbeats) = play(6.0, &[(40, 4, 120.0)]);
        let mut intro = vec![0.6, 2.1, 2.3, 3.9, 5.4];
        let mut intro_down = vec![0.6, 2.3, 5.4];
        intro.append(&mut beats);
        intro_down.append(&mut downbeats);
        let fit = fit_tempo_map(&intro, &intro_down).unwrap();
        assert_eq!(fit.map.signatures().len(), 1, "{:?}", fit.map.signatures());
        assert_eq!(fit.main_bpm, 120.0);
        // bar lines sit on the steady part's downbeats
        let bar = fit.map.bar_at(6.0 + 20.0 * 2.0);
        assert!((bar - bar.round()).abs() < 0.03, "{bar}");
    }

    #[test]
    fn drifting_tempo_stays_within_tolerance() {
        // Speeds up smoothly from 100 to 108 BPM over 48 bars.
        let (mut beats, mut downbeats) = (Vec::new(), Vec::new());
        let mut t = 0.2;
        for k in 0..48 * 4 {
            if k % 4 == 0 {
                downbeats.push(raster(t));
            }
            beats.push(raster(t));
            t += 60.0 / (100.0 + 8.0 * k as f64 / (48.0 * 4.0));
        }
        let fit = fit_tempo_map(&beats, &downbeats).unwrap();
        assert!(fit.map.tempos().len() > 2);
        for (bar, d) in downbeats.iter().enumerate() {
            let err = fit.map.time_of_bar(bar as f64) - d;
            assert!(err.abs() < 0.08, "bar {bar} is {err} s off");
        }
    }
}
