//! The unattended part of the setup wizard: everything is decided up-front in a
//! [`SetupPlan`]; [`run`] then works through its steps without ever asking anything.
//! Failures are collected as warnings and never stop the run.

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use stem_core::jobs::JobHandle;
use stem_core::{Settings, Store, scanner};

use crate::models::ModelManifest;
use crate::pipeline;

/// Analyses the track with the given id and returns the warnings of the run.
type AnalyzeFn =
    dyn Fn(&Store, &Settings, i64, &JobHandle) -> anyhow::Result<Vec<String>> + Send + Sync;

/// How setup analyses a song. Passed in by the caller because the analysis lives in a crate
/// that builds on this one.
#[derive(Clone)]
pub struct Analyzer(pub Arc<AnalyzeFn>);

impl std::fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Analyzer")
    }
}

#[derive(Clone, Debug)]
pub struct SetupPlan {
    /// The settings to end up with (folders, storage locations, model source…).
    pub settings: Settings,
    pub settings_path: PathBuf,
    /// Models to install during setup; the rest are fetched when first needed.
    pub models_now: Vec<String>,
    pub separate_library: bool,
    /// With `separate_library`: also analyse every song that has stems afterwards.
    pub analyze: Option<Analyzer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepStatus {
    Pending,
    Running,
    Done,
    DoneWithWarnings,
    Skipped,
}

pub struct Step {
    pub title: String,
    pub status: StepStatus,
    /// Progress of the step as a whole.
    pub job: JobHandle,
    /// Progress of the current item within the step (e.g. the song being separated).
    pub item: Option<JobHandle>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Finished,
    Cancelled,
}

pub struct SetupRun {
    pub steps: Mutex<Vec<Step>>,
    pub state: Mutex<RunState>,
    cancel: std::sync::atomic::AtomicBool,
}

impl SetupRun {
    pub fn cancel(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        for step in self.steps.lock().iter() {
            step.job.cancel();
            if let Some(item) = &step.item {
                item.cancel();
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn state(&self) -> RunState {
        *self.state.lock()
    }

    pub fn warning_count(&self) -> usize {
        self.steps.lock().iter().map(|s| s.warnings.len()).sum()
    }

    fn job(&self, i: usize) -> JobHandle {
        self.steps.lock()[i].job.clone()
    }

    fn begin(&self, i: usize) {
        self.steps.lock()[i].status = StepStatus::Running;
    }

    fn warn(&self, i: usize, message: String) {
        self.steps.lock()[i].warnings.push(message);
    }

    fn finish(&self, i: usize) {
        let mut steps = self.steps.lock();
        let step = &mut steps[i];
        step.item = None;
        step.status = if step.warnings.is_empty() {
            StepStatus::Done
        } else {
            StepStatus::DoneWithWarnings
        };
    }

    fn skip(&self, i: usize) {
        self.steps.lock()[i].status = StepStatus::Skipped;
    }
}

const STEP_PREPARE: usize = 0;
const STEP_SCAN: usize = 1;
const STEP_MODELS: usize = 2;
const STEP_SEPARATE: usize = 3;
const STEP_ANALYSE: usize = 4;

/// Starts the run on a background thread and returns its shared state for display.
pub fn start(plan: SetupPlan) -> Arc<SetupRun> {
    let step = |title: &str| Step {
        title: title.to_string(),
        status: StepStatus::Pending,
        job: JobHandle::detached(),
        item: None,
        warnings: Vec::new(),
    };
    let run = Arc::new(SetupRun {
        steps: Mutex::new(vec![
            step("Create folders and database"),
            step("Scan library folders"),
            step("Install models"),
            step("Separate library"),
            step("Analyse songs"),
        ]),
        state: Mutex::new(RunState::Running),
        cancel: std::sync::atomic::AtomicBool::new(false),
    });
    let r = run.clone();
    std::thread::Builder::new()
        .name("stem-setup".into())
        .spawn(move || {
            execute(&plan, &r);
            *r.state.lock() = if r.cancelled() {
                RunState::Cancelled
            } else {
                RunState::Finished
            };
        })
        .expect("spawning setup thread");
    run
}

fn execute(plan: &SetupPlan, run: &SetupRun) {
    let settings = &plan.settings;

    // 1. Folders and database. Without a database nothing else can run.
    run.begin(STEP_PREPARE);
    let job = run.job(STEP_PREPARE);
    job.set_message("Creating folders");
    let mut store = None;
    let prepared = (|| -> anyhow::Result<Store> {
        // The stems folders are made when the first song of a library folder gets one.
        std::fs::create_dir_all(settings.models_dir())?;
        job.set_message("Opening database");
        let store = Store::open(&settings.db_path(), &settings.library_folders)?;
        // Saved now so the chosen locations survive a cancelled or interrupted run;
        // `setup_completed` is only set at the very end.
        let mut partial = settings.clone();
        partial.setup_completed = false;
        partial.save(&plan.settings_path)?;
        Ok(store)
    })();
    match prepared {
        Ok(s) => {
            job.set_message("Ready");
            store = Some(s);
        }
        Err(e) => run.warn(STEP_PREPARE, format!("{e:#}")),
    }
    run.finish(STEP_PREPARE);
    let Some(store) = store else {
        for i in [STEP_SCAN, STEP_MODELS, STEP_SEPARATE, STEP_ANALYSE] {
            run.skip(i);
        }
        return;
    };

    // 2. Scan.
    if run.cancelled() {
        return;
    }
    if settings.library_folders.is_empty() {
        run.skip(STEP_SCAN);
    } else {
        run.begin(STEP_SCAN);
        let job = run.job(STEP_SCAN);
        match scanner::scan(&store, &settings.library_paths(), &job) {
            Ok(report) => {
                for (path, why) in report.skipped {
                    run.warn(STEP_SCAN, format!("Skipped {}: {why}", path.display()));
                }
            }
            Err(e) => run.warn(STEP_SCAN, format!("{e:#}")),
        }
        run.finish(STEP_SCAN);
    }

    // 3. Models.
    if run.cancelled() {
        return;
    }
    let wanted: Vec<&String> = plan
        .models_now
        .iter()
        .filter(|m| !ModelManifest::is_installed(&settings.models_dir(), m))
        .collect();
    if wanted.is_empty() {
        run.skip(STEP_MODELS);
    } else {
        run.begin(STEP_MODELS);
        let job = run.job(STEP_MODELS);
        for (i, model) in wanted.iter().enumerate() {
            if run.cancelled() {
                return;
            }
            job.set_message(format!("{model} ({} of {})", i + 1, wanted.len()));
            let item = JobHandle::detached();
            run.steps.lock()[STEP_MODELS].item = Some(item.clone());
            if let Err(e) = pipeline::ensure_model(settings, model, &item)
                && !run.cancelled()
            {
                run.warn(STEP_MODELS, format!("{model}: {e:#}"));
            }
        }
        job.set_message(format!(
            "{} installed",
            wanted.len() - run.steps.lock()[STEP_MODELS].warnings.len()
        ));
        run.finish(STEP_MODELS);
    }

    // 4. Separate the whole library, if asked.
    if run.cancelled() {
        return;
    }
    let todo: Vec<_> = if plan.separate_library {
        store
            .search_tracks("")
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !t.separated)
            .collect()
    } else {
        Vec::new()
    };
    if todo.is_empty() {
        run.skip(STEP_SEPARATE);
    } else {
        run.begin(STEP_SEPARATE);
        let job = run.job(STEP_SEPARATE);
        let model = settings.separation.default_model.clone();
        job.set_total(todo.len() as u64);
        job.set_done(0);
        for (i, track) in todo.iter().enumerate() {
            if run.cancelled() {
                return;
            }
            job.set_message(format!("Song {} of {}: {}", i + 1, todo.len(), track.title));
            let item = JobHandle::detached();
            run.steps.lock()[STEP_SEPARATE].item = Some(item.clone());
            if let Err(e) = pipeline::separate_track(&store, settings, track.id, &model, &item)
                && !run.cancelled()
            {
                run.warn(STEP_SEPARATE, format!("{}: {e:#}", track.title));
            }
            job.set_done(i as u64 + 1);
        }
        job.set_message(format!(
            "{} of {} songs separated",
            todo.len() - run.steps.lock()[STEP_SEPARATE].warnings.len(),
            todo.len()
        ));
        run.finish(STEP_SEPARATE);
    }

    // 5. Analyse what has stems now (tempo, key, chords, sections), if asked.
    if run.cancelled() {
        return;
    }
    let todo: Vec<_> = match &plan.analyze {
        Some(_) if plan.separate_library => store
            .search_tracks("")
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.separated && !matches!(store.analysis(t.id), Ok(Some(_))))
            .collect(),
        _ => Vec::new(),
    };
    if let (Some(analyzer), false) = (&plan.analyze, todo.is_empty()) {
        run.begin(STEP_ANALYSE);
        let job = run.job(STEP_ANALYSE);
        job.set_total(todo.len() as u64);
        job.set_done(0);
        let mut failed = 0;
        for (i, track) in todo.iter().enumerate() {
            if run.cancelled() {
                return;
            }
            job.set_message(format!("Song {} of {}: {}", i + 1, todo.len(), track.title));
            let item = JobHandle::detached();
            run.steps.lock()[STEP_ANALYSE].item = Some(item.clone());
            match (analyzer.0)(&store, settings, track.id, &item) {
                // Parts of an analysis can be skipped (no beat model, say); report them too.
                Ok(warnings) => warnings
                    .into_iter()
                    .for_each(|w| run.warn(STEP_ANALYSE, format!("{}: {w}", track.title))),
                Err(_) if run.cancelled() => {}
                Err(e) => {
                    failed += 1;
                    run.warn(STEP_ANALYSE, format!("{}: {e:#}", track.title));
                }
            }
            job.set_done(i as u64 + 1);
        }
        job.set_message(format!(
            "{} of {} songs analysed",
            todo.len() - failed,
            todo.len()
        ));
        run.finish(STEP_ANALYSE);
    } else {
        run.skip(STEP_ANALYSE);
    }

    if run.cancelled() {
        return;
    }
    let mut done = settings.clone();
    done.setup_completed = true;
    if let Err(e) = done.save(&plan.settings_path) {
        run.warn(STEP_PREPARE, format!("Could not save settings: {e:#}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn runs_to_the_end_and_collects_warnings() {
        let dir = std::env::temp_dir().join(format!("stem-setup-{}", std::process::id()));
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("broken.mp3"), b"not audio").unwrap();
        let settings = Settings {
            cache_dir: Some(dir.join("cache")),
            models_dir: Some(dir.join("models")),
            library_folders: vec![music.into()],
            // No model source, so nothing is downloaded: the default is a real server.
            separation: stem_core::settings::SeparationSettings {
                models_base_url: None,
                ..Default::default()
            },
            ..Default::default()
        };
        let settings_path = dir.join("config/settings.toml");
        let run = start(SetupPlan {
            settings,
            settings_path: settings_path.clone(),
            models_now: vec!["htdemucs".into()], // no source configured: must warn, not stop
            separate_library: true,
            analyze: Some(Analyzer(Arc::new(|_, _, _, _| Ok(Vec::new())))),
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while run.state() == RunState::Running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(run.state(), RunState::Finished);
        let statuses: Vec<_> = run.steps.lock().iter().map(|s| s.status).collect();
        assert_eq!(
            statuses,
            [
                StepStatus::Done,
                StepStatus::DoneWithWarnings,
                StepStatus::DoneWithWarnings,
                StepStatus::Skipped,
                StepStatus::Skipped
            ]
        );
        assert_eq!(run.warning_count(), 2);
        let saved = Settings::load(&settings_path).unwrap();
        assert!(saved.setup_completed);
        assert!(dir.join("cache/library.db").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
