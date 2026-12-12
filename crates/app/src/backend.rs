use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use stem_analysis::{Overwrite, steps};
use stem_audio::engine::{Engine, Transport};
use stem_audio::export::{Export, Exported};
use stem_core::jobs::{
    Group, JobHandle, JobSnapshot, JobStatus, Jobs, Priority, Resources, Summary, Task,
};
use stem_core::store::Track;
use stem_core::{Settings, Store, scanner};
use stem_separation::models::ModelManifest;
use stem_separation::pipeline;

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
    library_watch: RefCell<Option<LibraryWatch>>,
    /// Setup asked for the whole library to be separated: it is put into the queue once
    /// the scan that finds its songs is through.
    separate_after_scan: Cell<bool>,
}

/// What working through the whole library does to a song.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkWork {
    /// Separates it with the default model, if it has no stems. The analysis follows as
    /// for any separation.
    Separate,
    /// Analyses it, if it has stems and was never analysed.
    Analyse,
}

/// Watches the library folders for music files that are added, removed, moved or changed
/// while the app runs. It only says that something happened; the scan finds out what.
struct LibraryWatch {
    _watcher: notify::RecommendedWatcher,
    /// When the last change was seen, until a scan was started for it.
    changed: Arc<Mutex<Option<Instant>>>,
}

/// How long the library folders have to be quiet before they are scanned: copying an album
/// is many changes, and one scan after the last of them is enough.
const LIBRARY_SETTLE: Duration = Duration::from_millis(1500);

impl LibraryWatch {
    #[profiling::function]
    fn new(folders: &[PathBuf]) -> Option<Self> {
        use notify::{EventKind, RecursiveMode, Watcher};
        let changed: Arc<Mutex<Option<Instant>>> = Arc::default();
        let flag = changed.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Reading a file is an event too on some systems, and the scan reads them all.
                // What the app writes into a song folder is not a change to the music: the
                // stems dir is in the library folder unless another was chosen.
                let relevant = match &event {
                    Ok(e) => {
                        matches!(
                            e.kind,
                            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)
                        ) && !e
                            .paths
                            .iter()
                            .all(|p| stem_core::store::song_files::is_in_song_folder(p))
                    }
                    Err(_) => false,
                };
                if relevant {
                    *flag.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                }
            })
            .map_err(|e| eprintln!("library folders are not watched for changes: {e}"))
            .ok()?;
        for folder in folders {
            if let Err(e) = watcher.watch(folder, RecursiveMode::Recursive) {
                eprintln!("{} is not watched for changes: {e}", folder.display());
            }
        }
        Some(Self {
            _watcher: watcher,
            changed,
        })
    }
}

impl Backend {
    #[profiling::function]
    pub fn new() -> Result<Self> {
        let settings_path = Settings::default_path();
        let settings = Settings::load(&settings_path)?;
        let store = Arc::new(Store::open(&settings.db_path(), &settings.library_folders)?);
        watch_song_folders(&store);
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
        transport.set_click(settings.audio.metronome);
        transport.set_click_gain_db(settings.audio.click_db());
        let jobs = Jobs::with_capacity(settings.queue.capacity());
        Ok(Self {
            settings_path,
            settings: RefCell::new(settings),
            store,
            jobs,
            transport,
            audio_error,
            engine,
            library_watch: RefCell::new(None),
            separate_after_scan: Cell::new(false),
        })
    }

    /// Puts the whole library into the queue, or of it the songs in `only`: every song
    /// that has no stems is separated with the default model, or every song that has
    /// stems and was never analysed is analysed, in the order of the library. They are tasks like any other: the queue
    /// shows them, and they are cancelled there. Returns how many songs were queued.
    #[profiling::function]
    pub fn work_through_library(
        &self,
        work: BulkWork,
        only: Option<&std::collections::HashSet<i64>>,
    ) -> usize {
        let (order, model) = {
            let settings = self.settings.borrow();
            (
                stem_core::store::TrackOrder::from_key(&settings.library_order),
                settings.separation.default_model.clone(),
            )
        };
        let tracks = self.store.search_tracks_by("", order).unwrap_or_else(|e| {
            eprintln!("could not list the library: {e:#}");
            Vec::new()
        });
        let mut queued = 0;
        for track in &tracks {
            if only.is_some_and(|only| !only.contains(&track.id)) {
                continue;
            }
            match work {
                BulkWork::Separate if !track.separated => {
                    self.separate_at(track.id, &track.title, &model, Priority::Low)
                }
                BulkWork::Analyse
                    if track.separated && !matches!(self.store.analysis(track.id), Ok(Some(_))) =>
                {
                    self.analyze_at(track.id, &track.title, Overwrite::NONE, Priority::Low)
                }
                _ => continue,
            }
            queued += 1;
        }
        queued
    }

    /// The library folders of the settings were changed: the store learns where their
    /// stems are, and they are scanned and watched.
    pub fn library_folders_changed(&self) {
        self.store
            .set_library_folders(&self.settings.borrow().library_folders);
        self.scan_library();
        self.watch_library();
    }

    /// Has every song of the library separated once the scan that is running has found
    /// them (setup, which opens the library before it was ever scanned).
    pub fn separate_library_after_scan(&self) {
        self.separate_after_scan.set(true);
    }

    /// Called regularly: does what waits for the scan, once no scan runs.
    fn after_scan(&self) {
        if self.separate_after_scan.get() && !self.jobs.find("scan").is_some_and(|j| j.is_active())
        {
            self.separate_after_scan.set(false);
            self.work_through_library(BulkWork::Separate, None);
        }
    }

    /// Starts watching the library folders as the settings have them now.
    pub fn watch_library(&self) {
        let folders = self.settings.borrow().library_paths();
        *self.library_watch.borrow_mut() = LibraryWatch::new(&folders);
    }

    /// Scans the library if its folders changed and have been quiet for a moment since.
    /// Called regularly.
    #[profiling::function]
    pub fn scan_if_library_changed(&self) {
        let watch = self.library_watch.borrow();
        let Some(watch) = watch.as_ref() else { return };
        let mut changed = watch.changed.lock().unwrap_or_else(|e| e.into_inner());
        let settled = changed.is_some_and(|at| at.elapsed() >= LIBRARY_SETTLE);
        // A scan that is under way may have passed the change already: scan again after it.
        if settled && !self.jobs.find("scan").is_some_and(|j| j.is_active()) {
            *changed = None;
            drop(changed);
            self.scan_library();
        }
    }

    pub fn save_settings(&self) {
        if let Err(e) = self.settings.borrow().save(&self.settings_path) {
            eprintln!("could not save settings: {e:#}");
        }
    }

    pub fn scan_library(&self) {
        let folders = self.settings.borrow().library_paths();
        if self.jobs.find("scan").is_some_and(|j| j.is_active()) {
            return;
        }
        let store = self.store.clone();
        self.jobs
            .submit(uses::SCAN, "scan", "Scanning library", move |job| {
                let report = scanner::scan(&store, &folders, job)?;
                for (path, why) in &report.skipped {
                    eprintln!("skipped {}: {why}", path.display());
                }
                Ok(())
            });
    }

    /// Called when the song folders were found changed from outside. A song whose folder was
    /// deleted is a song that was never opened: what the queue holds for it is dropped,
    /// running or not, so nothing writes to it or reports on it any more.
    #[profiling::function]
    pub fn songs_changed(&self) {
        let reset = self.store.take_reset_songs().unwrap_or_else(|e| {
            eprintln!("could not tell which songs were reset: {e:#}");
            Vec::new()
        });
        for id in reset {
            let (separation, lyrics) = (Self::separation_key(id), Self::lyrics_key(id));
            let analysis = Self::analysis_key(id);
            self.jobs
                .forget(|key| key == separation || key == lyrics || key.starts_with(&analysis));
        }
    }

    pub fn separation_key(track_id: i64) -> String {
        format!("separate:{track_id}")
    }

    pub fn model_key(model: &str) -> String {
        format!("model:{model}")
    }

    /// Queues the download of a model that is not installed. Does nothing if it is already
    /// waiting or running, whoever asked for it.
    #[profiling::function]
    pub fn download_model(&self, model: &str) {
        self.model_task(model, self.jobs.new_batch());
    }

    /// The models whose download is waiting or running.
    pub fn models_downloading(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .jobs
            .snapshot()
            .iter()
            .filter(|j| j.is_active())
            .filter_map(|j| j.key.strip_prefix("model:").map(str::to_string))
            .collect();
        names.dedup();
        names
    }

    /// The task that fetches `model`, if it is not installed: the one already in the queue,
    /// or a new one.
    fn model_task(&self, model: &str, batch: u64) -> Option<u64> {
        queue_model(&self.jobs, self.settings.borrow().clone(), model, batch)
    }

    /// Queues the separation of a song: the model download if it is needed, then the
    /// separation, then (for a song that was never analysed or never had stems, unless
    /// automatic analysis is off) the analysis steps, most of which wait for the stems.
    pub fn separate(&self, track_id: i64, title: &str, model: &str) {
        self.separate_at(track_id, title, model, Priority::Normal)
    }

    /// Where a song's tasks are shown in the queue: under its album, then the song.
    fn groups(&self, track_id: i64, title: &str) -> Vec<Group> {
        match self.store.track(track_id) {
            Ok(Some(track)) => song_groups(&track),
            _ => vec![Group::new(format!("song:{track_id}"), title)],
        }
    }

    /// What a separation or a transcription is taken to use: the graphics card and two
    /// cores to feed it, or, where the settings say to compute without one, every core.
    fn heavy(&self) -> Resources {
        if self.settings.borrow().separation.device == "cpu" {
            Resources::cores(self.jobs.capacity().cores).ram_gb(uses::MODEL_RAM_GB)
        } else {
            Resources::cores(2).ram_gb(uses::MODEL_RAM_GB).gpu()
        }
    }

    /// [`Backend::separate`] with a priority. A separation of the song that is waiting
    /// already becomes at least that urgent.
    fn separate_at(&self, track_id: i64, title: &str, model: &str, priority: Priority) {
        let key = Self::separation_key(track_id);
        if let Some(job) = self.jobs.find(&key).filter(|j| j.is_active()) {
            self.jobs.raise_priority(job.batch, priority);
            return;
        }
        let batch = self.jobs.new_batch();
        let path = self.groups(track_id, title);
        let download = self.model_task(model, batch);
        let settings = self.settings.borrow().clone();
        // Never analysed, or only ever without stems (a step that does not need them may
        // have run before a separation that was cancelled).
        let fresh = !matches!(self.store.analysis(track_id), Ok(Some(_)))
            || !matches!(self.store.separation_for_track(track_id), Ok(Some(_)));
        let analyse = settings.analysis.auto
            && fresh
            && self
                .analysis_summary(track_id)
                .is_none_or(|s| !s.is_active());
        // The stems the model makes are only known once it is installed.
        let stems = ModelManifest::load(&settings.models_dir(), model)
            .ok()
            .map(|m| m.sources);
        let plan = AnalysisPlan {
            jobs: self.jobs.clone(),
            store: self.store.clone(),
            settings: settings.clone(),
            track_id,
            path: path.clone(),
            priority,
            batch,
            heavy: self.heavy(),
        };
        // Filled in below, for the separation to queue the notes of stems it was the first
        // to know of.
        let late_notes: Arc<Mutex<Option<[u64; 3]>>> = Arc::default();

        let store = self.store.clone();
        let model_name = model.to_string();
        let (late, late_plan) = (late_notes.clone(), plan.clone());
        let separation = self.jobs.add(
            Task::new(key, format!("Separate with {model}"))
                .uses(self.heavy())
                .priority(priority)
                .within(path)
                .batch(batch)
                .after(download),
            move |job| {
                let separation =
                    pipeline::separate_track(&store, &settings, track_id, &model_name, job)?;
                let late = late.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some([separation_task, key_task, beats_task]) = late {
                    let stems: Vec<String> =
                        separation.stems.iter().map(|s| s.name.clone()).collect();
                    late_plan.notes(&stems, Some(separation_task), key_task, beats_task);
                }
                Ok(())
            },
        );
        if analyse {
            let beat_model = self.model_task(stem_analysis::beats::MODEL_NAME, batch);
            let (key_task, beats_task) =
                plan.all_but_notes(Overwrite::NONE, Some(separation), beat_model);
            match stems {
                Some(stems) => plan.notes(&stems, Some(separation), key_task, beats_task),
                None => {
                    *late_notes.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some([separation, key_task, beats_task])
                }
            }
        }
    }

    /// Key prefix of the analysis tasks of a song.
    pub fn analysis_key(track_id: i64) -> String {
        format!("analyze:{track_id}:")
    }

    /// The analysis steps of a song that were queued last, as one piece of work.
    #[profiling::function]
    pub fn analysis_summary(&self, track_id: i64) -> Option<Summary> {
        self.jobs.summary(&Self::analysis_key(track_id))
    }

    /// The same, with how many of the steps that are done store something that can be
    /// selected in the song view (tempo map, chords, sections).
    #[profiling::function]
    pub fn analysis_progress(&self, track_id: i64) -> Option<(Summary, usize)> {
        let summary = self.analysis_summary(track_id)?;
        let prefix = Self::analysis_key(track_id);
        let editable = self
            .jobs
            .snapshot()
            .iter()
            .filter(|j| j.batch == summary.batch && j.status == JobStatus::Done)
            .filter_map(|j| j.key.strip_prefix(&prefix))
            .filter(|step| matches!(*step, "beats" | "chords" | "sections"))
            .count();
        Some((summary, editable))
    }

    /// Queues the analysis of a song: one task per step (beats and tempo, levels and checks,
    /// key, chords, key changes, sections, the notes of each stem), each waiting only for
    /// the steps it builds on. `overwrite` says which of the kinds the song already has may
    /// be replaced.
    pub fn analyze(&self, track_id: i64, title: &str, overwrite: Overwrite) {
        self.analyze_at(track_id, title, overwrite, Priority::Normal)
    }

    /// [`Backend::analyze`] with a priority. An analysis of the song that is waiting
    /// already becomes at least that urgent.
    fn analyze_at(&self, track_id: i64, title: &str, overwrite: Overwrite, priority: Priority) {
        if let Some(summary) = self.analysis_summary(track_id).filter(|s| s.is_active()) {
            self.jobs.raise_priority(summary.batch, priority);
            return;
        }
        let batch = self.jobs.new_batch();
        let plan = AnalysisPlan {
            jobs: self.jobs.clone(),
            store: self.store.clone(),
            settings: self.settings.borrow().clone(),
            track_id,
            path: self.groups(track_id, title),
            priority,
            batch,
            heavy: self.heavy(),
        };
        // A separation of the song that is still in the queue comes first.
        let separation = self
            .jobs
            .find(&Self::separation_key(track_id))
            .filter(|j| j.is_active())
            .map(|j| j.id);
        let beat_model = self.model_task(stem_analysis::beats::MODEL_NAME, batch);
        let (key_task, beats_task) = plan.all_but_notes(overwrite, separation, beat_model);
        let stems: Vec<String> = self
            .store
            .separation_for_track(track_id)
            .ok()
            .flatten()
            .map(|s| s.stems.into_iter().map(|s| s.name).collect())
            .unwrap_or_default();
        plan.notes(&stems, separation, key_task, beats_task);
    }

    pub fn lyrics_key(track_id: i64) -> String {
        format!("lyrics:{track_id}")
    }

    /// Whether the lyrics model is on disk, so that transcribing needs no download first.
    pub fn lyrics_model_installed(&self) -> bool {
        stem_analysis::lyrics::is_installed(&self.settings.borrow())
    }

    /// Queues the transcription of a song's lyrics from its vocal stem, after the download
    /// of the lyrics model if that is needed. `language` is a Whisper language code; empty
    /// or `auto` lets the model decide.
    pub fn transcribe(&self, track_id: i64, title: &str, language: &str) {
        let key = Self::lyrics_key(track_id);
        if self.jobs.find(&key).is_some_and(|j| j.is_active()) {
            return;
        }
        let batch = self.jobs.new_batch();
        let download = self.model_task(stem_analysis::lyrics::MODEL_NAME, batch);
        let separation = self
            .jobs
            .find(&Self::separation_key(track_id))
            .filter(|j| j.is_active())
            .map(|j| j.id);
        let store = self.store.clone();
        let settings = self.settings.borrow().clone();
        let language = language.trim().to_string();
        self.jobs.add(
            Task::new(key, "Lyrics")
                .uses(self.heavy())
                .within(self.groups(track_id, title))
                .batch(batch)
                .after(download.into_iter().chain(separation)),
            move |job| {
                let language = (!language.is_empty()).then_some(language.as_str());
                stem_analysis::lyrics::transcribe_track(&store, &settings, track_id, language, job)
                    .map(|_| ())
            },
        );
    }

    /// Key of the task that exports tracks of a song.
    pub fn export_key(track_id: i64) -> String {
        format!("export:{track_id}")
    }

    /// Queues an export of some of a song's tracks (see `stem_audio::export`). Does nothing
    /// while one of that song is still running. The task's message says what was written.
    pub fn export_tracks(&self, track_id: i64, title: &str, export: Export) {
        let key = Self::export_key(track_id);
        if self.jobs.find(&key).is_some_and(|j| j.is_active()) {
            return;
        }
        self.jobs.add(
            Task::new(key, "Export")
                .uses(uses::EXPORT)
                .priority(Priority::High)
                .within(self.groups(track_id, title)),
            move |job| {
                job.set_message("Exporting…");
                let done = stem_audio::export::export(&export, &mut |fraction| {
                    job.set_fraction(fraction);
                    job.check_cancelled()
                })?;
                job.set_message(export_summary(&done));
                Ok(())
            },
        );
    }

    #[profiling::function]
    pub fn housekeeping(&self) {
        self.scan_if_library_changed();
        self.after_scan();
        let seconds = self.settings.borrow().queue.clear_done_after_s;
        if seconds > 0 {
            self.jobs
                .hide_done_older_than(std::time::Duration::from_secs(u64::from(seconds)));
        }
        if let Some(engine) = &self.engine {
            engine.collect_garbage();
        }
    }
}

/// How often the stems dir is looked at for folders that were deleted, added or edited by
/// someone else while the app runs.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Keeps looking at the song folders for as long as the store lives. What it finds shows in
/// `Store::songs_generation`, which the workspace polls.
fn watch_song_folders(store: &Arc<Store>) {
    let store = Arc::downgrade(store);
    let spawned = std::thread::Builder::new()
        .name("stem-song-folders".into())
        .spawn(move || {
            loop {
                std::thread::sleep(WATCH_INTERVAL);
                let Some(store) = store.upgrade() else { break };
                store.rescan_songs();
            }
        });
    if let Err(e) = spawned {
        eprintln!("song folders are not watched for changes: {e}");
    }
}

/// What the tasks are taken to use while they run (see `stem_core::jobs::Resources`).
/// These are estimates from how the work is built, not measurements.
mod uses {
    use stem_core::jobs::Resources;

    /// Reading tags and covers: the disk, and a core for the pictures.
    pub const SCAN: Resources = Resources::cores(1).io();
    pub const DOWNLOAD: Resources = Resources::NONE.io();
    /// Memory of a separation or a transcription: the model and a song's audio.
    pub const MODEL_RAM_GB: u64 = 4;
    /// Signal processing or a small model, which uses up to four threads.
    pub const ANALYSIS_STEP: Resources = Resources::cores(4).ram_gb(1);
    /// Mixing and encoding a song's tracks.
    pub const EXPORT: Resources = Resources::cores(2).ram_gb(1);
}

/// Where a song's tasks are shown in the queue: under its album (with the cover), then
/// the song. A song without an album stands for itself.
pub fn song_groups(track: &Track) -> Vec<Group> {
    let song = Group::new(format!("song:{}", track.id), track.title.clone());
    if track.album.is_empty() {
        return vec![song.image(track.cover.clone())];
    }
    let album = Group::new(
        format!(
            "album:{}\u{1f}{}",
            track.album_artist_or_artist(),
            track.album
        ),
        track.album.clone(),
    )
    .image(track.cover.clone());
    vec![album, song]
}

/// Puts the analysis steps of one song into the queue.
#[derive(Clone)]
struct AnalysisPlan {
    jobs: Jobs,
    store: Arc<Store>,
    settings: Settings,
    track_id: i64,
    /// Where the tasks are shown in the queue (see [`song_groups`]).
    path: Vec<Group>,
    priority: Priority,
    batch: u64,
    /// What a step that runs a large model uses ([`Backend::heavy`]).
    heavy: Resources,
}

impl AnalysisPlan {
    fn add<T>(
        &self,
        step: &str,
        title: impl Into<String>,
        after: impl IntoIterator<Item = u64>,
        body: impl FnOnce(&Store, &Settings, &JobHandle) -> Result<T> + Send + 'static,
    ) -> u64 {
        self.add_using(uses::ANALYSIS_STEP, step, title, after, body)
    }

    /// [`AnalysisPlan::add`] for a step that uses something else than most.
    fn add_using<T>(
        &self,
        uses: Resources,
        step: &str,
        title: impl Into<String>,
        after: impl IntoIterator<Item = u64>,
        body: impl FnOnce(&Store, &Settings, &JobHandle) -> Result<T> + Send + 'static,
    ) -> u64 {
        let (store, settings) = (self.store.clone(), self.settings.clone());
        // Every step but the beats works on the stems. Those are one group in the queue:
        // while the stems are being made they all wait, and are one line.
        let mut path = self.path.clone();
        if step != "beats" {
            path.push(Group::new("stems", "Analysis of the stems"));
        }
        self.jobs.add(
            Task::new(
                format!("{}{step}", Backend::analysis_key(self.track_id)),
                title,
            )
            .uses(uses)
            .priority(self.priority)
            .within(path)
            .batch(self.batch)
            .after(after),
            move |job| body(&store, &settings, job).map(|_| ()),
        )
    }

    fn warn(&self, warnings: &[String]) {
        for w in warnings {
            eprintln!("analysis of track {}: {w}", self.track_id);
        }
    }

    /// Queues every step except the notes and returns the ids of the key step and of the
    /// beat step, which the notes of some stems wait for. `separation` is a separation of the song that is still
    /// in the queue, `beat_model` the download of the beat model if it is needed. The beat
    /// step does not wait for the separation: beats are found in the song, not the stems.
    fn all_but_notes(
        &self,
        overwrite: Overwrite,
        separation: Option<u64>,
        beat_model: Option<u64>,
    ) -> (u64, u64) {
        let id = self.track_id;
        let me = self.clone();
        let beats = self.add(
            "beats",
            "Beats and tempo",
            beat_model,
            move |store, settings, job| {
                let found = steps::beats(store, settings, id, overwrite, job)?;
                me.warn(&found.warnings);
                Ok(())
            },
        );
        let me = self.clone();
        self.add(
            "levels",
            "Levels and checks",
            separation,
            move |store, _, job| {
                me.warn(&steps::levels(store, id, job)?.warnings);
                Ok(())
            },
        );
        let me = self.clone();
        let with_beats = || separation.into_iter().chain([beats]);
        let key = self.add(
            "key",
            "Key and tuning",
            with_beats(),
            move |store, _, job| {
                me.warn(&steps::key(store, id, job)?);
                Ok(())
            },
        );
        let me = self.clone();
        self.add("chords", "Chords", with_beats(), move |store, _, job| {
            me.warn(&steps::chords(store, id, overwrite, job)?.warnings);
            Ok(())
        });
        let me = self.clone();
        self.add("keys", "Key changes", with_beats(), move |store, _, job| {
            me.warn(&steps::key_changes(store, id, job)?.1);
            Ok(())
        });
        let me = self.clone();
        self.add(
            "sections",
            "Sections",
            with_beats(),
            move |store, _, job| {
                me.warn(&steps::sections(store, id, overwrite, job)?.warnings);
                Ok(())
            },
        );
        (key, beats)
    }

    /// Queues the notes of each stem. They wait for `separation` (one that is still in the
    /// queue); the stems whose notes are tuned to the song also wait for the key step, and
    /// the drums, whose beats are laid on the bar grid, for the beats.
    fn notes(&self, stems: &[String], separation: Option<u64>, key: u64, beats: u64) {
        let id = self.track_id;
        for stem in stems {
            let title = match stem.as_str() {
                "drums" => "Drum hits".to_string(),
                name => format!("Notes: {name}"),
            };
            let tuning = steps::notes_need_tuning(stem).then_some(key);
            let grid = (stem == "drums").then_some(beats);
            let after = separation.into_iter().chain(tuning).chain(grid);
            let name = stem.clone();
            // Splitting the drums into the pieces of the kit is the work of a large model.
            let uses = if stem == "drums" && steps::drums_are_split(&self.settings) {
                self.heavy
            } else {
                uses::ANALYSIS_STEP
            };
            self.add_using(
                uses,
                &format!("notes:{stem}"),
                title,
                after,
                move |store, settings, job| steps::notes(store, settings, id, &name, job),
            );
        }
    }
}

/// What an export wrote, in a sentence or two.
fn export_summary(done: &Exported) -> String {
    let mut text = match done.files.as_slice() {
        [file] => format!("Saved {}", file.display()),
        files => format!(
            "{} files saved to {}",
            files.len(),
            files
                .first()
                .and_then(|f| f.parent())
                .map(|dir| dir.display().to_string())
                .unwrap_or_default()
        ),
    };
    if done.clipped {
        text.push_str(
            ". Some of it was louder than a file can hold and is cut off there: lower the \
             volumes and export again",
        );
    }
    text
}

pub fn format_time(seconds: f64) -> String {
    let s = seconds.max(0.0);
    format!("{}:{:04.1}", (s / 60.0) as u64, s % 60.0)
}

pub fn format_duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// What a list of models shows for one model.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelState {
    /// Not on disk, and nothing is fetching it.
    Missing,
    /// Its download is in the queue behind others.
    Waiting,
    /// `total` is 0 until the size is known; `stopping` once it was asked to stop.
    Downloading {
        done: u64,
        total: u64,
        message: String,
        stopping: bool,
    },
    Installed,
    /// The last download ended with this error.
    Failed(String),
}

/// The state of a model, from whether it is on disk and the most recent task that fetches
/// it (`Jobs::find` with [`Backend::model_key`]). A download that was cancelled leaves the
/// model missing: what it fetched is kept on disk, and the next one goes on from there.
pub fn model_state(installed: bool, job: Option<&JobSnapshot>) -> ModelState {
    match job {
        Some(j) if j.status == JobStatus::Queued => ModelState::Waiting,
        Some(j) if j.status == JobStatus::Running => ModelState::Downloading {
            done: j.done,
            total: j.total,
            message: j.message.clone(),
            stopping: j.cancelling,
        },
        _ if installed => ModelState::Installed,
        Some(j) if j.status == JobStatus::Failed => {
            ModelState::Failed(j.error.clone().unwrap_or_default())
        }
        _ => ModelState::Missing,
    }
}

/// The task that fetches `model` into the models folder of `settings`, if it is not
/// installed: the one already waiting or running in `jobs`, or a new one. Every download
/// goes through here (the button of a list of models, a separation, an analysis, the
/// lyrics), so a model is never fetched twice at the same time, and what needs it waits for
/// the one task.
fn queue_model(jobs: &Jobs, settings: Settings, model: &str, batch: u64) -> Option<u64> {
    if ModelManifest::is_installed(&settings.models_dir(), model) {
        return None;
    }
    let key = Backend::model_key(model);
    if let Some(job) = jobs.find(&key).filter(|j| j.is_active()) {
        return Some(job.id);
    }
    let name = model.to_string();
    Some(
        jobs.add(
            Task::new(key, format!("Download {model}"))
                .uses(uses::DOWNLOAD)
                .within([Group::new("models", "Models")])
                .batch(batch),
            move |job| pipeline::ensure_model(&settings, &name, job),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// What each analysis task of a song waits for, by the step part of its key.
    #[test]
    fn analysis_tasks_wait_for_what_they_build_on() {
        let jobs = Jobs::new();
        let release = Arc::new(AtomicBool::new(false));
        let hold = release.clone();
        // Stands in for a separation that is still running.
        let separation = jobs.submit(
            Resources::NONE.gpu(),
            "separate:7",
            "Separate",
            move |job| {
                while !hold.load(Ordering::Relaxed) && !job.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
        );
        let plan = AnalysisPlan {
            jobs: jobs.clone(),
            store: Arc::new(Store::open_in_memory().unwrap()),
            settings: Settings::default(),
            track_id: 7,
            path: vec![Group::new("song:7", "Song")],
            priority: Priority::Normal,
            batch: jobs.new_batch(),
            heavy: Resources::cores(2).gpu(),
        };
        let (key, beats_task) = plan.all_but_notes(Overwrite::NONE, Some(separation), None);
        let stems = ["drums", "bass", "other", "vocals"].map(String::from);
        plan.notes(&stems, Some(separation), key, beats_task);

        let tasks = jobs.snapshot();
        let id = |step: &str| {
            tasks
                .iter()
                .find(|t| t.key == format!("analyze:7:{step}"))
                .unwrap_or_else(|| panic!("no task for {step}"))
                .id
        };
        let deps = |step: &str| {
            let mut deps = tasks
                .iter()
                .find(|t| t.id == id(step))
                .unwrap()
                .deps
                .clone();
            deps.sort();
            deps
        };
        let beats = id("beats");
        assert_eq!(id("key"), key);
        // Beats are found in the song itself: they do not wait for the stems.
        assert!(deps("beats").is_empty());
        for step in ["levels", "notes:other"] {
            assert_eq!(deps(step), [separation], "{step}");
        }
        for step in ["key", "chords", "keys", "sections", "notes:drums"] {
            assert_eq!(deps(step), [separation, beats], "{step}");
        }
        for step in ["notes:bass", "notes:vocals"] {
            assert_eq!(deps(step), [separation, key], "{step}");
        }
        assert_eq!(tasks.len(), 11);

        // Cancelling the separation takes every step that reads the stems along; the beats
        // (which fail here for want of a song, as they would not in the app) are not
        // touched by it.
        jobs.cancel(separation);
        let tasks = jobs.snapshot();
        for t in tasks.iter().filter(|t| t.key != "analyze:7:beats") {
            assert!(
                t.status == JobStatus::Cancelled || t.cancelling,
                "{} is {:?}",
                t.key,
                t.status
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while jobs.has_active() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            jobs.find("analyze:7:beats").unwrap().status,
            JobStatus::Failed
        );
        release.store(true, Ordering::Relaxed);
    }

    /// A queue that runs one I/O task at a time, and settings whose data folder is a new,
    /// empty folder of the test `name` and that name no model source.
    fn model_sandbox(name: &str) -> (Jobs, Settings, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("stem-models-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let mut settings = Settings {
            models_dir: Some(dir.join("data/models")),
            ..Default::default()
        };
        settings.separation.models_base_url = None;
        let capacity = Resources {
            io: 1,
            ..Resources::of_this_machine()
        };
        (Jobs::with_capacity(capacity), settings, dir)
    }

    /// Takes the only place for I/O tasks until `release` is set.
    fn hold_io(jobs: &Jobs, key: &str, release: &Arc<AtomicBool>) -> u64 {
        let release = release.clone();
        jobs.submit(Resources::NONE.io(), key, "Hold", move |job| {
            job.set_total(760);
            job.set_done(190);
            job.set_message("Downloading file");
            while !release.load(Ordering::Relaxed) && !job.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            job.check_cancelled()
        })
    }

    fn wait_idle(jobs: &Jobs) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while jobs.has_active() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!jobs.has_active());
    }

    fn wait_running(jobs: &Jobs, key: &str) -> JobSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let job = jobs.find(key).unwrap();
            if job.status == JobStatus::Running && job.total > 0 && !job.message.is_empty() {
                return job;
            }
            assert!(Instant::now() < deadline, "{key} did not start");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A model is fetched by one task, whoever asks and how often; when that task failed,
    /// the row says why and the next request starts a new one.
    #[test]
    fn a_model_is_downloaded_by_one_task_at_a_time() {
        let (jobs, settings, dir) = model_sandbox("once");
        let key = Backend::model_key("beat_this");
        assert_eq!(
            model_state(false, jobs.find(&key).as_ref()),
            ModelState::Missing
        );

        let release = Arc::new(AtomicBool::new(false));
        hold_io(&jobs, "other", &release);
        // The button, then a separation and an analysis that need the model.
        let first = queue_model(&jobs, settings.clone(), "beat_this", jobs.new_batch()).unwrap();
        for _ in 0..2 {
            let again = queue_model(&jobs, settings.clone(), "beat_this", jobs.new_batch());
            assert_eq!(again, Some(first));
        }
        let downloads = |jobs: &Jobs| jobs.snapshot().iter().filter(|j| j.key == key).count();
        assert_eq!(downloads(&jobs), 1);
        assert_eq!(
            model_state(false, jobs.find(&key).as_ref()),
            ModelState::Waiting
        );
        // Another model gets a task of its own.
        let other = queue_model(&jobs, settings.clone(), "htdemucs", jobs.new_batch()).unwrap();
        assert_ne!(other, first);

        // No model source is set, so the download fails once it gets its turn.
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        match model_state(false, jobs.find(&key).as_ref()) {
            ModelState::Failed(why) => assert!(why.contains("no model source"), "{why}"),
            other => panic!("{other:?}"),
        }
        let retry = queue_model(&jobs, settings, "beat_this", jobs.new_batch()).unwrap();
        assert_ne!(retry, first);
        assert_eq!(downloads(&jobs), 2);
        wait_idle(&jobs);
        std::fs::remove_dir_all(dir).ok();
    }

    /// A running download shows how far it is; cancelled, it leaves the model missing, to
    /// be started again.
    #[test]
    fn a_running_download_shows_progress_and_can_be_cancelled() {
        let (jobs, _, dir) = model_sandbox("progress");
        let key = Backend::model_key("whisper-2");
        let release = Arc::new(AtomicBool::new(false));
        let id = hold_io(&jobs, &key, &release);
        let job = wait_running(&jobs, &key);
        let downloading = |stopping| ModelState::Downloading {
            done: 190,
            total: 760,
            message: "Downloading file".into(),
            stopping,
        };
        assert_eq!(model_state(false, Some(&job)), downloading(false));

        jobs.cancel(id);
        let job = jobs.find(&key).unwrap();
        if job.status == JobStatus::Running {
            assert_eq!(model_state(false, Some(&job)), downloading(true));
        }
        wait_idle(&jobs);
        let job = jobs.find(&key).unwrap();
        assert_eq!(job.status, JobStatus::Cancelled);
        assert_eq!(model_state(false, Some(&job)), ModelState::Missing);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Once the model is on disk it is installed, whatever happened to earlier downloads,
    /// and nothing is queued for it any more.
    #[test]
    fn an_installed_model_needs_no_download() {
        let (jobs, mut settings, dir) = model_sandbox("installed");
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("tiny.onnx"), b"model").unwrap();
        let sha = stem_separation::models::sha256_file(&source.join("tiny.onnx")).unwrap();
        let manifest = format!(
            r#"{{"name":"tiny","sources":[],"sample_rate":44100,"channels":2,
                "segment_samples":1,"nfft":1,"hop":1,
                "files":[{{"file":"tiny.onnx","sha256":"{sha}","size":5,"weights":[]}}]}}"#
        );
        std::fs::write(source.join("tiny.json"), manifest).unwrap();
        let key = Backend::model_key("tiny");

        // A first try without a source fails; with the folder as the source it installs.
        queue_model(&jobs, settings.clone(), "tiny", 0).unwrap();
        wait_idle(&jobs);
        settings.separation.models_base_url = Some(source.display().to_string());
        queue_model(&jobs, settings.clone(), "tiny", 0).unwrap();
        wait_idle(&jobs);
        let installed = ModelManifest::is_installed(&settings.models_dir(), "tiny");
        assert!(installed);
        assert_eq!(
            model_state(installed, jobs.find(&key).as_ref()),
            ModelState::Installed
        );
        assert_eq!(queue_model(&jobs, settings.clone(), "tiny", 0), None);

        // Deleted again (the Storage dialog), a failure from before does not come back.
        stem_separation::models::remove_model(&settings.models_dir(), "tiny").unwrap();
        assert_eq!(
            model_state(false, jobs.find(&key).as_ref()),
            ModelState::Missing
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
