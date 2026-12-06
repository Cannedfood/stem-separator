//! Song structure without a model: one feature vector per bar (harmony and which stems
//! play how loudly), a self-similarity matrix over bars, boundaries where a checkerboard
//! kernel finds a change, and parts that sound alike grouped under the same letter.
//!
//! This finds *where* the song changes and which parts repeat. It does not know what a
//! verse or a chorus is.

#[derive(Clone, Debug, PartialEq)]
pub struct SectionSpan {
    /// First bar of the section and one past its last.
    pub start_bar: usize,
    pub end_bar: usize,
    /// Parts with the same group sound alike; numbered in order of first appearance.
    pub group: usize,
}

/// Bars on either side of a candidate boundary that are compared.
const KERNEL_BARS: usize = 8;
const MIN_SECTION_BARS: usize = 4;
/// Segments whose mean features correlate above this are the same part.
const SAME_GROUP: f32 = 0.6;

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na < 1e-9 || nb < 1e-9 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// `features[bar]` are equally long vectors. Returns nothing for songs too short to split.
pub fn detect_sections(features: &[Vec<f32>]) -> Vec<SectionSpan> {
    let n = features.len();
    if n < 2 * MIN_SECTION_BARS || features[0].is_empty() {
        return Vec::new();
    }
    // Centre every dimension so that similarity reflects how a bar differs from the average bar.
    let dims = features[0].len();
    let mut centred = features.to_vec();
    for d in 0..dims {
        let mean = features.iter().map(|f| f[d]).sum::<f32>() / n as f32;
        centred.iter_mut().for_each(|f| f[d] -= mean);
    }
    let mut sim = vec![0f32; n * n];
    for i in 0..n {
        for j in i..n {
            let s = cosine(&centred[i], &centred[j]);
            sim[i * n + j] = s;
            sim[j * n + i] = s;
        }
    }

    // Novelty at the line before bar `b`: similar within each side, dissimilar across.
    let l = KERNEL_BARS as isize;
    let taper = |d: isize| (-0.5 * (d as f32 / (l as f32 * 0.5)).powi(2)).exp();
    let mut novelty = vec![0f32; n];
    for (b, slot) in novelty.iter_mut().enumerate().skip(1) {
        let mut sum = 0f32;
        for i in -l..l {
            for j in -l..l {
                let (bi, bj) = (b as isize + i, b as isize + j);
                if bi < 0 || bj < 0 || bi >= n as isize || bj >= n as isize {
                    continue;
                }
                let sign = if (i < 0) == (j < 0) { 1.0 } else { -1.0 };
                // distance from the boundary: bars -1 and 0 are adjacent to it
                let (di, dj) = (
                    if i < 0 { -i - 1 } else { i },
                    if j < 0 { -j - 1 } else { j },
                );
                sum += sign * taper(di) * taper(dj) * sim[bi as usize * n + bj as usize];
            }
        }
        *slot = sum;
    }

    // Boundaries: the strongest local maxima, at least MIN_SECTION_BARS apart.
    let mean = novelty.iter().sum::<f32>() / n as f32;
    let std = (novelty.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / n as f32).sqrt();
    let threshold = mean + 0.5 * std;
    let mut candidates: Vec<usize> = (MIN_SECTION_BARS..=n - MIN_SECTION_BARS)
        .filter(|&b| {
            novelty[b] > threshold
                && novelty[b] >= novelty[b - 1]
                && (b + 1 >= n || novelty[b] >= novelty[b + 1])
        })
        .collect();
    candidates.sort_by(|a, b| novelty[*b].total_cmp(&novelty[*a]));
    let mut boundaries: Vec<usize> = vec![0, n];
    for c in candidates {
        if boundaries.iter().all(|b| b.abs_diff(c) >= MIN_SECTION_BARS) {
            boundaries.push(c);
        }
    }
    boundaries.sort_unstable();

    // Group segments that sound alike.
    let mut groups: Vec<Vec<f32>> = Vec::new();
    let mut out = Vec::new();
    for w in boundaries.windows(2) {
        let mut mean = vec![0f32; dims];
        for f in &centred[w[0]..w[1]] {
            for (m, v) in mean.iter_mut().zip(f) {
                *m += v / (w[1] - w[0]) as f32;
            }
        }
        let best = groups
            .iter()
            .enumerate()
            .map(|(g, centre)| (g, cosine(centre, &mean)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, s)| *s > SAME_GROUP);
        let group = match best {
            Some((g, _)) => g,
            None => {
                groups.push(mean);
                groups.len() - 1
            }
        };
        // A boundary between two segments of the same part is no boundary.
        match out.last_mut() {
            Some(SectionSpan {
                end_bar,
                group: last,
                ..
            }) if *last == group => *end_bar = w[1],
            _ => out.push(SectionSpan {
                start_bar: w[0],
                end_bar: w[1],
                group,
            }),
        }
    }
    out
}

/// "A", "B", … "Z", "AA", …
pub fn group_name(group: usize) -> String {
    let letter = (b'A' + (group % 26) as u8) as char;
    std::iter::repeat_n(letter, group / 26 + 1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_boundaries_and_repeats() {
        // A (12 bars) B (8) A (12) C (8), with a little bar-to-bar variation.
        let part = |kind: usize, bar: usize| -> Vec<f32> {
            let wobble = (bar % 3) as f32 * 0.03;
            match kind {
                0 => vec![1.0, 0.1 + wobble, 0.0, 0.2, 0.9],
                1 => vec![0.1, 1.0, 0.8 + wobble, 0.9, 0.1],
                _ => vec![0.0, 0.0 + wobble, 0.1, 1.0, 1.0],
            }
        };
        let layout = [(0, 12), (1, 8), (0, 12), (2, 8)];
        let mut features = Vec::new();
        for (kind, bars) in layout {
            for b in 0..bars {
                features.push(part(kind, b));
            }
        }
        let sections = detect_sections(&features);
        let got: Vec<(usize, usize, usize)> = sections
            .iter()
            .map(|s| (s.start_bar, s.end_bar, s.group))
            .collect();
        assert_eq!(got, [(0, 12, 0), (12, 20, 1), (20, 32, 0), (32, 40, 2)]);
        assert_eq!(group_name(0), "A");
        assert_eq!(group_name(27), "BB");
    }

    #[test]
    fn short_or_uniform_songs() {
        assert!(detect_sections(&vec![vec![1.0, 2.0]; 5]).is_empty());
        let uniform = detect_sections(&vec![vec![1.0, 2.0]; 40]);
        assert_eq!(uniform.len(), 1);
        assert_eq!((uniform[0].start_bar, uniform[0].end_bar), (0, 40));
    }
}
