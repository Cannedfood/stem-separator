//! Developer CLI for the non-UI parts of the app.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use stem_audio::engine::{Engine, Song};
use stem_audio::loader;
use stem_core::drum_kit::NoteMap;
use stem_core::jobs::JobHandle;
use stem_core::{Settings, Store, scanner};
use stem_separation::{Demucs, Device, models, pipeline};

fn read_f32(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect())
}

/// Compares the Rust pipeline on one segment with the PyTorch reference written by
/// `tools/export/export.py --reference`.
fn parity(models_dir: &Path, name: &str, device: Device) -> Result<()> {
    let t = Instant::now();
    let mut demucs = Demucs::load(models_dir, name, device)?;
    println!(
        "loaded on {} in {:.2}s",
        demucs.device().label(),
        t.elapsed().as_secs_f64()
    );
    let mix = read_f32(&models_dir.join(format!("reference/{name}_mix.f32")))?;
    let reference = read_f32(&models_dir.join(format!("reference/{name}_out.f32")))?;
    let t = Instant::now();
    let out = demucs.run_segment(&mix)?;
    let first = t.elapsed();
    // The first run on a GPU includes shader compilation; time a second one as well.
    let t = Instant::now();
    demucs.run_segment(&mix)?;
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
        "parity: max abs err {max_err:.2e} (reference peak {max_ref:.3}); one {:.1}s segment took {:.2}s (first run {:.2}s)",
        seg as f64 / demucs.manifest.sample_rate as f64,
        elapsed.as_secs_f64(),
        first.as_secs_f64()
    );
    if max_err > 2e-3 {
        bail!("parity check failed");
    }
    Ok(())
}

/// Times the separation of `seconds` of noise, to compare devices without touching the library.
fn bench(models_dir: &Path, name: &str, device: Device, seconds: f64) -> Result<()> {
    let t = Instant::now();
    let mut demucs = Demucs::load(models_dir, name, device)?;
    println!(
        "loaded on {} in {:.2}s",
        demucs.device().label(),
        t.elapsed().as_secs_f64()
    );
    let rate = demucs.manifest.sample_rate;
    let mut state = 0x2545_f491u32;
    let samples: Vec<f32> = (0..(seconds * rate as f64) as usize * 2)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        })
        .collect();
    let audio = stem_audio::AudioBuffer::new(rate, 2, samples);
    let t = Instant::now();
    demucs.separate(&audio, |_| true)?;
    let elapsed = t.elapsed().as_secs_f64();
    println!(
        "separated {seconds:.0}s of audio in {elapsed:.1}s ({:.1}x real time)",
        seconds / elapsed
    );
    Ok(())
}

fn open() -> Result<(Settings, Arc<Store>)> {
    let settings = Settings::load(&Settings::default_path())?;
    let store = Arc::new(Store::open(&settings.db_path(), &settings.library_folders)?);
    Ok((settings, store))
}

/// Runs `body` on a thread while printing the job's progress.
fn with_progress<T: Send + 'static>(
    body: impl FnOnce(&JobHandle) -> Result<T> + Send + 'static,
) -> Result<T> {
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
    let sep = store
        .separation_for_track(track_id)?
        .ok_or_else(|| anyhow!("track {track_id} has no stems"))?;
    let paths: Vec<PathBuf> = sep.stems.iter().map(|s| s.path.clone()).collect();
    Ok(loader::load_song(&paths, rate)?.song)
}

/// Loads every `.onnx` file of the folders without and with the graphics card. For an
/// ONNX Runtime that was built with only the operators the models need
/// (`tools/onnxruntime/build.sh`): a model that needs another one fails here.
fn load_models(folders: &[&str]) -> Result<()> {
    let mut failed = 0;
    for folder in folders {
        let mut files: Vec<PathBuf> = std::fs::read_dir(folder)?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e == "onnx"))
            .collect();
        files.sort();
        for file in files {
            for (gpu, device) in [(false, "CPU"), (true, "GPU")] {
                match stem_separation::demucs::load_session_on(&file, gpu) {
                    Ok(_) => println!("ok      {device}  {}", file.display()),
                    Err(e) => {
                        failed += 1;
                        println!("FAILED  {device}  {e:#}");
                    }
                }
            }
        }
    }
    if failed > 0 {
        bail!("{failed} could not be loaded");
    }
    Ok(())
}

fn main() -> Result<()> {
    stem_core::profiler::start();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    match strs.as_slice() {
        ["parity", models_dir, name] => parity(&PathBuf::from(models_dir), name, Device::Auto),
        ["parity", models_dir, name, device] => parity(
            &PathBuf::from(models_dir),
            name,
            Device::from_setting(device),
        ),
        ["bench", models_dir, name, rest @ ..] => {
            let device = Device::from_setting(rest.first().copied().unwrap_or("auto"));
            let seconds = rest.get(1).map(|s| s.parse()).transpose()?.unwrap_or(198.0);
            bench(&PathBuf::from(models_dir), name, device, seconds)
        }
        ["load-models", folders @ ..] => load_models(folders),
        ["install-model", src_dir, name] => {
            let (settings, _) = open()?;
            models::install_from_dir(Path::new(src_dir), &settings.models_dir(), name)?;
            println!("installed {name} into {}", settings.models_dir().display());
            Ok(())
        }
        // Scans the library folders; a folder that is named becomes one of them first, since
        // a song keeps its stems in the stems folder of its library folder.
        ["scan", rest @ ..] => {
            let path = Settings::default_path();
            let mut settings = Settings::load(&path)?;
            for folder in rest {
                let folder = std::fs::canonicalize(folder)?;
                let inside = settings
                    .library_folders
                    .iter()
                    .any(|f| folder.starts_with(&f.path));
                if !inside && settings.add_library_folder(folder.clone()) {
                    settings.save(&path)?;
                    println!("added {} to the library", folder.display());
                }
            }
            let (settings, store) = open()?;
            let folders = settings.library_paths();
            let report = with_progress(move |job| scanner::scan(&store, &folders, job))?;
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
        // Every song of the library that has no stems yet, one after another.
        ["separate", "--all", rest @ ..] => {
            let (settings, store) = open()?;
            let model = rest
                .first()
                .map(|m| m.to_string())
                .unwrap_or_else(|| settings.separation.default_model.clone());
            let todo: Vec<_> = store
                .search_tracks("")?
                .into_iter()
                .filter(|t| !t.separated)
                .collect();
            let mut failed = 0;
            for (i, track) in todo.iter().enumerate() {
                eprintln!("{} of {}: {}", i + 1, todo.len(), track.title);
                let (store, settings, model, id) =
                    (store.clone(), settings.clone(), model.clone(), track.id);
                let done = with_progress(move |job| {
                    pipeline::separate_track(&store, &settings, id, &model, job)
                });
                if let Err(e) = done {
                    failed += 1;
                    eprintln!("  failed: {e:#}");
                }
            }
            println!("separated {} of {} songs", todo.len() - failed, todo.len());
            Ok(())
        }
        // Every song that has stems and was never analysed.
        ["analyze", "--all"] => {
            let (settings, store) = open()?;
            let todo: Vec<_> = store
                .search_tracks("")?
                .into_iter()
                .filter(|t| t.separated && !matches!(store.analysis(t.id), Ok(Some(_))))
                .collect();
            let mut failed = 0;
            for (i, track) in todo.iter().enumerate() {
                eprintln!("{} of {}: {}", i + 1, todo.len(), track.title);
                let (store, settings, id) = (store.clone(), settings.clone(), track.id);
                let done = with_progress(move |job| {
                    stem_analysis::analyze_track(
                        &store,
                        &settings,
                        id,
                        stem_analysis::Overwrite::NONE,
                        job,
                    )
                });
                if let Err(e) = done {
                    failed += 1;
                    eprintln!("  failed: {e:#}");
                }
            }
            println!("analysed {} of {} songs", todo.len() - failed, todo.len());
            Ok(())
        }
        ["separate", id, rest @ ..] => {
            let (settings, store) = open()?;
            let id: i64 = id.parse()?;
            let model = rest
                .first()
                .map(|m| m.to_string())
                .unwrap_or_else(|| settings.separation.default_model.clone());
            let t = Instant::now();
            let sep = with_progress(move |job| {
                pipeline::separate_track(&store, &settings, id, &model, job)
            })?;
            println!(
                "separated into {} stems in {:.1}s",
                sep.stems.len(),
                t.elapsed().as_secs_f64()
            );
            for s in &sep.stems {
                println!("  {}", s.path.display());
            }
            Ok(())
        }
        ["analyze", id, rest @ ..] => {
            let (settings, store) = open()?;
            let id: i64 = id.parse()?;
            // `--overwrite` alone replaces every kind; `--overwrite=tempo,chords` only those.
            let mut overwrite = stem_analysis::Overwrite::NONE;
            for arg in rest {
                overwrite = match arg.strip_prefix("--overwrite") {
                    Some("") => stem_analysis::Overwrite::ALL,
                    Some(list) if list.starts_with('=') => {
                        stem_analysis::Overwrite::parse(&list[1..])?
                    }
                    _ => bail!("unknown option '{arg}' for analyze"),
                };
            }
            let t = Instant::now();
            let s = store.clone();
            let report = with_progress(move |job| {
                stem_analysis::analyze_track(&s, &settings, id, overwrite, job)
            })?;
            let a = &report.analysis;
            println!("analysed in {:.1}s", t.elapsed().as_secs_f64());
            println!(
                "  key       {} (confidence {:.2}), tuning {:+.0} cents",
                if a.key.is_empty() { "unknown" } else { &a.key },
                a.key_confidence,
                a.tuning_cents
            );
            match a.loudness_lufs {
                Some(l) => println!("  loudness  {l:.1} LUFS, true peak {:.1} dBTP", a.peak_db),
                None => println!("  loudness  silent"),
            }
            println!(
                "  beats     {} ({} downbeats)",
                report.beats, report.downbeats
            );
            let map = store.load_tempo_map(id)?;
            println!(
                "  tempo     {}{}",
                a.bpm
                    .map(|b| format!("{b} BPM, {} tempo event(s)", report.tempo_events))
                    .unwrap_or_else(|| "not detected".into()),
                if report.tempo_written {
                    ""
                } else {
                    " (tempo map left as it was)"
                }
            );
            for e in map.tempos().iter().take(12) {
                let sig = map.signature_at_bar(e.bar as i64);
                println!(
                    "            bar {:>4}  {:>7.2} BPM  {}/{}  at {:.2}s",
                    e.bar + 1,
                    e.bpm,
                    sig.numerator,
                    sig.denominator,
                    map.time_of_bar(e.bar as f64)
                );
            }
            println!(
                "  sections  {}{}",
                report.sections,
                if report.sections_written {
                    ""
                } else {
                    " found (the song's sections left as they were)"
                }
            );
            for sec in store.sections(id)? {
                println!(
                    "            {:>7.2}s – {:>7.2}s  {}",
                    sec.start_s, sec.end_s, sec.name
                );
            }
            let chords = store.chords(id)?;
            println!(
                "  chords    {}{}",
                report.chords,
                if report.chords_written {
                    ""
                } else {
                    " found (the song's chords left as they were)"
                }
            );
            for line in chords.chunks(12).take(6) {
                println!(
                    "            {}",
                    line.iter()
                        .map(|c| c.label.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            let activity = store.stem_activity(id)?;
            let mut stems: Vec<&str> = activity.iter().map(|a| a.stem.as_str()).collect();
            stems.dedup();
            for stem in stems {
                let regions: Vec<_> = activity.iter().filter(|a| a.stem == stem).collect();
                let total: f64 = regions.iter().map(|r| r.end_s - r.start_s).sum();
                println!(
                    "  {stem:<9} plays {total:.0}s in {} region(s)",
                    regions.len()
                );
            }
            let notes = store.notes(id)?;
            let mut stems: Vec<&str> = notes.iter().map(|n| n.stem.as_str()).collect();
            stems.dedup();
            for stem in stems {
                let of_stem: Vec<_> = notes.iter().filter(|n| n.stem == stem).collect();
                let kit = store.drum_kit(id, stem)?.unwrap_or_default();
                let first: Vec<String> = of_stem
                    .iter()
                    .take(16)
                    .map(|n| {
                        if stem == "drums" {
                            kit.iter()
                                .find(|k| k.pitch == n.pitch)
                                .map(|k| k.name.clone())
                                .unwrap_or_else(|| NoteMap::GeneralMidi.name_of(n.pitch))
                        } else {
                            stem_analysis::midi::note_name(n.pitch)
                        }
                    })
                    .collect();
                let (lo, hi) = of_stem.iter().fold((127u8, 0u8), |(lo, hi), n| {
                    (lo.min(n.pitch), hi.max(n.pitch))
                });
                println!(
                    "  notes     {stem:<7} {:>5}, {} to {}: {} …",
                    of_stem.len(),
                    stem_analysis::midi::note_name(lo),
                    stem_analysis::midi::note_name(hi),
                    first.join(" ")
                );
            }
            for k in store.key_changes(id)? {
                println!("  key       {} from {:.1}s", k.key, k.start_s);
            }
            for c in store.checks(id)? {
                println!(
                    "  check     {}: {}",
                    if c.stem.is_empty() { "song" } else { &c.stem },
                    c.message
                );
            }
            for w in &report.warnings {
                println!("  warning: {w}");
            }
            Ok(())
        }
        ["midi", id, path] => {
            let (_, store) = open()?;
            let id: i64 = id.parse()?;
            let track = store.track(id)?.ok_or_else(|| anyhow!("track not found"))?;
            let notes = store.notes(id)?;
            if notes.is_empty() {
                bail!("track {id} has no detected notes; run `analyze` first");
            }
            let map = store.load_tempo_map(id)?;
            stem_analysis::midi::write_midi(Path::new(path), &map, track.duration_s, &notes)?;
            println!("wrote {} notes to {path}", notes.len());
            Ok(())
        }
        ["lyrics", id, rest @ ..] => {
            let (settings, store) = open()?;
            let id: i64 = id.parse()?;
            let language = rest.first().map(|l| l.to_string());
            let t = Instant::now();
            let report = {
                let store = store.clone();
                with_progress(move |job| {
                    stem_analysis::lyrics::transcribe_track(
                        &store,
                        &settings,
                        id,
                        language.as_deref(),
                        job,
                    )
                })?
            };
            println!(
                "{} words in {} lines, language {}, in {:.1}s",
                report.words,
                report.lines,
                report.language,
                t.elapsed().as_secs_f64()
            );
            let mut line = String::new();
            for w in store.lyrics(id)? {
                if w.line_start && !line.is_empty() {
                    println!("{line}");
                    line.clear();
                }
                if line.is_empty() {
                    line = format!("  {:>6.1}s ", w.start_s);
                }
                line.push(' ');
                line.push_str(&w.text);
            }
            if !line.is_empty() {
                println!("{line}");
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
                "usage:\n  stem-cli parity <models_dir> <model> [auto|cpu|gpu]\n  stem-cli bench <models_dir> <model> [auto|cpu|gpu] [seconds]\n  \
                 stem-cli install-model <export_dir> <model>\n  stem-cli load-models <folder>...\n  \
                 stem-cli scan [folder]\n  stem-cli list [query]\n  stem-cli separate <track_id> [model]\n  stem-cli separate --all [model]\n  \
                 stem-cli analyze <track_id> [--overwrite[=tempo,sections,chords]]\n  stem-cli analyze --all\n  stem-cli midi <track_id> <file.mid>\n  \
                 stem-cli lyrics <track_id> [language]\n  stem-cli play <track_id> [loop_start_s loop_end_s]"
            );
            Ok(())
        }
    }
}
