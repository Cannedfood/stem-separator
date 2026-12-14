//! Drawing the drum hits by hand.
//!
//! The editor takes the place of the tracks, under the ruler and the lanes of the song, so
//! that zoom, scroll and grid are those of the song view. At the top is the spectrum of
//! the drums, which shows where the hits are and roughly what they are (a kick low down, a
//! cymbal high up); below it a row per piece of the kit. A click on a row adds a hit there,
//! on the grid unless Shift is held; a click on a hit takes it away.
//!
//! The rows are the song's drum kit (`stem_core::drum_kit`): each has a name and the MIDI
//! note its hits are written as, both changeable, and they can be moved, removed and added.
//! Every change is saved at once, with the hits, in the song's `notes.json`.

use gpui_kit::component::IndexPath;
use gpui_kit::component::searchable_list::{
    SearchableListDelegate, SearchableListItem, SearchableVec,
};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use stem_analysis::drum_guess::{self, Guess};
use stem_core::drum_kit::{self, KitPiece, NoteMap};

use super::*;

/// Height of the spectrum above the rows.
const SPECTRUM_H: f32 = 120.0;
/// The rows share the room left; none gets less than this.
const MIN_ROW_H: f32 = 18.0;
/// How close to a hit (in pixels) a click takes that hit away instead of adding one.
const HIT_PX: f32 = 5.0;
/// Hits of a row closer together than this (in pixels) look like one; a click does not add
/// one that close to another. Zoomed out, the grid's bars can be closer than that.
const APART_PX: f32 = 8.0;
/// Velocity of a drawn hit.
const DRAWN_VELOCITY: f32 = 0.8;
/// Length of a drawn hit: drums have no length, but a MIDI note needs one.
const HIT_S: f64 = 0.05;
/// What the list of pieces to add ends with; followed by the typed name, if there is one.
const CUSTOM: &str = "Custom instrument";

type Choice = SelectState<SearchableVec<SharedString>>;

/// The open editor.
/// A left drag along a row of the drum editor. It goes on doing what the click it began
/// with did.
#[derive(Clone, Copy)]
struct Paint {
    pitch: u8,
    stroke: Stroke,
    /// Where the pointer was last, in pixels across the lane.
    last_x: f32,
}

/// What a left drag along a row does to the places it passes.
#[derive(Clone, Copy, PartialEq)]
enum Stroke {
    /// It began on an empty place: a hit on every grid line, and where a guess is near one,
    /// the guess instead.
    Draw,
    /// It began on a hit: the hits go.
    Erase,
    /// It began on a guess: the guesses become hits, and nothing else is drawn.
    Accept,
}

pub(super) struct DrumEdit {
    /// The track whose hits are drawn.
    pub(super) stem: usize,
    /// Name and note of each row of the kit: the name is chosen from the note map's pieces or
    /// typed, the note typed.
    rows: Vec<(Entity<SelectState<AddChoices>>, Entity<InputState>)>,
    /// The pieces that can be added, and the note map.
    add: Entity<SelectState<AddChoices>>,
    map: Entity<Choice>,
    /// The row whose removal was asked for once: it has hits, which go with it.
    confirm_remove: Option<usize>,
    /// A row being dragged to another place: the row, and the gap it would go into (0 is
    /// above the first row, the number of rows below the last).
    dragging: Option<(usize, usize)>,
    /// A left drag along a row, drawing or taking away hits wherever it passes.
    painting: Option<Paint>,
    /// The hits the drawn ones suggest (`stem_analysis::drum_guess`), shown faintly.
    guesses: Rc<Vec<Guess>>,
    /// The drawn hits or the spectrum changed since the guesses were made.
    guesses_stale: bool,
    /// Counts the times guessing was started: one that ends after a later one began is
    /// dropped.
    guess_run: u64,
    /// Where the rows are on screen, for telling which one was clicked.
    rows_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Those of the lists of choices, for as long as the editor is open.
    _choices: Vec<Subscription>,
    /// Those of the fields of the rows, made anew with them.
    _rows: Vec<Subscription>,
}

impl DawView {
    fn note_map(&self) -> NoteMap {
        NoteMap::from_key(&self.backend.settings.borrow().drum_notes)
    }

    /// The kit a drum track shows: the song's own, or the note map's, with a row for every
    /// note that has hits.
    pub(super) fn kit_for(&self, stem: &str, hits: &[StemNote]) -> Vec<KitPiece> {
        let map = self.note_map();
        let stored = self
            .track
            .as_ref()
            .and_then(|t| self.backend.store.drum_kit(t.id, stem).ok().flatten());
        let notes: Vec<Note> = hits.iter().map(|h| h.to_note(stem)).collect();
        drum_kit::complete_kit(stored.unwrap_or_else(|| map.default_kit()), &notes, map)
    }

    pub(super) fn toggle_drum_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drum_edit.is_some() {
            self.drum_edit = None;
        } else if let Some(i) = self.stems.iter().position(|s| s.is_drums()) {
            self.open_drum_editor(i, window, cx);
        }
        cx.notify();
    }

    pub(super) fn open_drum_editor(
        &mut self,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let map = self.note_map();
        let names: Vec<SharedString> = NoteMap::ALL.iter().map(|m| m.name().into()).collect();
        let current = NoteMap::ALL.iter().position(|m| *m == map);
        let map_choice = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(names),
                current.map(IndexPath::new),
                window,
                cx,
            )
        });
        let add = cx.new(|cx| {
            SelectState::new(AddChoices::new(Vec::new()), None, window, cx).searchable(true)
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &map_choice,
                window,
                |this, _, event: &SelectEvent<_>, window, cx| {
                    let SelectEvent::Confirm(Some(name)) = event else {
                        return;
                    };
                    let Some(map) = NoteMap::ALL.into_iter().find(|m| m.name() == name.as_ref())
                    else {
                        return;
                    };
                    this.backend.settings.borrow_mut().drum_notes = map.key().into();
                    this.backend.save_settings();
                    this.refresh_drum_rows(window, cx);
                },
            ),
            cx.subscribe_in(
                &add,
                window,
                |this, add, event: &SelectEvent<_>, window, cx| {
                    let SelectEvent::Confirm(Some(choice)) = event else {
                        return;
                    };
                    this.add_kit_piece(choice, cx);
                    add.update(cx, |add, cx| add.set_selected_index(None, window, cx));
                    this.refresh_drum_rows(window, cx);
                },
            ),
            cx.on_focus(&map_choice.focus_handle(cx), window, |this, window, cx| {
                this.leave_choice(window, cx)
            }),
            cx.on_focus(&add.focus_handle(cx), window, |this, window, cx| {
                this.leave_choice(window, cx)
            }),
        ];
        self.drum_edit = Some(DrumEdit {
            stem: i,
            rows: Vec::new(),
            add,
            map: map_choice,
            confirm_remove: None,
            dragging: None,
            painting: None,
            guesses: Rc::default(),
            guesses_stale: true,
            guess_run: 0,
            rows_bounds: Rc::default(),
            _choices: subscriptions,
            _rows: Vec::new(),
        });
        // The spectrum is what the hits are drawn from.
        self.ensure_spectrum(i, cx);
        self.refresh_drum_rows(window, cx);
    }

    /// Makes the name and note fields of the rows anew, and the list of pieces to add:
    /// after the kit changed.
    fn refresh_drum_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.drum_edit else { return };
        let i = edit.stem;
        let Some(stem) = self.stems.get(i) else {
            return;
        };
        let kit = stem.kit.clone();
        let map = self.note_map();
        let mut subscriptions = Vec::new();
        let rows: Vec<_> = kit
            .iter()
            .enumerate()
            .map(|(row, piece)| {
                // The row's own name first, then the pieces of the map it could become: those
                // whose note no other row has.
                let choices: Vec<SharedString> = map
                    .pieces()
                    .iter()
                    .filter(|p| p.note == piece.pitch || !kit.iter().any(|k| k.pitch == p.note))
                    .map(|p| choice_title(p).into())
                    .collect();
                let own = AddChoices::new(choices).with_current(piece.name.clone().into());
                let name = cx.new(|cx| {
                    SelectState::new(own, Some(IndexPath::new(0)), window, cx).searchable(true)
                });
                let note =
                    cx.new(|cx| InputState::new(window, cx).default_value(piece.pitch.to_string()));
                subscriptions.push(cx.subscribe_in(
                    &name,
                    window,
                    move |this, _, event: &SelectEvent<_>, window, cx| {
                        if let SelectEvent::Confirm(Some(choice)) = event {
                            this.choose_kit_piece(row, choice, window, cx);
                        }
                    },
                ));
                subscriptions.push(cx.on_focus(
                    &name.focus_handle(cx),
                    window,
                    |this, window, cx| this.leave_choice(window, cx),
                ));
                subscriptions.push(cx.subscribe_in(
                    &note,
                    window,
                    move |this, input, event: &InputEvent, window, cx| {
                        if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            return;
                        }
                        let typed = input.read(cx).value().trim().parse::<u8>().ok();
                        this.set_kit_note(row, typed.filter(|n| *n <= 127), window, cx);
                    },
                ));
                (name, note)
            })
            .collect();
        // Every piece of the map the kit has no row for (one made up by hand follows).
        let choices: Vec<SharedString> = map
            .pieces()
            .iter()
            .filter(|p| !kit.iter().any(|k| k.pitch == p.note))
            .map(|p| choice_title(p).into())
            .collect();
        let Some(edit) = &mut self.drum_edit else {
            return;
        };
        edit.add.update(cx, |add, cx| {
            add.set_items(AddChoices::new(choices), window, cx)
        });
        edit.rows = rows;
        edit.confirm_remove = None;
        edit._rows = subscriptions;
        cx.notify();
    }

    /// Changes the kit and the hits of the edited track and saves both.
    fn edit_drums(&mut self, f: impl FnOnce(&mut Vec<KitPiece>, &mut Vec<StemNote>)) {
        self.change_drums(f);
        self.save_drums();
    }

    /// Changes the kit and the hits of the edited track without saving them (as a drag does
    /// until it ends).
    fn change_drums(&mut self, f: impl FnOnce(&mut Vec<KitPiece>, &mut Vec<StemNote>)) {
        let Some(i) = self.drum_edit.as_ref().map(|e| e.stem) else {
            return;
        };
        let Some(stem) = self.stems.get_mut(i) else {
            return;
        };
        let mut kit = (*stem.kit).clone();
        let mut hits = (*stem.notes).clone();
        f(&mut kit, &mut hits);
        hits.sort_by(|a, b| a.start_s.total_cmp(&b.start_s).then(a.pitch.cmp(&b.pitch)));
        stem.kit = Rc::new(kit);
        stem.notes = Rc::new(hits);
        self.drum_guesses_stale();
    }

    /// The guesses are to be made anew: the drawn hits changed, or the spectrum arrived.
    pub(super) fn drum_guesses_stale(&mut self) {
        if let Some(edit) = &mut self.drum_edit {
            edit.guesses_stale = true;
        }
    }

    /// Guesses the hits not drawn yet from those that are, in the background, when they are
    /// stale and no drag is drawing more. Called before the editor is drawn.
    #[profiling::function]
    pub(super) fn refresh_drum_guesses(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.drum_edit else {
            return;
        };
        if !edit.guesses_stale || edit.painting.is_some() {
            return;
        }
        let Some(stem) = self.stems.get(edit.stem) else {
            return;
        };
        // Without the spectrum there is nothing to guess from yet; it says when it is there.
        let SpectrumState::Ready(spectrum) = &stem.spectrum else {
            return;
        };
        let Some(onsets) = spectrum.onsets.clone() else {
            return;
        };
        edit.guesses_stale = false;
        edit.guess_run += 1;
        let run = edit.guess_run;
        let drawn: Vec<(f64, u8)> = stem.notes.iter().map(|h| (h.start_s, h.pitch)).collect();
        let generation = self.load_generation;
        let task = cx.background_spawn(async move { drum_guess::guess_hits(&onsets, &drawn) });
        cx.spawn(async move |this, cx| {
            let guesses = task.await;
            this.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                if let Some(edit) = this.drum_edit.as_mut().filter(|e| e.guess_run == run) {
                    edit.guesses = Rc::new(guesses);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Saves the kit and the hits of the edited track.
    fn save_drums(&self) {
        let Some(i) = self.drum_edit.as_ref().map(|e| e.stem) else {
            return;
        };
        let Some(stem) = self.stems.get(i) else {
            return;
        };
        if let Some(track) = &self.track {
            let notes: Vec<Note> = stem.notes.iter().map(|h| h.to_note(&stem.name)).collect();
            if let Err(e) = self
                .backend
                .store
                .save_drum_edit(track.id, &stem.name, &stem.kit, &notes)
            {
                eprintln!("could not save the drum hits: {e:#}");
            }
        }
    }

    fn add_kit_piece(&mut self, choice: &SharedString, _: &mut Context<Self>) {
        let map = self.note_map();
        self.edit_drums(|kit, _| {
            let piece = if let Some(name) = custom_name(choice) {
                match drum_kit::free_note(kit) {
                    Some(pitch) => KitPiece { name, pitch },
                    None => return,
                }
            } else {
                match map
                    .pieces()
                    .iter()
                    .find(|p| choice_title(p) == choice.as_ref())
                {
                    Some(p) => KitPiece::from(*p),
                    None => return,
                }
            };
            // Above the bottom row, where the kick usually is.
            let at = kit.len().saturating_sub(1);
            kit.insert(at, piece);
        });
    }

    /// Makes a row the piece of the note map chosen for it, with that piece's name and
    /// note (its hits move to the note), or gives it the name typed.
    fn choose_kit_piece(
        &mut self,
        row: usize,
        choice: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kit = self.edited_kit();
        let Some(old) = kit.get(row).cloned() else {
            return;
        };
        let chosen = if let Some(name) = custom_name(choice) {
            Some(KitPiece {
                name,
                pitch: old.pitch,
            })
        } else {
            self.note_map()
                .pieces()
                .iter()
                .find(|p| choice_title(p) == choice.as_ref())
                .map(|p| KitPiece::from(*p))
        };
        // The row's own name, or a note another row has: nothing to do.
        let taken = |n: u8| {
            kit.iter()
                .enumerate()
                .any(|(r, k)| r != row && k.pitch == n)
        };
        if let Some(new) = chosen.filter(|n| *n != old && !taken(n.pitch)) {
            self.edit_drums(|kit, hits| {
                for hit in hits.iter_mut().filter(|h| h.pitch == old.pitch) {
                    hit.pitch = new.pitch;
                }
                kit[row] = new;
            });
        }
        self.refresh_drum_rows(window, cx);
        cx.notify();
    }

    /// Gives a row another note, and its hits with it. A note that is no number, or that
    /// another row has, puts the old one back.
    fn set_kit_note(
        &mut self,
        row: usize,
        note: Option<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kit = self.edited_kit();
        let usable = note.filter(|n| {
            !kit.iter()
                .enumerate()
                .any(|(r, k)| r != row && k.pitch == *n)
        });
        match (usable, kit.get(row)) {
            (Some(new), Some(piece)) if piece.pitch != new => {
                let old = piece.pitch;
                self.edit_drums(|kit, hits| {
                    kit[row].pitch = new;
                    for hit in hits.iter_mut().filter(|h| h.pitch == old) {
                        hit.pitch = new;
                    }
                });
                cx.notify();
            }
            _ => self.refresh_drum_rows(window, cx),
        }
    }

    /// Gives the keys back to the timeline (Space plays) when a list of choices has closed.
    /// A list hands the keys to its button when it closes, however it was closed, and to its
    /// search field when it opens: the button keeping them means the list is closed.
    fn leave_choice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |this, window, cx| {
            let Some(edit) = &this.drum_edit else { return };
            let on_button = [edit.add.focus_handle(cx), edit.map.focus_handle(cx)]
                .into_iter()
                .chain(edit.rows.iter().map(|(name, _)| name.focus_handle(cx)))
                .any(|f| f.is_focused(window));
            if on_button {
                this.focus.focus(window, cx);
            }
        });
    }

    /// The gap between rows nearest to the pointer, while a row is dragged.
    fn drag_kit_piece(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.drum_edit else {
            return;
        };
        let Some((from, _)) = edit.dragging else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go outside the window.
            edit.dragging = None;
            cx.notify();
            return;
        }
        let rows = self.stems.get(edit.stem).map_or(0, |s| s.kit.len());
        let bounds = edit.rows_bounds.get();
        let row_h = f32::from(bounds.size.height) / rows.max(1) as f32;
        let gap = (f32::from(event.position.y - bounds.origin.y) / row_h).round();
        let gap = (gap.max(0.0) as usize).min(rows);
        if edit.dragging != Some((from, gap)) {
            edit.dragging = Some((from, gap));
            cx.notify();
        }
    }

    /// Puts the dragged row where it was let go.
    fn drop_kit_piece(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, gap)) = self.drum_edit.as_mut().and_then(|e| e.dragging.take()) else {
            return;
        };
        let to = if gap > from { gap - 1 } else { gap };
        if to != from {
            self.edit_drums(|kit, _| {
                let piece = kit.remove(from);
                kit.insert(to.min(kit.len()), piece);
            });
            self.refresh_drum_rows(window, cx);
        }
        cx.notify();
    }

    /// Removes a row. One with hits asks first: the hits go with it.
    fn remove_kit_piece(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.drum_edit else {
            return;
        };
        let Some(stem) = self.stems.get(edit.stem) else {
            return;
        };
        let Some(pitch) = stem.kit.get(row).map(|k| k.pitch) else {
            return;
        };
        let has_hits = stem.notes.iter().any(|h| h.pitch == pitch);
        if has_hits && edit.confirm_remove != Some(row) {
            edit.confirm_remove = Some(row);
            cx.notify();
            return;
        }
        self.edit_drums(|kit, hits| {
            kit.remove(row);
            hits.retain(|h| h.pitch != pitch);
        });
        self.refresh_drum_rows(window, cx);
    }

    fn edited_kit(&self) -> Rc<Vec<KitPiece>> {
        self.drum_edit
            .as_ref()
            .and_then(|e| self.stems.get(e.stem))
            .map(|s| s.kit.clone())
            .unwrap_or_default()
    }

    /// A click on the rows: a hit added on the row, or the hit under the pointer taken away.
    fn click_drum_rows(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(edit) = &self.drum_edit else { return };
        let bounds = edit.rows_bounds.get();
        let kit = self.edited_kit();
        if kit.is_empty() || !bounds.contains(&event.position) {
            return;
        }
        let row_h = f32::from(bounds.size.height) / kit.len() as f32;
        let row = (f32::from(event.position.y - bounds.origin.y) / row_h) as usize;
        let Some(pitch) = kit.get(row.min(kit.len() - 1)).map(|k| k.pitch) else {
            return;
        };
        let x = self.lane_x(event.position);
        let pps = self.pps;
        let t = self.time_at(x);
        let t = if event.modifiers.shift {
            t
        } else {
            self.tempo.snap(t, pps, MIN_GRID_PX)
        };
        let t = t.clamp(0.0, self.duration_s.max(0.0));
        // A right click only moves the playhead; a left click draws and leaves it be.
        if event.button == MouseButton::Right {
            self.backend.transport.seek(t);
            return cx.notify();
        }
        let at_x = self.time_at(x);
        // A hit is under the click if it is under the pointer, or where the click would put
        // one (it snaps to the grid): a second click in the same place takes away what the
        // first one drew, and two hits that would look like one are never made.
        let under = |h: &StemNote| {
            h.pitch == pitch
                && ((((h.start_s - at_x) * pps).abs() as f32) <= HIT_PX
                    || (((h.start_s - t) * pps).abs() as f32) < APART_PX)
        };
        let stem = &self.stems[edit.stem];
        // The nearest one, should two be close together.
        let hit = stem
            .notes
            .iter()
            .enumerate()
            .filter(|(_, h)| under(h))
            .min_by(|a, b| {
                (a.1.start_s - at_x)
                    .abs()
                    .total_cmp(&(b.1.start_s - at_x).abs())
            })
            .map(|(i, _)| i);
        // A guess is under the click by the same rule; the click says it is right.
        let guess = edit
            .guesses
            .iter()
            .filter(|g| {
                g.pitch == pitch
                    && ((((g.time_s - at_x) * pps).abs() as f32) <= HIT_PX
                        || (((g.time_s - t) * pps).abs() as f32) < APART_PX)
            })
            .min_by(|a, b| (a.time_s - at_x).abs().total_cmp(&(b.time_s - at_x).abs()))
            .map(|g| g.time_s);
        let stroke = match (hit, guess) {
            (Some(at), _) => {
                self.change_drums(|_, hits| {
                    hits.remove(at);
                });
                Stroke::Erase
            }
            (None, Some(at)) => {
                self.change_drums(|_, hits| hits.push(drawn_hit(at, pitch)));
                Stroke::Accept
            }
            (None, None) => {
                self.change_drums(|_, hits| hits.push(drawn_hit(t, pitch)));
                Stroke::Draw
            }
        };
        // Dragging on goes on doing the same along the row; saved when it ends.
        if let Some(edit) = &mut self.drum_edit {
            edit.painting = Some(Paint {
                pitch,
                stroke,
                last_x: x,
            });
        }
        cx.notify();
    }

    /// Makes hits of the guesses in the selection, on all rows (the A key).
    pub(super) fn accept_drum_guesses(&mut self, cx: &mut Context<Self>) {
        let (Some(edit), Some((from, to))) = (&self.drum_edit, self.selection) else {
            return;
        };
        let guesses = edit.guesses.clone();
        self.edit_drums(|_, hits| {
            for g in guesses
                .iter()
                .filter(|g| g.time_s >= from && g.time_s <= to)
            {
                if free_of_hits(hits, g.pitch, g.time_s) {
                    hits.push(drawn_hit(g.time_s, g.pitch));
                }
            }
        });
        cx.notify();
    }

    /// Draws hits on the grid lines a left drag passes over, or takes away the hits it
    /// passes over if it began on one.
    fn paint_drum_rows(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(paint) = self.drum_edit.as_ref().and_then(|e| e.painting) else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go outside the window.
            return self.end_paint(cx);
        }
        let x = self.lane_x(event.position);
        let pps = self.pps;
        let (a, b) = (
            self.time_at(paint.last_x.min(x)),
            self.time_at(paint.last_x.max(x)),
        );
        let pitch = paint.pitch;
        let reach = HIT_PX as f64 / pps;
        // The guesses of the row, as they were when the drag began (they are not made anew
        // during one).
        let guesses: Vec<f64> = self
            .drum_edit
            .iter()
            .flat_map(|e| e.guesses.iter())
            .filter(|g| g.pitch == pitch)
            .map(|g| g.time_s)
            .collect();
        if paint.stroke == Stroke::Erase {
            self.change_drums(|_, hits| {
                hits.retain(|h| h.pitch != pitch || h.start_s < a - reach || h.start_s > b + reach)
            });
        } else if paint.stroke == Stroke::Accept {
            self.change_drums(|_, hits| {
                for t in guesses {
                    if t >= a - reach && t <= b + reach && free_of_hits(hits, pitch, t) {
                        hits.push(drawn_hit(t, pitch));
                    }
                }
            });
        } else {
            // Every grid line passed since the last move, as a quick drag skips some.
            let mut places: Vec<f64> = if event.modifiers.shift {
                vec![self.time_at(x)]
            } else {
                let mut lines: Vec<f64> = self
                    .tempo
                    .grid_lines(a, b, pps, MIN_GRID_PX)
                    .iter()
                    .map(|l| l.time)
                    .collect();
                lines.push(self.tempo.snap(self.time_at(x), pps, MIN_GRID_PX));
                lines
            };
            let end = self.duration_s.max(0.0);
            places.retain(|t| (0.0..=end).contains(t));
            self.change_drums(|_, hits| {
                for t in places {
                    // A guess where the hit would go is taken instead of a hit beside it.
                    let near = |g: &&f64| (((**g - t) * pps).abs() as f32) < APART_PX;
                    let t = guesses.iter().find(near).copied().unwrap_or(t);
                    let free = !hits.iter().any(|h| {
                        h.pitch == pitch && (((h.start_s - t) * pps).abs() as f32) < APART_PX
                    });
                    if free {
                        hits.push(drawn_hit(t, pitch));
                    }
                }
            });
        }
        if let Some(edit) = &mut self.drum_edit {
            edit.painting = Some(Paint { last_x: x, ..paint });
        }
        cx.notify();
    }

    /// Ends a drag along a row and saves what it drew.
    fn end_paint(&mut self, cx: &mut Context<Self>) {
        if self
            .drum_edit
            .as_mut()
            .and_then(|e| e.painting.take())
            .is_some()
        {
            self.save_drums();
            cx.notify();
        }
    }

    /// The editor, in place of the tracks.
    #[profiling::function]
    pub(super) fn render_drum_editor(
        &self,
        paint: &LanePaint,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(i) = self.drum_edit.as_ref().map(|e| e.stem) else {
            return div().into_any_element();
        };
        if i >= self.stems.len() {
            return div().into_any_element();
        }
        // The track's own controls stay at hand while its hits are drawn.
        let (mix, gain) = (self.mix_buttons(i, cx), self.gain_row(i, cx));
        let Some(edit) = &self.drum_edit else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let (border, muted_fg, bg) = (theme.border, theme.muted_foreground, theme.background);
        let stem = &self.stems[i];
        let color = stem.color;
        let kit = stem.kit.clone();
        let hits = stem.notes.clone();

        let toolbar = div()
            .h_flex()
            .gap_3()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(border)
            .child(div().text_sm().child(format!("{} · drawing hits", capitalize(&stem.name))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(
                        "Click or drag along a row to add hits on the grid (Shift: off the grid), over hits to take them away, over guesses (the outlines) to accept them; A accepts the guesses in the selection. Click the spectrum or right-click anywhere to move the playhead.",
                    ),
            )
            .child(
                div().w(px(190.0)).child(
                    Select::new(&edit.add)
                        .small()
                        .placeholder("Add an instrument…")
                        .search_placeholder("Kick, ride, cowbell…")
                        .menu_width(px(260.0))
                        .accessibility_label("Add an instrument to the kit"),
                ),
            )
            .child(div().text_xs().text_color(muted_fg).child("Note map"))
            .child(
                div().w(px(170.0)).child(
                    Select::new(&edit.map)
                        .small()
                        .accessibility_label("Note map: which MIDI note stands for which drum"),
                ),
            )
            .child(
                Button::new("drums-done")
                    .small()
                    .primary()
                    .label("Done")
                    .tooltip(tip("Back to all tracks", ActionId::EditDrums, cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drum_edit = None;
                        cx.notify();
                    })),
            );

        // The spectrum, with the grid over it.
        let spectrum = stem.spectrum.clone();
        let p = paint.clone();
        let spectrum_note = match &spectrum {
            SpectrumState::Ready(_) => None,
            SpectrumState::Failed(why) => Some(format!("No spectrum: {why}")),
            _ => Some("Working out the spectrum…".to_string()),
        };
        let spectrum_lane = div()
            .h_flex()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
            )
            .h(px(SPECTRUM_H))
            .flex_none()
            .child(
                div()
                    .w(px(HEADER_W))
                    .h_full()
                    .flex_shrink_0()
                    .v_flex()
                    .justify_center()
                    .gap_1p5()
                    .px_3()
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(div().size(px(10.0)).rounded_full().bg(stem.color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(capitalize(&stem.name)),
                            )
                            .child(mix),
                    )
                    .child(gain)
                    .child(div().text_xs().text_color(muted_fg).child("Spectrum")),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    // As over a track: a click moves the playhead, a drag selects; a right click
                    // moves it too, as over the hits.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.begin_range_drag(e, false, window, cx)
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.focus.focus(window, cx);
                            let t = this.snapped(
                                this.time_at(this.lane_x(e.position)),
                                &e.modifiers,
                                None,
                            );
                            this.backend.transport.seek(t);
                            cx.notify();
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                if let SpectrumState::Ready(s) = &spectrum {
                                    s.paint(&p, bounds, None, window);
                                }
                                p.paint(bounds, window, false, true);
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(spectrum_note.map(|text| {
                        div()
                            .absolute()
                            .left(px(8.0))
                            .top(px(8.0))
                            .text_xs()
                            .text_color(muted_fg)
                            .child(text)
                    })),
            );

        // A header per row: a handle to drag it by, beside the remove button above name and note.
        let rows = kit.len();
        let dragging = edit.dragging;
        let accent = theme.primary;
        let headers = kit.iter().enumerate().map(|(row, piece)| {
            let (name, note) = edit.rows.get(row).cloned().unzip();
            let count = hits.iter().filter(|h| h.pitch == piece.pitch).count();
            let confirming = edit.confirm_remove == Some(row);
            let held = dragging.map(|d| d.0) == Some(row);
            div()
                .flex_1()
                .min_h(px(MIN_ROW_H))
                .flex()
                .gap_1()
                .pr_1()
                .overflow_hidden()
                .border_b_1()
                .border_color(border)
                .when(held, |d| d.opacity(0.5))
                .child(
                    div()
                        .id(("kit-grab", row))
                        .flex_none()
                        .w(px(18.0))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(muted_fg)
                        .cursor(CursorStyle::OpenHand)
                        .hover(|s| s.bg(theme.list_hover))
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new("Drag to move the row")
                                .build(window, cx)
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(edit) = &mut this.drum_edit {
                                    edit.dragging = Some((row, row));
                                    edit.confirm_remove = None;
                                }
                                cx.notify();
                            }),
                        )
                        .child("⋮⋮"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .pt(px(2.0))
                        .child(div().h_flex().justify_end().child({
                            let b = Button::new(("kit-remove", row))
                                .xsmall()
                                .label(if confirming { "Sure?" } else { "✕" })
                                .tooltip(if confirming {
                                    format!("Click again to remove the row and its {count} hits")
                                } else if count > 0 {
                                    format!("Remove the row and its {count} hits")
                                } else {
                                    "Remove the row".to_string()
                                });
                            let b = if confirming { b.danger() } else { b.ghost() };
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_kit_piece(row, window, cx)
                            }))
                        }))
                        .child(
                            div()
                                .h_flex()
                                .gap_1()
                                .child(div().flex_1().min_w_0().children(name.map(|n| {
                                    Select::new(&n)
                                        .xsmall()
                                        .search_placeholder("Another instrument, or a name…")
                                        .menu_width(px(260.0))
                                        .accessibility_label("The instrument of the row")
                                })))
                                .child(
                                    div()
                                        .id(("kit-note", row))
                                        .w(px(38.0))
                                        .flex_none()
                                        // Escape drops what was typed and gives the keys
                                        // back to the timeline; a second one leaves the editor.
                                        .capture_key_down(cx.listener(
                                            |this, e: &KeyDownEvent, window, cx| {
                                                if e.keystroke.key == "escape" {
                                                    cx.stop_propagation();
                                                    this.focus.focus(window, cx);
                                                    this.refresh_drum_rows(window, cx);
                                                }
                                            },
                                        ))
                                        .tooltip({
                                            let text = format!(
                                                "The MIDI note its hits are written as: {} is {}",
                                                piece.pitch,
                                                note_name(piece.pitch)
                                            );
                                            move |window, cx| {
                                                gpui_kit::component::tooltip::Tooltip::new(
                                                    text.clone(),
                                                )
                                                .build(window, cx)
                                            }
                                        })
                                        .children(note.map(|n| Input::new(&n).xsmall())),
                                ),
                        ),
                )
        });
        let header_column = div()
            .w(px(HEADER_W))
            .flex_none()
            .h_full()
            .v_flex()
            .relative()
            .border_r_1()
            .border_color(border)
            .children(headers)
            // Where the dragged row would go.
            .children(dragging.map(|(_, gap)| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(gap as f32 / rows.max(1) as f32))
                    .mt(px(-1.5))
                    .h(px(3.0))
                    .bg(accent)
            }));

        // The hits, a row per piece of the kit; the waveform of the drums as a backdrop.
        let p = paint.clone();
        let peaks = stem.peaks.clone();
        let rate = peaks.sample_rate.max(1) as f64;
        let rows_bounds = edit.rows_bounds.clone();
        let row_line = border;
        let pitches: Vec<u8> = kit.iter().map(|k| k.pitch).collect();
        let guesses = edit.guesses.clone();
        let lane = div()
            .id("drum-rows")
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.click_drum_rows(e, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.click_drum_rows(e, cx)
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| rows_bounds.set(bounds),
                    move |bounds, _, window, _| {
                        profiling::scope!("paint drum rows");
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let rows = pitches.len().max(1) as f32;
                        let row_h = h / rows;
                        // The drums' waveform, faint, across all rows.
                        let frames_per_px = rate / p.pps;
                        let mid = h / 2.0;
                        let mut x = 0.0f32;
                        while x < w {
                            let f0 = (p.scroll_s + x as f64 / p.pps) * rate;
                            if let Some((lo, hi)) =
                                peaks.range(f0, f0 + frames_per_px, frames_per_px)
                            {
                                let top = mid - hi.clamp(-1.0, 1.0) * mid;
                                let bottom = mid - lo.clamp(-1.0, 1.0) * mid;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(x), bounds.origin.y + px(top)),
                                        size(px(1.0), px((bottom - top).max(1.0))),
                                    ),
                                    color.opacity(0.08),
                                ));
                            }
                            x += 1.0;
                        }
                        p.paint(bounds, window, false, true);
                        for r in 1..pitches.len() {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(bounds.origin.x, bounds.origin.y + px(r as f32 * row_h)),
                                    size(px(w), px(1.0)),
                                ),
                                row_line,
                            ));
                        }
                        // A hit is a block as tall as its row, more opaque when louder.
                        let mark_w = 6.0f32.min((0.05 * p.pps) as f32).max(3.0);
                        // A guess is an outline of one, greyer than a hit and fainter the less
                        // sure it is.
                        let guess_color = Hsla {
                            s: color.s * 0.3,
                            ..color
                        };
                        for guess in guesses.iter() {
                            let Some(row) = pitches.iter().position(|p| *p == guess.pitch) else {
                                continue;
                            };
                            let x = p.x(guess.time_s);
                            if x < -mark_w || x > w {
                                continue;
                            }
                            window.paint_quad(
                                fill(
                                    Bounds::new(
                                        point(
                                            bounds.origin.x + px(x - mark_w / 2.0),
                                            bounds.origin.y + px(row as f32 * row_h + 2.0),
                                        ),
                                        size(px(mark_w), px((row_h - 4.0).max(2.0))),
                                    ),
                                    guess_color.opacity(0.1 + 0.15 * guess.confidence),
                                )
                                .corner_radii(px(2.0))
                                .border_widths(px(1.0))
                                .border_color(guess_color.opacity(0.45 + 0.35 * guess.confidence)),
                            );
                        }
                        for hit in hits.iter() {
                            let Some(row) = pitches.iter().position(|p| *p == hit.pitch) else {
                                continue;
                            };
                            let x = p.x(hit.start_s);
                            if x < -mark_w || x > w {
                                continue;
                            }
                            window.paint_quad(
                                fill(
                                    Bounds::new(
                                        point(
                                            bounds.origin.x + px(x - mark_w / 2.0),
                                            bounds.origin.y + px(row as f32 * row_h + 2.0),
                                        ),
                                        size(px(mark_w), px((row_h - 4.0).max(2.0))),
                                    ),
                                    color.opacity(0.5 + 0.5 * hit.velocity),
                                )
                                .corner_radii(px(2.0)),
                            );
                        }
                    },
                )
                .absolute()
                .size_full(),
            );

        div()
            .id("drum-editor")
            .relative()
            .flex_1()
            .min_h_0()
            .v_flex()
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.drag_kit_piece(e, cx);
                this.paint_drum_rows(e, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.drop_kit_piece(window, cx);
                    this.end_paint(cx);
                }),
            )
            .child(toolbar)
            .child(spectrum_lane)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .h_flex()
                    .child(header_column)
                    .child(lane),
            )
            // While a row is dragged, the pointer holds it wherever it is.
            .children(dragging.map(|_| div().absolute().inset_0().cursor(CursorStyle::ClosedHand)))
            .into_any_element()
    }
}

/// How a piece is listed among those to add: its name, its MIDI note as a number and as a
/// note name ("Kick · 36 · C2"; 60 is C4, as everywhere in the app).
fn choice_title(p: &drum_kit::Piece) -> String {
    format!("{} · {} · {}", p.name, p.note, note_name(p.note))
}

/// The entry that adds a piece made up by hand: with the name typed into the search, if
/// one was.
fn custom_title(query: &str) -> SharedString {
    match query.trim() {
        "" => CUSTOM.into(),
        name => format!("{CUSTOM}: \u{201c}{name}\u{201d}").into(),
    }
}

/// The name of the piece an entry of [`custom_title`] adds; `None` for any other entry.
fn custom_name(choice: &str) -> Option<String> {
    let rest = choice.strip_prefix(CUSTOM)?;
    let name = rest
        .trim_start_matches(": \u{201c}")
        .trim_end_matches('\u{201d}')
        .trim();
    Some(if name.is_empty() { "Custom" } else { name }.to_string())
}

/// The pieces that can be added, as the search narrows them down, and always one made up
/// by hand at the end, named as typed: a search that finds no piece still offers that.
pub(super) struct AddChoices {
    /// The name a row has, listed first; none for the list of pieces to add.
    current: Option<SharedString>,
    pieces: Vec<SharedString>,
    shown: Vec<SharedString>,
}

impl AddChoices {
    fn new(pieces: Vec<SharedString>) -> Self {
        let mut shown = pieces.clone();
        shown.push(custom_title(""));
        Self {
            current: None,
            pieces,
            shown,
        }
    }

    fn with_current(mut self, name: SharedString) -> Self {
        self.shown.insert(0, name.clone());
        self.current = Some(name);
        self
    }
}

impl SearchableListDelegate for AddChoices {
    type Item = SharedString;

    fn items_count(&self, _: usize) -> usize {
        self.shown.len()
    }

    fn item(&self, ix: IndexPath) -> Option<&Self::Item> {
        self.shown.get(ix.row)
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        Self::Item: SearchableListItem<Value = V>,
        V: PartialEq,
    {
        self.shown
            .iter()
            .position(|item| item.value() == value)
            .map(IndexPath::new)
    }

    fn perform_search(&mut self, query: &str, _: &mut Window, _: &mut App) -> Task<()> {
        let lower = query.trim().to_lowercase();
        self.shown = self
            .current
            .iter()
            .chain(&self.pieces)
            .filter(|p| p.to_lowercase().contains(&lower))
            .cloned()
            .collect();
        self.shown.push(custom_title(query));
        Task::ready(())
    }
}

/// Whether no hit of the piece is where a guess at `t` is (as near as the guesses count a
/// drawn hit as theirs).
fn free_of_hits(hits: &[StemNote], pitch: u8, t: f64) -> bool {
    !hits
        .iter()
        .any(|h| h.pitch == pitch && (h.start_s - t).abs() <= 0.06)
}

/// A hit drawn by hand.
fn drawn_hit(t: f64, pitch: u8) -> StemNote {
    StemNote {
        start_s: t,
        end_s: t + HIT_S,
        pitch,
        velocity: DRAWN_VELOCITY,
    }
}

#[cfg(test)]
mod tests {
    use super::{CUSTOM, custom_name, custom_title};

    #[test]
    fn a_custom_piece_is_named_as_typed() {
        assert_eq!(custom_name(&custom_title("  Tabla ")), Some("Tabla".into()));
        assert_eq!(custom_name(&custom_title("")), Some("Custom".into()));
        assert_eq!(custom_name(CUSTOM), Some("Custom".into()));
        assert_eq!(custom_name("Cowbell · 56 · Ab3"), None);
    }
}
