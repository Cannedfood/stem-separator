//! Settings screen: everything the setup wizard asked, editable later.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stemsep_core::Settings;
use stemsep_core::settings::free_space;
use stemsep_separator::models::{CATALOG, ModelManifest, is_url};

use crate::wizard::{DEVICES, can_create_in, device_choice, format_size};

pub enum SettingsClosed {
    Saved,
    Cancelled,
}

pub struct SettingsView {
    settings_path: PathBuf,
    original: Settings,
    folders: Vec<PathBuf>,
    data_dir: PathBuf,
    stems_dir: Option<PathBuf>,
    default_model: String,
    device: String,
    source: Entity<InputState>,
    error: Option<String>,
}

impl EventEmitter<SettingsClosed> for SettingsView {}

impl SettingsView {
    pub fn new(settings_path: PathBuf, settings: Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let source_text = settings.separation.models_base_url.clone().unwrap_or_default();
        let source = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://… or a folder with exported models").default_value(source_text)
        });
        cx.observe(&source, |_, _, cx| cx.notify()).detach();
        Self {
            settings_path,
            folders: settings.library_folders.clone(),
            data_dir: settings.data_dir.clone(),
            stems_dir: settings.stems_dir.clone(),
            default_model: settings.separation.default_model.clone(),
            device: device_choice(&settings.separation.device).0.to_string(),
            source,
            error: None,
            original: settings,
        }
    }

    fn stems_dir(&self) -> PathBuf {
        self.stems_dir.clone().unwrap_or_else(|| self.data_dir.join("stems"))
    }

    fn source_text(&self, cx: &App) -> String {
        self.source.read(cx).value().trim().to_string()
    }

    fn edited(&self, cx: &App) -> Settings {
        let mut s = self.original.clone();
        s.library_folders = self.folders.clone();
        s.data_dir = self.data_dir.clone();
        s.stems_dir = self.stems_dir.clone();
        s.separation.default_model = self.default_model.clone();
        // Leave an untouched setting as it was written, so "no change" is recognised.
        if device_choice(&s.separation.device).0 != self.device {
            s.separation.device = self.device.clone();
        }
        let source = self.source_text(cx);
        s.separation.models_base_url = (!source.is_empty()).then_some(source);
        s
    }

    fn problems(&self, cx: &App) -> Vec<String> {
        let mut out = Vec::new();
        for f in &self.folders {
            if !f.is_dir() {
                out.push(format!("Library folder not found: {}", f.display()));
            }
        }
        if !can_create_in(&self.data_dir) {
            out.push(format!("Cannot write to the data folder: {}", self.data_dir.display()));
        }
        if self.stems_dir.is_some() && !can_create_in(&self.stems_dir()) {
            out.push(format!("Cannot write to the stems folder: {}", self.stems_dir().display()));
        }
        let source = self.source_text(cx);
        if !source.is_empty() && !is_url(&source) && !Path::new(&source).is_dir() {
            out.push(format!("Model source folder not found: {source}"));
        }
        out
    }

    fn pick(&mut self, prompt: &'static str, multiple: bool, cx: &mut Context<Self>, apply: fn(&mut Self, Vec<PathBuf>)) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple, prompt: Some(prompt.into()) });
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

    fn section(title: &'static str, text: Option<String>, cx: &App) -> Div {
        div()
            .v_flex()
            .gap_1()
            .child(div().text_lg().child(title))
            .children(text.map(|t| div().text_xs().text_color(cx.theme().muted_foreground).child(t)))
    }

    fn path_row(&self, id: &'static str, label: &'static str, path: PathBuf, note: String, cx: &mut Context<Self>, on_change: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>)) -> Div {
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
                    .child(Button::new(id).label("Change…").on_click(cx.listener(on_change))),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(note))
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, border, muted_fg, danger, warning) =
            (theme.background, theme.foreground, theme.border, theme.muted_foreground, theme.danger, theme.warning);
        let free = |p: &Path| free_space(p).map(|b| format!("{} free", format_size(b))).unwrap_or_else(|| "free space unknown".into());
        let moved = self.data_dir != self.original.data_dir || self.stems_dir() != self.original.stems_dir();
        let problems = self.problems(cx);
        let blocked = !problems.is_empty();
        let models_dir = self.data_dir.join("models");

        let folder_rows: Vec<_> = self
            .folders
            .iter()
            .enumerate()
            .map(|(i, folder)| {
                let folder = folder.clone();
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(folder.display().to_string()))
                    .child(Button::new(("remove-folder", i)).xsmall().label("Remove").on_click(cx.listener(move |this, _, _, cx| {
                        this.folders.retain(|f| f != &folder);
                        cx.notify();
                    })))
            })
            .collect();

        let model_rows: Vec<_> = CATALOG
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let name = m.name;
                let selected = self.default_model == name;
                let installed = ModelManifest::is_installed(&models_dir, name);
                let b = Button::new(("default-model", i)).small().label(if selected { "Default" } else { "Use as default" });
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
                    .child(div().text_xs().text_color(muted_fg).child(if installed {
                        "Installed".to_string()
                    } else {
                        format!("Fetched when first used · about {}", format_size(m.approx_size))
                    }))
                    .child((if selected { b.primary() } else { b }).on_click(cx.listener(move |this, _, _, cx| {
                        this.default_model = name.to_string();
                        cx.notify();
                    })))
            })
            .collect();

        let body = div()
            .v_flex()
            .gap_8()
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .child(Self::section("Library folders", Some("Songs in removed folders disappear from the library; their stems stay on disk.".into()), cx))
                    .child(div().v_flex().rounded_md().border_1().border_color(border).children(folder_rows).when(self.folders.is_empty(), |d| {
                        d.child(div().p_4().text_sm().text_color(muted_fg).child("No folders"))
                    }))
                    .child(div().h_flex().child(Button::new("add-folder").label("Add folder…").on_click(cx.listener(|this, _, _, cx| {
                        this.pick("Add to library", true, cx, |this, paths| {
                            for p in paths {
                                if !this.folders.contains(&p) {
                                    this.folders.push(p);
                                }
                            }
                        });
                    })))),
            )
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .child(Self::section("Storage", None, cx))
                    .child(self.path_row(
                        "change-data",
                        "Data folder",
                        self.data_dir.clone(),
                        format!("Library database and models. {}.", free(&self.data_dir)),
                        cx,
                        |this, _, _, cx| {
                            this.pick("Use as data folder", false, cx, |this, mut paths| {
                                if let Some(p) = paths.pop() {
                                    this.data_dir = p;
                                }
                            });
                        },
                    ))
                    .child(self.path_row(
                        "change-stems",
                        "Stems folder",
                        self.stems_dir(),
                        format!("Separated stems. {}.", free(&self.stems_dir())),
                        cx,
                        |this, _, _, cx| {
                            this.pick("Use as stems folder", false, cx, |this, mut paths| {
                                if let Some(p) = paths.pop() {
                                    this.stems_dir = Some(p);
                                }
                            });
                        },
                    ))
                    .when(self.stems_dir.is_some(), |d| {
                        d.child(div().h_flex().child(Button::new("stems-default").small().label("Keep stems inside the data folder").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.stems_dir = None;
                                cx.notify();
                            }),
                        )))
                    })
                    .when(moved, |d| {
                        d.child(div().text_sm().text_color(warning).child(
                            "Existing data is not moved. A new data folder starts with an empty library and no models; \
                             a new stems folder only receives stems made from now on. Move the files yourself to keep them.",
                        ))
                    }),
            )
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .child(Self::section("Separation", Some("The default model is used for songs that have no stems yet.".into()), cx))
                    .child(div().v_flex().rounded_md().border_1().border_color(border).children(model_rows))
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
            .children(problems.into_iter().map(|p| div().text_sm().text_color(danger).child(p)))
            .children(self.error.clone().map(|e| div().text_sm().text_color(danger).child(e)));

        div().flex_1().min_h_0().h_flex().justify_center().bg(bg).text_color(fg).child(
            div()
                .w(px(760.0))
                .max_w_full()
                .h_full()
                .v_flex()
                .child(div().px_8().pt_6().pb_2().text_xl().child("Settings"))
                .child(div().id("settings-body").flex_1().min_h_0().overflow_y_scroll().px_8().py_4().child(body))
                .child(
                    div()
                        .h_flex()
                        .gap_2()
                        .justify_end()
                        .px_8()
                        .py_4()
                        .border_t_1()
                        .border_color(border)
                        .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsClosed::Cancelled))))
                        .child(Button::new("save").primary().label("Save").disabled(blocked).on_click(cx.listener(|this, _, _, cx| this.save(cx)))),
                ),
        )
    }
}
