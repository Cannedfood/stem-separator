//! Settings screen: everything the setup wizard asked, editable later.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_audio::encode::StemFormat;
use stem_core::Settings;
use stem_core::settings::{LibraryFolder, STEMS_FOLDER, default_models_dir, free_space};
use stem_separation::app_data::{self, AppData};
use stem_separation::models::{ANALYSIS_MODELS, CATALOG, CatalogEntry, ModelManifest, is_url};

use stem_core::drum_kit::NoteMap;

use crate::actions::{ActionId, Step, tip};
use crate::backend::{Backend, ModelState, model_state};
use crate::wizard::{
    DEVICES, can_create_in, device_choice, format_size, stem_format_choice, stems_per_song,
};

/// The sections of the screen, in order; also the entries of the table of contents.
const SECTIONS: [&str; 8] = [
    "Library folders",
    "Storage",
    "Models",
    "Analysis",
    "Performance",
    "Queue",
    "Keyboard",
    "Delete app data",
];

/// What the limits of the queue offer, in percent of what the queue gives out by default.
const LIMIT_PERCENT: [u32; 4] = [25, 50, 75, 100];

/// What "Clear finished tasks" offers, in seconds; 0 is never.
const CLEAR_DONE_AFTER: [u32; 5] = [0, 10, 60, 600, 3600];

fn clear_done_label(seconds: u32) -> String {
    let plural = |n: u32, unit: &str| {
        if n == 1 {
            format!("After 1 {unit}")
        } else {
            format!("After {n} {unit}s")
        }
    };
    match seconds {
        0 => "Never".into(),
        s if s % 3600 == 0 => plural(s / 3600, "hour"),
        s if s % 60 == 0 => plural(s / 60, "minute"),
        s => plural(s, "second"),
    }
}

pub enum SettingsClosed {
    Saved,
    Cancelled,
}

pub struct SettingsView {
    /// For the downloads of models: they are tasks of the queue, like everywhere else.
    backend: Rc<Backend>,
    settings_path: PathBuf,
    original: Settings,
    folders: Vec<LibraryFolder>,
    /// `None`: the default folder.
    models_dir: Option<PathBuf>,
    default_model: String,
    device: String,
    stem_format: StemFormat,
    stem_kbps: u32,
    /// What "Delete app data" would delete; nothing is ticked at first.
    delete: AppData,
    /// The delete button was clicked once: the next click deletes.
    delete_armed: bool,
    /// What the last deletion did, and whether it failed.
    delete_status: Option<(String, bool)>,
    auto_analysis: bool,
    /// Seconds; 0 is never.
    clear_done_after: u32,
    cores_percent: u32,
    ram_percent: u32,
    /// What the arrow keys move the playhead by.
    arrow_step: Step,
    /// Which note stands for which piece of a drum kit.
    drum_notes: NoteMap,
    source: Entity<InputState>,
    error: Option<String>,
    focus: FocusHandle,
    /// Scroll position of the sections; the table of contents reads and sets it.
    scroll: ScrollHandle,
}

impl EventEmitter<SettingsClosed> for SettingsView {}

impl SettingsView {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings_path = backend.settings_path.clone();
        let settings = backend.settings.borrow().clone();
        let source_text = settings
            .separation
            .models_base_url
            .clone()
            .unwrap_or_default();
        let source = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://… or a folder with exported models")
                .default_value(source_text)
        });
        cx.observe(&source, |_, _, cx| cx.notify()).detach();
        // The screen's shortcuts need the focus inside it.
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // Keeps the progress of a download moving; nothing is drawn anew while none runs
        // or ends.
        cx.spawn(async move |this, cx| {
            let mut last = None;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let jobs = &this.backend.jobs;
                    let now = (jobs.generation(), jobs.has_active());
                    if now.1 || last != Some(now) {
                        last = Some(now);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            backend,
            focus,
            scroll: ScrollHandle::new(),
            settings_path,
            folders: settings.library_folders.clone(),
            models_dir: settings.models_dir.clone(),
            default_model: settings.separation.default_model.clone(),
            device: device_choice(&settings.separation.device).0.to_string(),
            stem_format: StemFormat::from_setting(&settings.separation.stem_format),
            stem_kbps: settings.separation.stem_kbps,
            auto_analysis: settings.analysis.auto,
            clear_done_after: settings.queue.clear_done_after_s,
            cores_percent: settings.queue.cores_percent,
            ram_percent: settings.queue.ram_percent,
            arrow_step: Step::from_key(&settings.arrow_step),
            drum_notes: NoteMap::from_key(&settings.drum_notes),
            source,
            delete: AppData::default(),
            delete_armed: false,
            delete_status: None,
            error: None,
            original: settings,
        }
    }

    fn models_dir(&self) -> PathBuf {
        self.models_dir.clone().unwrap_or_else(default_models_dir)
    }

    /// Asks for the folder the library folder `i` keeps its stems and song data in.
    fn pick_stems_dir(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(library) = self.folders.get(i).map(|f| f.path.clone()) else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Keep stems here".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                this.update(cx, |this, cx| {
                    let folder = this.folders.iter_mut().find(|f| f.path == library);
                    if let (Some(folder), Some(chosen)) = (folder, paths.pop()) {
                        // The default place is not written down as a choice.
                        folder.stems_dir =
                            (chosen != folder.path.join(STEMS_FOLDER)).then_some(chosen);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn source_text(&self, cx: &App) -> String {
        self.source.read(cx).value().trim().to_string()
    }

    fn edited(&self, cx: &App) -> Settings {
        let mut s = self.original.clone();
        s.library_folders = self.folders.clone();
        s.models_dir = self.models_dir.clone();
        s.separation.default_model = self.default_model.clone();
        s.analysis.auto = self.auto_analysis;
        s.queue.clear_done_after_s = self.clear_done_after;
        s.queue.cores_percent = self.cores_percent;
        s.queue.ram_percent = self.ram_percent;
        if Step::from_key(&s.arrow_step) != self.arrow_step {
            s.arrow_step = self.arrow_step.key().into();
        }
        if NoteMap::from_key(&s.drum_notes) != self.drum_notes {
            s.drum_notes = self.drum_notes.key().into();
        }
        // Leave an untouched setting as it was written, so "no change" is recognised.
        if device_choice(&s.separation.device).0 != self.device {
            s.separation.device = self.device.clone();
        }
        if StemFormat::from_setting(&s.separation.stem_format) != self.stem_format {
            s.separation.stem_format = self.stem_format.id().to_string();
        }
        s.separation.stem_kbps = self.stem_kbps;
        let source = self.source_text(cx);
        s.separation.models_base_url = (!source.is_empty()).then_some(source);
        s
    }

    fn problems(&self, cx: &App) -> Vec<String> {
        let mut out = Vec::new();
        for f in &self.folders {
            if !f.path.is_dir() {
                out.push(format!("Library folder not found: {}", f.path.display()));
            } else if !can_create_in(&f.stems_dir()) {
                out.push(format!(
                    "Cannot write to the stems folder of {}: {}. Choose another folder for its stems.",
                    f.path.display(),
                    f.stems_dir().display()
                ));
            }
        }
        if !can_create_in(&self.models_dir()) {
            out.push(format!(
                "Cannot write to the models folder: {}",
                self.models_dir().display()
            ));
        }
        let source = self.source_text(cx);
        if !source.is_empty() && !is_url(&source) && !Path::new(&source).is_dir() {
            out.push(format!("Model source folder not found: {source}"));
        }
        out
    }

    fn pick(
        &mut self,
        prompt: &'static str,
        multiple: bool,
        cx: &mut Context<Self>,
        apply: fn(&mut Self, Vec<PathBuf>),
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| {
                    apply(this, paths);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Does one of this screen's actions (see `actions.rs`).
    #[profiling::function]
    pub fn run_action(&mut self, id: ActionId, cx: &mut Context<Self>) {
        match id {
            ActionId::SettingsCancel => cx.emit(SettingsClosed::Cancelled),
            ActionId::SettingsSave => self.save(cx),
            _ => {}
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.problems(cx).is_empty() {
            return;
        }
        match self.edited(cx).save(&self.settings_path) {
            Ok(()) => cx.emit(SettingsClosed::Saved),
            Err(e) => {
                self.error = Some(format!("Could not save settings: {e:#}"));
                cx.notify();
            }
        }
    }

    /// True if the folder the models are in or the place they come from was changed and
    /// not saved: a download would go by the saved settings, not by what the screen shows.
    fn model_settings_unsaved(&self, cx: &App) -> bool {
        let saved = &self.original;
        let source = self.source_text(cx);
        self.models_dir != saved.models_dir
            || source
                != saved
                    .separation
                    .models_base_url
                    .as_deref()
                    .unwrap_or("")
                    .trim()
    }

    /// The right-hand side of a model's row: whether it is installed, and if not, the way
    /// to fetch it now, how far that is and the way to stop it, or why it failed.
    #[profiling::function]
    fn model_status(
        &self,
        index: usize,
        m: &'static CatalogEntry,
        unsaved: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (muted_fg, danger) = (theme.muted_foreground, theme.danger);
        let name = m.name;
        let installed = ModelManifest::is_installed(&self.models_dir(), name);
        let job = self.backend.jobs.find(&Backend::model_key(name));
        let state = model_state(installed, job.as_ref());
        let text = |t: String| div().text_xs().text_color(muted_fg).child(t);
        let download = |label: &'static str, cx: &mut Context<Self>| {
            Button::new(("model-download", index))
                .small()
                .label(label)
                .disabled(unsaved)
                .tooltip(if unsaved {
                    "Save the settings first: the models folder or the model source was changed"
                } else {
                    "Fetch the model now instead of when it is first used"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.backend.download_model(name);
                    cx.notify();
                }))
        };
        let cancel = |stopping: bool, cx: &mut Context<Self>| {
            let id = job.as_ref().map(|j| j.id);
            Button::new(("model-cancel", index))
                .small()
                .label(if stopping { "Stopping…" } else { "Cancel" })
                .disabled(stopping)
                .tooltip("Stop the download; the next one goes on from what was fetched")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(id) = id {
                        this.backend.jobs.cancel(id);
                    }
                    cx.notify();
                }))
        };
        let row = div().h_flex().flex_shrink_0().gap_3();
        match state {
            ModelState::Installed => row.child(text("Installed".into())),
            ModelState::Missing => row
                .child(text(format!(
                    "Fetched when first used · about {}",
                    format_size(m.approx_size)
                )))
                .child(download("Download", cx)),
            ModelState::Waiting => row
                .child(text(format!(
                    "Waiting to download · about {}",
                    format_size(m.approx_size)
                )))
                .child(cancel(false, cx)),
            ModelState::Downloading {
                done,
                total,
                message,
                stopping,
            } => {
                let fraction = if total > 0 {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                // The file is checked once it is all there, which takes a moment.
                let label = if total == 0 || done >= total {
                    if message.is_empty() {
                        "Starting…".to_string()
                    } else {
                        format!("{message}…")
                    }
                } else {
                    format!(
                        "Downloading · {} of {} · {:.0}%",
                        format_size(done),
                        format_size(total),
                        fraction * 100.0
                    )
                };
                row.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .w(px(230.0))
                        .child(text(label))
                        .child(Progress::new(("model-progress", index)).value(fraction * 100.0)),
                )
                .child(cancel(stopping, cx))
            }
            ModelState::Failed(why) => row
                .child(
                    div()
                        .max_w(px(260.0))
                        .text_xs()
                        .text_color(danger)
                        .child(format!("Download failed: {why}")),
                )
                .child(download("Try again", cx)),
        }
    }

    /// "Delete" under "Delete app data": armed by the first click, done by the second.
    /// Works on the settings as they are saved, not as they are being edited here. The
    /// app closes when the library database or the settings went: it runs on both.
    #[profiling::function]
    fn delete_app_data(&mut self, cx: &mut Context<Self>) {
        if !self.delete_armed {
            self.delete_armed = true;
            cx.notify();
            return;
        }
        self.delete_armed = false;
        let what = self.delete;
        let quits = what.cache || what.settings;
        let done = (|| {
            if what.cache {
                self.backend.store.close_database()?;
            }
            let settings = self.backend.settings.borrow().clone();
            app_data::delete(&settings, &self.settings_path, what)
        })();
        match done {
            Ok(()) if quits => cx.quit(),
            Ok(()) => {
                // The songs are without stems from now, the models not there.
                self.backend.store.rescan_songs();
                self.delete = AppData::default();
                self.delete_status = Some(("Deleted.".into(), false));
            }
            Err(e) => self.delete_status = Some((format!("Could not delete: {e:#}"), true)),
        }
        cx.notify();
    }

    /// The section "Delete app data": a box per kind of data, and the button.
    #[profiling::function]
    fn delete_section(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted_fg, danger, hover) = (theme.muted_foreground, theme.danger, theme.list_hover);
        let settings = self.backend.settings.borrow();
        let list = |paths: Vec<PathBuf>| {
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let stems: Vec<PathBuf> = settings
            .library_folders
            .iter()
            .map(|f| f.stems_dir())
            .collect();
        type Flag = fn(&mut AppData) -> &mut bool;
        let kinds: [(&str, &str, String, bool, Flag); 4] = [
            (
                "delete-songs",
                "Song data",
                format!(
                    "The stems, the analysis, the lyrics and everything you changed by hand, \
                     for every song. Cannot be made again without separating anew. In: {}",
                    if stems.is_empty() {
                        "no library folder yet".to_string()
                    } else {
                        list(stems)
                    }
                ),
                self.delete.songs,
                |d| &mut d.songs,
            ),
            (
                "delete-models",
                "Models",
                format!(
                    "The downloaded models. They are downloaded again when they are needed. \
                     In: {}",
                    settings.models_dir().display()
                ),
                self.delete.models,
                |d| &mut d.models,
            ),
            (
                "delete-cache",
                "Library database and covers",
                format!(
                    "The list of your music files. The next start scans the library folders \
                     and makes it again. In: {}",
                    list(
                        settings
                            .db_path()
                            .parent()
                            .map(Path::to_path_buf)
                            .into_iter()
                            .collect()
                    )
                ),
                self.delete.cache,
                |d| &mut d.cache,
            ),
            (
                "delete-settings",
                "Settings",
                format!(
                    "Everything on this page, the library folders and the shortcuts you \
                     changed. The next start begins with the setup. In: {}",
                    self.settings_path.display()
                ),
                self.delete.settings,
                |d| &mut d.settings,
            ),
        ];
        let busy = self.backend.jobs.has_active();
        let quits = self.delete.cache || self.delete.settings;
        let button = Button::new("delete-app-data")
            .label(if self.delete_armed {
                "Really delete?"
            } else {
                "Delete…"
            })
            .disabled(busy || !self.delete.any())
            .on_click(cx.listener(|this, _, _, cx| this.delete_app_data(cx)));
        div()
            .v_flex()
            .flex_shrink_0()
            .gap_3()
            .child(Self::section(
                "Delete app data",
                Some(
                    "Deletes what the app has stored, of the kinds you tick. Your music files \
                     are never touched. This cannot be undone."
                        .into(),
                ),
                cx,
            ))
            .child(div().v_flex().gap_1().children(kinds.map(
                |(id, label, note, checked, flag)| {
                    div()
                        .v_flex()
                        .child(
                            Checkbox::new(id)
                                .label(label)
                                .checked(checked)
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    *flag(&mut this.delete) = *on;
                                    // Another choice is asked about anew.
                                    this.delete_armed = false;
                                    this.delete_status = None;
                                    cx.notify();
                                })),
                        )
                        .child(div().pl_8().text_xs().text_color(muted_fg).child(note))
                },
            )))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(if self.delete_armed {
                        button.danger()
                    } else {
                        button
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(if busy {
                                "Tasks are running or waiting: cancel them in the queue first."
                            } else if quits {
                                "The app closes after this."
                            } else {
                                ""
                            }),
                    ),
            )
            .children(self.delete_status.as_ref().map(|(text, failed)| {
                div()
                    .text_xs()
                    .text_color(if *failed { danger } else { muted_fg })
                    .child(text.clone())
            }))
    }

    fn section(title: &'static str, text: Option<String>, cx: &App) -> Div {
        div()
            .v_flex()
            .gap_1()
            .child(div().text_lg().child(title))
            .children(text.map(|t| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t)
            }))
    }

    fn path_row(
        &self,
        id: &'static str,
        label: &'static str,
        path: PathBuf,
        note: String,
        cx: &mut Context<Self>,
        on_change: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
    ) -> Div {
        let theme = cx.theme();
        div()
            .v_flex()
            .gap_1()
            .child(div().text_sm().child(label))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .text_sm()
                            .truncate()
                            .child(path.display().to_string()),
                    )
                    .child(
                        Button::new(id)
                            .label("Change…")
                            .on_click(cx.listener(on_change)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(note),
            )
    }
}

impl Render for SettingsView {
    #[profiling::function]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, border, muted_fg, danger, warning) = (
            theme.background,
            theme.foreground,
            theme.border,
            theme.muted_foreground,
            theme.danger,
            theme.warning,
        );
        let hover = theme.list_hover;
        let muted = theme.muted;
        let free = |p: &Path| {
            free_space(p)
                .map(|b| format!("{} free", format_size(b)))
                .unwrap_or_else(|| "free space unknown".into())
        };
        // A stems folder that was changed, of a library folder that was there before.
        let stems_moved = self.folders.iter().any(|f| {
            let before = self
                .original
                .library_folders
                .iter()
                .find(|o| o.path == f.path);
            before.is_some_and(|o| o.stems_dir() != f.stems_dir())
        });
        let models_moved = self.models_dir() != self.original.models_dir();
        let problems = self.problems(cx);
        let blocked = !problems.is_empty();
        let unsaved = self.model_settings_unsaved(cx);

        let folder_rows: Vec<_> = self
            .folders
            .iter()
            .enumerate()
            .map(|(i, folder)| {
                let path = folder.path.clone();
                let stems = folder.stems_dir();
                let chosen = folder.stems_dir.is_some();
                let place = if stems == path {
                    "Stems: next to each music file".to_string()
                } else {
                    format!("Stems: {}", stems.display())
                };
                div()
                    .v_flex()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(path.display().to_string()),
                            )
                            .child(
                                Button::new(("remove-folder", i))
                                    .xsmall()
                                    .label("Remove")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.folders.retain(|f| f.path != path);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("{place} ({})", free(&stems))),
                            )
                            .when(chosen, |d| {
                                d.child(
                                    Button::new(("stems-default", i))
                                        .xsmall()
                                        .label("Use the default folder")
                                        .tooltip("Keep the stems in the folder \"stems\" of this library folder")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(f) = this.folders.get_mut(i) {
                                                f.stems_dir = None;
                                            }
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new(("stems-change", i))
                                    .xsmall()
                                    .label("Change stems folder…")
                                    .tooltip(
                                        "Where the stems and what is known about the songs of this \
                                         folder are kept. It may be the library folder itself.",
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_stems_dir(i, cx);
                                    })),
                            ),
                    )
            })
            .collect();

        let model_rows: Vec<_> = CATALOG
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let name = m.name;
                let selected = self.default_model == name;
                let status = self.model_status(i, m, unsaved, cx);
                let b = Button::new(("default-model", i))
                    .small()
                    .label(if selected {
                        "Default"
                    } else {
                        "Use as default"
                    });
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .v_flex()
                            .child(div().text_sm().child(name))
                            .child(div().text_xs().text_color(muted_fg).child(m.description)),
                    )
                    .child(status)
                    .child(
                        (if selected { b.primary() } else { b }).on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.default_model = name.to_string();
                                cx.notify();
                            },
                        )),
                    )
            })
            .collect();

        let analysis_rows: Vec<_> = ANALYSIS_MODELS
            .iter()
            .enumerate()
            .map(|(i, m)| {
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .v_flex()
                            .child(div().text_sm().child(m.name))
                            .child(div().text_xs().text_color(muted_fg).child(m.description)),
                    )
                    .child(self.model_status(CATALOG.len() + i, m, unsaved, cx))
            })
            .collect();

        // Room below the last section: exactly as much as it takes for the top of that section
        // to reach the top of the scroll area, whatever the height of the window. The sizes
        // are those of the previous frame; before the first one, the window's height stands
        // in and another frame is asked for.
        let viewport = self.scroll.bounds().size.height;
        let last = self
            .scroll
            .bounds_for_item(SECTIONS.len() - 1)
            .map(|b| b.size.height);
        let bottom_room = match last {
            // Less the gap above the spacer (`gap_8`) and the padding below it (`py_4`).
            Some(last) if viewport > px(0.0) => (viewport - last - px(48.0)).max(px(0.0)),
            _ => {
                window.request_animation_frame();
                window.viewport_size().height
            }
        };

        let body = div()
            .id("settings-body")
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_8()
            .py_4()
            .v_flex()
            .gap_8()
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section(
                        "Library folders",
                        Some(
                            "Each folder keeps the stems of its songs, and what is known about them, in a stems \
                             folder of its own, laid out like the library folder. Songs in removed folders \
                             disappear from the library; their stems stay on disk."
                                .into(),
                        ),
                        cx,
                    ))
                    .child(div().v_flex().rounded_md().border_1().border_color(border).children(folder_rows).when(self.folders.is_empty(), |d| {
                        d.child(div().p_4().text_sm().text_color(muted_fg).child("No folders"))
                    }))
                    .child(div().h_flex().child(Button::new("add-folder").label("Add folder…").on_click(cx.listener(|this, _, _, cx| {
                        this.pick("Add to library", true, cx, |this, paths| {
                            for p in paths {
                                if !this.folders.iter().any(|f| f.path == p) {
                                    this.folders.push(LibraryFolder::new(p));
                                }
                            }
                        });
                    })))),
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section("Storage", None, cx))
                    .child(self.path_row(
                        "change-models",
                        "Models folder",
                        self.models_dir(),
                        format!(
                            "The separation and analysis models. It can be on a network drive that several computers share. {}.",
                            free(&self.models_dir())
                        ),
                        cx,
                        |this, _, _, cx| {
                            this.pick("Use as models folder", false, cx, |this, mut paths| {
                                if let Some(p) = paths.pop() {
                                    this.models_dir = (p != default_models_dir()).then_some(p);
                                }
                            });
                        },
                    ))
                    .when(self.models_dir.is_some(), |d| {
                        d.child(div().h_flex().child(Button::new("models-default").small().label("Use the default models folder").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.models_dir = None;
                                cx.notify();
                            }),
                        )))
                    })
                    .when(models_moved, |d| {
                        d.child(div().text_sm().text_color(warning).child(
                            "The models are not moved: those that are not in the new folder are downloaded again when they are needed. Move the files yourself to keep them.",
                        ))
                    })
                    .child(div().text_xs().text_color(muted_fg).child(format!(
                        "Settings: {}",
                        self.settings_path.display()
                    )))
                    .child(div().text_xs().text_color(muted_fg).child(format!(
                        "List of songs and covers: {} (a cache; if it is deleted, the next scan of the library folders makes it again)",
                        self.original.db_path().parent().unwrap_or(Path::new("")).display()
                    )))
                    .child(stem_format_choice(
                        self.stem_format,
                        self.stem_kbps,
                        stems_per_song(&self.default_model, self.stem_format, self.stem_kbps),
                        cx,
                        |this, format| this.stem_format = format,
                        |this, kbps| this.stem_kbps = kbps,
                    ))
                    .child(div().text_xs().text_color(muted_fg).child(
                        "Used for stems made from now on. Existing stems stay as they are until a song is separated again.",
                    ))
                    .when(stems_moved, |d| {
                        d.child(div().text_sm().text_color(warning).child(
                            "Existing stems are not moved. A new stems folder starts empty: the songs of that library folder \
                             show as not separated until the content of the old stems folder is moved into it.",
                        ))
                    }),
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section("Models", Some("The default model is used for songs that have no stems yet.".into()), cx))
                    .child(div().v_flex().rounded_md().border_1().border_color(border).children(model_rows))
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("Model source"))
                            .child(
                                div()
                                    .h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.source)))
                                    .child(Button::new("browse-source").label("Folder…").on_click(cx.listener(|_, _, window, cx| {
                                        let rx = cx.prompt_for_paths(PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some("Use as model source".into()),
                                        });
                                        cx.spawn_in(window, async move |this, cx| {
                                            if let Ok(Ok(Some(mut paths))) = rx.await
                                                && let Some(p) = paths.pop()
                                            {
                                                this.update_in(cx, |this, window, cx| {
                                                    this.source.update(cx, |s, cx| s.set_value(p.display().to_string(), window, cx));
                                                    cx.notify();
                                                })
                                                .ok();
                                            }
                                        })
                                        .detach();
                                    }))),
                            )
                            .child(div().text_xs().text_color(muted_fg).child("A web address or a local folder that holds the exported model files.")),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section(
                        "Analysis",
                        Some("Detects tempo and bars, key, chords, sections and loudness of a song.".into()),
                        cx,
                    ))
                    .child(
                        // Label and explanation are both part of the checkbox, so a click
                        // on either ticks it.
                        Checkbox::new("auto-analysis")
                            .label("Analyse songs when they are first opened")
                            .checked(self.auto_analysis)
                            .w_full()
                            .p_2()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.auto_analysis = *on;
                                cx.notify();
                            }))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "When off, use \"Analyse\" in a song's data dialog. A tempo map you made yourself is never replaced automatically.",
                            )),
                    )
                    .children(analysis_rows)
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("Drum hits are written as the notes of"))
                            .child(div().h_flex().flex_wrap().gap_2().children(NoteMap::ALL.into_iter().enumerate().map(|(i, map)| {
                                let b = Button::new(("drum-notes", i)).small().label(map.name());
                                (if map == self.drum_notes { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.drum_notes = map;
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "The kit a song's drums start with, and the pieces offered when adding one in the drum editor, which can also change this. Each song keeps the notes its kit was given; where both maps have a piece, it is on the same note.",
                            )),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section("Performance", Some("Where the separation itself is computed.".into()), cx))
                    .child({
                        let current = device_choice(&self.device);
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("Run separation on"))
                            .child(div().h_flex().gap_2().children(DEVICES.iter().enumerate().map(|(i, d)| {
                                let b = Button::new(("device", i)).small().label(d.1);
                                (if d.0 == current.0 { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.device = d.0.to_string();
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(current.2))
                    })
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section("Queue", Some("The list of running and finished tasks below the library.".into()), cx))
                    .child({
                        // A time written into the settings file by hand is offered too.
                        let mut choices = CLEAR_DONE_AFTER.to_vec();
                        if !choices.contains(&self.clear_done_after) {
                            choices.push(self.clear_done_after);
                            choices.sort();
                        }
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("Clear finished tasks"))
                            .child(div().h_flex().flex_wrap().gap_2().children(choices.into_iter().map(|seconds| {
                                let b = Button::new(("clear-done", seconds as usize)).small().label(clear_done_label(seconds));
                                (if seconds == self.clear_done_after { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.clear_done_after = seconds;
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "Tasks that are done leave the list this long after they ended. Failed tasks stay until you clear them.",
                            ))
                    })
                    .child({
                        let all = stem_core::jobs::Resources::of_this_machine();
                        let now = all.limited(self.cores_percent, self.ram_percent);
                        let gb = |mb: u64| format!("{:.1} GB", mb as f64 / 1024.0);
                        // A value written into the settings file by hand is offered too.
                        let choices = |current: u32| {
                            let mut choices = LIMIT_PERCENT.to_vec();
                            if !choices.contains(&current) {
                                choices.push(current);
                                choices.sort();
                            }
                            choices
                        };
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("Processor cores the tasks may use together"))
                            .child(div().h_flex().flex_wrap().gap_2().children(choices(self.cores_percent).into_iter().map(|percent| {
                                let b = Button::new(("limit-cores", percent as usize)).small().label(format!("{percent}%"));
                                (if percent == self.cores_percent { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.cores_percent = percent;
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(format!("{} of {} cores.", now.cores, all.cores)))
                            .child(div().pt_2().text_sm().child("Memory the tasks may use together"))
                            .child(div().h_flex().flex_wrap().gap_2().children(choices(self.ram_percent).into_iter().map(|percent| {
                                let b = Button::new(("limit-ram", percent as usize)).small().label(format!("{percent}%"));
                                (if percent == self.ram_percent { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.ram_percent = percent;
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(format!(
                                "{} of {}, which is three quarters of this machine's memory.",
                                gb(now.ram_mb), gb(all.ram_mb)
                            )))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "The queue starts a task when what it is expected to use is free; these are estimates, nothing is measured. There is always at least one core and one gigabyte, and a task that asks for more than the limit runs on its own.",
                            ))
                    })
            )
            .child(
                div()
                    .v_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .child(Self::section("Keyboard", Some("All shortcuts are listed, and can be changed, on the shortcuts page.".into()), cx))
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_sm().child("The Left and Right arrow keys move the playhead by one"))
                            .child(div().h_flex().flex_wrap().gap_2().children(Step::ALL.into_iter().enumerate().map(|(i, step)| {
                                let b = Button::new(("arrow-step", i)).small().label(step.name());
                                (if step == self.arrow_step { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                                    this.arrow_step = step;
                                    cx.notify();
                                }))
                            })))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "A grid position is a line of the grid as it is drawn at the current zoom, never more than a bar. This is what \"Previous position\" and \"Next position\" do; each of the four also has its own shortcuts.",
                            )),
                    ),
            )
            .child(self.delete_section(cx))
            // Room below the last section, so every section can be scrolled to the top.
            .child(div().flex_shrink_0().h(bottom_room));

        let current = self.scroll.top_item().min(SECTIONS.len() - 1);
        let toc = div()
            .w(px(200.0))
            .flex_shrink_0()
            .v_flex()
            .gap_1()
            .px_3()
            .pt_6()
            .border_r_1()
            .border_color(border)
            .child(div().px_3().pb_3().text_xl().child("Settings"))
            .children(SECTIONS.iter().enumerate().map(|(i, title)| {
                div()
                    .id(("toc", i))
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .text_sm()
                    .cursor_pointer()
                    .when(i == current, |d| d.bg(muted))
                    .when(i != current, |d| d.text_color(muted_fg))
                    .hover(|d| d.bg(muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.scroll.scroll_to_top_of_item(i);
                        cx.notify();
                    }))
                    .child(*title)
            }));

        div()
            .key_context("Settings")
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .h_flex()
            .justify_center()
            .bg(bg)
            .text_color(fg)
            .child(
                div()
                    .w(px(980.0))
                    .max_w_full()
                    .h_full()
                    .h_flex()
                    .items_start()
                    .child(toc.h_full())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .v_flex()
                            .child(body)
                            .child(
                                div()
                                    .v_flex()
                                    .gap_2()
                                    .px_8()
                                    .py_4()
                                    .border_t_1()
                                    .border_color(border)
                                    .children(
                                        problems
                                            .into_iter()
                                            .map(|p| div().text_sm().text_color(danger).child(p)),
                                    )
                                    .children(
                                        self.error
                                            .clone()
                                            .map(|e| div().text_sm().text_color(danger).child(e)),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .gap_2()
                                            .justify_end()
                                            .child(
                                                Button::new("cancel")
                                                    .label("Cancel")
                                                    .tooltip("Esc")
                                                    .on_click(cx.listener(|_, _, _, cx| {
                                                        cx.emit(SettingsClosed::Cancelled)
                                                    })),
                                            )
                                            .child(
                                                Button::new("save")
                                                    .primary()
                                                    .label("Save")
                                                    .tooltip(tip(
                                                        "Save the settings",
                                                        ActionId::SettingsSave,
                                                        cx,
                                                    ))
                                                    .disabled(blocked)
                                                    .on_click(
                                                        cx.listener(|this, _, _, cx| this.save(cx)),
                                                    ),
                                            ),
                                    ),
                            ),
                    ),
            )
    }
}
