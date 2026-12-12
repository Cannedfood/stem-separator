//! Musical key from the overall pitch-class distribution (Krumhansl-Schmuckler).

pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

const MAJOR: [f32; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR: [f32; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    /// Pitch class of the tonic, C = 0.
    pub tonic: usize,
    pub minor: bool,
    /// Correlation with the key profile minus that of the runner-up; roughly 0 (toss-up) to 0.5 (clear).
    pub confidence: f32,
}

impl Key {
    pub fn name(&self) -> String {
        format!(
            "{} {}",
            NOTE_NAMES[self.tonic],
            if self.minor { "minor" } else { "major" }
        )
    }
}

fn correlation(a: &[f32; 12], b: &[f32; 12], shift: usize) -> f32 {
    let mean_a = a.iter().sum::<f32>() / 12.0;
    let mean_b = b.iter().sum::<f32>() / 12.0;
    let (mut num, mut da, mut db) = (0f32, 0f32, 0f32);
    for i in 0..12 {
        let x = a[(i + shift) % 12] - mean_a;
        let y = b[i] - mean_b;
        num += x * y;
        da += x * x;
        db += y * y;
    }
    if da <= 0.0 || db <= 0.0 {
        0.0
    } else {
        num / (da * db).sqrt()
    }
}

/// `chroma` is the pitch-class energy summed over the whole song. `None` for silence.
#[profiling::function]
pub fn detect_key(chroma: &[f32; 12]) -> Option<Key> {
    if chroma.iter().sum::<f32>() <= 1e-9 {
        return None;
    }
    let mut scores: Vec<(f32, usize, bool)> = Vec::with_capacity(24);
    for tonic in 0..12 {
        scores.push((correlation(chroma, &MAJOR, tonic), tonic, false));
        scores.push((correlation(chroma, &MINOR, tonic), tonic, true));
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best, tonic, minor) = scores[0];
    Some(Key {
        tonic,
        minor,
        confidence: best - scores[1].0,
    })
}

/// Bars around a bar that its key is judged from.
const WINDOW_BARS: usize = 4;
/// What a change of key costs, in units of profile correlation summed over bars: the new
/// key has to fit better for a good dozen bars before a change is reported.
const SWITCH_PENALTY: f32 = 4.0;
/// A stretch in another key shorter than this is not reported.
const MIN_KEY_BARS: usize = 8;

fn key_at(index: usize) -> Key {
    Key {
        tonic: index / 2,
        minor: index % 2 == 1,
        confidence: 0.0,
    }
}

/// Keys that share their notes (C major and A minor) have the same signature.
fn signature(key: &Key) -> usize {
    if key.minor {
        (key.tonic + 3) % 12
    } else {
        key.tonic
    }
}

/// Stretches of the song in different keys, as `(first bar, key)`; empty if the song stays
/// in one key. `bars` holds the pitch-class energy of every bar, `global` the key of the
/// whole song.
///
/// Deliberately slow to report a change: the best path through the keys pays
/// [`SWITCH_PENALTY`] for every change, a move between a major key and its relative minor
/// does not count, and short stretches are absorbed.
#[profiling::function]
pub fn detect_key_changes(bars: &[[f32; 12]], global: Option<Key>) -> Vec<(usize, Key)> {
    let n = bars.len();
    if n < 2 * MIN_KEY_BARS {
        return Vec::new();
    }
    // How well each key fits around each bar.
    let mut fit = vec![[0f32; 24]; n];
    for (b, row) in fit.iter_mut().enumerate() {
        let from = b.saturating_sub(WINDOW_BARS / 2 - 1);
        let to = (b + WINDOW_BARS / 2 + 1).min(n);
        let mut sum = [0f32; 12];
        for bar in &bars[from..to] {
            sum.iter_mut().zip(bar).for_each(|(s, v)| *s += v);
        }
        if sum.iter().sum::<f32>() <= 1e-9 {
            continue;
        }
        for (k, slot) in row.iter_mut().enumerate() {
            let profile = if k % 2 == 1 { &MINOR } else { &MAJOR };
            *slot = correlation(&sum, profile, k / 2);
        }
    }
    // Best path (Viterbi).
    let mut score = fit[0];
    let mut back = vec![[0u8; 24]; n];
    for b in 1..n {
        let (best_k, best) = score
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, v)| (k, *v))
            .unwrap();
        let mut next = [0f32; 24];
        for k in 0..24 {
            let (from, value) = if score[k] >= best - SWITCH_PENALTY {
                (k, score[k])
            } else {
                (best_k, best - SWITCH_PENALTY)
            };
            back[b][k] = from as u8;
            next[k] = value + fit[b][k];
        }
        score = next;
    }
    let mut k = score
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(k, _)| k)
        .unwrap();
    let mut path = vec![0usize; n];
    for b in (0..n).rev() {
        path[b] = k;
        k = back[b][k] as usize;
    }

    // Runs of one signature; the relative major or minor is the same stretch.
    let mut runs: Vec<(usize, usize, Vec<usize>)> = Vec::new(); // start, signature, keys per bar
    for (b, k) in path.iter().enumerate() {
        let sig = signature(&key_at(*k));
        match runs.last_mut() {
            Some((_, s, keys)) if *s == sig => keys.push(*k),
            _ => runs.push((b, sig, vec![*k])),
        }
    }
    // Absorb short runs into their longer neighbour, then join equal neighbours.
    while runs.len() > 1 {
        let Some(i) = (0..runs.len())
            .filter(|i| runs[*i].2.len() < MIN_KEY_BARS)
            .min_by_key(|i| runs[*i].2.len())
        else {
            break;
        };
        let into = if i == 0 {
            1
        } else if i + 1 == runs.len() || runs[i - 1].2.len() >= runs[i + 1].2.len() {
            i - 1
        } else {
            i + 1
        };
        let (_, _, keys) = runs.remove(i);
        let into = if into > i { into - 1 } else { into };
        let filler = runs[into].2[0];
        runs[into].2.extend(std::iter::repeat_n(filler, keys.len()));
        if into >= i {
            runs[into].0 -= keys.len();
        }
        let mut j = 1;
        while j < runs.len() {
            if runs[j].1 == runs[j - 1].1 {
                let (_, _, keys) = runs.remove(j);
                runs[j - 1].2.extend(keys);
            } else {
                j += 1;
            }
        }
    }
    if runs.len() < 2 {
        return Vec::new();
    }
    runs.into_iter()
        .map(|(start, sig, keys)| {
            // Major or minor: the song's own key if it has this signature, else the majority.
            let key = match global {
                Some(g) if signature(&g) == sig => g,
                _ => {
                    let minor = keys.iter().filter(|k| *k % 2 == 1).count() * 2 > keys.len();
                    Key {
                        tonic: if minor { (sig + 9) % 12 } else { sig },
                        minor,
                        confidence: 0.0,
                    }
                }
            };
            (start, key)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_changes_need_to_last() {
        let major = [0, 2, 4, 5, 7, 9, 11];
        let w = [3.0, 1.0, 2.0, 1.2, 2.5, 1.0, 0.8];
        let bar = |tonic: usize, i: usize| {
            let mut c = scale_chroma(tonic, &major, &w);
            c[(tonic + i) % 12] += 0.3; // bars differ a little
            c
        };
        // 24 bars in C, 20 bars a whole tone up in D.
        let mut bars: Vec<[f32; 12]> = (0..24).map(|i| bar(0, i)).collect();
        bars.extend((0..20).map(|i| bar(2, i)));
        let global = detect_key(&scale_chroma(0, &major, &w));
        let changes = detect_key_changes(&bars, global);
        let got: Vec<(usize, String)> = changes.iter().map(|(b, k)| (*b, k.name())).collect();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], (0, "C major".to_string()));
        assert!(
            got[1].0.abs_diff(24) <= 1 && got[1].1 == "D major",
            "{got:?}"
        );

        // Three bars in D inside a song in C are not a key change.
        let mut bars: Vec<[f32; 12]> = (0..40).map(|i| bar(0, i)).collect();
        for b in bars.iter_mut().skip(20).take(3) {
            *b = bar(2, 0);
        }
        assert!(detect_key_changes(&bars, global).is_empty());

        // Neither is a chorus in the relative minor.
        let minor = [0, 2, 3, 5, 7, 8, 10];
        let mut bars: Vec<[f32; 12]> = (0..20).map(|i| bar(0, i)).collect();
        bars.extend((0..20).map(|_| scale_chroma(9, &minor, &w)));
        assert!(detect_key_changes(&bars, global).is_empty());
        assert!(detect_key_changes(&bars[..10], global).is_empty());
    }

    fn scale_chroma(tonic: usize, steps: &[usize], weights: &[f32]) -> [f32; 12] {
        let mut c = [0f32; 12];
        for (s, w) in steps.iter().zip(weights) {
            c[(tonic + s) % 12] = *w;
        }
        c
    }

    #[test]
    fn major_and_minor_keys() {
        let major = [0, 2, 4, 5, 7, 9, 11];
        let minor = [0, 2, 3, 5, 7, 8, 10];
        let w = [3.0, 1.0, 2.0, 1.2, 2.5, 1.0, 0.8];
        let k = detect_key(&scale_chroma(7, &major, &w)).unwrap();
        assert_eq!(k.name(), "G major");
        let k = detect_key(&scale_chroma(9, &minor, &w)).unwrap();
        assert_eq!(k.name(), "A minor");
        assert!(detect_key(&[0.0; 12]).is_none());
    }
}
