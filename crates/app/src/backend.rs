use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use stemsep_audio::engine::{Engine, Transport};
use stemsep_core::jobs::{Jobs, Lane};
use stemsep_core::{Settings, Store, scanner};
use stemsep_separator::pipeline;

/// Everything the views share that is not UI state.
pub struct Backend {
    pub settings_path: PathBuf,
    pub settings: RefCell<Settings>,
    pub store: Arc<Store>,
    pub jobs: Jobs,
    pub transport: Transport,
    /// Set when no audio output could be opened; the app still works, silently.
    pub audio_error: Option<String>,
    engine: Option<Engine>,
}

impl Backend {
    pub fn new() -> Result<Self> {
        let settings_path = Settings::default_path();
        let settings = Settings::load(&settings_path)?;
        let store = Arc::new(Store::open(&settings.db_path())?);
        let (engine, transport, audio_error) = match Engine::new() {
            Ok(engine) => {
                let t = engine.transport().clone();
                (Some(engine), t, None)
            }
            Err(e) => {
                // A transport without an output stream: everything works except sound.
                let (t, _mixer, _trash) = Transport::new(44100);
                (None, t, Some(format!("{e:#}")))
            }
        };
        Ok(Self {
            settings_path,
            settings: RefCell::new(settings),
            store,
            jobs: Jobs::new(),
            transport,
            audio_error,
            engine,
        })
    }

    pub fn save_settings(&self) {
        if let Err(e) = self.settings.borrow().save(&self.settings_path) {
            eprintln!("could not save settings: {e:#}");
        }
    }

    pub fn scan_library(&self) {
        let folders = self.settings.borrow().library_folders.clone();
        if self.jobs.find("scan").is_some_and(|j| j.is_active()) {
            return;
        }
        let store = self.store.clone();
        self.jobs
            .submit(Lane::Io, "scan", "Scanning library", move |job| {
                let report = scanner::scan(&store, &folders, job)?;
                for (path, why) in &report.skipped {
                    eprintln!("skipped {}: {why}", path.display());
                }
                Ok(())
            });
    }

    pub fn separation_key(track_id: i64) -> String {
        format!("separate:{track_id}")
    }

    pub fn separate(&self, track_id: i64, title: &str, model: &str) {
        let key = Self::separation_key(track_id);
        if self.jobs.find(&key).is_some_and(|j| j.is_active()) {
            return;
        }
        let store = self.store.clone();
        let settings = self.settings.borrow().clone();
        let model = model.to_string();
        self.jobs.submit(
            Lane::Separation,
            key,
            format!("Separating {title} with {model}"),
            move |job| {
                pipeline::separate_track(&store, &settings, track_id, &model, job).map(|_| ())
            },
        );
    }

    pub fn analysis_key(track_id: i64) -> String {
        format!("analyze:{track_id}")
    }

    /// Detects tempo, key, chords, sections, notes and more of a track in the background. With `overwrite`
    /// the detected tempo map replaces the existing one.
    pub fn analyze(&self, track_id: i64, title: &str, overwrite: bool) {
        let key = Self::analysis_key(track_id);
        if self.jobs.find(&key).is_some_and(|j| j.is_active()) {
            return;
        }
        let store = self.store.clone();
        let settings = self.settings.borrow().clone();
        // Not in the separation lane: a song being opened should not wait for a batch of separations.
        self.jobs
            .submit(Lane::Io, key, format!("Analysing {title}"), move |job| {
                let report =
                    stemsep_analysis::analyze_track(&store, &settings, track_id, overwrite, job)?;
                for w in &report.warnings {
                    eprintln!("analysis of track {track_id}: {w}");
                }
                Ok(())
            });
    }

    pub fn lyrics_key(track_id: i64) -> String {
        format!("lyrics:{track_id}")
    }

    /// Transcribes the lyrics of a track from its vocal stem in the background. `language`
    /// is a Whisper language code; empty or `auto` lets the model decide.
    pub fn transcribe(&self, track_id: i64, title: &str, language: &str) {
        let key = Self::lyrics_key(track_id);
        if self.jobs.find(&key).is_some_and(|j| j.is_active()) {
            return;
        }
        let store = self.store.clone();
        let settings = self.settings.borrow().clone();
        let language = language.trim().to_string();
        self.jobs.submit(
            Lane::Io,
            key,
            format!("Transcribing the lyrics of {title}"),
            move |job| {
                let language = (!language.is_empty()).then_some(language.as_str());
                stemsep_analysis::lyrics::transcribe_track(
                    &store, &settings, track_id, language, job,
                )
                .map(|_| ())
            },
        );
    }

    pub fn housekeeping(&self) {
        if let Some(engine) = &self.engine {
            engine.collect_garbage();
        }
    }
}

pub fn format_time(seconds: f64) -> String {
    let s = seconds.max(0.0);
    format!("{}:{:04.1}", (s / 60.0) as u64, s % 60.0)
}

pub fn format_duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}
