//! Chord recognition without a model: chroma per beat, matched against the chords it
//! knows, smoothed with a Viterbi pass.
//!
//! It knows, on every root, the major and minor triad, the power chord (root and fifth, no
//! third: `C5`), and the three common seventh chords (`C7`, `Cmaj7`, `Cm7`). Anything else
//! (suspended, diminished, extended chords) is reported as the nearest of these.
//!
//! A note played on an instrument also sounds at its overtones, which are other pitch
//! classes: the fifth above (third harmonic) and the major third above (fifth harmonic). A
//! plain triad therefore always shows some energy on its major seventh and ninth. The
//! chords are matched with that in mind (see [`template`]), so a seventh is only reported
//! when there is more of it than the overtones of the triad explain.

use crate::key::NOTE_NAMES;
use crate::spectral::{Chroma, l2_normalize};

#[derive(Clone, Debug, PartialEq)]
pub struct ChordSpan {
    pub start_s: f64,
    pub end_s: f64,
    pub label: String,
    /// Pitch class of the root, C = 0.
    pub root: usize,
    /// Whether the chord has a minor third, a major third (`Some(false)`) or none.
    pub minor: Option<bool>,
}

/// The kinds of chord on each root: the suffix of the name and the notes above the root.
const KINDS: [(&str, &[usize]); 6] = [
    ("", &[0, 4, 7]),
    ("m", &[0, 3, 7]),
    ("5", &[0, 7]),
    ("7", &[0, 4, 7, 10]),
    ("maj7", &[0, 4, 7, 11]),
    ("m7", &[0, 3, 7, 10]),
];
const N_CHORDS: usize = 12 * KINDS.len();
/// State index for "no chord".
const NONE: usize = N_CHORDS;
const STATES: usize = N_CHORDS + 1;
/// Score of the "no chord" state; a chord has to match better than this.
const NONE_SCORE: f32 = 0.45;
/// How much the bass note counts towards the chord whose root it is.
const BASS_WEIGHT: f32 = 0.25;
/// Cost of changing chord between two beats, in score units.
const CHANGE_PENALTY: f32 = 0.12;
/// Cost of changing only the kind of chord on the same root (C to C7).
const KIND_PENALTY: f32 = 0.2;
/// What a chord with a seventh has to match better by than its triad: a seventh that is
/// barely there is not worth reporting.
const SEVENTH_COST: f32 = 0.02;
/// How strongly a note sounds a fifth above itself and a major third above itself.
const OVERTONE_FIFTH: f32 = 0.3;
const OVERTONE_THIRD: f32 = 0.12;
/// Beats quieter than this fraction of the median beat count as silence.
const SILENCE_RATIO: f32 = 0.03;

pub fn chord_label(index: usize) -> String {
    format!("{}{}", NOTE_NAMES[index % 12], KINDS[index / 12].0)
}

/// What the chroma of a chord looks like: its notes and their overtones, as a unit vector.
fn template(index: usize) -> [f32; 12] {
    let root = index % 12;
    let mut t = [0f32; 12];
    for interval in KINDS[index / 12].1 {
        let note = (root + interval) % 12;
        t[note] += 1.0;
        t[(note + 7) % 12] += OVERTONE_FIFTH;
        t[(note + 4) % 12] += OVERTONE_THIRD;
    }
    l2_normalize(&mut t);
    t
}

/// One chord per interval between consecutive `boundaries` (beat times), merged into spans.
/// `harmony` is the chroma of what plays the chords (best without drums and singing),
/// `bass` the chroma of the bass stem, if there is one.
#[profiling::function]
pub fn detect_chords(
    harmony: &Chroma,
    bass: Option<&Chroma>,
    boundaries: &[f64],
) -> Vec<ChordSpan> {
    if boundaries.len() < 2 {
        return Vec::new();
    }
    let templates: Vec<[f32; 12]> = (0..N_CHORDS).map(template).collect();
    let n = boundaries.len() - 1;
    let mut energies = Vec::with_capacity(n);
    let mut scores: Vec<[f32; STATES]> = Vec::with_capacity(n);
    for w in boundaries.windows(2) {
        let mut c = harmony.sum(w[0], w[1]);
        let energy = l2_normalize(&mut c) / ((w[1] - w[0]).max(1e-3) as f32);
        energies.push(energy);
        let b = bass.map(|b| {
            let mut v = b.sum(w[0], w[1]);
            l2_normalize(&mut v);
            v
        });
        let mut row = [0f32; STATES];
        for (i, score) in row.iter_mut().take(N_CHORDS).enumerate() {
            *score = templates[i].iter().zip(&c).map(|(t, c)| t * c).sum();
            if KINDS[i / 12].1.len() > 3 {
                *score -= SEVENTH_COST;
            }
            if let Some(b) = &b {
                *score += BASS_WEIGHT * b[i % 12];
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

    // Viterbi: best path, with a cost for every change. Changing only the kind of chord
    // on a root costs more than moving to another root: the kinds on one root score
    // close to each other, and without that the path would flicker between them.
    let cost = |from: usize, to: usize| {
        if from == to {
            0.0
        } else if from != NONE && to != NONE && from % 12 == to % 12 {
            KIND_PENALTY
        } else {
            CHANGE_PENALTY
        }
    };
    let mut best = scores[0];
    let mut back = vec![[0u8; STATES]; n];
    for t in 1..n {
        let mut next = [0f32; STATES];
        for s in 0..STATES {
            let from = (0..STATES)
                .max_by(|a, b| (best[*a] - cost(*a, s)).total_cmp(&(best[*b] - cost(*b, s))))
                .unwrap();
            next[s] = best[from] - cost(from, s) + scores[t][s];
            back[t][s] = from as u8;
        }
        best = next;
    }
    let mut state = (0..STATES)
        .max_by(|a, b| best[*a].total_cmp(&best[*b]))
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
                root: state % 12,
                minor: match KINDS[state / 12].1[1] {
                    3 => Some(true),
                    4 => Some(false),
                    _ => None,
                },
            }),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::{chroma, spectrogram, testing::tones};

    /// The chords named for two seconds each of the given notes (MIDI numbers), with the
    /// bass on the first of `roots` and so on, and beats every half second.
    fn named(progression: &[(&[f64], f64)], with_bass: bool) -> Vec<String> {
        let sr = 22050;
        let (mut harmony, mut bass) = (Vec::new(), Vec::new());
        for (notes, root) in progression {
            harmony.extend(tones(notes, 2.0, sr, 0.0));
            bass.extend(tones(&[*root], 2.0, sr, 0.0));
        }
        let h = chroma(&spectrogram(&harmony, sr, 4096, 1024), 100.0, 2000.0, 0.0);
        let b = chroma(&spectrogram(&bass, sr, 8192, 1024), 40.0, 300.0, 0.0);
        let beats: Vec<f64> = (0..=progression.len() * 4)
            .map(|k| k as f64 * 0.5)
            .collect();
        detect_chords(&h, with_bass.then_some(&b), &beats)
            .into_iter()
            .map(|s| s.label)
            .collect()
    }

    #[test]
    fn tells_sevenths_and_power_chords_from_triads() {
        let progression: [(&[f64], f64); 6] = [
            (&[60.0, 64.0, 67.0], 36.0),       // C
            (&[60.0, 64.0, 67.0, 70.0], 36.0), // C7
            (&[60.0, 64.0, 67.0, 71.0], 36.0), // Cmaj7
            (&[57.0, 60.0, 64.0, 67.0], 45.0), // Am7
            (&[52.0, 59.0, 64.0], 40.0),       // E5
            (&[57.0, 60.0, 64.0], 45.0),       // Am
        ];
        for with_bass in [true, false] {
            assert_eq!(
                named(&progression, with_bass),
                ["C", "C7", "Cmaj7", "Am7", "E5", "Am"],
                "with bass: {with_bass}"
            );
        }
    }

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
