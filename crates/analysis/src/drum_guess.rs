//! Guesses where the hits of a drum kit's pieces are, from the hits drawn by hand.
//!
//! Every drawn hit marks an onset in the drum stem as an example of its piece of the kit,
//! and every other onset between the first and the last drawn hit of that piece as an example
//! of what the piece is not. From both, each piece gets a weight per frequency band: which
//! bands get loud when it is hit, and which do when something else is (the bands it shares
//! with others count for little). An onset anywhere in the song whose bands, weighted so,
//! come out on the piece's side is a guess.
//!
//! Two things the weights cannot say are added. An onset that has far more of what a piece
//! has than any drawn hit of it is something louder in the same bands, and no guess. And
//! where a hit of another piece is drawn that the piece never sounded together with among
//! its own drawn hits (two cymbals played with one hand, a tom and the snare), the sound is
//! taken to be that other piece's.
//!
//! Nothing here knows what a snare sounds like: a piece is whatever the drawn hits on its row
//! have in common. A piece with too few drawn hits gets no guesses.
//!
//! The hits drawn by hand need not be exactly on the onsets (they snap to the grid): each
//! takes the strongest onset within [`NEAR_S`] of it.

use crate::spectral::PitchSpectrogram;

/// How far below the loudest value of the stem a band counts as silent.
const RANGE_DB: f32 = 80.0;
/// An onset is a frame whose rise in loudness is above this share of all frames', and above
/// that of the [`PEAK_FRAMES`] frames on either side.
const ONSET_QUANTILE: f64 = 0.8;
const PEAK_FRAMES: usize = 3;
/// Bands averaged into one value of an onset's description: with two bands to a semitone,
/// two semitones.
const POOL: usize = 4;
/// How far from a drawn hit its onset may be, in seconds, and how close to a drawn hit an
/// onset is that hit's and no guess.
const NEAR_S: f64 = 0.06;
/// How much a second of distance from the drawn hit costs an onset, in units of its
/// strength, when a drawn hit has several onsets near it.
const DISTANCE_COST: f64 = 200.0;
/// A piece needs this many drawn hits, and this many other onsets among them, before it
/// gets guesses.
const MIN_EXAMPLES: usize = 4;
/// How strongly the weights are held small: more for fewer, noisier examples.
const RIDGE: f64 = 10.0;
/// The score from which an onset is a guess: 1 is a typical drawn hit of the piece, -1 a
/// typical other onset.
const MIN_SCORE: f64 = 0.2;
/// The score above which an onset is no guess either: it has far more of what the piece has
/// than any drawn hit of it, and so is something louder in the same bands (a crash, to an
/// open hi-hat). In the songs measured, no drawn hit scored above 1.6.
const MAX_SCORE: f64 = 2.0;
/// Two pieces are taken never to sound together when, of at least [`MIN_EXAMPLES`] onsets
/// of the one among the drawn hits of the other, less than this share had both (counting
/// one more with and one more without than there were, so that few onsets say little).
const TOGETHER_SHARE: f64 = 0.15;
/// Guesses of one piece closer together than this are one hit, the surest of them.
const APART_S: f64 = 0.07;

/// The onsets of a drum stem, each with a description of its sound: what the guesses are
/// made from. Small enough to keep while the song is open (the spectrogram is not).
pub struct Onsets {
    /// When each onset is, in seconds, in order.
    times: Vec<f64>,
    /// How strong each is: the rise in loudness over all bands.
    strengths: Vec<f64>,
    /// The description of each: per group of bands, how much louder it got and how loud it
    /// is right after. `dims` values per onset.
    features: Vec<f32>,
    dims: usize,
}

/// A hit the drawn ones suggest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guess {
    pub time_s: f64,
    /// The note of the piece of the kit (the row).
    pub pitch: u8,
    /// From 0 (just a guess) to 1 (as a typical drawn hit of the piece).
    pub confidence: f32,
}

impl Onsets {
    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    fn feature(&self, i: usize) -> &[f32] {
        &self.features[i * self.dims..(i + 1) * self.dims]
    }

    /// The onset a hit drawn at `time_s` is about: a strong one near it.
    fn near(&self, time_s: f64) -> Option<usize> {
        let first = self.times.partition_point(|t| *t < time_s - NEAR_S);
        (first..self.times.len())
            .take_while(|i| self.times[*i] <= time_s + NEAR_S)
            .max_by(|a, b| {
                let worth =
                    |i: usize| self.strengths[i] - DISTANCE_COST * (self.times[i] - time_s).abs();
                worth(*a).total_cmp(&worth(*b))
            })
    }
}

/// Finds the onsets in the spectrogram of a drum stem (two bands to a semitone, a frame
/// every 10 ms over a short window, as the drum editor shows).
#[profiling::function]
pub fn onsets(spec: &PitchSpectrogram) -> Onsets {
    let (frames, bands) = (spec.frames, spec.bands);
    let groups = bands / POOL;
    let dims = groups * 2;
    let mut out = Onsets {
        times: Vec::new(),
        strengths: Vec::new(),
        features: Vec::new(),
        dims,
    };
    if frames < 8 || groups == 0 {
        return out;
    }
    let top = spec.max_db();
    let level = |db: f32| ((db - top + RANGE_DB) / RANGE_DB).clamp(0.0, 1.0);
    // How much louder each frame is than the one before, over all bands.
    let rise = |t: usize| -> f64 {
        let (before, now) = (spec.frame(t - 1), spec.frame(t));
        now.iter()
            .zip(before)
            .map(|(n, b)| (level(*n) - level(*b)).max(0.0) as f64)
            .sum()
    };
    let flux: Vec<f64> = std::iter::once(0.0).chain((1..frames).map(rise)).collect();
    let mut sorted = flux.clone();
    sorted.sort_by(f64::total_cmp);
    let threshold = sorted[((frames - 1) as f64 * ONSET_QUANTILE) as usize];
    let mut after = vec![0f32; bands];
    let mut before = vec![0f32; bands];
    for t in 4..frames - 3 {
        let around = &flux[t - PEAK_FRAMES..=t + PEAK_FRAMES];
        if flux[t] < threshold || flux[t] <= 0.0 || around.iter().any(|f| *f > flux[t]) {
            continue;
        }
        // Loudest of the frames from the onset on, and of those before it.
        after.fill(0.0);
        before.fill(0.0);
        for frame in t..t + 3 {
            for (a, db) in after.iter_mut().zip(spec.frame(frame)) {
                *a = a.max(level(*db));
            }
        }
        for frame in t - 4..t - 1 {
            for (b, db) in before.iter_mut().zip(spec.frame(frame)) {
                *b = b.max(level(*db));
            }
        }
        out.times.push(t as f64 * spec.hop_s);
        out.strengths.push(flux[t]);
        for g in 0..groups {
            let range = g * POOL..(g + 1) * POOL;
            let rise: f32 = range.clone().map(|j| (after[j] - before[j]).max(0.0)).sum();
            out.features.push(rise / POOL as f32);
        }
        for g in 0..groups {
            let sum: f32 = after[g * POOL..(g + 1) * POOL].iter().sum();
            out.features.push(sum / POOL as f32);
        }
    }
    out
}

/// Guesses the hits that are not drawn yet, from those that are: `(time in seconds, note of
/// the piece)` each. In order of time.
#[profiling::function]
pub fn guess_hits(onsets: &Onsets, drawn: &[(f64, u8)]) -> Vec<Guess> {
    let mut pieces: Vec<u8> = drawn.iter().map(|d| d.1).collect();
    pieces.sort_unstable();
    pieces.dedup();
    // The drawn hits of each piece, in order of time.
    let times: Vec<Vec<f64>> = pieces
        .iter()
        .map(|pitch| {
            let mut times: Vec<f64> = drawn
                .iter()
                .filter(|d| d.1 == *pitch)
                .map(|d| d.0)
                .collect();
            times.sort_by(f64::total_cmp);
            times
        })
        .collect();
    let mut guesses: Vec<Guess> = (0..pieces.len())
        .flat_map(|i| {
            let others: Vec<&[f64]> = (0..pieces.len())
                .filter(|j| *j != i)
                .map(|j| times[j].as_slice())
                .collect();
            guess_piece(onsets, pieces[i], &times[i], &others)
        })
        .collect();
    guesses.sort_by(|a, b| a.time_s.total_cmp(&b.time_s).then(a.pitch.cmp(&b.pitch)));
    guesses
}

/// Whether one of `times` (in order) is within [`NEAR_S`] of `t`.
fn near_one(times: &[f64], t: f64) -> bool {
    let at = times.partition_point(|d| *d < t);
    [at.checked_sub(1), Some(at)]
        .into_iter()
        .flatten()
        .filter_map(|i| times.get(i))
        .any(|d| (d - t).abs() <= NEAR_S)
}

/// Whether a piece and another are taken never to sound together: `is` and `is_not` are the
/// onsets among the piece's drawn hits that are it and that are not, `other` the drawn hits
/// of the other piece.
fn never_together(onsets: &Onsets, is: &[usize], is_not: &[usize], other: &[f64]) -> bool {
    let with = |of: &[usize]| {
        of.iter()
            .filter(|i| near_one(other, onsets.times[**i]))
            .count()
    };
    let (both, only_other) = (with(is), with(is_not));
    let all = both + only_other;
    all >= MIN_EXAMPLES && ((both + 1) as f64) < TOGETHER_SHARE * (all + 2) as f64
}

/// The guesses for one piece, whose drawn hits are at `times` (in order); `others` are the
/// drawn hits of each other piece.
fn guess_piece(onsets: &Onsets, pitch: u8, times: &[f64], others: &[&[f64]]) -> Vec<Guess> {
    let (Some(first), Some(last)) = (times.first(), times.last()) else {
        return Vec::new();
    };
    let drawn_near = |t: f64| near_one(times, t);
    let mut is: Vec<usize> = times.iter().filter_map(|t| onsets.near(*t)).collect();
    is.sort_unstable();
    is.dedup();
    // Between the first and the last drawn hit, the piece is taken to be drawn wherever it
    // sounds: every other onset there is something else.
    let is_not: Vec<usize> = (0..onsets.len())
        .filter(|i| {
            let t = onsets.times[*i];
            t >= first - NEAR_S / 2.0
                && t <= last + NEAR_S / 2.0
                && is.binary_search(i).is_err()
                && !drawn_near(t)
        })
        .collect();
    if is.len() < MIN_EXAMPLES || is_not.len() < MIN_EXAMPLES {
        return Vec::new();
    }
    let Some(score) = weights(onsets, &is, &is_not) else {
        return Vec::new();
    };
    // Where a piece is drawn that this one never sounded together with, among its own drawn
    // hits, whatever sounds there is taken to be that piece's (one hand, one cymbal).
    let apart: Vec<&[f64]> = others
        .iter()
        .copied()
        .filter(|other| never_together(onsets, &is, &is_not, other))
        .collect();
    let mut found: Vec<Guess> = (0..onsets.len())
        .filter(|i| {
            let t = onsets.times[*i];
            !drawn_near(t) && !apart.iter().any(|other| near_one(other, t))
        })
        .filter_map(|i| {
            let s = score(onsets.feature(i));
            (s > MIN_SCORE && s <= MAX_SCORE).then(|| Guess {
                time_s: onsets.times[i],
                pitch,
                confidence: ((s - MIN_SCORE) / (1.0 - MIN_SCORE)).clamp(0.0, 1.0) as f32,
            })
        })
        .collect();
    // Of guesses too close together to be two hits, the surest stays.
    found.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
    let mut kept: Vec<Guess> = Vec::new();
    for guess in found {
        if kept
            .iter()
            .all(|k| (k.time_s - guess.time_s).abs() > APART_S)
        {
            kept.push(guess);
        }
    }
    kept
}

/// The weight of each value of an onset's description that best tells the onsets `is` from
/// the onsets `is_not` (a score of 1 for the first, of -1 for the others), both sides
/// counting the same however many each has: a least-squares fit, with the weights held
/// small. Returns the scoring of a description.
fn weights(onsets: &Onsets, is: &[usize], is_not: &[usize]) -> Option<impl Fn(&[f32]) -> f64> {
    let dims = onsets.dims;
    let examples = is.len() + is_not.len();
    let rows = || {
        let yes = is.iter().map(|i| (*i, 1.0, 0.5 / is.len() as f64));
        let no = is_not.iter().map(|i| (*i, -1.0, 0.5 / is_not.len() as f64));
        yes.chain(no)
    };
    // Each value is centred and scaled, so that loud bands do not count for more.
    let mut mean = vec![0f64; dims];
    for (i, _, w) in rows() {
        for (m, x) in mean.iter_mut().zip(onsets.feature(i)) {
            *m += w * *x as f64;
        }
    }
    let mut spread = vec![0f64; dims];
    for (i, _, w) in rows() {
        for ((s, m), x) in spread.iter_mut().zip(&mean).zip(onsets.feature(i)) {
            *s += w * (*x as f64 - m).powi(2);
        }
    }
    for s in &mut spread {
        *s = s.sqrt() + 1e-3;
    }
    // The normal equations: (Zᵀ W Z + ridge) weights = Zᵀ W y.
    let mut a = vec![0f64; dims * dims];
    let mut b = vec![0f64; dims];
    let mut z = vec![0f64; dims];
    for (i, y, w) in rows() {
        for (((z, x), m), s) in z.iter_mut().zip(onsets.feature(i)).zip(&mean).zip(&spread) {
            *z = (*x as f64 - m) / s;
        }
        for r in 0..dims {
            let wz = w * z[r];
            b[r] += wz * y;
            for c in r..dims {
                a[r * dims + c] += wz * z[c];
            }
        }
    }
    for r in 0..dims {
        for c in 0..r {
            a[r * dims + c] = a[c * dims + r];
        }
        a[r * dims + r] += RIDGE / examples as f64;
    }
    let solved = solve(a, b, dims)?;
    Some(move |feature: &[f32]| {
        feature
            .iter()
            .zip(&mean)
            .zip(&spread)
            .zip(&solved)
            .map(|(((x, m), s), w)| (*x as f64 - m) / s * w)
            .sum()
    })
}

/// Solves `a x = b` for a symmetric positive definite `a` of `n` rows (Cholesky).
fn solve(mut a: Vec<f64>, mut b: Vec<f64>, n: usize) -> Option<Vec<f64>> {
    for j in 0..n {
        let mut d = a[j * n + j];
        for k in 0..j {
            d -= a[j * n + k] * a[j * n + k];
        }
        if d <= 0.0 {
            return None;
        }
        let d = d.sqrt();
        a[j * n + j] = d;
        for i in j + 1..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k];
            }
            a[i * n + j] = s / d;
        }
    }
    // L y = b, then Lᵀ x = y.
    for i in 0..n {
        for k in 0..i {
            b[i] -= a[i * n + k] * b[k];
        }
        b[i] /= a[i * n + i];
    }
    for i in (0..n).rev() {
        for k in i + 1..n {
            b[i] -= a[k * n + i] * b[k];
        }
        b[i] /= a[i * n + i];
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::pitch_spectrogram;

    const RATE: u32 = 44100;

    /// A short decaying tone at `hz`, starting at `at_s`.
    fn hit(x: &mut [f32], at_s: f64, hz: f64) {
        let start = (at_s * RATE as f64) as usize;
        for n in 0..(0.08 * RATE as f64) as usize {
            let t = n as f64 / RATE as f64;
            x[start + n] +=
                ((-t * 60.0).exp() * (2.0 * std::f64::consts::PI * hz * t).sin()) as f32;
        }
    }

    /// Two drums taking turns, a low and a high one, sometimes together; the first half
    /// drawn (a little off the onsets), the second half to be guessed.
    #[test]
    fn the_second_half_is_guessed_from_the_first() {
        let mut x = vec![0f32; RATE as usize * 21];
        let (mut low, mut high) = (Vec::new(), Vec::new());
        for k in 0..80 {
            let t = 0.5 + k as f64 * 0.25;
            if k % 2 == 0 || k % 5 == 0 {
                hit(&mut x, t, 110.0);
                low.push(t);
            }
            if k % 2 == 1 || k % 7 == 0 {
                hit(&mut x, t, 2400.0);
                high.push(t);
            }
        }
        let spec = pitch_spectrogram(&x, RATE, 0.01, 0.023, (24.0, 132.0), 2);
        let onsets = onsets(&spec);
        assert!(onsets.len() >= 75, "{} onsets", onsets.len());

        let drawn: Vec<(f64, u8)> = low
            .iter()
            .map(|t| (*t, 36))
            .chain(high.iter().map(|t| (*t, 42)))
            .filter(|(t, _)| *t < 10.0)
            .map(|(t, p)| (t + 0.02, p))
            .collect();
        let guesses = guess_hits(&onsets, &drawn);
        for (pitch, truth) in [(36, &low), (42, &high)] {
            let guessed: Vec<f64> = guesses
                .iter()
                .filter(|g| g.pitch == pitch)
                .map(|g| g.time_s)
                .collect();
            let rest: Vec<f64> = truth.iter().copied().filter(|t| *t >= 10.0).collect();
            for t in &rest {
                assert!(
                    guessed.iter().any(|g| (g - t).abs() < 0.03),
                    "no guess for {pitch} at {t}: {guessed:?}"
                );
            }
            assert_eq!(guessed.len(), rest.len(), "{pitch}: {guessed:?}");
        }
    }

    /// Onsets a quarter of a second apart, all sounding the same.
    fn even_onsets(count: usize) -> Onsets {
        Onsets {
            times: (0..count).map(|k| k as f64 * 0.25).collect(),
            strengths: vec![1.0; count],
            features: vec![1.0; count],
            dims: 1,
        }
    }

    #[test]
    fn pieces_that_alternate_are_never_together_and_those_that_coincide_are() {
        let onsets = even_onsets(40);
        // The piece is on the even onsets up to the 20th.
        let is: Vec<usize> = (0..20).step_by(2).collect();
        let is_not: Vec<usize> = (1..20).step_by(2).collect();
        let odd: Vec<f64> = (1..40).step_by(2).map(|k| k as f64 * 0.25).collect();
        let every_fourth: Vec<f64> = (0..40).step_by(4).map(|k| k as f64 * 0.25).collect();
        assert!(never_together(&onsets, &is, &is_not, &odd));
        assert!(!never_together(&onsets, &is, &is_not, &every_fourth));
        // Too few onsets of the other piece say nothing.
        assert!(!never_together(&onsets, &is, &is_not, &odd[..3]));
    }

    #[test]
    fn a_piece_with_few_drawn_hits_gets_no_guesses() {
        let mut x = vec![0f32; RATE as usize * 6];
        for k in 0..20 {
            hit(
                &mut x,
                0.5 + k as f64 * 0.25,
                if k % 2 == 0 { 110.0 } else { 2400.0 },
            );
        }
        let spec = pitch_spectrogram(&x, RATE, 0.01, 0.023, (24.0, 132.0), 2);
        let onsets = onsets(&spec);
        assert!(guess_hits(&onsets, &[(0.5, 36), (1.0, 36), (1.5, 36)]).is_empty());
    }
}
