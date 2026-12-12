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
#[profiling::function]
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

/// What is known about a detected section, for naming it.
#[derive(Clone, Debug)]
pub struct SectionFacts {
    pub group: usize,
    pub bars: usize,
    /// Mean level of the whole mix in the section.
    pub level_db: f32,
    /// Share of the section in which the vocals are heard; `None` without a vocal stem.
    pub vocals: Option<f32>,
}

/// A section counts as sung from this share of vocals on.
const SUNG: f32 = 0.3;
/// A part without vocals this far below the loudest part is a break rather than an instrumental.
const BREAK_DB: f32 = 8.0;

/// Names for detected sections, guessed from where the vocals are, which parts repeat and
/// how loud they are: the loudest sung part that repeats is the chorus, other sung parts are
/// verses (or a bridge, if one appears once late in the song), parts without vocals are
/// intro, outro, instrumental or break.
///
/// These are guesses. Without a vocal stem, or in a song without a repeating sung part,
/// sung parts keep the letters ("Part A").
pub fn name_sections(sections: &[SectionFacts]) -> Vec<String> {
    let letters = |s: &SectionFacts| format!("Part {}", group_name(s.group));
    let n = sections.len();
    if n == 0 || sections.iter().any(|s| s.vocals.is_none()) {
        return sections.iter().map(letters).collect();
    }
    let sung = |s: &SectionFacts| s.vocals.unwrap_or(0.0) >= SUNG;
    let groups = sections.iter().map(|s| s.group).max().unwrap_or(0) + 1;
    let of_group = |g: usize| sections.iter().filter(move |s| s.group == g);
    let occurrences = |g: usize| of_group(g).count();
    let group_sung = |g: usize| {
        let bars: usize = of_group(g).map(|s| s.bars).sum();
        let sung_bars: usize = of_group(g).filter(|s| sung(s)).map(|s| s.bars).sum();
        sung_bars * 2 > bars
    };
    let group_level = |g: usize| {
        let bars: usize = of_group(g).map(|s| s.bars).sum();
        of_group(g).map(|s| s.level_db * s.bars as f32).sum::<f32>() / bars.max(1) as f32
    };
    let chorus = (0..groups)
        .filter(|g| occurrences(*g) >= 2 && group_sung(*g))
        .max_by(|a, b| group_level(*a).total_cmp(&group_level(*b)));
    let loudest = sections
        .iter()
        .map(|s| s.level_db)
        .fold(f32::NEG_INFINITY, f32::max);
    let first_chorus = chorus.and_then(|c| sections.iter().position(|s| s.group == c));
    // Sung parts that appear once after the first chorus; a single one is the bridge.
    let late_singles: Vec<usize> = (0..n)
        .filter(|i| {
            let s = &sections[*i];
            sung(s)
                && Some(s.group) != chorus
                && occurrences(s.group) == 1
                && first_chorus.is_some_and(|c| *i > c)
                && *i + 1 < n
        })
        .collect();

    let mut names: Vec<String> = Vec::with_capacity(n);
    for (i, s) in sections.iter().enumerate() {
        let name = if !sung(s) {
            if i == 0 {
                "Intro"
            } else if i + 1 == n {
                "Outro"
            } else if s.level_db < loudest - BREAK_DB {
                "Break"
            } else {
                "Instrumental"
            }
            .to_string()
        } else if chorus.is_none() {
            letters(s)
        } else if Some(s.group) == chorus {
            "Chorus".to_string()
        } else if late_singles.len() == 1 && late_singles[0] == i {
            "Bridge".to_string()
        } else {
            "Verse".to_string()
        };
        names.push(name);
    }
    // Number the verses if there are several.
    if names.iter().filter(|x| *x == "Verse").count() > 1 {
        let mut k = 0;
        for name in names.iter_mut().filter(|x| *x == "Verse") {
            k += 1;
            *name = format!("Verse {k}");
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_vocals_repeats_and_level() {
        let s = |group: usize, bars: usize, level_db: f32, vocals: f32| SectionFacts {
            group,
            bars,
            level_db,
            vocals: Some(vocals),
        };
        let song = [
            s(0, 4, -20.0, 0.0),  // intro
            s(1, 16, -16.0, 0.8), // verse
            s(2, 8, -11.0, 0.9),  // chorus
            s(1, 16, -16.0, 0.8), // verse
            s(2, 8, -11.0, 0.9),  // chorus
            s(3, 8, -14.0, 0.7),  // sung once, late: bridge
            s(4, 8, -12.0, 0.05), // solo
            s(5, 4, -24.0, 0.0),  // quiet break
            s(2, 16, -10.0, 0.9), // chorus
            s(6, 6, -22.0, 0.1),  // outro
        ];
        assert_eq!(
            name_sections(&song),
            [
                "Intro",
                "Verse 1",
                "Chorus",
                "Verse 2",
                "Chorus",
                "Bridge",
                "Instrumental",
                "Break",
                "Chorus",
                "Outro"
            ]
        );
        // Nothing sung repeats: no guess about verse and chorus.
        let song = [
            s(0, 8, -20.0, 0.0),
            s(1, 16, -15.0, 0.9),
            s(2, 16, -12.0, 0.8),
        ];
        assert_eq!(name_sections(&song), ["Intro", "Part B", "Part C"]);
        // No vocal stem: letters only.
        let mut song = song.to_vec();
        song.iter_mut().for_each(|x| x.vocals = None);
        assert_eq!(name_sections(&song), ["Part A", "Part B", "Part C"]);
    }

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
