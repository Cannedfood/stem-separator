//! Scores the drum transcription against recordings whose hits people wrote down.
//!
//!   cargo run --release -p stem-analysis --example score -- <MDB Drums folder> [<split folder>]
//!
//! The folder is the `MDB Drums` folder of the dataset of that name
//! (github.com/CarlSouthall/MDBDrums; CC BY-NC-SA 4.0, so it is not part of this
//! repository): `audio/drum_only/<track>_Drum.wav` are drums alone, as a separated drum
//! stem is, and `annotations/subclass/<track>_subclass.txt` holds a time and a label per
//! hit. Nothing is written.
//!
//! With a split folder, the hits are not looked for in the drums as a whole but in
//! recordings of the pieces of the kit, as a model that splits drums makes them:
//! `<split folder>/<track>/<piece>.wav`, the pieces named as [`kind_of_piece`] knows them.
//!
//! A found hit counts if a hit of the same kind was written down within [`TOLERANCE_S`] of
//! it and no other found hit has claimed that one. Per kind it prints how many of the
//! found hits are right (precision), how many of the written ones were found (recall) and
//! F, which is high only if both are. The first table tells every kind apart; the second
//! only kick, snare and anything made of metal, which is what the detector could do
//! before it knew kinds of cymbals.

use std::path::Path;

use anyhow::{Context, Result, bail};
use stem_analysis::{drums, spectral};
use stem_audio::{AudioBuffer, decode, resample};
use stem_core::store::{DRUM_CRASH, DRUM_HAT, DRUM_KICK, DRUM_OPEN_HAT, DRUM_SNARE};

const RATE: u32 = 22050;
/// How far a found hit may be from the written one. 50 ms is what papers on drum
/// transcription mostly use.
const TOLERANCE_S: f64 = 0.05;

const KINDS: [&str; 7] = [
    "kick",
    "snare",
    "closed hi-hat",
    "open hi-hat",
    "ride",
    "crash",
    "tom",
];
const COARSE: [&str; 3] = ["kick", "snare", "cymbals"];

/// The kind (index into [`KINDS`]) a label of the dataset stands for; `None` for
/// percussion that is not part of a drum kit.
fn kind_of_label(label: &str) -> Option<usize> {
    Some(match label {
        "KD" => 0,
        // Every way of hitting a snare, the side stick included.
        "SD" | "SDB" | "SDD" | "SDF" | "SDG" | "SDNS" | "SST" => 1,
        "CHH" | "PHH" => 2,
        "OHH" => 3,
        "RDC" | "RDB" => 4,
        "CRC" | "CHC" | "SPC" => 5,
        "HIT" | "MHT" | "HFT" | "LFT" => 6,
        _ => return None,
    })
}

/// The kind a pitch of the detector stands for (General MIDI drums).
fn kind_of_pitch(pitch: u8) -> Option<usize> {
    Some(match pitch {
        DRUM_KICK => 0,
        DRUM_SNARE => 1,
        DRUM_HAT => 2,
        DRUM_OPEN_HAT => 3,
        51 | 53 | 59 => 4,
        DRUM_CRASH | 52 | 55 | 57 => 5,
        41 | 43 | 45 | 47 | 48 | 50 => 6,
        _ => return None,
    })
}

/// The kind a recording of one piece of the kit holds, by its file name. A recording of
/// all cymbals counts as hi-hats: only the second table is fair to it.
fn kind_of_piece(name: &str) -> Option<usize> {
    Some(match name {
        "kick" | "bombo" => 0,
        "snare" | "redoblante" => 1,
        "hh" | "cymbals" | "platillos" => 2,
        "ride" => 4,
        "crash" => 5,
        "toms" => 6,
        _ => return None,
    })
}

/// A hit in the split recording counts if it reaches this share of the loudest sample of
/// all of them.
const FLOOR: f32 = 0.05;

fn samples_of(file: &Path) -> Result<Vec<f32>> {
    let audio = decode::decode_file(file)?;
    let mono = spectral::mono(&audio);
    Ok(resample::resample(AudioBuffer::new(audio.sample_rate, 1, mono), RATE).samples)
}

/// The hits found in the recordings of the pieces of the kit in `folder`.
fn hits_of_split(folder: &Path) -> Result<Vec<(f64, usize)>> {
    let mut pieces = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(|| folder.display().to_string())? {
        let file = entry?.path();
        let name = file.file_stem().unwrap().to_string_lossy().to_string();
        if let Some(kind) = kind_of_piece(&name) {
            pieces.push((kind, name == "hh", samples_of(&file)?));
        }
    }
    let loudest = pieces
        .iter()
        .flat_map(|(_, _, s)| s.iter())
        .fold(0f32, |m, x| m.max(x.abs()));
    let mut hits = Vec::new();
    for (kind, hat, samples) in &pieces {
        for onset in drums::onsets(samples, RATE, FLOOR * loudest) {
            // An open hi-hat is told from a closed one by how long it rings.
            let kind = if *hat && onset.ring_s >= drums::OPEN_HAT_S {
                3
            } else {
                *kind
            };
            hits.push((onset.time_s, kind));
        }
    }
    Ok(hits)
}

fn coarse(kind: usize) -> Option<usize> {
    match kind {
        0 => Some(0),
        1 => Some(1),
        2..=5 => Some(2),
        _ => None,
    }
}

/// Right, found and written hits of one kind.
#[derive(Clone, Copy, Default)]
struct Count {
    right: usize,
    found: usize,
    written: usize,
}

impl Count {
    fn add(&mut self, other: Count) {
        self.right += other.right;
        self.found += other.found;
        self.written += other.written;
    }

    fn line(&self, name: &str) -> String {
        let share = |a: usize, b: usize| if b == 0 { 0.0 } else { a as f64 / b as f64 };
        let (p, r) = (
            share(self.right, self.found),
            share(self.right, self.written),
        );
        let f = if p + r == 0.0 {
            0.0
        } else {
            2.0 * p * r / (p + r)
        };
        format!(
            "  {name:<14} F {f:>4.2}   precision {p:>4.2}   recall {r:>4.2}   ({} found, {} written)",
            self.found, self.written
        )
    }
}

/// Pairs found with written times, both in order: each written hit can be claimed once,
/// by the earliest found hit within the tolerance.
fn count(found: &[f64], written: &[f64]) -> Count {
    let mut right = 0;
    let mut next = 0;
    for t in found {
        while next < written.len() && written[next] < t - TOLERANCE_S {
            next += 1;
        }
        if next < written.len() && written[next] <= t + TOLERANCE_S {
            right += 1;
            next += 1;
        }
    }
    Count {
        right,
        found: found.len(),
        written: written.len(),
    }
}

/// The times per group, in order. `group` says which group a kind belongs to.
fn grouped<const N: usize>(
    hits: &[(f64, usize)],
    group: impl Fn(usize) -> Option<usize>,
) -> [Vec<f64>; N] {
    let mut out: [Vec<f64>; N] = std::array::from_fn(|_| Vec::new());
    for (t, kind) in hits {
        if let Some(g) = group(*kind) {
            out[g].push(*t);
        }
    }
    for times in &mut out {
        times.sort_by(f64::total_cmp);
    }
    out
}

fn written(path: &Path) -> Result<Vec<(f64, usize)>> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let t: f64 = parts.next()?.parse().ok()?;
            Some((t, kind_of_label(parts.next()?)?))
        })
        .collect())
}

fn main() -> Result<()> {
    let Some(folder) = std::env::args().nth(1) else {
        bail!("usage: score <MDB Drums folder> [<split folder>]");
    };
    let split = std::env::args().nth(2);
    let folder = Path::new(&folder);
    let mut files: Vec<_> = std::fs::read_dir(folder.join("audio/drum_only"))
        .with_context(|| format!("no audio/drum_only in {}", folder.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "wav"))
        .collect();
    files.sort();

    let mut fine = [Count::default(); 7];
    let mut rough = [Count::default(); 3];
    for file in &files {
        let name = file.file_stem().unwrap().to_string_lossy();
        let track = name.trim_end_matches("_Drum");
        let truth = written(&folder.join(format!("annotations/subclass/{track}_subclass.txt")))?;
        let hits: Vec<(f64, usize)> = match &split {
            Some(split) => hits_of_split(&Path::new(split).join(track))?,
            None => drums::detect_hits(&samples_of(file)?, RATE, "drums")
                .iter()
                .filter_map(|n| Some((n.start_s, kind_of_pitch(n.pitch)?)))
                .collect(),
        };

        let (found, wrote): ([Vec<f64>; 3], [Vec<f64>; 3]) =
            (grouped(&hits, coarse), grouped(&truth, coarse));
        let mut of_track = Count::default();
        for g in 0..3 {
            let c = count(&found[g], &wrote[g]);
            rough[g].add(c);
            of_track.add(c);
        }
        println!("{}", of_track.line(track.trim_start_matches("MusicDelta_")));
        let (found, wrote): ([Vec<f64>; 7], [Vec<f64>; 7]) =
            (grouped(&hits, Some), grouped(&truth, Some));
        for k in 0..7 {
            fine[k].add(count(&found[k], &wrote[k]));
        }
    }

    println!("\nEvery kind told apart, {} recordings:", files.len());
    let mut all = Count::default();
    for (count, name) in fine.iter().zip(KINDS) {
        println!("{}", count.line(name));
        all.add(*count);
    }
    println!("{}", all.line("all"));
    println!("\nKick, snare and anything made of metal:");
    let mut all = Count::default();
    for (count, name) in rough.iter().zip(COARSE) {
        println!("{}", count.line(name));
        all.add(*count);
    }
    println!("{}", all.line("all"));
    Ok(())
}
