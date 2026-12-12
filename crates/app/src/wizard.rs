//! Setup wizard: every question is asked up-front (folders, storage, models, processing,
//! summary). "Start" saves the answers and opens the library; what is left to do (the scan,
//! the models, the separation of the library) are tasks of the queue there.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_audio::encode::StemFormat;
use stem_core::settings::{LibraryFolder, STEMS_FOLDER, default_models_dir, free_space};
use stem_core::{Settings, scanner};
use stem_separation::models::{ANALYSIS_MODELS, CATALOG, ModelManifest, all_models, is_url};

/// The settings are saved. What the answers leave to do is for the queue of the library
/// that opens now.
pub struct SetupFinished {
    /// The models to download now.
    pub models: Vec<String>,
    /// Separate every song of the library once it is scanned.
    pub separate_library: bool,
}

const PAGES: [&str; 5] = ["Library", "Storage", "Models", "Processing", "Summary"];
/// Rough size of one stem of a song as FLAC, for the disk-space estimate; other formats
/// are scaled from this.
const BYTES_PER_STEM: u64 = 17_500_000;

/// Roughly what the stems of one song take: as many as `model` makes, in `format`.
pub(crate) fn stems_per_song(model: &str, format: StemFormat, kbps: u32) -> u64 {
    let tracks = CATALOG
        .iter()
        .find(|m| m.name == model)
        .map_or(4, |m| u64::from(m.tracks));
    ((BYTES_PER_STEM * tracks) as f64 * format.relative_size(kbps)) as u64
}

pub struct Wizard {
    settings_path: PathBuf,
    base: Settings,
    page: usize,
    folders: Vec<PathBuf>,
    /// Audio files per folder; `None` while counting.
    counts: HashMap<PathBuf, Option<usize>>,
    /// Where a library folder keeps its stems, if not in its folder "stems".
    stems_dirs: HashMap<PathBuf, PathBuf>,
    /// `None`: the default folder.
    models_dir: Option<PathBuf>,
    models_now: BTreeSet<String>,
    source: Entity<InputState>,
    separate_library: bool,
    /// Why the settings could not be saved, if "Start" failed.
    error: Option<String>,
}

impl EventEmitter<SetupFinished> for Wizard {}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

/// Can files be created in `dir` once it exists? Checked on the nearest existing ancestor
/// so that nothing is created before the user presses Start.
pub(crate) fn can_create_in(dir: &Path) -> bool {
    let mut p = dir;
    loop {
        if p.is_dir() {
            let probe = p.join(format!(".stem-separator-probe-{}", std::process::id()));
            let ok = std::fs::write(&probe, b"").is_ok();
            std::fs::remove_file(&probe).ok();
            return ok;
        }
        match p.parent() {
            Some(parent) => p = parent,
            None => return false,
        }
    }
}

/// The choices for `separation.device`: setting value, label, explanation.
pub(crate) const DEVICES: [(&str, &str, &str); 3] = [
    (
        "auto",
        "Automatic",
        "Uses the graphics card when it works and the CPU otherwise.",
    ),
    (
        "gpu",
        "Graphics card",
        "Always the graphics card; separation fails if it cannot be used.",
    ),
    (
        "cpu",
        "CPU",
        "Always the CPU. Slower, but independent of the graphics driver.",
    ),
];

/// Buttons to choose the format stems are stored in and, for a lossy one, its bit rate,
/// with a note about the chosen one and roughly what a song takes in it (`per_song`,
/// bytes).
pub(crate) fn stem_format_choice<V: 'static>(
    current: StemFormat,
    kbps: u32,
    per_song: u64,
    cx: &mut Context<V>,
    set: impl Fn(&mut V, StemFormat) + Copy + 'static,
    set_kbps: impl Fn(&mut V, u32) + Copy + 'static,
) -> Div {
    let muted_fg = cx.theme().muted_foreground;
    let kbps = current.bit_rate(kbps);
    div()
        .v_flex()
        .gap_1()
        .child(div().text_sm().child("Store stems as"))
        .child(
            div()
                .h_flex()
                .gap_2()
                .children(StemFormat::ALL.into_iter().enumerate().map(|(i, format)| {
                    let b = Button::new(("stem-format", i))
                        .small()
                        .label(format.label());
                    (if format == current { b.primary() } else { b }).on_click(cx.listener(
                        move |this, _, _, cx| {
                            set(this, format);
                            cx.notify();
                        },
                    ))
                })),
        )
        .when(current.is_lossy(), |d| {
            d.child(
                div()
                    .h_flex()
                    .gap_2()
                    .pt_1()
                    .child(div().text_sm().mr_1().child("Bit rate"))
                    .children(
                        current
                            .bit_rates()
                            .iter()
                            .copied()
                            .enumerate()
                            .map(|(i, rate)| {
                                let b = Button::new(("stem-kbps", i))
                                    .small()
                                    .label(rate.to_string());
                                (if rate == kbps { b.primary() } else { b }).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        set_kbps(this, rate);
                                        cx.notify();
                                    },
                                ))
                            }),
                    )
                    .child(div().text_xs().text_color(muted_fg).child("kbit/s")),
            )
        })
        .child(div().text_xs().text_color(muted_fg).child(format!(
            "{} Roughly {} per song.",
            current.note(kbps),
            format_size(per_song)
        )))
}

/// The `DEVICES` entry a stored setting stands for; unknown values mean automatic.
pub(crate) fn device_choice(setting: &str) -> &'static (&'static str, &'static str, &'static str) {
    let value = setting.trim().to_ascii_lowercase();
    DEVICES.iter().find(|d| d.0 == value).unwrap_or(&DEVICES[0])
}

impl Wizard {
    #[profiling::function]
    pub fn new(
        settings_path: PathBuf,
        base: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source_text = base.separation.models_base_url.clone().unwrap_or_default();
        let source = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://… or a folder with exported models")
                .default_value(source_text)
        });
        cx.observe(&source, |_, _, cx| cx.notify()).detach();
        // A first setup starts from the model with the most tracks.
        let mut base = base;
        if !base.setup_completed {
            base.separation.default_model = "htdemucs_6s".into();
        }
        let mut models_now = BTreeSet::new();
        models_now.insert(base.separation.default_model.clone());
        // The analysis runs by default, and its model is small.
        // The beat model is small and every analysis uses it; the lyrics model and the one
        // that splits the drums are large and only wanted by some, so they are offered but
        // not ticked.
        models_now.extend(
            ANALYSIS_MODELS
                .iter()
                .filter(|m| m.name == stem_analysis::beats::MODEL_NAME)
                .map(|m| m.name.to_string()),
        );
        let mut this = Self {
            settings_path,
            folders: Vec::new(),
            counts: HashMap::new(),
            stems_dirs: base
                .library_folders
                .iter()
                .filter_map(|f| Some((f.path.clone(), f.stems_dir.clone()?)))
                .collect(),
            models_dir: base.models_dir.clone(),
            models_now,
            source,
            separate_library: false,
            error: None,
            page: 0,
            base,
        };
        for folder in this.base.library_paths() {
            this.add_folder(folder, cx);
        }
        // Development aid: `STEMSEP_WIZARD=page=3`, `STEMSEP_WIZARD=start` or `=start,all`.
        if let Ok(demo) = std::env::var("STEMSEP_WIZARD") {
            for part in demo.split(',') {
                match part.split_once('=') {
                    Some(("page", n)) => {
                        this.page = n.parse::<usize>().unwrap_or(0).min(PAGES.len() - 1)
                    }
                    _ if part == "all" => this.separate_library = true,
                    _ if part == "start" => {
                        this.page = PAGES.len() - 1;
                        cx.defer_in(window, |this, _, cx| this.start(cx));
                    }
                    _ => {}
                }
            }
        }
        this
    }

    // ---- state ----------------------------------------------------------------------------

    fn add_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.folders.contains(&folder) {
            return;
        }
        self.folders.push(folder.clone());
        self.counts.insert(folder.clone(), None);
        // Purely informational count, off the UI thread.
        let f = folder.clone();
        let count = cx.background_spawn(async move { scanner::find_audio_files(&f, |_| {}).len() });
        cx.spawn(async move |this, cx| {
            let n = count.await;
            this.update(cx, |this, cx| {
                if let Some(slot) = this.counts.get_mut(&folder) {
                    *slot = Some(n);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn pick_folders(
        &mut self,
        prompt: &'static str,
        multiple: bool,
        cx: &mut Context<Self>,
        apply: fn(&mut Self, Vec<PathBuf>, &mut Context<Self>),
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
                    apply(this, paths, cx);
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

    fn song_count(&self) -> usize {
        self.counts.values().map(|c| c.unwrap_or(0)).sum()
    }

    fn models_dir(&self) -> PathBuf {
        self.models_dir.clone().unwrap_or_else(default_models_dir)
    }

    /// The library folders with where each keeps its stems.
    fn library_folders(&self) -> Vec<LibraryFolder> {
        self.folders
            .iter()
            .map(|path| LibraryFolder {
                path: path.clone(),
                stems_dir: self.stems_dirs.get(path).cloned(),
            })
            .collect()
    }

    /// Asks for the folder the library folder `library` keeps its stems in.
    fn pick_stems_dir(&mut self, library: PathBuf, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Keep stems here".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                this.update(cx, |this, cx| {
                    match paths.pop() {
                        // The default place is not written down as a choice.
                        Some(chosen) if chosen != library.join(STEMS_FOLDER) => {
                            this.stems_dirs.insert(library, chosen);
                        }
                        Some(_) => {
                            this.stems_dirs.remove(&library);
                        }
                        None => {}
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn is_installed(&self, model: &str) -> bool {
        ModelManifest::is_installed(&self.models_dir(), model)
    }

    /// Bytes to download / copy for the models selected for "now".
    fn model_bytes(&self) -> u64 {
        all_models()
            .filter(|m| self.models_now.contains(m.name) && !self.is_installed(m.name))
            .map(|m| m.approx_size)
            .sum()
    }

    fn stem_format(&self) -> StemFormat {
        StemFormat::from_setting(&self.base.separation.stem_format)
    }

    /// Roughly what the stems of one song take with the default model, in the chosen
    /// format.
    fn stems_per_song(&self) -> u64 {
        let s = &self.base.separation;
        stems_per_song(&s.default_model, self.stem_format(), s.stem_kbps)
    }

    /// Roughly what the stems of all songs take, if the library is separated now.
    fn stems_bytes(&self) -> u64 {
        self.folders.iter().map(|f| self.stems_bytes_of(f)).sum()
    }

    /// Roughly what the stems of the songs of one library folder take, if the library is
    /// separated now.
    fn stems_bytes_of(&self, library: &Path) -> u64 {
        let songs = self.counts.get(library).copied().flatten().unwrap_or(0);
        if self.separate_library {
            songs as u64 * self.stems_per_song()
        } else {
            0
        }
    }

    /// Things that would make the run fail or ask later. Start stays disabled while any exist.
    fn problems(&self, cx: &App) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.library_folders() {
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
        let to_install: Vec<&str> = self
            .models_now
            .iter()
            .map(|s| s.as_str())
            .filter(|m| !self.is_installed(m))
            .collect();
        if !to_install.is_empty() {
            if source.is_empty() {
                out.push("Models are selected for installation but no model source is set.".into());
            } else if !is_url(&source) {
                for m in &to_install {
                    if ModelManifest::load(Path::new(&source), m).is_err() {
                        out.push(format!("The model source folder does not contain {m}."));
                    }
                }
            }
        }
        let default_model = &self.base.separation.default_model;
        if self.separate_library
            && !self.models_now.contains(default_model)
            && !self.is_installed(default_model)
        {
            out.push(format!(
                "Separating the library needs the {default_model} model installed now."
            ));
        }
        if let Some(free) = free_space(&self.models_dir())
            && self.model_bytes() > free
        {
            out.push(format!(
                "Not enough space in the models folder: {} needed, {} free.",
                format_size(self.model_bytes()),
                format_size(free)
            ));
        }
        // Each stems folder against the songs of its own library folder: two on one disk
        // are not added up.
        for f in self.library_folders() {
            let need = self.stems_bytes_of(&f.path);
            if let Some(free) = free_space(&f.stems_dir())
                && need > free
            {
                out.push(format!(
                    "Not enough space in the stems folder {}: about {} needed, {} free.",
                    f.stems_dir().display(),
                    format_size(need),
                    format_size(free)
                ));
            }
        }
        out
    }

    /// The settings as the answers make them.
    fn settings(&self, cx: &App) -> Settings {
        let mut settings = self.base.clone();
        settings.library_folders = self.library_folders();
        settings.models_dir = self.models_dir.clone();
        let source = self.source_text(cx);
        settings.separation.models_base_url = (!source.is_empty()).then_some(source);
        settings.separation.download_models = if self.models_now.len() == all_models().count() {
            "upfront".into()
        } else {
            "on_demand".into()
        };
        settings.setup_completed = true;
        settings
    }

    /// "Start": saves the settings and hands over to the library.
    #[profiling::function]
    fn start(&mut self, cx: &mut Context<Self>) {
        if !self.problems(cx).is_empty() {
            return;
        }
        let settings = self.settings(cx);
        let saved = std::fs::create_dir_all(settings.models_dir())
            .map_err(anyhow::Error::from)
            .and_then(|()| settings.save(&self.settings_path));
        match saved {
            Ok(()) => cx.emit(SetupFinished {
                models: self.models_now.iter().cloned().collect(),
                separate_library: self.separate_library,
            }),
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    // ---- pages ----------------------------------------------------------------------------

    fn heading(title: &'static str, text: &'static str, cx: &App) -> Div {
        div()
            .v_flex()
            .gap_1()
            .child(div().text_xl().child(title))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
    }

    fn path_row(
        &self,
        id: &'static str,
        label: &'static str,
        path: &Path,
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

    fn page_library(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (border, muted_fg) = (theme.border, theme.muted_foreground);
        let rows: Vec<_> = self
            .folders
            .iter()
            .enumerate()
            .map(|(i, folder)| {
                let count = match self.counts.get(folder).copied().flatten() {
                    Some(n) => format!("{n} audio files"),
                    None => "counting…".to_string(),
                };
                let folder = folder.clone();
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
                            .truncate()
                            .text_sm()
                            .child(folder.display().to_string()),
                    )
                    .child(div().text_xs().text_color(muted_fg).child(count))
                    .child(
                        Button::new(("remove-folder", i))
                            .xsmall()
                            .label("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.folders.retain(|f| f != &folder);
                                this.counts.remove(&folder);
                                this.stems_dirs.remove(&folder);
                                cx.notify();
                            })),
                    )
            })
            .collect();
        div()
            .v_flex()
            .gap_4()
            .child(Self::heading(
                "Which folders hold your music?",
                "Songs in these folders appear in the library. Files are only read, never changed.",
                cx,
            ))
            .child(
                div()
                    .v_flex()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .children(rows)
                    .when(self.folders.is_empty(), |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_sm()
                                .text_color(muted_fg)
                                .child("No folders yet. You can also add folders later."),
                        )
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .child(
                        Button::new("add-folder")
                            .label("Add folder…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_folders("Add to library", true, cx, |this, paths, cx| {
                                    for p in paths {
                                        this.add_folder(p, cx);
                                    }
                                });
                            })),
                    ),
            )
    }

    fn page_storage(&self, cx: &mut Context<Self>) -> Div {
        let free = |p: &Path| {
            free_space(p)
                .map(|b| format!("{} free", format_size(b)))
                .unwrap_or_else(|| "free space unknown".into())
        };
        let models_note = format!(
            "The separation and analysis models. It can be on a network drive that several computers share. {}.",
            free(&self.models_dir())
        );
        let (border, muted_fg) = (cx.theme().border, cx.theme().muted_foreground);
        let stems_rows: Vec<_> = self
            .library_folders()
            .into_iter()
            .enumerate()
            .map(|(i, folder)| {
                let stems = folder.stems_dir();
                let place = if stems == folder.path {
                    "Next to each music file".to_string()
                } else {
                    stems.display().to_string()
                };
                let (library, reset) = (folder.path.clone(), folder.path.clone());
                div()
                    .v_flex()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .truncate()
                            .child(format!("Stems of {}", folder.path.display())),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(place))
                            .child(div().text_xs().text_color(muted_fg).child(free(&stems)))
                            .when(folder.stems_dir.is_some(), |d| {
                                d.child(
                                    Button::new(("stems-default", i))
                                        .xsmall()
                                        .label("Use the default folder")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.stems_dirs.remove(&reset);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new(("stems-change", i))
                                    .xsmall()
                                    .label("Change…")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pick_stems_dir(library.clone(), cx);
                                    })),
                            ),
                    )
            })
            .collect();
        let custom = self.models_dir.is_some();
        div()
            .v_flex()
            .gap_5()
            .child(Self::heading(
                "Where should the app keep its data?",
                "Each library folder keeps the stems of its songs in a stems folder of its own, laid out like the \
                 library folder. Stems take the most space; put them on a larger disk if you like.",
                cx,
            ))
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_sm().child("Stems folders"))
                    .child(
                        div()
                            .v_flex()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .children(stems_rows)
                            .when(self.folders.is_empty(), |d| {
                                d.child(div().p_3().text_sm().text_color(muted_fg).child(
                                    "No library folders yet. A folder added later keeps its stems in its folder \"stems\".",
                                ))
                            }),
                    )
            )
            .child(self.path_row(
                "change-models",
                "Models folder",
                &self.models_dir(),
                models_note,
                cx,
                |this, _, _, cx| {
                    this.pick_folders("Use as models folder", false, cx, |this, mut paths, _| {
                        if let Some(p) = paths.pop() {
                            this.models_dir = (p != default_models_dir()).then_some(p);
                        }
                    });
                },
            ))
            .when(custom, |d| {
                d.child(
                    div().h_flex().child(
                        Button::new("models-default")
                            .small()
                            .label("Use the default models folder")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.models_dir = None;
                                cx.notify();
                            })),
                    ),
                )
            })
            .child(stem_format_choice(
                self.stem_format(),
                self.base.separation.stem_kbps,
                self.stems_per_song(),
                cx,
                |this, format| {
                    this.base.separation.stem_format = format.id().to_string();
                },
                |this, kbps| this.base.separation.stem_kbps = kbps,
            ))
    }

    fn page_models(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (border, muted_fg, hover) = (theme.border, theme.muted_foreground, theme.list_hover);
        let default_model = self.base.separation.default_model.clone();
        let rows: Vec<_> = all_models()
            .map(|m| {
                let installed = self.is_installed(m.name);
                let name = m.name;
                let checked = installed || self.models_now.contains(name);
                let state = if installed {
                    "Already installed".to_string()
                } else if checked {
                    format!("Install now · about {}", format_size(m.approx_size))
                } else {
                    format!("When first needed · about {}", format_size(m.approx_size))
                };
                // The checkbox is the whole row: a click anywhere on it ticks the model.
                Checkbox::new(name)
                    .accessibility_label(name)
                    .checked(checked)
                    .disabled(installed)
                    .w_full()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .when(!installed, |c| {
                        c.cursor_pointer().hover(move |s| s.bg(hover))
                    })
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        if *on {
                            this.models_now.insert(name.to_string());
                        } else {
                            this.models_now.remove(name);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .v_flex()
                                    .child(div().text_sm().child(if name == default_model {
                                        format!("{name} (default)")
                                    } else {
                                        name.to_string()
                                    }))
                                    .child(
                                        div().text_xs().text_color(muted_fg).child(m.description),
                                    ),
                            )
                            .child(div().text_xs().text_color(muted_fg).child(state)),
                    )
            })
            .collect();
        div()
            .v_flex()
            .gap_4()
            .child(Self::heading(
                "Which separation models should be installed now?",
                "Ticked models are downloaded when the library opens. The others are fetched the first time you use them.",
                cx,
            ))
            .child(div().v_flex().rounded_md().border_1().border_color(border).children(rows))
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
                    .child(div().text_xs().text_color(muted_fg).child(
                        "A web address or a local folder that holds the exported model files. No other downloads are needed.",
                    )),
            )
            .child({
                let current = device_choice(&self.base.separation.device);
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_sm().child("Run separation on"))
                    .child(div().h_flex().gap_2().children(DEVICES.iter().enumerate().map(|(i, d)| {
                        let b = Button::new(("device", i)).small().label(d.1);
                        (if d.0 == current.0 { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                            this.base.separation.device = d.0.to_string();
                            cx.notify();
                        }))
                    })))
                    .child(div().text_xs().text_color(muted_fg).child(current.2))
            })
    }

    fn page_processing(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (border, primary, muted_fg) = (theme.border, theme.primary, theme.muted_foreground);
        let hover = theme.list_hover;
        let songs = self.song_count();
        let option = |id: &'static str,
                      on: bool,
                      selected: bool,
                      title: &'static str,
                      text: String,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .v_flex()
                .gap_1()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(if selected { primary } else { border })
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.separate_library = on;
                    cx.notify();
                }))
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(muted_fg).child(text))
        };
        div()
            .v_flex()
            .gap_4()
            .child(Self::heading("When should songs be separated?", "Separation takes roughly 10–30 seconds per song on this kind of machine.", cx))
            .child(option(
                "on-demand",
                false,
                !self.separate_library,
                "When I open a song",
                "Nothing is separated now. Each song is separated when you ask for it.".into(),
                cx,
            ))
            .child(option(
                "whole-library",
                true,
                self.separate_library,
                "The whole library now",
                format!(
                    "All {songs} songs are put into the queue and separated{} one after another while you use the app; the queue shows them and can cancel them. Needs about {} for stems and can take a long time.",
                    if self.base.analysis.auto { " and analysed" } else { "" },
                    format_size(songs as u64 * self.stems_per_song())
                ),
                cx,
            ))
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .pt_2()
                    .child(
                        // Label and explanation are both part of the checkbox, so a click
                        // on either ticks it.
                        Checkbox::new("auto-analysis")
                            .label("Analyse songs automatically")
                            .checked(self.base.analysis.auto)
                            .w_full()
                            .p_2()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.base.analysis.auto = *on;
                                cx.notify();
                            }))
                            .child(div().text_xs().text_color(muted_fg).child(
                                "Detects tempo and bars, key, chords and sections, a few seconds per song. \
                                 It follows each separation, and can also be started by hand for each song.",
                            )),
                    ),
            )
    }

    fn page_summary(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (border, muted_fg, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let counting = self.counts.values().any(|c| c.is_none());
        let to_install: Vec<String> = self
            .models_now
            .iter()
            .filter(|m| !self.is_installed(m))
            .cloned()
            .collect();
        let mut lines = vec![
            (
                "Library".to_string(),
                match (self.folders.len(), counting) {
                    (0, _) => "No folders; add them later from the library panel".to_string(),
                    (n, true) => format!("{n} folder(s), still counting files"),
                    (n, false) => format!("{n} folder(s), {} audio files", self.song_count()),
                },
            ),
            (
                "Stems".to_string(),
                match self.library_folders().as_slice() {
                    [] => "In the folder \"stems\" of each library folder".to_string(),
                    folders => folders
                        .iter()
                        .map(|f| f.stems_dir().display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                },
            ),
            (
                "Models folder".to_string(),
                self.models_dir().display().to_string(),
            ),
            (
                "Stem format".to_string(),
                if self.stem_format().is_lossy() {
                    format!(
                        "{}, {} kbit/s",
                        self.stem_format().label(),
                        self.stem_format().bit_rate(self.base.separation.stem_kbps)
                    )
                } else {
                    self.stem_format().label().to_string()
                },
            ),
            (
                "Models now".to_string(),
                if to_install.is_empty() {
                    "Nothing to install".to_string()
                } else {
                    format!(
                        "{} (about {})",
                        to_install.join(", "),
                        format_size(self.model_bytes())
                    )
                },
            ),
            (
                "Separation".to_string(),
                if self.separate_library {
                    format!(
                        "All {} songs, in the queue (about {} of stems){}",
                        self.song_count(),
                        format_size(self.stems_bytes()),
                        if self.base.analysis.auto {
                            ", then analysed"
                        } else {
                            ""
                        }
                    )
                } else {
                    "When a song is opened".to_string()
                },
            ),
        ];
        let source = self.source_text(cx);
        lines.push((
            "Model source".to_string(),
            if source.is_empty() {
                "Not set".to_string()
            } else {
                source
            },
        ));
        let problems = self.problems(cx);
        div()
            .v_flex()
            .gap_4()
            .child(Self::heading("Ready to set up", "Start saves this and opens the library. What is left to do runs there, as tasks of the queue.", cx))
            .child(div().v_flex().rounded_md().border_1().border_color(border).children(lines.into_iter().map(|(k, v)| {
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(div().w(px(120.0)).flex_shrink_0().text_sm().text_color(muted_fg).child(k))
                    .child(div().flex_1().min_w_0().text_sm().child(v))
            })))
            .children(problems.into_iter().map(|p| div().text_sm().text_color(danger).child(p)))
            .children(self.error.as_ref().map(|e| {
                div()
                    .text_sm()
                    .text_color(danger)
                    .child(format!("Could not save the settings: {e}"))
            }))
    }
}

impl Render for Wizard {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, border, muted_fg, primary) = (
            theme.background,
            theme.foreground,
            theme.border,
            theme.muted_foreground,
            theme.primary,
        );

        let body = match self.page {
            0 => self.page_library(cx),
            1 => self.page_storage(cx),
            2 => self.page_models(cx),
            3 => self.page_processing(cx),
            _ => self.page_summary(cx),
        };
        let last = self.page == PAGES.len() - 1;
        let blocked = last && !self.problems(cx).is_empty();
        let footer = div()
            .h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .h_flex()
                    .gap_3()
                    .children(PAGES.iter().enumerate().map(|(i, name)| {
                        div()
                            .text_xs()
                            .text_color(if i == self.page { primary } else { muted_fg })
                            .child(format!("{}  {name}", i + 1))
                    })),
            )
            .child(
                Button::new("back")
                    .label("Back")
                    .disabled(self.page == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = this.page.saturating_sub(1);
                        cx.notify();
                    })),
            )
            .child(if last {
                Button::new("start")
                    .primary()
                    .label("Start")
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
            } else {
                Button::new("next")
                    .primary()
                    .label("Next")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page += 1;
                        cx.notify();
                    }))
            });

        div()
            .flex_1()
            .min_h_0()
            .h_flex()
            .justify_center()
            .bg(bg)
            .text_color(fg)
            .child(
                div()
                    .w(px(760.0))
                    .max_w_full()
                    .h_full()
                    .v_flex()
                    .child(
                        div()
                            .id("wizard-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_8()
                            .child(body),
                    )
                    .child(
                        div()
                            .px_8()
                            .py_4()
                            .border_t_1()
                            .border_color(border)
                            .child(footer),
                    ),
            )
    }
}
