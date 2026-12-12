//! Tempo map: converts between musical position (bars/beats) and time (seconds).
//!
//! Bars are 0-based here (bar 0 is the first bar, shown as "1" in the UI). Tempo and
//! time-signature changes take effect at bar boundaries. BPM counts quarter notes.
//! The grid extends before bar 0 using the first tempo and signature.

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TempoEvent {
    pub bar: u32,
    pub bpm: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SignatureEvent {
    pub bar: u32,
    pub numerator: u32,
    pub denominator: u32,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    start_bar: i64,
    start_time: f64,
    bar_dur: f64,
    beat_dur: f64,
    beats_per_bar: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridKind {
    Bar,
    Beat,
    Sub,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridLine {
    pub time: f64,
    pub kind: GridKind,
    /// 0-based bar the line belongs to.
    pub bar: i64,
}

/// How fine the grid is at a zoom: which lines are drawn, and so what things snap to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridLevel {
    /// Every this many bars.
    Bars(i64),
    Beats,
    /// This many parts of a beat: 2 or 4.
    Parts(u32),
}

impl Segment {
    /// The finest level whose lines are at least `min_px` pixels apart.
    fn level(&self, px_per_second: f64, min_px: f64) -> GridLevel {
        let beat_px = self.beat_dur * px_per_second;
        if beat_px / 4.0 >= min_px {
            GridLevel::Parts(4)
        } else if beat_px / 2.0 >= min_px {
            GridLevel::Parts(2)
        } else if beat_px >= min_px {
            GridLevel::Beats
        } else {
            let bar_px = self.bar_dur * px_per_second;
            let mut step: i64 = 1;
            while bar_px * (step as f64) < min_px && step < 1 << 20 {
                step *= 2;
            }
            GridLevel::Bars(step)
        }
    }
}

/// The clicks before playback starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CountIn {
    /// How many clicks.
    pub beats: u32,
    /// The first of every this many is the first beat of a bar.
    pub beats_per_bar: u32,
    /// Seconds from one click to the next, at the recorded speed.
    pub beat_s: f64,
}

/// A musical position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    /// 0-based bar.
    pub bar: i64,
    /// 0-based beat within the bar, with fraction.
    pub beat: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TempoMap {
    first_downbeat_s: f64,
    tempos: Vec<TempoEvent>,
    signatures: Vec<SignatureEvent>,
}

impl Default for TempoMap {
    fn default() -> Self {
        Self::new(0.0, 120.0, 4, 4)
    }
}

impl TempoMap {
    pub fn new(first_downbeat_s: f64, bpm: f64, numerator: u32, denominator: u32) -> Self {
        Self {
            first_downbeat_s,
            tempos: vec![TempoEvent { bar: 0, bpm }],
            signatures: vec![SignatureEvent {
                bar: 0,
                numerator,
                denominator,
            }],
        }
    }

    /// Builds a map from stored events; missing bar-0 events are filled with defaults.
    pub fn from_events(
        first_downbeat_s: f64,
        tempos: Vec<TempoEvent>,
        signatures: Vec<SignatureEvent>,
    ) -> Self {
        let mut map = Self {
            first_downbeat_s,
            tempos: Vec::new(),
            signatures: Vec::new(),
        };
        map.tempos.push(TempoEvent { bar: 0, bpm: 120.0 });
        map.signatures.push(SignatureEvent {
            bar: 0,
            numerator: 4,
            denominator: 4,
        });
        for t in tempos {
            map.set_tempo(t.bar, t.bpm);
        }
        for s in signatures {
            map.set_signature(s.bar, s.numerator, s.denominator);
        }
        map
    }

    pub fn first_downbeat_s(&self) -> f64 {
        self.first_downbeat_s
    }

    pub fn set_first_downbeat(&mut self, seconds: f64) {
        self.first_downbeat_s = seconds;
    }

    pub fn tempos(&self) -> &[TempoEvent] {
        &self.tempos
    }

    pub fn signatures(&self) -> &[SignatureEvent] {
        &self.signatures
    }

    /// Adds or replaces the tempo event at `bar`.
    pub fn set_tempo(&mut self, bar: u32, bpm: f64) {
        let bpm = bpm.clamp(10.0, 999.0);
        match self.tempos.binary_search_by_key(&bar, |e| e.bar) {
            Ok(i) => self.tempos[i].bpm = bpm,
            Err(i) => self.tempos.insert(i, TempoEvent { bar, bpm }),
        }
    }

    /// Adds or replaces the signature event at `bar`.
    pub fn set_signature(&mut self, bar: u32, numerator: u32, denominator: u32) {
        let numerator = numerator.clamp(1, 64);
        let denominator = if denominator.is_power_of_two() {
            denominator.clamp(1, 64)
        } else {
            4
        };
        match self.signatures.binary_search_by_key(&bar, |e| e.bar) {
            Ok(i) => {
                self.signatures[i] = SignatureEvent {
                    bar,
                    numerator,
                    denominator,
                }
            }
            Err(i) => self.signatures.insert(
                i,
                SignatureEvent {
                    bar,
                    numerator,
                    denominator,
                },
            ),
        }
    }

    /// Moves the tempo and signature events at bar `from` to bar `to`. Does nothing and
    /// returns `false` if `from` is bar 0 or has no event, or if `to` is bar 0 or already has
    /// one.
    pub fn move_events(&mut self, from: u32, to: u32) -> bool {
        let bars = self.event_bars();
        if from == 0 || to == 0 || !bars.contains(&from) || bars.contains(&to) {
            return false;
        }
        let tempo = self.tempos.iter().find(|e| e.bar == from).map(|e| e.bpm);
        let signature = self.signatures.iter().find(|e| e.bar == from).copied();
        self.remove_events_at(from);
        if let Some(bpm) = tempo {
            self.set_tempo(to, bpm);
        }
        if let Some(s) = signature {
            self.set_signature(to, s.numerator, s.denominator);
        }
        true
    }

    /// Removes the events at `bar`. The events at bar 0 cannot be removed.
    pub fn remove_events_at(&mut self, bar: u32) {
        if bar == 0 {
            return;
        }
        self.tempos.retain(|e| e.bar != bar);
        self.signatures.retain(|e| e.bar != bar);
    }

    /// Bars at which a tempo or signature event exists, ascending.
    pub fn event_bars(&self) -> Vec<u32> {
        let mut bars: Vec<u32> = self
            .tempos
            .iter()
            .map(|e| e.bar)
            .chain(self.signatures.iter().map(|e| e.bar))
            .collect();
        bars.sort_unstable();
        bars.dedup();
        bars
    }

    pub fn tempo_at_bar(&self, bar: i64) -> f64 {
        self.tempos
            .iter()
            .rev()
            .find(|e| e.bar as i64 <= bar)
            .unwrap_or(&self.tempos[0])
            .bpm
    }

    pub fn signature_at_bar(&self, bar: i64) -> SignatureEvent {
        *self
            .signatures
            .iter()
            .rev()
            .find(|e| e.bar as i64 <= bar)
            .unwrap_or(&self.signatures[0])
    }

    fn segments(&self) -> Vec<Segment> {
        let bars = self.event_bars();
        let mut out: Vec<Segment> = Vec::with_capacity(bars.len());
        let mut time = self.first_downbeat_s;
        let mut prev: Option<Segment> = None;
        for bar in bars {
            if let Some(p) = prev {
                time = p.start_time + (bar as i64 - p.start_bar) as f64 * p.bar_dur;
            }
            let sig = self.signature_at_bar(bar as i64);
            let bpm = self.tempo_at_bar(bar as i64);
            let beat_dur = 60.0 / bpm * 4.0 / sig.denominator as f64;
            let seg = Segment {
                start_bar: bar as i64,
                start_time: time,
                bar_dur: beat_dur * sig.numerator as f64,
                beat_dur,
                beats_per_bar: sig.numerator,
            };
            out.push(seg);
            prev = Some(seg);
        }
        out
    }

    /// Time in seconds of a (fractional) bar position.
    pub fn time_of_bar(&self, bar: f64) -> f64 {
        let segs = self.segments();
        let seg = segs
            .iter()
            .rev()
            .find(|s| s.start_bar as f64 <= bar)
            .unwrap_or(&segs[0]);
        seg.start_time + (bar - seg.start_bar as f64) * seg.bar_dur
    }

    /// Fractional bar position at a time in seconds.
    pub fn bar_at(&self, time: f64) -> f64 {
        let segs = self.segments();
        let seg = segs
            .iter()
            .rev()
            .find(|s| s.start_time <= time)
            .unwrap_or(&segs[0]);
        seg.start_bar as f64 + (time - seg.start_time) / seg.bar_dur
    }

    pub fn position_at(&self, time: f64) -> Position {
        let segs = self.segments();
        let seg = segs
            .iter()
            .rev()
            .find(|s| s.start_time <= time)
            .unwrap_or(&segs[0]);
        let bars = (time - seg.start_time) / seg.bar_dur;
        // Guard against landing a hair below a bar line through rounding.
        let whole = (bars + 1e-9).floor();
        let beat = ((bars - whole) * seg.beats_per_bar as f64).max(0.0);
        Position {
            bar: seg.start_bar + whole as i64,
            beat,
        }
    }

    pub fn time_of(&self, pos: Position) -> f64 {
        let sig = self.signature_at_bar(pos.bar);
        self.time_of_bar(pos.bar as f64 + pos.beat / sig.numerator as f64)
    }

    /// Nearest bar line to `time` (never before bar 0).
    pub fn nearest_bar(&self, time: f64) -> u32 {
        self.bar_at(time).round().max(0.0) as u32
    }

    /// The beat nearest to `time`, moved by `beats` beats (negative: earlier).
    pub fn step_beats(&self, time: f64, beats: i64) -> f64 {
        let mut pos = self.position_at(time);
        pos.beat = pos.beat.round();
        if pos.beat >= self.signature_at_bar(pos.bar).numerator as f64 {
            pos = Position {
                bar: pos.bar + 1,
                beat: 0.0,
            };
        }
        for _ in 0..beats.unsigned_abs() {
            if beats > 0 {
                pos.beat += 1.0;
                if pos.beat >= self.signature_at_bar(pos.bar).numerator as f64 {
                    pos = Position {
                        bar: pos.bar + 1,
                        beat: 0.0,
                    };
                }
            } else if pos.beat >= 1.0 {
                pos.beat -= 1.0;
            } else {
                pos.bar -= 1;
                pos.beat = self.signature_at_bar(pos.bar).numerator as f64 - 1.0;
            }
        }
        self.time_of(pos)
    }

    /// The clicks that count in playback from `start_s`: `bars` bars in the tempo and time
    /// signature of the bar playback starts in.
    pub fn count_in(&self, start_s: f64, bars: u32) -> CountIn {
        let bar = self.position_at(start_s).bar;
        let signature = self.signature_at_bar(bar);
        CountIn {
            beats: signature.numerator * bars,
            beats_per_bar: signature.numerator,
            beat_s: 60.0 / self.tempo_at_bar(bar) * 4.0 / signature.denominator as f64,
        }
    }

    /// The beats in `[t0, t1)` in order: `(seconds, whether it is the first beat of its bar)`.
    pub fn beats(&self, t0: f64, t1: f64) -> Vec<(f64, bool)> {
        let mut pos = self.position_at(t0);
        pos.beat = pos.beat.floor();
        let mut beats = Vec::new();
        loop {
            let time = self.time_of(pos);
            if time >= t1 {
                break;
            }
            if time >= t0 {
                beats.push((time, pos.beat == 0.0));
            }
            pos.beat += 1.0;
            if pos.beat >= self.signature_at_bar(pos.bar).numerator as f64 {
                pos = Position {
                    bar: pos.bar + 1,
                    beat: 0.0,
                };
            }
        }
        beats
    }

    /// Grid lines in `[t0, t1]`, at the finest level whose spacing is at least `min_px`
    /// pixels at the given zoom. The level is chosen per tempo region.
    pub fn grid_lines(&self, t0: f64, t1: f64, px_per_second: f64, min_px: f64) -> Vec<GridLine> {
        let segs = self.segments();
        let mut lines = Vec::new();
        for (i, seg) in segs.iter().enumerate() {
            let seg_start = if i == 0 {
                f64::NEG_INFINITY
            } else {
                seg.start_time
            };
            let seg_end = segs
                .get(i + 1)
                .map(|n| n.start_time)
                .unwrap_or(f64::INFINITY);
            let lo = t0.max(seg_start);
            let hi = t1.min(seg_end);
            if lo > hi {
                continue;
            }
            let level = seg.level(px_per_second, min_px);
            let first_bar = seg.start_bar + ((lo - seg.start_time) / seg.bar_dur).floor() as i64;
            let last_bar = seg.start_bar + ((hi - seg.start_time) / seg.bar_dur).ceil() as i64;
            let in_range = |t: f64| {
                t >= lo - 1e-9 && t <= hi + 1e-9 && (t < seg_end - 1e-9 || seg_end.is_infinite())
            };

            // Parts of a beat that get a line (0: bars only).
            let subs = match level {
                GridLevel::Parts(parts) => parts,
                GridLevel::Beats => 1,
                GridLevel::Bars(_) => 0,
            };
            if let GridLevel::Bars(step) = level {
                let mut bar = first_bar.div_euclid(step) * step;
                while bar <= last_bar {
                    let t = seg.start_time + (bar - seg.start_bar) as f64 * seg.bar_dur;
                    if in_range(t) {
                        lines.push(GridLine {
                            time: t,
                            kind: GridKind::Bar,
                            bar,
                        });
                    }
                    bar += step;
                }
            } else {
                for bar in first_bar..=last_bar {
                    let bar_time = seg.start_time + (bar - seg.start_bar) as f64 * seg.bar_dur;
                    for k in 0..seg.beats_per_bar * subs {
                        let t = bar_time + k as f64 * seg.beat_dur / subs as f64;
                        if !in_range(t) {
                            continue;
                        }
                        let kind = if k == 0 {
                            GridKind::Bar
                        } else if k % subs == 0 {
                            GridKind::Beat
                        } else {
                            GridKind::Sub
                        };
                        lines.push(GridLine { time: t, kind, bar });
                    }
                }
            }
        }
        lines
    }

    /// How fine the grid is around `time` at the given zoom (it can differ between tempo
    /// regions).
    pub fn grid_level(&self, time: f64, px_per_second: f64, min_px: f64) -> GridLevel {
        let segs = self.segments();
        segs.iter()
            .rev()
            .find(|s| s.start_time <= time)
            .unwrap_or(&segs[0])
            .level(px_per_second, min_px)
    }

    /// Snaps `time` to the nearest visible grid line (same level selection as [`grid_lines`]),
    /// and to the nearest bar line where only every few bars have a line: a step coarser
    /// than a bar would keep the start of most bars out of reach.
    pub fn snap(&self, time: f64, px_per_second: f64, min_px: f64) -> f64 {
        if let GridLevel::Bars(_) = self.grid_level(time, px_per_second, min_px) {
            return self.time_of_bar(self.bar_at(time).round());
        }
        let window = (min_px * 4.0 / px_per_second).max(0.05);
        let mut window = window;
        for _ in 0..12 {
            let lines = self.grid_lines(time - window, time + window, px_per_second, min_px);
            if let Some(best) = lines.iter().min_by(|a, b| {
                (a.time - time)
                    .abs()
                    .partial_cmp(&(b.time - time).abs())
                    .unwrap()
            }) {
                return best.time;
            }
            window *= 4.0;
        }
        time
    }

    /// Step in bars between bar-number labels so that they are at least `min_px` apart.
    pub fn label_step(&self, time: f64, px_per_second: f64, min_px: f64) -> i64 {
        let segs = self.segments();
        let seg = segs
            .iter()
            .rev()
            .find(|s| s.start_time <= time)
            .unwrap_or(&segs[0]);
        let bar_px = seg.bar_dur * px_per_second;
        let mut step = 1i64;
        while bar_px * (step as f64) < min_px && step < 1 << 20 {
            step *= 2;
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_count_in_of_several_bars_in_the_tempo_where_playback_starts() {
        // Bar 1 starts at 1 s; 120 BPM in 3/4, from bar 3 on 60 BPM in 6/8.
        let mut m = TempoMap::new(1.0, 120.0, 3, 4);
        m.set_tempo(2, 60.0);
        m.set_signature(2, 6, 8);
        let one = m.count_in(1.2, 1);
        assert_eq!((one.beats, one.beats_per_bar), (3, 3));
        assert!(close(one.beat_s, 0.5));
        let two = m.count_in(1.2, 2);
        assert_eq!((two.beats, two.beats_per_bar), (6, 3));
        assert!(close(two.beat_s, 0.5));
        // Four bars last four times as long as one.
        let four = m.count_in(3.9, 4);
        assert!(close(
            four.beats as f64 * four.beat_s,
            4.0 * one.beats as f64 * one.beat_s
        ));
        // In the later part: eighth notes, six to the bar, half as long as a quarter.
        let later = m.count_in(4.0, 3);
        assert_eq!((later.beats, later.beats_per_bar), (18, 6));
        assert!(close(later.beat_s, 0.5));
        // Before bar 1 the grid runs on backwards.
        assert_eq!(m.count_in(0.0, 2).beats, 6);
    }

    #[test]
    fn beats_in_a_range_with_their_downbeats() {
        // Bar 1 starts at 1 s; 120 BPM in 3/4, from bar 3 on 60 BPM in 4/4.
        let mut m = TempoMap::new(1.0, 120.0, 3, 4);
        m.set_tempo(2, 60.0);
        m.set_signature(2, 4, 4);
        let beats = m.beats(0.0, 6.5);
        let times: Vec<f64> = beats.iter().map(|b| b.0).collect();
        // The grid runs on before bar 1; then two bars of three, then beats a second apart.
        assert_eq!(
            times,
            [0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 6.0]
        );
        let downbeats: Vec<f64> = beats.iter().filter(|b| b.1).map(|b| b.0).collect();
        assert_eq!(downbeats, [1.0, 2.5, 4.0]);
        // The start is included, the end is not, and a range between beats starts after it.
        assert_eq!(m.beats(1.0, 1.5), [(1.0, true)]);
        assert_eq!(m.beats(1.1, 2.1), [(1.5, false), (2.0, false)]);
    }

    #[test]
    fn constant_tempo() {
        let m = TempoMap::new(1.0, 120.0, 4, 4);
        assert!(close(m.time_of_bar(0.0), 1.0));
        assert!(close(m.time_of_bar(1.0), 3.0));
        assert!(close(m.bar_at(5.0), 2.0));
        // before the first downbeat the grid extends backwards
        assert!(close(m.time_of_bar(-1.0), -1.0));
        assert!(close(m.bar_at(0.0), -0.5));
    }

    #[test]
    fn tempo_and_signature_changes() {
        let mut m = TempoMap::new(0.0, 120.0, 4, 4); // 2 s per bar
        m.set_tempo(4, 60.0); // from bar 4: 4 s per bar
        m.set_signature(6, 3, 4); // from bar 6: 3 s per bar
        m.set_signature(8, 6, 8); // from bar 8: 6 eighths at 60 bpm = 3 s per bar
        assert!(close(m.time_of_bar(4.0), 8.0));
        assert!(close(m.time_of_bar(6.0), 16.0));
        assert!(close(m.time_of_bar(8.0), 22.0));
        assert!(close(m.time_of_bar(9.0), 25.0));
        let p = m.position_at(17.0);
        assert_eq!(p.bar, 6);
        assert!(close(p.beat, 1.0));
        let p = m.position_at(22.5);
        assert_eq!(p.bar, 8);
        assert!(close(p.beat, 1.0)); // eighth-note beats, 0.5 s each
    }

    #[test]
    fn roundtrip_is_monotonic() {
        let mut m = TempoMap::new(0.37, 97.0, 7, 8);
        m.set_tempo(3, 143.5);
        m.set_signature(5, 5, 4);
        m.set_tempo(11, 61.0);
        let mut prev = f64::NEG_INFINITY;
        for i in -40..400 {
            let bar = i as f64 * 0.173;
            let t = m.time_of_bar(bar);
            assert!(t > prev);
            prev = t;
            assert!((m.bar_at(t) - bar).abs() < 1e-9, "bar {bar}");
            let p = m.position_at(t);
            assert!((m.time_of(p) - t).abs() < 1e-9);
        }
    }

    #[test]
    fn events_at_bar_zero_are_permanent() {
        let mut m = TempoMap::default();
        m.set_tempo(8, 90.0);
        m.remove_events_at(0);
        m.remove_events_at(8);
        assert_eq!(m.tempos().len(), 1);
        assert_eq!(m.signatures().len(), 1);
        m.set_tempo(0, 100.0);
        assert_eq!(m.tempo_at_bar(0), 100.0);
    }

    #[test]
    fn grid_level_follows_zoom() {
        let m = TempoMap::new(0.0, 120.0, 4, 4); // beat = 0.5 s, bar = 2 s
        // 100 px/s: beat = 50 px, sixteenth = 12.5 px -> sixteenths visible
        let lines = m.grid_lines(0.0, 2.0, 100.0, 12.0);
        assert_eq!(lines.len(), 17);
        assert_eq!(lines.iter().filter(|l| l.kind == GridKind::Bar).count(), 2);
        assert_eq!(lines.iter().filter(|l| l.kind == GridKind::Beat).count(), 3);
        // 30 px/s: beat = 15 px -> beats only
        let lines = m.grid_lines(0.0, 2.0, 30.0, 12.0);
        assert_eq!(lines.len(), 5);
        // 1 px/s: bar = 2 px -> every 8 bars (16 px)
        let lines = m.grid_lines(0.0, 64.0, 1.0, 12.0);
        assert!(
            lines
                .iter()
                .all(|l| l.kind == GridKind::Bar && l.bar % 8 == 0)
        );
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn grid_level_is_chosen_per_tempo_region() {
        let mut m = TempoMap::new(0.0, 60.0, 4, 4); // beat = 1 s
        m.set_tempo(2, 240.0); // beat = 0.25 s from t = 8 s
        let lines = m.grid_lines(0.0, 12.0, 20.0, 12.0); // 20 px per slow beat, 5 px per fast beat
        let slow: Vec<_> = lines.iter().filter(|l| l.time < 8.0).collect();
        let fast: Vec<_> = lines.iter().filter(|l| l.time >= 8.0).collect();
        assert!(slow.iter().any(|l| l.kind == GridKind::Beat));
        assert!(fast.iter().all(|l| l.kind == GridKind::Bar));
        // no duplicate line at the region boundary
        assert_eq!(lines.iter().filter(|l| close(l.time, 8.0)).count(), 1);
    }

    #[test]
    fn snapping() {
        let m = TempoMap::new(0.0, 120.0, 4, 4);
        assert!(close(m.snap(0.26, 30.0, 12.0), 0.5)); // beats visible
        assert!(close(m.snap(0.9, 1.0, 12.0), 0.0)); // only every 8th bar visible
        // What is snapped to follows the zoom: a beat is 0.5 s.
        assert_eq!(m.grid_level(3.0, 1.0, 12.0), GridLevel::Bars(8));
        assert_eq!(m.grid_level(3.0, 6.0, 12.0), GridLevel::Bars(1));
        assert_eq!(m.grid_level(3.0, 30.0, 12.0), GridLevel::Beats);
        assert_eq!(m.grid_level(3.0, 50.0, 12.0), GridLevel::Parts(2));
        assert_eq!(m.grid_level(3.0, 200.0, 12.0), GridLevel::Parts(4));
        assert!(close(m.snap(0.3, 200.0, 12.0), 0.25));
        // Never coarser than a bar (2 s), however far zoomed out; before bar 1 as well.
        assert!(close(m.snap(2.9, 1.0, 12.0), 2.0));
        assert!(close(m.snap(13.2, 0.1, 12.0), 14.0));
        assert!(close(m.snap(-2.7, 1.0, 12.0), -2.0));
        assert_eq!(m.nearest_bar(3.1), 2);
        assert_eq!(m.nearest_bar(-5.0), 0);
    }

    #[test]
    fn stepping_by_beats() {
        let mut m = TempoMap::new(0.0, 120.0, 4, 4); // beat = 0.5 s
        m.set_signature(2, 3, 4); // from 4 s on: 3 beats per bar
        assert!(close(m.step_beats(0.26, 1), 1.0)); // snaps to 0.5 first
        assert!(close(m.step_beats(0.0, -1), -0.5));
        assert!(close(m.step_beats(3.5, 1), 4.0)); // over the bar line
        assert!(close(m.step_beats(5.5, -4), 3.5)); // bar 2 has 3 beats, bar 1 has 4
        assert!(close(m.step_beats(5.0, 2), 6.0));
    }

    #[test]
    fn moving_events() {
        let mut m = TempoMap::new(0.0, 120.0, 4, 4);
        m.set_tempo(4, 90.0);
        m.set_signature(4, 3, 4);
        m.set_tempo(8, 100.0);
        assert!(!m.move_events(0, 2)); // bar 1 stays
        assert!(!m.move_events(4, 8)); // taken
        assert!(!m.move_events(5, 6)); // nothing there
        assert!(m.move_events(4, 6));
        assert_eq!(m.event_bars(), [0, 6, 8]);
        assert_eq!(m.tempo_at_bar(6), 90.0);
        let s = m.signature_at_bar(6);
        assert_eq!((s.numerator, s.denominator), (3, 4));
        assert_eq!(m.signature_at_bar(5).numerator, 4);
    }
}
