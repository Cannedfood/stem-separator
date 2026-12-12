//! Playback speed and pitch, independent of each other, for the playback engine.
//!
//! Two stages. The first changes the length without changing the pitch (WSOLA: short
//! windows of the song are overlapped at a different spacing, each moved a little to where
//! it lines up best with what was played before it). The second resamples, which changes
//! pitch and length together. Speed `s` and pitch ratio `r` are reached by stretching to
//! `s / r` of the song's rate and resampling by `r`.
//!
//! Made for the audio callback: everything is allocated in `new`, and the song is read
//! through a function of the frame position, so loops and gains stay with the caller.
//! Drums lose some of their attack at slow speeds; that is the price of this method.

/// Half the length of a window, in seconds: one window is added per this much output.
const HOP_S: f64 = 0.03;
/// How far a window may be moved from its place to line up, in seconds either way.
const SEARCH_S: f64 = 0.0125;
/// The resampling filter: zero crossings each side at full bandwidth, and table steps
/// between two of them.
const LOBES: usize = 8;
const TABLE_STEPS: usize = 128;

pub struct Stretcher {
    hop: usize,
    search: usize,
    window: Vec<f32>,
    /// The windows added so far that are not complete yet: one window long.
    ola: Vec<[f32; 2]>,
    /// Stretched frames waiting for the resampler, with the song position each stands for.
    fifo: Vec<[f32; 2]>,
    fifo_pos: Vec<u64>,
    /// Where in `fifo` the next output frame is read.
    read: f64,
    /// Where in the song the next window nominally starts.
    at: f64,
    /// Where the last window really started; `None` right after a reset.
    prev: Option<i64>,
    // Mono scratch for lining the next window up.
    target: Vec<f32>,
    region: Vec<f32>,
    /// One side of a Hann-windowed sinc.
    kernel: Vec<f32>,
}

impl Stretcher {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate as f64;
        let hop = ((HOP_S * sr) as usize).max(16);
        // A multiple of 4, so the coarse search tries the unmoved place.
        let search = (((SEARCH_S * sr) as usize) / 4).max(1) * 4;
        let n = hop * 2;
        let window = (0..n)
            .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32)
            .collect();
        let kernel = (0..=LOBES * TABLE_STEPS)
            .map(|i| {
                let x = i as f64 / TABLE_STEPS as f64;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let hann = 0.5 + 0.5 * (std::f64::consts::PI * x / LOBES as f64).cos();
                (sinc * hann) as f32
            })
            .collect();
        let capacity = n * 4 + 4096;
        Self {
            hop,
            search,
            window,
            ola: vec![[0.0; 2]; n],
            fifo: Vec::with_capacity(capacity),
            fifo_pos: Vec::with_capacity(capacity),
            read: 0.0,
            at: 0.0,
            prev: None,
            target: vec![0.0; hop],
            region: vec![0.0; hop + 2 * search],
            kernel,
        }
    }

    /// Starts afresh at a song position: nothing of what was played before is used.
    pub fn reset(&mut self, pos: u64) {
        self.ola.fill([0.0; 2]);
        self.fifo.clear();
        self.fifo_pos.clear();
        self.read = 0.0;
        self.at = pos as f64;
        self.prev = None;
    }

    /// The next output frame and the song position it stands for.
    ///
    /// `speed` is how fast the song moves (1 = as recorded), `pitch` the frequency ratio
    /// (1 = as recorded). `looped` is the loop as `(start, end)` in frames, if one is on:
    /// positions are kept inside it, and `src` must read a position past its end as the
    /// loop going round. `src` gives the song's frame at a position, silence outside it.
    pub fn next(
        &mut self,
        speed: f64,
        pitch: f64,
        looped: Option<(u64, u64)>,
        src: &mut impl FnMut(i64) -> [f32; 2],
    ) -> ([f32; 2], u64) {
        let pitch = pitch.clamp(0.25, 4.0);
        let rate = (speed / pitch).clamp(0.1, 8.0);
        // Pitching up reads the stretched signal faster: what would land above half the
        // sample rate is filtered out first.
        let cutoff = (1.0 / pitch).min(1.0);
        let reach = (LOBES as f64 / cutoff).ceil() as usize;
        while self.fifo.len() < self.read as usize + reach + 2 {
            self.add_window(rate, looped, src);
        }
        let i0 = self.read as usize;
        let frac = self.read - i0 as f64;
        let frame = if pitch == 1.0 && frac == 0.0 {
            self.fifo[i0]
        } else {
            let (mut l, mut r, mut sum) = (0f32, 0f32, 0f32);
            let first = (i0 + 1).saturating_sub(reach);
            for j in first..=i0 + reach {
                let x = (j as f64 - self.read).abs() * cutoff * TABLE_STEPS as f64;
                let k = x as usize;
                if k >= LOBES * TABLE_STEPS {
                    continue;
                }
                let t = (x - k as f64) as f32;
                let w = self.kernel[k] + (self.kernel[k + 1] - self.kernel[k]) * t;
                l += self.fifo[j][0] * w;
                r += self.fifo[j][1] * w;
                sum += w;
            }
            if sum.abs() > 1e-6 {
                [l / sum, r / sum]
            } else {
                [0.0; 2]
            }
        };
        let pos = self.fifo_pos[i0];
        self.read += pitch;
        // Let go of what the filter cannot reach any more, a good piece at a time.
        let done = (self.read as usize).saturating_sub(reach + 1);
        if done >= self.hop {
            self.fifo.drain(..done);
            self.fifo_pos.drain(..done);
            self.read -= done as f64;
        }
        (frame, pos)
    }

    /// Adds the next window of the song and hands the part that is complete to the fifo.
    fn add_window(
        &mut self,
        rate: f64,
        looped: Option<(u64, u64)>,
        src: &mut impl FnMut(i64) -> [f32; 2],
    ) {
        let hop = self.hop;
        let nominal = self.at.round() as i64;
        let start = match self.prev {
            None => nominal,
            Some(prev) => {
                // What would follow the last window if the song just went on: the new
                // window is put where it sounds most like that.
                for (i, t) in self.target.iter_mut().enumerate() {
                    let [l, r] = src(prev + (hop + i) as i64);
                    *t = l + r;
                }
                let base = nominal - self.search as i64;
                for (i, s) in self.region.iter_mut().enumerate() {
                    let [l, r] = src(base + i as i64);
                    *s = l + r;
                }
                base + best_offset(&self.region, &self.target, self.search) as i64
            }
        };
        for i in 0..hop * 2 {
            let [l, r] = src(start + i as i64);
            // The very first window has nothing before it to fade in over.
            let w = if self.prev.is_none() && i < hop {
                1.0
            } else {
                self.window[i]
            };
            self.ola[i][0] += l * w;
            self.ola[i][1] += r * w;
        }
        for i in 0..hop {
            let mut pos = self.at + rate * i as f64;
            if let Some((a, b)) = looped
                && pos >= b as f64
            {
                pos = a as f64 + (pos - b as f64) % ((b - a).max(1) as f64);
            }
            self.fifo.push(self.ola[i]);
            self.fifo_pos.push(pos.max(0.0) as u64);
        }
        self.ola.copy_within(hop.., 0);
        self.ola[hop..].fill([0.0; 2]);

        self.prev = Some(start);
        self.at += rate * hop as f64;
        if let Some((a, b)) = looped
            && self.at >= b as f64
        {
            let len = (b - a).max(1) as f64;
            let back = self.at - (a as f64 + (self.at - b as f64) % len);
            self.at -= back;
            self.prev = Some(start - back.round() as i64);
        }
    }
}

/// Where in `region` (`2 * search` longer than `target`) the target is matched best, by
/// normalised correlation: coarsely first, then around the best place. Silence, or
/// nothing better, leaves the middle.
fn best_offset(region: &[f32], target: &[f32], search: usize) -> usize {
    let score = |d: usize, stride: usize| -> f32 {
        let (mut dot, mut energy) = (0f32, 1e-9f32);
        for i in (0..target.len()).step_by(stride) {
            let s = region[d + i];
            dot += target[i] * s;
            energy += s * s;
        }
        dot / energy.sqrt()
    };
    let mut best = search;
    let mut best_score = score(search, 4);
    for d in (0..=2 * search).step_by(4) {
        let s = score(d, 4);
        if s > best_score {
            best = d;
            best_score = s;
        }
    }
    let coarse = best;
    let mut best_score = score(coarse, 2);
    for d in coarse.saturating_sub(3)..=(coarse + 3).min(2 * search) {
        let s = score(d, 2);
        if s > best_score {
            best = d;
            best_score = s;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 44100;

    fn sine(freq: f64) -> impl FnMut(i64) -> [f32; 2] {
        move |p| {
            if p < 0 {
                return [0.0; 2];
            }
            let s = (std::f64::consts::TAU * freq * p as f64 / SR as f64).sin() as f32 * 0.5;
            [s, s]
        }
    }

    /// Something without a period: every place in it sounds different.
    fn noise(p: i64) -> [f32; 2] {
        if p < 0 {
            return [0.0; 2];
        }
        let mut x = (p as u64).wrapping_mul(0x9E3779B97F4A7C15);
        x ^= x >> 29;
        x = x.wrapping_mul(0xBF58476D1CE4E5B9);
        x ^= x >> 32;
        let s = (x & 0xFFFF) as f32 / 32768.0 - 1.0;
        [s * 0.5, -s * 0.5]
    }

    fn run(
        st: &mut Stretcher,
        frames: usize,
        speed: f64,
        pitch: f64,
        looped: Option<(u64, u64)>,
        mut src: impl FnMut(i64) -> [f32; 2],
    ) -> (Vec<f32>, Vec<u64>) {
        let mut out = Vec::new();
        let mut pos = Vec::new();
        for _ in 0..frames {
            let (f, p) = st.next(speed, pitch, looped, &mut src);
            out.push(f[0]);
            pos.push(p);
        }
        (out, pos)
    }

    /// Frequency by counting the upward zero crossings.
    fn frequency(signal: &[f32]) -> f64 {
        let ups = signal
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        ups as f64 * SR as f64 / signal.len() as f64
    }

    fn rms(signal: &[f32]) -> f32 {
        (signal.iter().map(|s| s * s).sum::<f32>() / signal.len() as f32).sqrt()
    }

    #[test]
    fn at_normal_speed_and_pitch_the_song_comes_out_as_it_is() {
        let mut st = Stretcher::new(SR);
        st.reset(1000);
        let (out, pos) = run(&mut st, 20000, 1.0, 1.0, None, noise);
        for (i, (s, p)) in out.iter().zip(&pos).enumerate() {
            assert_eq!(*p, 1000 + i as u64);
            assert!((s - noise(*p as i64)[0]).abs() < 1e-5, "frame {i}");
        }
    }

    #[test]
    fn half_speed_takes_twice_as_long_at_the_same_pitch() {
        let mut st = Stretcher::new(SR);
        st.reset(0);
        let (out, pos) = run(&mut st, SR as usize * 2, 0.5, 1.0, None, sine(440.0));
        // Two seconds of output are one second of song.
        let end = *pos.last().unwrap() as f64;
        assert!((end - SR as f64).abs() < 100.0, "ended at {end}");
        assert!(pos.windows(2).all(|w| w[1] >= w[0]));
        assert!((frequency(&out) - 440.0).abs() < 3.0, "{}", frequency(&out));
        // The windows line up: no part is noticeably quieter than the rest.
        let whole = rms(&out);
        for piece in out.chunks(2048) {
            assert!((rms(piece) / whole - 1.0).abs() < 0.1);
        }
    }

    #[test]
    fn faster_keeps_the_pitch_too() {
        let mut st = Stretcher::new(SR);
        st.reset(0);
        let (out, pos) = run(&mut st, SR as usize, 1.5, 1.0, None, sine(440.0));
        let end = *pos.last().unwrap() as f64;
        assert!((end - 1.5 * SR as f64).abs() < 100.0, "ended at {end}");
        assert!((frequency(&out) - 440.0).abs() < 3.0, "{}", frequency(&out));
    }

    #[test]
    fn an_octave_up_at_the_same_speed() {
        let mut st = Stretcher::new(SR);
        st.reset(0);
        let (out, pos) = run(&mut st, SR as usize, 1.0, 2.0, None, sine(440.0));
        let end = *pos.last().unwrap() as f64;
        assert!((end - SR as f64).abs() < 200.0, "ended at {end}");
        assert!((frequency(&out) - 880.0).abs() < 6.0, "{}", frequency(&out));
        let whole = rms(&out[4096..]);
        assert!((whole / 0.3536 - 1.0).abs() < 0.1, "level {whole}");
    }

    #[test]
    fn a_fifth_down_and_slower_at_once() {
        let mut st = Stretcher::new(SR);
        st.reset(0);
        let ratio = 2f64.powf(-7.0 / 12.0);
        let (out, pos) = run(&mut st, SR as usize, 0.75, ratio, None, sine(440.0));
        let end = *pos.last().unwrap() as f64;
        assert!((end - 0.75 * SR as f64).abs() < 200.0, "ended at {end}");
        let want = 440.0 * ratio;
        assert!((frequency(&out) - want).abs() < 4.0, "{}", frequency(&out));
    }

    #[test]
    fn positions_stay_inside_a_loop() {
        let mut st = Stretcher::new(SR);
        st.reset(10_000);
        let (a, b) = (10_000u64, 30_000u64);
        let mut src = sine(440.0);
        let wrapped = move |p: i64| {
            let p = if p >= b as i64 {
                a as i64 + (p - b as i64) % (b - a) as i64
            } else {
                p
            };
            src(p)
        };
        let (_, pos) = run(&mut st, SR as usize * 2, 0.8, 1.0, Some((a, b)), wrapped);
        assert!(pos.iter().all(|p| (a..b).contains(p)));
        // It went round: 1.6 s of song in a loop of about 0.45 s.
        let wraps = pos.windows(2).filter(|w| w[1] < w[0]).count();
        assert_eq!(wraps, 3);
    }
}
