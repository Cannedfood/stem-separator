//! Measures the guessed drum hits (`stem_analysis::drum_guess`) against hits drawn by hand:
//! the hits before a time are given, those after it are to be guessed.
//!
//!   cargo run -p stem-cli --example drum_guesses -- <song folder> <drawn before, s> <until, s> [known]
//!
//! `<song folder>` is a song's folder in the stems folder (it has `notes.json` and a folder
//! per model with `drums.*`). With `known`, the hits of the other pieces are given also
//! after the time, as when they were drawn or accepted there already. For each piece it
//! prints how many of the hits drawn in the stretch were guessed (within 60 ms) and how
//! many guesses there have no drawn hit.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use stem_analysis::drum_guess::{guess_hits, onsets};
use stem_analysis::spectral::{mono, pitch_spectrogram};
use stem_core::store::song_files::{self, NotesFile};

const NEAR_S: f64 = 0.06;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, from, until, rest @ ..] = args.as_slice() else {
        bail!("usage: drum_guesses <song folder> <drawn before, s> <until, s> [known]");
    };
    let (from, until): (f64, f64) = (from.parse()?, until.parse()?);
    let known = rest.first().is_some_and(|a| a == "known");
    let folder = Path::new(folder);
    let notes: NotesFile =
        song_files::read(&folder.join("notes.json"))?.context("no notes.json")?;
    let hits: Vec<(f64, u8)> = notes
        .stems
        .get("drums")
        .context("no drum hits")?
        .iter()
        .map(|n| (n.start_s, n.pitch))
        .collect();
    let name = |pitch: u8| {
        let kit = notes.kits.get("drums");
        kit.and_then(|k| k.iter().find(|p| p.pitch == pitch))
            .map_or_else(|| pitch.to_string(), |p| p.name.clone())
    };

    let audio = stem_audio::decode::decode_file(&drums_file(folder)?)?;
    // As the drum editor makes it (`crates/app/src/daw/spectrum.rs`).
    let spec = pitch_spectrogram(
        &mono(&audio),
        audio.sample_rate,
        0.01,
        0.023,
        (24.0, 132.0),
        2,
    );
    let onsets = onsets(&spec);

    let mut pieces: Vec<u8> = hits.iter().filter(|h| h.0 < from).map(|h| h.1).collect();
    pieces.sort_unstable();
    pieces.dedup();
    let (mut all_found, mut all_drawn, mut all_wrong) = (0, 0, 0);
    for piece in pieces {
        // What is given: everything before the time, and with `known` the other pieces
        // after it too.
        let given: Vec<(f64, u8)> = hits
            .iter()
            .copied()
            .filter(|h| h.0 < from || (known && h.1 != piece))
            .collect();
        let guessed: Vec<f64> = guess_hits(&onsets, &given)
            .iter()
            .filter(|g| g.pitch == piece && g.time_s >= from && g.time_s < until)
            .map(|g| g.time_s)
            .collect();
        let drawn: Vec<f64> = hits
            .iter()
            .filter(|h| h.1 == piece && h.0 >= from && h.0 < until)
            .map(|h| h.0)
            .collect();
        let near = |of: &[f64], t: f64| of.iter().any(|o| (o - t).abs() <= NEAR_S);
        let found = drawn.iter().filter(|t| near(&guessed, **t)).count();
        let wrong = guessed.iter().filter(|t| !near(&drawn, **t)).count();
        let examples = hits.iter().filter(|h| h.1 == piece && h.0 < from).count();
        println!(
            "{:16} {examples:3} given: found {found}/{}, wrong {wrong}",
            name(piece),
            drawn.len()
        );
        all_found += found;
        all_drawn += drawn.len();
        all_wrong += wrong;
    }
    println!(
        "{:16}            found {all_found}/{all_drawn}, wrong {all_wrong}",
        "all"
    );
    Ok(())
}

/// The drum stem in a song's folder: `drums.*` that is audio, in the first model's folder.
fn drums_file(folder: &Path) -> Result<PathBuf> {
    for model in std::fs::read_dir(folder)?.flatten() {
        let Ok(files) = std::fs::read_dir(model.path()) else {
            continue;
        };
        for file in files.flatten().map(|f| f.path()) {
            let audio = matches!(
                file.extension().and_then(|e| e.to_str()),
                Some("ogg" | "flac" | "wav" | "mp3")
            );
            if audio && file.file_stem().is_some_and(|s| s == "drums") {
                return Ok(file);
            }
        }
    }
    bail!("no drums.* in a folder of {}", folder.display())
}
