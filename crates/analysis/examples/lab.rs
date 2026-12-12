//! A test bench for the detectors: runs them on songs that have been separated and prints
//! what they find next to what is stored, without writing anything.
//!
//!   cargo run --release -p stem-analysis --example lab -- [chords|keys|drums]… <Song.stems>…
//!
//! A song's folder is read as the app wrote it: `song.json`, `beats.json`, and the stems of
//! its first separation.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use stem_analysis::spectral::{self, Chroma};
use stem_analysis::{chords, drums, key};
use stem_audio::{AudioBuffer, decode, resample};

const RATE: u32 = 22050;

struct Song {
    title: String,
    stored_key: String,
    stored_chords: Vec<(f64, f64, String)>,
    stored_key_changes: Vec<(f64, String)>,
    beats: Vec<(f64, bool)>,
    /// Name and mono samples at [`RATE`].
    stems: Vec<(String, Vec<f32>)>,
    duration_s: f64,
}

fn json(path: &Path) -> Result<serde_json::Value> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    Ok(serde_json::from_str(&text)?)
}

fn load(dir: &Path) -> Result<Song> {
    let song = json(&dir.join("song.json"))?;
    let beats = json(&dir.join("beats.json"))
        .ok()
        .and_then(|b| b["beats"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|b| {
            (
                b["time_s"].as_f64().unwrap_or(0.0),
                b["downbeat"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    let separation = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("separation.json").is_file())
        .context("no separation")?;
    let mut stems = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&separation)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("ogg" | "flac" | "mp3" | "wav")
            )
        })
        .collect();
    files.sort();
    let mut duration_s = 0f64;
    for file in files {
        let audio = decode::decode_file(&file)?;
        duration_s = duration_s.max(audio.duration_s());
        let mono = spectral::mono(&audio);
        let samples =
            resample::resample(AudioBuffer::new(audio.sample_rate, 1, mono), RATE).samples;
        let name = file.file_stem().unwrap().to_string_lossy().to_string();
        stems.push((name, samples));
    }
    let spans = |v: &serde_json::Value| -> Vec<(f64, f64, String)> {
        v.as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|c| {
                (
                    c["start_s"].as_f64().unwrap_or(0.0),
                    c["end_s"].as_f64().unwrap_or(0.0),
                    c["label"]
                        .as_str()
                        .or(c["key"].as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect()
    };
    Ok(Song {
        title: format!(
            "{} – {}",
            song["source"]["artist"].as_str().unwrap_or(""),
            song["source"]["title"].as_str().unwrap_or("")
        ),
        stored_key: song["analysis"]["key"].as_str().unwrap_or("").to_string(),
        stored_chords: spans(&song["chords"]),
        stored_key_changes: spans(&song["key_changes"])
            .into_iter()
            .map(|(s, _, k)| (s, k))
            .collect(),
        beats,
        stems,
        duration_s,
    })
}

fn sum_of(song: &Song, keep: impl Fn(&str) -> bool) -> Vec<f32> {
    let len = song.stems.iter().map(|s| s.1.len()).max().unwrap_or(0);
    let mut sum = vec![0f32; len];
    for (name, samples) in &song.stems {
        if keep(name) {
            sum.iter_mut().zip(samples).for_each(|(o, v)| *o += v);
        }
    }
    sum
}

fn chroma_of(signal: &[f32]) -> (Chroma, f64) {
    let spec = spectral::spectrogram(signal, RATE, 4096, 1024);
    let tuning = spectral::estimate_tuning(&spec, 100.0, 2000.0);
    (spectral::chroma(&spec, 100.0, 2000.0, tuning), tuning)
}

/// The bars as `(start, end)`, from the downbeats.
fn bars(song: &Song) -> Vec<(f64, f64)> {
    let downs: Vec<f64> = song.beats.iter().filter(|b| b.1).map(|b| b.0).collect();
    downs
        .iter()
        .enumerate()
        .map(|(i, t)| (*t, downs.get(i + 1).copied().unwrap_or(song.duration_s)))
        .collect()
}

/// Chords written bar by bar: `| C . Am . |`.
fn chart(song: &Song, spans: &[(f64, f64, String)]) -> String {
    let beats: Vec<f64> = song.beats.iter().map(|b| b.0).collect();
    let mut out = String::new();
    let mut last = String::new();
    for (i, (t, down)) in song.beats.iter().enumerate() {
        if *down {
            out.push_str("| ");
        }
        let mid = (t + beats.get(i + 1).copied().unwrap_or(t + 0.5)) / 2.0;
        let label = spans
            .iter()
            .find(|s| s.0 <= mid && mid < s.1)
            .map(|s| s.2.clone())
            .unwrap_or_else(|| "-".into());
        if label == last {
            out.push_str(". ");
        } else {
            out.push_str(&label);
            out.push(' ');
            last = label;
        }
    }
    out
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let what: Vec<&str> = args
        .iter()
        .map(|a| a.as_str())
        .filter(|a| ["chords", "keys", "drums", "bars"].contains(a))
        .collect();
    let wants = |w: &str| what.is_empty() || what.contains(&w);
    for dir in args.iter().filter(|a| !what.contains(&a.as_str())) {
        let song = match load(Path::new(dir)) {
            Ok(song) => song,
            Err(e) => {
                eprintln!("{dir}: {e:#}");
                continue;
            }
        };
        println!("\n=== {} ({:.0} s)", song.title, song.duration_s);
        let pitched = sum_of(&song, |n| n != "drums");
        let (harmony, tuning) = chroma_of(&pitched);
        let bass = song.stems.iter().find(|s| s.0 == "bass").map(|s| {
            let spec = spectral::spectrogram(&s.1, RATE, 8192, 1024);
            spectral::chroma(&spec, 40.0, 300.0, tuning)
        });
        let mut boundaries: Vec<f64> = song.beats.iter().map(|b| b.0).collect();
        boundaries.push(song.duration_s);
        let (accompaniment, _) = chroma_of(&sum_of(&song, |n| n != "drums" && n != "vocals"));
        let found = chords::detect_chords(&accompaniment, bass.as_ref(), &boundaries);
        if wants("keys") {
            let global = key::detect_key_with_chords(&harmony, &found, song.duration_s);
            println!(
                "key: stored {} | now {} ({:.2}), tuning {tuning:+.0} cents",
                song.stored_key,
                global.map(|k| k.name()).unwrap_or_default(),
                global.map(|k| k.confidence).unwrap_or(0.0)
            );
            let bars = bars(&song);
            let changes = key::detect_key_changes(&bars, &harmony, &found, global);
            println!("key changes: stored {:?}", song.stored_key_changes);
            println!(
                "key changes: now {:?}",
                changes
                    .iter()
                    .map(|(bar, k)| (format!("bar {} ({:.0} s)", bar + 1, bars[*bar].0), k.name()))
                    .collect::<Vec<_>>()
            );
        }
        if wants("chords") {
            let found: Vec<(f64, f64, String)> = found
                .iter()
                .map(|c| (c.start_s, c.end_s, c.label.clone()))
                .collect();
            println!("chords stored: {}", chart(&song, &song.stored_chords));
            println!("chords now:    {}", chart(&song, &found));
        }
        if wants("drums")
            && let Some((_, samples)) = song.stems.iter().find(|s| s.0 == "drums")
        {
            let hits = drums::detect_hits(samples, RATE, "drums");
            let mut counts = std::collections::BTreeMap::new();
            for h in &hits {
                *counts.entry(h.pitch).or_insert(0usize) += 1;
            }
            println!("drum hits: {counts:?}");
            let bars = bars(&song);
            let grid: Vec<(f64, f64, bool)> = bars.iter().map(|b| (b.0, b.1, true)).collect();
            for beat in stem_analysis::drum_beats::name_beats(&hits, &grid) {
                println!(
                    "  {:>4.0}–{:<4.0} s  {} ({:.0}%)",
                    beat.start_s,
                    beat.end_s,
                    beat.name,
                    beat.similarity * 100.0
                );
            }
            if !args.iter().any(|a| a == "bars") {
                continue;
            }
            // Bars from the middle of the song, sixteen steps each.
            let names = [
                (36u8, "kick "),
                (38, "snare"),
                (42, "hat  "),
                (46, "open "),
                (49, "crash"),
                (45, "tom  "),
            ];
            for (b, (start, end)) in bars.iter().enumerate().skip(bars.len() / 3).take(6) {
                println!("bar {}", b + 1);
                for (pitch, name) in names {
                    let mut row = ['.'; 16];
                    let mut any = false;
                    for h in hits.iter().filter(|h| h.pitch == pitch) {
                        let at = (h.start_s - start) / (end - start) * 16.0;
                        if (-0.5..15.5).contains(&at) {
                            let cell = at.round() as usize;
                            let on = (at - at.round()).abs() < 0.3;
                            row[cell] = if on { 'x' } else { '?' };
                            any = true;
                        }
                    }
                    if any || pitch <= 42 {
                        println!("  {name} {}", row.iter().collect::<String>());
                    }
                }
            }
        }
    }
    Ok(())
}
