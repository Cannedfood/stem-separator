//! Chord recognition without a model: chroma per beat, matched against major and minor
//! triads, smoothed with a Viterbi pass. Knows 24 chords; sevenths, suspended chords and
//! the like are reported as the nearest triad.

use crate::key::NOTE_NAMES;
use crate::spectral::{Chroma, l2_normalize};

#[derive(Clone, Debug, PartialEq)]
pub struct ChordSpan {
    pub start_s: f64,
    pub end_s: f64,
    pub label: String,
}

const N_CHORDS: usize = 24;
/// State index for "no chord".
const NONE: usize = N_CHORDS;
/// Score of the "no chord" state; a triad has to match better than this.
const NONE_SCORE: f32 = 0.45;
/// How much the bass note counts towards the chord whose root it is.
const BASS_WEIGHT: f32 = 0.25;
/// Cost of changing chord between two beats, in score units.
const CHANGE_PENALTY: f32 = 0.12;
/// Beats quieter than this fraction of the median beat count as silence.
const SILENCE_RATIO: f32 = 0.03;

pub fn chord_label(index: usize) -> String {
    let root = NOTE_NAMES[index % 12];
    if index < 12 {
        root.to_string()
    } else {
        format!("{root}m")
    }
}

fn chord_tones(index: usize) -> [usize; 3] {
    let root = index % 12;
    let third = if index < 12 { 4 } else { 3 };
    [root, (root + third) % 12, (root + 7) % 12]
}

/// One chord per interval between consecutive `boundaries` (beat times), merged into spans.
/// `bass` is the chroma of the bass stem, if there is one.
#[profiling::function]
pub fn detect_chords(
    harmony: &Chroma,
    bass: Option<&Chroma>,
    boundaries: &[f64],
) -> Vec<ChordSpan> {
    if boundaries.len() < 2 {
        return Vec::new();
    }
    let n = boundaries.len() - 1;
    let mut energies = Vec::with_capacity(n);
    let mut scores: Vec<[f32; N_CHORDS + 1]> = Vec::with_capacity(n);
    for w in boundaries.windows(2) {
        let mut c = harmony.sum(w[0], w[1]);
        let energy = l2_normalize(&mut c) / ((w[1] - w[0]).max(1e-3) as f32);
        energies.push(energy);
        let b = bass.map(|b| {
            let mut v = b.sum(w[0], w[1]);
            l2_normalize(&mut v);
            v
        });
        let mut row = [0f32; N_CHORDS + 1];
        for (i, score) in row.iter_mut().take(N_CHORDS).enumerate() {
            let tones = chord_tones(i);
            *score = tones.iter().map(|t| c[*t]).sum::<f32>() / 3f32.sqrt();
            if let Some(b) = &b {
                *score += BASS_WEIGHT * b[tones[0]];
            }
        }
        row[NONE] = NONE_SCORE;
        scores.push(row);
    }
    let mut sorted = energies.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let silence = sorted[n / 2] * SILENCE_RATIO;
    for (row, e) in scores.iter_mut().zip(&energies) {
        if *e <= silence {
            row[..N_CHORDS].fill(0.0);
            row[NONE] = 1.0;
        }
    }

    // Viterbi: best path with a fixed cost for every change.
    let states = N_CHORDS + 1;
    let mut best = scores[0];
    let mut back = vec![[0u8; N_CHORDS + 1]; n];
    for t in 1..n {
        let (top, top_score) = best
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(i, s)| (i, *s))
            .unwrap();
        let mut next = [0f32; N_CHORDS + 1];
        for s in 0..states {
            let (from, value) = if best[s] >= top_score - CHANGE_PENALTY {
                (s, best[s])
            } else {
                (top, top_score - CHANGE_PENALTY)
            };
            next[s] = value + scores[t][s];
            back[t][s] = from as u8;
        }
        best = next;
    }
    let mut state = best
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i)
        .unwrap();
    let mut path = vec![0usize; n];
    for t in (0..n).rev() {
        path[t] = state;
        state = back[t][state] as usize;
    }

    let mut spans: Vec<ChordSpan> = Vec::new();
    for (t, &state) in path.iter().enumerate() {
        if state == NONE {
            continue;
        }
        let label = chord_label(state);
        match spans.last_mut() {
            Some(last) if last.label == label && (last.end_s - boundaries[t]).abs() < 1e-9 => {
                last.end_s = boundaries[t + 1]
            }
            _ => spans.push(ChordSpan {
                start_s: boundaries[t],
                end_s: boundaries[t + 1],
                label,
            }),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::{chroma, spectrogram, testing::tones};

    #[test]
    fn follows_a_progression() {
        // C – G – Am – F, two seconds each, then silence, beats every 0.5 s.
        let sr = 22050;
        let progression: [(&str, [f64; 3], f64); 4] = [
            ("C", [60.0, 64.0, 67.0], 36.0),
            ("G", [59.0, 62.0, 67.0], 43.0),
            ("Am", [57.0, 60.0, 64.0], 45.0),
            ("F", [60.0, 65.0, 69.0], 41.0),
        ];
        let (mut harmony, mut bass) = (Vec::new(), Vec::new());
        for (_, notes, root) in &progression {
            harmony.extend(tones(notes, 2.0, sr, 0.0));
            bass.extend(tones(&[*root], 2.0, sr, 0.0));
        }
        harmony.extend(vec![0.0; sr as usize * 2]);
        bass.extend(vec![0.0; sr as usize * 2]);
        let h = chroma(&spectrogram(&harmony, sr, 4096, 1024), 100.0, 2000.0, 0.0);
        let b = chroma(&spectrogram(&bass, sr, 8192, 1024), 40.0, 300.0, 0.0);
        let beats: Vec<f64> = (0..=20).map(|k| k as f64 * 0.5).collect();

        for bass in [Some(&b), None] {
            let spans = detect_chords(&h, bass, &beats);
            let labels: Vec<&str> = spans.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels, ["C", "G", "Am", "F"], "{spans:?}");
            for (i, s) in spans.iter().enumerate() {
                assert!(
                    (s.start_s - i as f64 * 2.0).abs() < 0.51
                        && (s.end_s - (i + 1) as f64 * 2.0).abs() < 0.51,
                    "{s:?}"
                );
            }
        }
    }
}
