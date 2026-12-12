//! The "Storage" dialog: what the models and the song folders take on disk, and the ways to
//! get room back. Models can be downloaded and deleted here; the stems of a song can be
//! removed (what is known about the song stays), and the folders of songs that are not in
//! the library any more can be removed whole.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_core::store::SongUsage;
use stem_separation::models::{ANALYSIS_MODELS, CATALOG, installed_size, remove_model};

use crate::backend::{Backend, ModelState, model_state};

/// Stems or a song folder were removed: whoever shows songs looks at them again.
pub struct StorageChanged;

pub struct StorageView {
    backend: Rc<Backend>,
    /// `None` while the song folders are being measured.
    usage: Option<Vec<SongUsage>>,
    /// The button that was clicked once and removes at the second click.
    confirm: Option<String>,
    error: Option<String>,
}

impl EventEmitter<StorageChanged> for StorageView {}

/// A size for reading: "1.2 GB", "85 MB", "340 kB".
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / 1e6)
    } else if bytes >= 1_000 {
        format!("{:.0} kB", bytes as f64 / 1e3)
    } else {
        format!("{bytes} bytes")
    }
}

impl StorageView {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>) -> Self {
        Self {
            backend,
            usage: None,
            confirm: None,
            error: None,
        }
    }

    /// Measures the song folders again, off the UI thread.
    #[profiling::function]
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let store = self.backend.store.clone();
        cx.spawn(async move |this, cx| {
            let usage = cx.background_spawn(async move { store.disk_usage() }).await;
            this.update(cx, |this, cx| {
                match usage {
                    Ok(usage) => this.usage = Some(usage),
                    Err(e) => this.error = Some(format!("{e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Called when the dialog opens.
    pub fn opened(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        self.error = None;
        self.refresh(cx);
    }

    /// True at the second click on the button `key`; the first only arms it.
    fn confirmed(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.confirm.as_deref() == Some(key) {
            self.confirm = None;
            true
        } else {
            self.confirm = Some(key.to_string());
            cx.notify();
            false
        }
    }

    fn done(&mut self, result: anyhow::Result<()>, cx: &mut Context<Self>) {
        self.error = result.err().map(|e| format!("{e:#}"));
        cx.emit(StorageChanged);
        self.refresh(cx);
        cx.notify();
    }

    /// Whether a task of the song is waiting or running: its folder is then left alone.
    fn song_busy(&self, track_id: i64) -> bool {
        let jobs = &self.backend.jobs;
        let active = |key: &str| jobs.find(key).is_some_and(|j| j.is_active());
        active(&Backend::separation_key(track_id))
            || active(&Backend::lyrics_key(track_id))
            || self
                .backend
                .analysis_summary(track_id)
                .is_some_and(|s| s.is_active())
    }

    #[profiling::function]
    fn render_models(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let models_dir = self.backend.settings.borrow().models_dir();
        // A model is not deleted from under a task that may be using it.
        let queue_busy = self.backend.jobs.has_active();
        let mut total = 0;
        let rows: Vec<_> = CATALOG
            .iter()
            .chain(ANALYSIS_MODELS)
            .enumerate()
            .map(|(i, m)| {
                let name = m.name;
                let size = installed_size(&models_dir, name);
                total += size;
                let job = self.backend.jobs.find(&Backend::model_key(name));
                let (status, bad) = match model_state(size > 0, job.as_ref()) {
                    ModelState::Waiting => ("Waiting".to_string(), false),
                    ModelState::Downloading { done, total, .. } => {
                        let percent = if total > 0 {
                            done as f32 / total as f32 * 100.0
                        } else {
                            0.0
                        };
                        (format!("Downloading… {percent:.0}%"), false)
                    }
                    ModelState::Failed(why) => (format!("Download failed: {why}"), true),
                    ModelState::Installed => (format!("Installed · {}", format_bytes(size)), false),
                    ModelState::Missing => (
                        format!("Not installed · about {}", format_bytes(m.approx_size)),
                        false,
                    ),
                };
                let downloading = job.as_ref().is_some_and(|j| j.is_active());
                let key = format!("model:{name}");
                let armed = self.confirm.as_deref() == Some(key.as_str());
                let button = if size > 0 {
                    let b = Button::new(("model-delete", i))
                        .small()
                        .label(if armed { "Really delete?" } else { "Delete" })
                        .disabled(queue_busy)
                        .tooltip(if queue_busy {
                            "Not while tasks are running or waiting: one of them may use the model"
                        } else {
                            "Delete the model's files. It can be downloaded again."
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.confirmed(&key, cx) {
                                let dir = this.backend.settings.borrow().models_dir();
                                let result = remove_model(&dir, name);
                                this.done(result, cx);
                            }
                        }));
                    if armed { b.danger() } else { b }
                } else {
                    Button::new(("model-download", i))
                        .small()
                        .label("Download")
                        .disabled(downloading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm = None;
                            this.backend.download_model(name);
                            cx.notify();
                        }))
                };
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .when(i > 0, |d| d.border_t_1().border_color(border))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(name))
                            .child(div().text_xs().text_color(muted_fg).child(m.description)),
                    )
                    .child(
                        div()
                            .max_w(px(220.0))
                            .text_xs()
                            .text_color(if bad { danger } else { muted_fg })
                            .child(status),
                    )
                    .child(button)
            })
            .collect();
        div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .child(div().flex_1().text_sm().child("Models"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(format!("{} installed", format_bytes(total))),
                    ),
            )
            .child(
                div()
                    .v_flex()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .children(rows),
            )
    }

    #[profiling::function]
    fn render_songs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, warning) = (theme.border, theme.muted_foreground, theme.warning);
        let stems_dirs = self
            .backend
            .store
            .stems_dirs()
            .iter()
            .map(|dir| dir.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let heading = div().text_sm().child("Songs");
        let Some(usage) = &self.usage else {
            return div().v_flex().gap_2().child(heading).child(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(format!("Measuring {stems_dirs}…")),
            );
        };
        let total: u64 = usage.iter().map(|u| u.bytes()).sum();
        let gone: Vec<&SongUsage> = usage.iter().filter(|u| u.track_id.is_none()).collect();
        let gone_bytes: u64 = gone.iter().map(|u| u.bytes()).sum();
        let songs = |n: usize| if n == 1 { "song" } else { "songs" };
        let mut summary = format!(
            "{} in {} {} in {}.",
            format_bytes(total),
            usage.len(),
            if usage.len() == 1 {
                "song folder"
            } else {
                "song folders"
            },
            if stems_dirs.is_empty() {
                "no stems folder"
            } else {
                &stems_dirs
            }
        );
        if !gone.is_empty() {
            summary.push_str(&format!(
                " {} of it belongs to {} {} not in the library any more.",
                format_bytes(gone_bytes),
                gone.len(),
                songs(gone.len())
            ));
        }

        let rows: Vec<_> = usage
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let mut parts: Vec<String> = u
                    .separations
                    .iter()
                    .map(|(model, bytes)| format!("{model} {}", format_bytes(*bytes)))
                    .collect();
                parts.push(format!("song data {}", format_bytes(u.data_bytes)));
                let key = format!("song:{}", u.folder.display());
                let armed = self.confirm.as_deref() == Some(key.as_str());
                let button = match u.track_id {
                    // Not in the library: nothing can be done with the folder but remove it.
                    None => {
                        let folder = u.folder.clone();
                        let b = Button::new(("song-remove", i))
                            .small()
                            .label(if armed {
                                "Really remove?"
                            } else {
                                "Remove folder"
                            })
                            .tooltip(
                                "Delete the folder with its stems, analysis and everything \
                                 that was edited by hand. This cannot be undone.",
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.confirmed(&key, cx) {
                                    let result = this.backend.store.remove_song_folder(&folder);
                                    this.done(result, cx);
                                }
                            }));
                        Some(if armed { b.danger() } else { b })
                    }
                    Some(id) if !u.separations.is_empty() => {
                        let busy = self.song_busy(id);
                        let b = Button::new(("song-stems", i))
                            .small()
                            .label(if armed {
                                "Really remove?"
                            } else {
                                "Remove stems"
                            })
                            .disabled(busy)
                            .tooltip(if busy {
                                "Not while a task of this song is running or waiting"
                            } else {
                                "Delete the stems of this song. Tempo, sections, chords and the \
                                 rest of what is known about it stay; it can be separated again."
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.confirmed(&key, cx) {
                                    let result = this.backend.store.remove_stems(id);
                                    this.done(result, cx);
                                }
                            }));
                        Some(if armed { b.danger() } else { b })
                    }
                    Some(_) => None,
                };
                div()
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .when(i > 0, |d| d.border_t_1().border_color(border))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(u.title.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(parts.join(" · ")),
                            )
                            .when(u.track_id.is_none(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(warning)
                                        .child("Not in the library any more"),
                                )
                            }),
                    )
                    .child(div().text_sm().child(format_bytes(u.bytes())))
                    .children(button)
            })
            .collect();

        div()
            .v_flex()
            .gap_2()
            .child(heading)
            .child(div().text_xs().text_color(muted_fg).child(summary))
            .when(!rows.is_empty(), |d| {
                d.child(
                    div()
                        .id("storage-songs")
                        .v_flex()
                        .max_h(px(320.0))
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .children(rows),
                )
            })
    }
}

impl Render for StorageView {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        div()
            .v_flex()
            .gap_5()
            .children(
                self.error
                    .clone()
                    .map(|e| div().text_sm().text_color(danger).child(e)),
            )
            .child(self.render_models(cx))
            .child(self.render_songs(cx))
    }
}
