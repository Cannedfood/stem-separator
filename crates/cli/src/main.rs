//! Developer CLI for the non-UI parts of the app.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use stemsep_audio::engine::{Engine, Song};
use stemsep_audio::loader;
use stemsep_core::jobs::JobHandle;
use stemsep_core::{Settings, Store, scanner};
use stemsep_separator::{Demucs, models, pipeline};

fn read_f32(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Compares the Rust pipeline on one segment with the PyTorch reference written by
/// `tools/export/export.py --reference`.
fn parity(models_dir: &Path, name: &str) -> Result<()> {
    let mut demucs = Demucs::load(models_dir, name)?;
    let mix = read_f32(&models_dir.join(format!("reference/{name}_mix.f32")))?;
    let reference = read_f32(&models_dir.join(format!("reference/{name}_out.f32")))?;
    let t = Instant::now();
    let out = demucs.run_segment(&mix)?;
    let elapsed = t.elapsed();
    let seg = demucs.manifest.segment_samples;
    let mut max_err = 0f32;
    let mut max_ref = 0f32;
    for (s, o) in out.iter().enumerate() {
        let r = &reference[s * 2 * seg..(s + 1) * 2 * seg];
        for (a, b) in o.iter().zip(r) {
            max_err = max_err.max((a - b).abs());
            max_ref = max_ref.max(b.abs());
        }
    }
    println!(
        "parity: max abs err {max_err:.2e} (reference peak {max_ref:.3}); one {:.1}s segment took {:.2}s",
        seg as f64 / demucs.manifest.sample_rate as f64,
        elapsed.as_secs_f64()
    );
    if max_err > 2e-3 {
        bail!("parity check failed");
    }
    Ok(())
}

fn open() -> Result<(Settings, Store)> {
    let settings = Settings::load(&Settings::default_path())?;
    let store = Store::open(&settings.db_path())?;
    Ok((settings, store))
}

/// Runs `body` on a thread while printing the job's progress.
fn with_progress<T: Send + 'static>(body: impl FnOnce(&JobHandle) -> Result<T> + Send + 'static) -> Result<T> {
    let job = JobHandle::detached();
    let j = job.clone();
    let worker = std::thread::spawn(move || body(&j));
    let mut last = String::new();
    while !worker.is_finished() {
        let msg = job.message();
        if msg != last {
            eprintln!("  {msg}");
            last = msg;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    worker.join().map_err(|_| anyhow!("worker panicked"))?
}

fn load_song(store: &Store, track_id: i64, rate: u32) -> Result<Arc<Song>> {
    let sep = store.separation_for_track(track_id)?.ok_or_else(|| anyhow!("track {track_id} has no stems"))?;
    let paths: Vec<PathBuf> = sep.stems.iter().map(|s| s.path.clone()).collect();
    Ok(loader::load_song(&paths, rate)?.song)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match strs.as_slice() {
        ["parity", models_dir, name] => parity(&PathBuf::from(models_dir), name),
        ["install-model", src_dir, name] => {
            let (settings, _) = open()?;
            models::install_from_dir(Path::new(src_dir), &settings.models_dir(), name)?;
            println!("installed {name} into {}", settings.models_dir().display());
            Ok(())
        }
        ["scan", folder] => {
            let (_, store) = open()?;
            let folder = std::fs::canonicalize(folder)?;
            let report = with_progress(move |job| scanner::scan(&store, &[folder], job))?;
            println!(
                "found {}, added/updated {}, unchanged {}, missing {}, skipped {}",
                report.found,
                report.added_or_updated,
                report.unchanged,
                report.missing,
                report.skipped.len()
            );
            for (path, why) in &report.skipped {
                println!("  skipped {}: {why}", path.display());
            }
            Ok(())
        }
        ["list", rest @ ..] => {
            let (_, store) = open()?;
            for t in store.search_tracks(&rest.join(" "))? {
                println!(
                    "{:>5}  {}{} — {} [{}:{:02}]",
                    t.id,
                    if t.separated { "● " } else { "  " },
                    t.title,
                    t.artist,
                    t.duration_s as u64 / 60,
                    t.duration_s as u64 % 60
                );
            }
            Ok(())
        }
        ["separate", id, rest @ ..] => {
            let (settings, store) = open()?;
            let id: i64 = id.parse()?;
            let model = rest.first().map(|m| m.to_string()).unwrap_or_else(|| settings.separation.default_model.clone());
            let t = Instant::now();
            let sep = with_progress(move |job| pipeline::separate_track(&store, &settings, id, &model, job))?;
            println!("separated into {} stems in {:.1}s", sep.stems.len(), t.elapsed().as_secs_f64());
            for s in &sep.stems {
                println!("  {}", s.path.display());
            }
            Ok(())
        }
        ["play", id, rest @ ..] => {
            let (_, store) = open()?;
            let engine = Engine::new()?;
            let t = engine.transport().clone();
            let song = load_song(&store, id.parse()?, t.sample_rate())?;
            t.load(Some(song));
            if let [a, b] = rest {
                t.set_loop(Some((a.parse()?, b.parse()?)));
            }
            t.play();
            println!("playing at {} Hz (ctrl-c to stop)", t.sample_rate());
            while t.is_playing() {
                eprint!("\r{:7.2}s / {:.2}s ", t.position_s(), t.duration_s());
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        }
        _ => {
            eprintln!(
                "usage:\n  stemsep-cli parity <models_dir> <model>\n  stemsep-cli install-model <export_dir> <model>\n  \
                 stemsep-cli scan <folder>\n  stemsep-cli list [query]\n  stemsep-cli separate <track_id> [model]\n  \
                 stemsep-cli play <track_id> [loop_start_s loop_end_s]"
            );
            Ok(())
        }
    }
}
