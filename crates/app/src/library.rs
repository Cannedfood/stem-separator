//! Library side panel: a field that filters the list on top, the songs below. (Searching
//! from anywhere is the title bar's `search_bar.rs`.)

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stemsep_core::jobs::{JobStatus, format_eta};
use stemsep_core::store::Track;

use crate::backend::{Backend, format_duration};

pub struct OpenTrack(pub i64);

/// The "Storage…" button was pressed.
pub struct OpenStorage;

pub struct LibraryPanel {
    backend: Rc<Backend>,
    search: Entity<InputState>,
    tracks: Rc<Vec<Track>>,
    selected: Option<i64>,
    /// The song Enter in the search field opens; Up and Down move it. Shown while the
    /// search field has the keyboard.
    cursor: Option<i64>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for LibraryPanel {}
impl EventEmitter<OpenStorage> for LibraryPanel {}

impl LibraryPanel {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter the list"));
        let sub = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        // A new search starts at its first result.
                        this.cursor = None;
                        this.refresh(cx);
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    InputEvent::PressEnter { .. } => this.open_cursor(window, cx),
                    _ => {}
                }
            },
        );
        let mut this = Self {
            backend,
            search,
            tracks: Rc::new(Vec::new()),
            selected: None,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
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
        // The cursor stays on its song while that is listed, else it is on the first one.
        if !self.tracks.iter().any(|t| Some(t.id) == self.cursor) {
            self.cursor = self.tracks.first().map(|t| t.id);
        }
        cx.notify();
    }

    /// Moves the cursor up or down the list, stopping at its ends.
    fn move_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.tracks.is_empty() {
            return;
        }
        let at = self.tracks.iter().position(|t| Some(t.id) == self.cursor);
        let next = match at {
            Some(i) => (i as isize + step).clamp(0, self.tracks.len() as isize - 1) as usize,
            None => 0,
        };
        self.cursor = Some(self.tracks[next].id);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Opens the song the cursor is on and clears the search: it has done its job, and the
    /// next one starts from nothing. The list is the whole library again, at the opened song.
    fn open_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.cursor else { return };
        self.selected = Some(id);
        cx.emit(OpenTrack(id));
        // Setting the text from here sends no `Change`.
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.refresh(cx);
        self.cursor = Some(id);
        if let Some(at) = self.tracks.iter().position(|t| t.id == id) {
            self.scroll.scroll_to_item(at, ScrollStrategy::Center);
        }
    }

    /// Asks for folders and adds them to the library.
    pub fn add_folder(&mut self, cx: &mut Context<Self>) {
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
                    this.backend.watch_library();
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        // The cursor only means something while Enter would act on it.
        let cursor = self
            .cursor
            .filter(|_| self.search.focus_handle(cx).is_focused(window));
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
                    .border_l_2()
                    .border_color(gpui_kit::transparent_black())
                    .when(self.selected == Some(id), |d| d.bg(active))
                    .when(cursor == Some(id), |d| d.bg(hover).border_color(primary))
                    .hover(|s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(id);
                        this.cursor = Some(id);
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
    /// Marks a song that was opened from elsewhere, and brings it into view.
    pub fn show_opened(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        if let Some(at) = self.tracks.iter().position(|t| t.id == id) {
            self.scroll.scroll_to_item(at, ScrollStrategy::Center);
        }
        cx.notify();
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
            .child(
                div()
                    .p_2()
                    // Up and Down do nothing in a one-line field: they move through the results.
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        this.move_cursor(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        this.move_cursor(1, cx);
                        cx.stop_propagation();
                    }))
                    .child(Input::new(&self.search).cleanable(true)),
            )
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
                        uniform_list("tracks", count, cx.processor(Self::render_rows))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(footer_text),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new("rescan")
                                    .small()
                                    .label("Rescan")
                                    .tooltip(
                                        "Look through the library folders again. Changes to them are \
                                         also noticed by themselves while the app runs.",
                                    )
                                    .disabled(!has_folders || scan.as_ref().is_some_and(|j| j.is_active()))
                                    .on_click(cx.listener(|this, _, _, _| this.backend.scan_library())),
                            )
                            .child(
                                Button::new("storage")
                                    .small()
                                    .label("Storage…")
                                    .tooltip("Disk usage, models, removing stems")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenStorage))),
                            )
                            .child(
                                Button::new("add-folder")
                                    .small()
                                    .label("Add folder…")
                                    .on_click(cx.listener(|this, _, _, cx| this.add_folder(cx))),
                            ),
                    ),
            )
    }
}
