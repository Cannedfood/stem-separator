//! Library side panel: a field that filters the list on top, the songs below. (Searching
//! from anywhere is the title bar's `search_bar.rs`.)

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_core::jobs::{JobStatus, format_eta};
use stem_core::store::{Track, TrackOrder};

use crate::backend::{Backend, BulkWork, format_duration};

/// Height of a line of the list and side of a cover in it.
const ROW_PX: f32 = 46.0;
const COVER_PX: f32 = 34.0;

pub struct OpenTrack(pub i64);

/// The "Storage…" button was pressed.
pub struct OpenStorage;

/// A line of the list: a song, or the heading above the songs of an artist or an album.
enum Row {
    Heading {
        title: String,
        note: String,
        /// Albums show their cover here, so their songs need not repeat it.
        cover: Option<PathBuf>,
        /// The songs below it: a click on the heading selects them.
        songs: Vec<i64>,
    },
    Song(Track),
}

/// The songs with the headings their order calls for: one per artist or per album.
fn rows_of(tracks: &[Track], order: TrackOrder) -> Vec<Row> {
    let key = |t: &Track| -> Option<(String, String)> {
        let artist = t.album_artist_or_artist().to_lowercase();
        match order {
            TrackOrder::Artist => Some((artist, String::new())),
            TrackOrder::Album if t.album.is_empty() => Some((String::new(), String::new())),
            TrackOrder::Album => Some((t.album.to_lowercase(), artist)),
            TrackOrder::Title | TrackOrder::Added => None,
        }
    };
    let songs = |n: usize| {
        if n == 1 {
            "1 song".to_string()
        } else {
            format!("{n} songs")
        }
    };
    let mut rows = Vec::with_capacity(tracks.len());
    let mut start = 0;
    while start < tracks.len() {
        let first = &tracks[start];
        let group = key(first);
        let len = match &group {
            Some(group) => tracks[start..]
                .iter()
                .take_while(|t| key(t).as_ref() == Some(group))
                .count(),
            None => tracks.len() - start,
        };
        let members = &tracks[start..start + len];
        if group.is_some() {
            let artist = first.album_artist_or_artist();
            let ids: Vec<i64> = members.iter().map(|t| t.id).collect();
            rows.push(match order {
                TrackOrder::Album if first.album.is_empty() => Row::Heading {
                    title: "No album".into(),
                    note: songs(len),
                    cover: None,
                    songs: ids,
                },
                TrackOrder::Album => {
                    let mut note: Vec<String> = Vec::new();
                    if !artist.is_empty() {
                        note.push(artist.to_string());
                    }
                    if let Some(year) = members.iter().map(|t| t.year).find(|y| *y > 0) {
                        note.push(year.to_string());
                    }
                    note.push(songs(len));
                    Row::Heading {
                        title: first.album.clone(),
                        note: note.join(" · "),
                        cover: members.iter().find_map(|t| t.cover.clone()),
                        songs: ids,
                    }
                }
                _ => Row::Heading {
                    title: if artist.is_empty() {
                        "Unknown artist".into()
                    } else {
                        artist.to_string()
                    },
                    note: songs(len),
                    cover: None,
                    songs: ids,
                },
            });
        }
        rows.extend(members.iter().cloned().map(Row::Song));
        start += len;
    }
    rows
}

pub struct LibraryPanel {
    backend: Rc<Backend>,
    search: Entity<InputState>,
    order: TrackOrder,
    tracks: Rc<Vec<Track>>,
    /// `tracks` with headings, as listed.
    rows: Rc<Vec<Row>>,
    selected: Option<i64>,
    /// The songs that are selected, for "Separate" and "Analyse" to work on: one after a
    /// plain click, more with Ctrl or Shift held, a click on a heading or "select all".
    marked: HashSet<i64>,
    /// Where a selection with Shift held starts: the song that was clicked last.
    anchor: Option<i64>,
    /// The song Enter in the search field opens; Up and Down move it. Shown while the
    /// search field has the keyboard.
    cursor: Option<i64>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for LibraryPanel {}
impl EventEmitter<OpenStorage> for LibraryPanel {}

impl LibraryPanel {
    #[profiling::function]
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
        let order = TrackOrder::from_key(&backend.settings.borrow().library_order);
        let mut this = Self {
            backend,
            search,
            order,
            tracks: Rc::new(Vec::new()),
            rows: Rc::new(Vec::new()),
            selected: None,
            marked: HashSet::new(),
            anchor: None,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: vec![sub],
        };
        this.refresh(cx);
        this
    }

    #[profiling::function]
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        match self.backend.store.search_tracks_by(&query, self.order) {
            Ok(tracks) => {
                self.rows = Rc::new(rows_of(&tracks, self.order));
                self.tracks = Rc::new(tracks);
            }
            Err(e) => eprintln!("library query failed: {e:#}"),
        }
        // What is not listed is not selected: the buttons act on what can be seen.
        let listed: HashSet<i64> = self.tracks.iter().map(|t| t.id).collect();
        self.marked.retain(|id| listed.contains(id));
        // The cursor stays on its song while that is listed, else it is on the first one.
        if !self.tracks.iter().any(|t| Some(t.id) == self.cursor) {
            self.cursor = self.tracks.first().map(|t| t.id);
        }
        cx.notify();
    }

    /// Sorts the list another way. The choice is kept across launches.
    pub fn set_order(&mut self, order: TrackOrder, cx: &mut Context<Self>) {
        if self.order == order {
            return;
        }
        self.order = order;
        self.backend.settings.borrow_mut().library_order = order.key().to_string();
        self.backend.save_settings();
        self.refresh(cx);
        // The song that is open stays in view, wherever it is listed now.
        match self.selected.and_then(|id| self.row_of(id)) {
            Some(at) => self.scroll.scroll_to_item(at, ScrollStrategy::Center),
            None => self.scroll.scroll_to_item(0, ScrollStrategy::Top),
        }
    }

    /// Where a song is in the list.
    fn row_of(&self, id: i64) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Song(t) if t.id == id))
    }

    /// A click on a song. Plain, it opens the song and selects it alone. With Ctrl (Cmd on
    /// macOS) it adds the song to the selection or takes it out; with Shift it selects
    /// from the song clicked last to this one. Neither of those opens anything.
    fn click_song(&mut self, id: i64, modifiers: Modifiers, cx: &mut Context<Self>) {
        if modifiers.shift {
            let at = |id: i64| self.tracks.iter().position(|t| t.id == id);
            let from = self.anchor.and_then(at).or_else(|| at(id)).unwrap_or(0);
            let to = at(id).unwrap_or(from);
            let range = &self.tracks[from.min(to)..=from.max(to)];
            if !modifiers.secondary(cx) {
                self.marked.clear();
            }
            self.marked.extend(range.iter().map(|t| t.id));
        } else if modifiers.secondary(cx) {
            if !self.marked.remove(&id) {
                self.marked.insert(id);
            }
            self.anchor = Some(id);
        } else {
            self.marked = HashSet::from([id]);
            self.anchor = Some(id);
            self.selected = Some(id);
            self.cursor = Some(id);
            cx.emit(OpenTrack(id));
        }
        cx.notify();
    }

    /// A click on the heading of an album or an artist: selects its songs, in addition to
    /// what is selected if Ctrl (Cmd on macOS) or Shift is held.
    fn click_heading(&mut self, songs: &[i64], modifiers: Modifiers, cx: &mut Context<Self>) {
        if !modifiers.secondary(cx) && !modifiers.shift {
            self.marked.clear();
        }
        self.marked.extend(songs.iter().copied());
        self.anchor = songs.first().copied();
        cx.notify();
    }

    /// Selects every song that is listed.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.marked = self.tracks.iter().map(|t| t.id).collect();
        cx.notify();
    }

    /// Separates or analyses the selected songs if several are selected, else the whole
    /// library.
    pub fn work(&mut self, work: BulkWork, cx: &mut Context<Self>) {
        let only = (self.marked.len() > 1).then_some(&self.marked);
        self.backend.work_through_library(work, only);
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
        let id = self.tracks[next].id;
        self.cursor = Some(id);
        // The first song is shown with its heading.
        let at = if next == 0 { Some(0) } else { self.row_of(id) };
        if let Some(at) = at {
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Opens the song the cursor is on and clears the search: it has done its job, and the
    /// next one starts from nothing. The list is the whole library again, at the opened song.
    fn open_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.cursor else { return };
        self.selected = Some(id);
        self.marked = HashSet::from([id]);
        self.anchor = Some(id);
        cx.emit(OpenTrack(id));
        // Setting the text from here sends no `Change`.
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.refresh(cx);
        self.cursor = Some(id);
        if let Some(at) = self.row_of(id) {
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
                            settings.add_library_folder(p);
                        }
                    }
                    this.backend.save_settings();
                    this.backend.library_folders_changed();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    #[profiling::function]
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
        let (hover, active, muted_fg, primary, muted, border) = (
            theme.list_hover,
            theme.list_active,
            theme.muted_foreground,
            theme.primary,
            theme.muted,
            theme.border,
        );
        // A cover, or the same room without one, so the titles line up.
        let cover = move |file: &Option<PathBuf>| {
            let slot = div()
                .size(px(COVER_PX))
                .flex_shrink_0()
                .rounded_sm()
                .overflow_hidden();
            match file {
                Some(file) => slot.child(
                    img(file.clone())
                        .size(px(COVER_PX))
                        .object_fit(ObjectFit::Cover),
                ),
                None => slot.bg(muted),
            }
        };
        let order = self.order;
        let rows = self.rows.clone();
        let several = self.marked.len() > 1;
        range
            .filter_map(|i| rows.get(i).map(|row| (i, row)))
            .map(|(i, row)| {
                let t = match row {
                    Row::Song(t) => t,
                    Row::Heading {
                        title,
                        note,
                        cover: file,
                        songs,
                    } => {
                        let songs = songs.clone();
                        let all_marked = songs.iter().all(|id| self.marked.contains(id));
                        return div()
                            .id(("heading", i))
                            .h(px(ROW_PX))
                            .w_full()
                            .px_3()
                            .h_flex()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|s| s.bg(hover))
                            .when(several && all_marked, |d| d.bg(active))
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                this.click_heading(&songs, event.modifiers(), cx);
                            }))
                            .when(i > 0, |d| d.border_t_1().border_color(border))
                            .when(order == TrackOrder::Album, |d| d.child(cover(file)))
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().text_sm().child(title.clone()))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(note.clone()),
                                    ),
                            );
                    }
                };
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
                // Under the title: what the heading above does not say already.
                let mut sub: Vec<String> = Vec::new();
                match order {
                    TrackOrder::Title | TrackOrder::Added => {
                        sub.extend([t.artist.clone(), t.album.clone()]);
                    }
                    TrackOrder::Artist => {
                        if !t.artist.eq_ignore_ascii_case(t.album_artist_or_artist()) {
                            sub.push(t.artist.clone());
                        }
                        sub.push(t.album.clone());
                        if t.year > 0 {
                            sub.push(t.year.to_string());
                        }
                    }
                    TrackOrder::Album => {
                        if !t.artist.eq_ignore_ascii_case(t.album_artist_or_artist())
                            || t.album.is_empty()
                        {
                            sub.push(t.artist.clone());
                        }
                    }
                }
                let sub = sub
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                // On an album the cover is in the heading; the songs show their number.
                let lead = if order == TrackOrder::Album && !t.album.is_empty() {
                    div()
                        .w(px(COVER_PX))
                        .flex_shrink_0()
                        .h_flex()
                        .justify_end()
                        .text_xs()
                        .text_color(muted_fg)
                        .children((t.track_no > 0).then(|| t.track_no.to_string()))
                } else {
                    cover(&t.cover)
                };
                div()
                    .id(("track", id as usize))
                    .h(px(ROW_PX))
                    .w_full()
                    .px_3()
                    .h_flex()
                    .gap_2()
                    .cursor_pointer()
                    .border_l_2()
                    .border_color(gpui_kit::transparent_black())
                    // One song: the open one is the one that stands out. Several: the
                    // selected ones do, and the open one keeps a quieter mark.
                    .when(!several && self.selected == Some(id), |d| d.bg(active))
                    .when(several && self.selected == Some(id), |d| d.bg(muted))
                    .when(several && self.marked.contains(&id), |d| d.bg(active))
                    .when(cursor == Some(id), |d| d.bg(hover).border_color(primary))
                    .hover(|s| s.bg(hover))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_song(id, event.modifiers(), cx);
                    }))
                    .child(lead)
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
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
                            ),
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
        // A selection of several stays: it was made for the buttons, not by opening.
        if self.marked.len() <= 1 {
            self.marked = HashSet::from([id]);
            self.anchor = Some(id);
        }
        if let Some(at) = self.row_of(id) {
            self.scroll.scroll_to_item(at, ScrollStrategy::Center);
        }
        cx.notify();
    }
}

impl Render for LibraryPanel {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, bg) = (theme.border, theme.muted_foreground, theme.sidebar);
        let count = self.tracks.len();
        let row_count = self.rows.len();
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
        // The buttons work on the selection once it is more than the song that is open.
        let several = self.marked.len() > 1;
        let in_scope = |t: &&Track| !several || self.marked.contains(&t.id);
        let scope = self.tracks.iter().filter(in_scope).count();
        let not_separated = self
            .tracks
            .iter()
            .filter(in_scope)
            .filter(|t| !t.separated)
            .count();
        let footer_text = if several {
            format!("{footer_text} · {} selected", self.marked.len())
        } else {
            footer_text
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
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .px_2()
                    .pb_2()
                    .child(div().pr_1().text_xs().text_color(muted_fg).child("Sort"))
                    .children(TrackOrder::ALL.into_iter().enumerate().map(|(i, order)| {
                        let (label, tooltip) = match order {
                            TrackOrder::Title => ("Title", "By title"),
                            TrackOrder::Artist => {
                                ("Artist", "By artist, each with a heading; albums in track order")
                            }
                            TrackOrder::Album => {
                                ("Album", "By album, each with a heading; in track order")
                            }
                            TrackOrder::Added => ("Added", "What was added last comes first"),
                        };
                        let b = Button::new(("sort", i)).xsmall().label(label).tooltip(tooltip);
                        (if order == self.order { b.primary() } else { b })
                            .on_click(cx.listener(move |this, _, _, cx| this.set_order(order, cx)))
                    })),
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
                        uniform_list("tracks", row_count, cx.processor(Self::render_rows))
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
                                Button::new("separate-all")
                                    .small()
                                    .label(if several {
                                        "Separate selected"
                                    } else {
                                        "Separate all"
                                    })
                                    .tooltip(
                                        "Separate the songs that have no stems yet with the default \
                                         model, one after another: the selected songs if several \
                                         are selected, else all. Select with Ctrl or Shift held, \
                                         or by a click on an album or artist. The analysis follows \
                                         each separation unless it is turned off in the settings. \
                                         They are tasks of the queue, and are cancelled there.",
                                    )
                                    .disabled(not_separated == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.work(BulkWork::Separate, cx);
                                    })),
                            )
                            .child(
                                Button::new("analyse-all")
                                    .small()
                                    .label(if several {
                                        "Analyse selected"
                                    } else {
                                        "Analyse all"
                                    })
                                    .tooltip(
                                        "Detect tempo, key, chords, sections and notes for the \
                                         songs that have stems and were never analysed: the \
                                         selected songs if several are selected, else all.",
                                    )
                                    .disabled(not_separated == scope)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.work(BulkWork::Analyse, cx);
                                    })),
                            ),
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
