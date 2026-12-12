//! Names the common drum beat that the drums of a song are closest to, stretch by stretch.
//!
//! Every bar is laid on a grid of sixteen steps (so only bars in four are looked at) and
//! compared with a short list of beats that drummers and producers have names for. The
//! song is then cut into stretches that stay with one beat. What is reported is the
//! nearest of those beats and how close it is, not what the drummer plays: a fill, a
//! ghost note or a beat that is not on the list comes out as the beat it resembles most,
//! with a low similarity. Beats in triplets (shuffles) are not on the list.
//!
//! The grid is that of the detected tempo. Where that is half or double of what a player
//! would count, the names are off in the same way: a rock beat counted at half its tempo
//! looks like a double-time beat.

use stem_core::store::{DRUM_KICK, DRUM_SNARE, DRUM_TOM, Note};

/// Steps in a bar.
const STEPS: usize = 16;

/// A beat on the list: its name and where the kick, the snare and the hi-hat (or any
/// cymbal) fall, as sixteen characters each, `x` for a hit.
struct Named {
    name: &'static str,
    kick: &'static str,
    snare: &'static str,
    hat: &'static str,
}

const BEATS: &[Named] = &[
    Named {
        name: "Rock beat",
        kick: "x.......x.......",
        snare: "....x.......x...",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Rock beat with a pickup kick",
        kick: "x.......x.x.....",
        snare: "....x.......x...",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Four on the floor",
        kick: "x...x...x...x...",
        snare: "....x.......x...",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Disco beat",
        kick: "x...x...x...x...",
        snare: "....x.......x...",
        hat: "..x...x...x...x.",
    },
    Named {
        name: "House beat",
        kick: "x...x...x...x...",
        snare: "................",
        hat: "..x...x...x...x.",
    },
    Named {
        name: "Half-time beat",
        kick: "x.........x.....",
        snare: "........x.......",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Double-time beat",
        kick: "x...x...x...x...",
        snare: "..x...x...x...x.",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Boom bap",
        kick: "x......x..x.....",
        snare: "....x.......x...",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Sixteenth-note groove",
        kick: "x.....x...x.....",
        snare: "....x.......x...",
        hat: "xxxxxxxxxxxxxxxx",
    },
    Named {
        name: "Motown beat",
        kick: "x.......x.......",
        snare: "x...x...x...x...",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "One drop",
        kick: "........x.......",
        snare: "........x.......",
        hat: "x.x.x.x.x.x.x.x.",
    },
    Named {
        name: "Trap beat",
        kick: "x.....x...x.....",
        snare: "........x.......",
        hat: "xxxxxxxxxxxxxxxx",
    },
    Named {
        name: "Breakbeat",
        kick: "x.x.......xx....",
        snare: "....x..x.x..x..x",
        hat: "x.x.x.x.x.x.x.x.",
    },
];

/// What a bar that matches nothing well counts as, against the similarities of the beats.
const NO_BEAT: f32 = 0.3;
/// What changing from one beat to another costs, in similarity summed over bars.
const SWITCH_PENALTY: f32 = 1.2;
/// How much the kick, the snare and the hi-hat count.
const WEIGHTS: [f32; 3] = [0.4, 0.4, 0.2];

/// A stretch of the song and the beat it is closest to.
#[derive(Clone, Debug, PartialEq)]
pub struct BeatSpan {
    pub start_s: f64,
    pub end_s: f64,
    pub name: String,
    /// How close the bars of the stretch are to that beat on average, 0 to 1.
    pub similarity: f32,
}

fn mask(pattern: &str) -> u16 {
    pattern
        .bytes()
        .enumerate()
        .fold(0, |m, (i, c)| if c == b'x' { m | 1 << i } else { m })
}

/// How alike two sets of steps are: what they share over what either has. Two empty sets
/// are alike.
fn alike(a: u16, b: u16) -> f32 {
    let either = (a | b).count_ones();
    if either == 0 {
        1.0
    } else {
        (a & b).count_ones() as f32 / either as f32
    }
}

/// The steps of a bar on which the kick, the snare and a hi-hat or cymbal are hit.
fn steps_of(hits: &[Note], start_s: f64, end_s: f64) -> [u16; 3] {
    let mut out = [0u16; 3];
    let step_s = (end_s - start_s) / STEPS as f64;
    for hit in hits {
        let at = (hit.start_s - start_s) / step_s;
        // A hit just before the bar line belongs to the first step of the bar.
        if !(-0.5..STEPS as f64 - 0.5).contains(&at) {
            continue;
        }
        let which = match hit.pitch {
            DRUM_KICK => 0,
            DRUM_SNARE => 1,
            // None of the beats has toms.
            DRUM_TOM => continue,
            _ => 2,
        };
        out[which] |= 1 << (at.round() as usize).min(STEPS - 1);
    }
    out
}

/// The beat each stretch of the song is closest to. `hits` are the drum hits in order of
/// time, `bars` the bars as `(start, end, whether the bar is in four)`. Stretches without
/// drums, or with drums that are like none of the beats, are left out.
#[profiling::function]
pub fn name_beats(hits: &[Note], bars: &[(f64, f64, bool)]) -> Vec<BeatSpan> {
    let n = bars.len();
    if n == 0 || hits.is_empty() {
        return Vec::new();
    }
    let named: Vec<[u16; 3]> = BEATS
        .iter()
        .map(|b| [mask(b.kick), mask(b.snare), mask(b.hat)])
        .collect();
    let none = BEATS.len();
    // How close each bar is to each beat; the last column is "none of them".
    let mut first_hit = 0;
    let scores: Vec<Vec<f32>> = bars
        .iter()
        .map(|(start, end, four)| {
            while first_hit < hits.len() && hits[first_hit].start_s < start - 0.1 {
                first_hit += 1;
            }
            let until = hits[first_hit..]
                .iter()
                .position(|h| h.start_s > *end)
                .map_or(hits.len(), |i| first_hit + i);
            let played = steps_of(&hits[first_hit..until], *start, *end);
            let mut row = vec![0f32; none + 1];
            let silent = played.iter().all(|m| *m == 0);
            if *four && !silent {
                for (slot, beat) in row.iter_mut().zip(&named) {
                    *slot = (0..3).map(|i| WEIGHTS[i] * alike(played[i], beat[i])).sum();
                }
                row[none] = NO_BEAT;
            } else {
                row[none] = 1.0;
            }
            row
        })
        .collect();

    // Best path (Viterbi) with a cost for every change of beat.
    let states = none + 1;
    let mut best = scores[0].clone();
    let mut back = vec![vec![0usize; states]; n];
    for t in 1..n {
        let top = (0..states)
            .max_by(|a, b| best[*a].total_cmp(&best[*b]))
            .unwrap();
        let mut next = vec![0f32; states];
        for s in 0..states {
            let from = if best[s] >= best[top] - SWITCH_PENALTY {
                s
            } else {
                top
            };
            let cost = if from == s { 0.0 } else { SWITCH_PENALTY };
            next[s] = best[from] - cost + scores[t][s];
            back[t][s] = from;
        }
        best = next;
    }
    let mut state = (0..states)
        .max_by(|a, b| best[*a].total_cmp(&best[*b]))
        .unwrap();
    let mut path = vec![0usize; n];
    for t in (0..n).rev() {
        path[t] = state;
        state = back[t][state];
    }

    let mut spans: Vec<(usize, usize, usize)> = Vec::new(); // first bar, bars, beat
    for (bar, beat) in path.iter().enumerate() {
        match spans.last_mut() {
            Some((_, len, b)) if b == beat => *len += 1,
            _ => spans.push((bar, 1, *beat)),
        }
    }
    spans
        .into_iter()
        .filter(|(_, _, beat)| *beat != none)
        .map(|(first, len, beat)| BeatSpan {
            start_s: bars[first].0,
            end_s: bars[first + len - 1].1,
            name: BEATS[beat].name.to_string(),
            similarity: scores[first..first + len]
                .iter()
                .map(|row| row[beat])
                .sum::<f32>()
                / len as f32,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use stem_core::store::DRUM_HAT;

    /// The hits of `bars` bars of two seconds each, from `first` on, playing the patterns.
    fn play(first: usize, bars: usize, kick: &str, snare: &str, hat: &str) -> Vec<Note> {
        let mut hits = Vec::new();
        for bar in first..first + bars {
            for (pattern, pitch) in [(kick, DRUM_KICK), (snare, DRUM_SNARE), (hat, DRUM_HAT)] {
                for (step, c) in pattern.bytes().enumerate() {
                    if c == b'x' {
                        // A little late, as a player is.
                        let start_s = bar as f64 * 2.0 + step as f64 * 0.125 + 0.01;
                        hits.push(Note {
                            stem: "drums".into(),
                            start_s,
                            end_s: start_s + 0.05,
                            pitch,
                            velocity: 1.0,
                        });
                    }
                }
            }
        }
        hits.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
        hits
    }

    #[test]
    fn names_the_beats_of_a_song_and_where_they_change() {
        let bars: Vec<(f64, f64, bool)> = (0..36)
            .map(|b| (b as f64 * 2.0, b as f64 * 2.0 + 2.0, true))
            .collect();
        // Eight bars of a rock beat (one of them a fill), four bars of nothing, twelve
        // bars of four on the floor with an extra kick here and there, twelve bars of
        // something that is like nothing on the list.
        let mut hits = play(
            0,
            5,
            "x.......x.......",
            "....x.......x...",
            "x.x.x.x.x.x.x.x.",
        );
        hits.extend(play(
            5,
            1,
            "x.......x.......",
            "....x...x.xxxxxx",
            "x.x.x.x.........",
        ));
        hits.extend(play(
            6,
            2,
            "x.......x.......",
            "....x.......x...",
            "x.x.x.x.x.x.x.x.",
        ));
        hits.extend(play(
            12,
            12,
            "x...x...x...x.x.",
            "....x.......x...",
            "x.x.x.x.x.x.x.x.",
        ));
        hits.extend(play(
            24,
            12,
            ".x.x.x.x.x.x.x.x",
            "xxx.............",
            "................",
        ));
        let found = name_beats(&hits, &bars);
        let got: Vec<(f64, f64, &str)> = found
            .iter()
            .map(|s| (s.start_s, s.end_s, s.name.as_str()))
            .collect();
        assert_eq!(
            got,
            [(0.0, 16.0, "Rock beat"), (24.0, 48.0, "Four on the floor")],
            "{found:?}"
        );
        assert!(found[0].similarity > 0.85 && found[0].similarity < 1.0);
        assert!(found[1].similarity > 0.8);
        // Bars that are not in four are not named, and neither is silence.
        let odd: Vec<(f64, f64, bool)> = bars.iter().map(|b| (b.0, b.1, false)).collect();
        assert!(name_beats(&hits, &odd).is_empty());
        assert!(name_beats(&[], &bars).is_empty());
    }
}
