//! The search in the middle of the title bar: finds songs of the library and actions of the
//! app (`actions.rs`) by what is typed, and opens or runs the one chosen. Each action is
//! listed with its shortcut, so the search is also where shortcuts are learned.

use std::rc::Rc;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_core::store::Track;

use crate::actions::{self, ActionId, Scope};
use crate::backend::{Backend, format_duration};

pub enum SearchEvent {
    /// A song was chosen.
    Open(i64),
    /// An action was chosen.
    Run(ActionId),
    /// The search was left without choosing anything.
    Left,
}

enum Hit {
    Song(Track),
    Action(ActionId),
}

/// At most this many songs are listed: a search that finds more needs another word.
const MAX_SONGS: usize = 8;
/// Side of the cover beside the highlighted song.
const COVER_PX: f32 = 56.0;

/// What the tags of a song say beyond title and artist, as lines for under its hit: the
/// album with its year, then genre, place on the album and whether it has stems.
fn song_details(track: &Track) -> Vec<String> {
    let mut lines = Vec::new();
    let album = match (track.album.is_empty(), track.year) {
        (true, 0) => String::new(),
        (true, year) => year.to_string(),
        (false, 0) => track.album.clone(),
        (false, year) => format!("{} · {year}", track.album),
    };
    if !album.is_empty() {
        lines.push(album);
    }
    let mut rest = Vec::new();
    if !track.genre.is_empty() {
        rest.push(track.genre.clone());
    }
    if track.track_no > 0 {
        rest.push(format!("Track {}", track.track_no));
    }
    // Without tags there is nothing to say; the stems alone do not make a line.
    if !lines.is_empty() || !rest.is_empty() {
        rest.push(
            if track.separated {
                "Stems ready"
            } else {
                "No stems yet"
            }
            .to_string(),
        );
        lines.push(rest.join(" · "));
    }
    lines
}
const ROW_H: f32 = 30.0;
const MAX_ROWS: usize = 12;
const WIDTH: f32 = 440.0;

pub struct SearchBar {
    backend: Rc<Backend>,
    input: Entity<InputState>,
    hits: Rc<Vec<Hit>>,
    /// The hit Enter acts on.
    cursor: usize,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<SearchEvent> for SearchBar {}

/// The actions whose name or group has every word of `query`, in the list's order. Only
/// those of the main screen: the search is not shown elsewhere.
pub fn matching_actions(query: &str) -> Vec<ActionId> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    actions::all()
        .iter()
        .filter(|a| matches!(a.scope, Scope::Main | Scope::App) && a.id != ActionId::FocusSearch)
        .filter(|a| {
            let text = format!("{} {}", a.name, a.group).to_lowercase();
            words.iter().all(|w| text.contains(w))
        })
        .map(|a| a.id)
        .collect()
}

impl SearchBar {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search songs and actions"));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.refresh(cx),
                InputEvent::PressEnter { .. } => this.choose(this.cursor, window, cx),
                // The results show while the field has the keyboard.
                InputEvent::Focus => this.refresh(cx),
                InputEvent::Blur => cx.notify(),
            },
        );
        Self {
            backend,
            input,
            hits: Rc::new(Vec::new()),
            cursor: 0,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.focus_handle(cx).focus(window, cx);
        self.refresh(cx);
    }

    /// Looks the typed text up again; the cursor goes back to the first hit.
    #[profiling::function]
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().trim().to_string();
        let mut hits = Vec::new();
        // Without a word every action is listed, to browse; the songs are in the library.
        if !query.is_empty() {
            match self.backend.store.search_tracks(&query) {
                Ok(tracks) => hits.extend(tracks.into_iter().take(MAX_SONGS).map(Hit::Song)),
                Err(e) => eprintln!("library query failed: {e:#}"),
            }
        }
        hits.extend(matching_actions(&query).into_iter().map(Hit::Action));
        self.hits = Rc::new(hits);
        self.cursor = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn move_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.hits.is_empty() {
            return;
        }
        self.cursor = (self.cursor as isize + step).clamp(0, self.hits.len() as isize - 1) as usize;
        self.scroll.scroll_to_item(self.cursor);
        cx.notify();
    }

    /// Opens the song or runs the action at `index`, and empties the field for next time.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let event = match self.hits.get(index) {
            Some(Hit::Song(track)) => SearchEvent::Open(track.id),
            Some(Hit::Action(id)) => SearchEvent::Run(*id),
            None => return,
        };
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(event);
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(SearchEvent::Left);
    }

    /// What is shown under the highlighted hit: the explanation of an action, if it has
    /// one, and what the tags of a song say besides title and artist.
    #[profiling::function]
    fn render_detail(&self, hit: &Hit, cx: &App) -> Option<Div> {
        let detail = div()
            .pb_1p5()
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        match hit {
            Hit::Action(id) => Some(detail.child(actions::info(*id).help?)),
            Hit::Song(track) => {
                let lines = song_details(track);
                (!lines.is_empty()).then(|| {
                    detail
                        .v_flex()
                        .children(lines.into_iter().map(|line| div().truncate().child(line)))
                })
            }
        }
    }

    /// The cover of the highlighted song, which stands left of its title and details; a
    /// gray box of the same size for a song without one, so every song looks alike.
    #[profiling::function]
    fn render_cover(&self, hit: &Hit, cx: &App) -> Option<Div> {
        let Hit::Song(track) = hit else {
            return None;
        };
        let theme = cx.theme();
        let slot = div()
            .size(px(COVER_PX))
            .flex_shrink_0()
            .rounded_sm()
            .overflow_hidden()
            .border_1()
            .border_color(theme.border);
        Some(match track.cover.clone() {
            Some(file) => slot.child(img(file).size(px(COVER_PX)).object_fit(ObjectFit::Cover)),
            None => slot.bg(theme.muted_foreground.opacity(0.25)),
        })
    }

    #[profiling::function]
    fn render_rows(&self, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let theme = cx.theme();
        let (muted, muted_fg, border) = (theme.muted, theme.muted_foreground, theme.border);
        self.hits
            .iter()
            .enumerate()
            .map(|(i, hit)| {
                // A song says how long it is, an action which key runs it.
                let (text, length, key) = match hit {
                    Hit::Song(track) => (
                        if track.artist.is_empty() {
                            track.title.clone()
                        } else {
                            format!("{} — {}", track.title, track.artist)
                        },
                        Some(format_duration(track.duration_s)),
                        None,
                    ),
                    Hit::Action(id) => (
                        actions::info(*id).name.clone(),
                        None,
                        actions::hint(*id, cx),
                    ),
                };
                let highlighted = i == self.cursor;
                let detail = highlighted.then(|| self.render_detail(hit, cx)).flatten();
                let cover = highlighted.then(|| self.render_cover(hit, cx)).flatten();
                div()
                    .id(("search-hit", i))
                    .h_flex()
                    .gap_3()
                    .when(cover.is_some(), |d| d.py_1p5())
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .cursor_pointer()
                    .when(i == self.cursor, |d| d.bg(muted))
                    .hover(|d| d.bg(muted))
                    // On the press: the click must not first take the keyboard elsewhere.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.choose(i, window, cx)
                        }),
                    )
                    .children(cover)
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .h_flex()
                                    .h(px(ROW_H))
                                    .gap_3()
                                    .child(
                                        div().flex_1().min_w_0().truncate().text_sm().child(text),
                                    )
                                    .children(length.map(|length| {
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(length)
                                    }))
                                    .children(key.map(|key| {
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .border_1()
                                            .border_color(border)
                                            .rounded_sm()
                                            .text_xs()
                                            .child(key)
                                    })),
                            )
                            .children(detail),
                    )
            })
            .collect()
    }

    #[profiling::function]
    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, border, muted_fg) = (theme.popover, theme.border, theme.muted_foreground);
        let count = self.hits.len();
        div()
            .occlude()
            .mt_1()
            .w(px(WIDTH))
            .v_flex()
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded_md()
            .shadow_lg()
            .child(if count == 0 {
                div()
                    .p_3()
                    .text_sm()
                    .text_color(muted_fg)
                    .child("No song and no action found")
                    .into_any_element()
            } else {
                // A plain list: there are at most a few dozen hits, and the highlighted
                // one is taller than the others.
                div()
                    .id("search-hits")
                    .v_flex()
                    .max_h(px(ROW_H * MAX_ROWS as f32))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(self.render_rows(cx))
                    .into_any_element()
            })
            .child(
                div()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Enter opens the song or runs the action · Up/Down choose · Esc leaves"),
            )
    }
}

impl Render for SearchBar {
    #[profiling::function]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.input.focus_handle(cx).is_focused(window);
        let placeholder_hint = actions::hint(ActionId::FocusSearch, cx);
        div()
            .relative()
            .w(px(WIDTH))
            // Up and Down do nothing in a one-line field: they move through the results.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_cursor(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_cursor(1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.leave(window, cx);
                cx.stop_propagation();
            }))
            .when(open, |d| {
                // A click anywhere else leaves the search. (A click on a result has
                // chosen it by then.)
                d.on_mouse_down_out(cx.listener(|this, _, window, cx| this.leave(window, cx)))
            })
            .child(Input::new(&self.input).small().cleanable(true).when_some(
                placeholder_hint.filter(|_| !open),
                |input, key| {
                    input.suffix(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(key),
                    )
                },
            ))
            .when(open, |d| {
                d.child(
                    div().absolute().top_full().left_0().child(
                        deferred(
                            anchored()
                                .snap_to_window_with_margin(px(8.0))
                                .child(self.render_results(cx)),
                        )
                        .with_priority(1),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::matching_actions;
    use crate::actions::ActionId;

    #[test]
    fn actions_are_found_by_words_of_their_name_and_group() {
        assert_eq!(matching_actions("zoom in"), [ActionId::ZoomIn]);
        assert_eq!(
            matching_actions("METRO"),
            [
                ActionId::ToggleClick,
                ActionId::ClickQuieter,
                ActionId::ClickLouder
            ]
        );
        // The group counts: everything of the mixer.
        assert_eq!(matching_actions("mixer").len(), 18);
        // Without a word: every action of the main screen, but not the search itself or
        // what belongs to the queue or another screen.
        let all = matching_actions("");
        assert!(all.contains(&ActionId::TogglePlay) && all.contains(&ActionId::Quit));
        assert!(!all.contains(&ActionId::FocusSearch));
        assert!(!all.contains(&ActionId::QueueCancel));
        assert!(!all.contains(&ActionId::SettingsSave));
        assert!(matching_actions("no such thing").is_empty());
    }
}
