//! Library side panel: search field on top, list of songs below.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stemsep_core::jobs::{JobStatus, format_eta};
use stemsep_core::store::Track;

use crate::backend::{Backend, format_duration};

pub struct OpenTrack(pub i64);

pub struct LibraryPanel {
    backend: Rc<Backend>,
    search: Entity<InputState>,
    tracks: Rc<Vec<Track>>,
    selected: Option<i64>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for LibraryPanel {}

impl LibraryPanel {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search songs"));
        let sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh(cx);
            }
        });
        let mut this = Self {
            backend,
            search,
            tracks: Rc::new(Vec::new()),
            selected: None,
            _subscriptions: vec![sub],
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        match self.backend.store.search_tracks(&query) {
            Ok(tracks) => self.tracks = Rc::new(tracks),
            Err(e) => eprintln!("library query failed: {e:#}"),
        }
        cx.notify();
    }

    fn add_folder(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add to library".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| {
                    {
                        let mut settings = this.backend.settings.borrow_mut();
                        for p in paths {
                            if !settings.library_folders.contains(&p) {
                                settings.library_folders.push(p);
                            }
                        }
                    }
                    this.backend.save_settings();
                    this.backend.scan_library();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let theme = cx.theme();
        let (hover, active, muted_fg, primary) = (
            theme.list_hover,
            theme.list_active,
            theme.muted_foreground,
            theme.primary,
        );
        let tracks = self.tracks.clone();
        range
            .filter_map(|i| tracks.get(i))
            .map(|t| {
                let id = t.id;
                let job = self
                    .backend
                    .jobs
                    .find(&Backend::separation_key(id))
                    .filter(|j| j.is_active());
                let badge = match (&job, t.separated) {
                    (Some(j), _) if j.status == JobStatus::Queued => {
                        Some(("queued".to_string(), muted_fg))
                    }
                    (Some(j), _) => Some((
                        format!("{:.0}%", j.fraction().unwrap_or(0.0) * 100.0),
                        primary,
                    )),
                    (None, true) => Some(("●".to_string(), primary)),
                    (None, false) => None,
                };
                let mut sub = String::new();
                if !t.artist.is_empty() {
                    sub.push_str(&t.artist);
                }
                if !t.album.is_empty() {
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(&t.album);
                }
                div()
                    .id(("track", id as usize))
                    .h(px(46.))
                    .w_full()
                    .px_3()
                    .v_flex()
                    .justify_center()
                    .cursor_pointer()
                    .when(self.selected == Some(id), |d| d.bg(active))
                    .hover(|s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(id);
                        cx.emit(OpenTrack(id));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(t.title.clone()),
                            )
                            .children(badge.map(|(text, color)| {
                                div().text_xs().text_color(color).child(text)
                            })),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(div().flex_1().min_w_0().truncate().child(sub))
                            .child(format_duration(t.duration_s)),
                    )
            })
            .collect()
    }
}

impl LibraryPanel {
    /// Puts the cursor into the search field.
    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search.focus_handle(cx).focus(window, cx);
    }
}

impl Render for LibraryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, bg) = (theme.border, theme.muted_foreground, theme.sidebar);
        let count = self.tracks.len();
        let scan = self.backend.jobs.find("scan");
        let has_folders = !self.backend.settings.borrow().library_folders.is_empty();

        let footer_text = match &scan {
            Some(j) if j.is_active() => {
                let mut text = j.message.clone();
                if let Some(f) = j.fraction() {
                    text = format!("{text} — {:.0}%", f * 100.0);
                }
                if let Some(eta) = j.eta {
                    text = format!("{text}, {} left", format_eta(eta));
                }
                text
            }
            Some(j) if j.status == JobStatus::Failed => {
                format!("Scan failed: {}", j.error.clone().unwrap_or_default())
            }
            _ => format!("{count} songs"),
        };

        div()
            .v_flex()
            .w(px(300.))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .child(div().p_2().child(Input::new(&self.search).cleanable(true)))
            .child(if count == 0 {
                div()
                    .flex_1()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .text_sm()
                    .text_color(muted_fg)
                    .child(if has_folders {
                        "No songs found"
                    } else {
                        "Your library is empty"
                    })
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("tracks", count, cx.processor(Self::render_rows)).size_full(),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(footer_text),
                    )
                    .child(
                        Button::new("add-folder")
                            .small()
                            .label("Add folder…")
                            .on_click(cx.listener(Self::add_folder)),
                    ),
            )
    }
}
