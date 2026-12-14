//! DAW-style view of one song: transport, rulers (bars, tempo/signature, sections) and one
//! track per stem.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Confirm;
use gpui_kit::component::input::{Input, InputEvent, InputState, MaskPattern};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_analysis::Overwrite;
use stem_analysis::midi::note_name;
use stem_audio::encode::StemFormat;
use stem_audio::engine::effective_gains;
use stem_audio::export::{Export, ExportStem, Target};
use stem_audio::loader;
use stem_audio::peaks::Peaks;
use stem_core::drum_kit::KitPiece;
use stem_core::jobs::{JobStatus, format_eta};
use stem_core::stem_layout;
use stem_core::store::song_files::{OriginalMix, Practice};
use stem_core::store::{Analysis, Check, Chord, KeyChange, NO_CHORD, Note, Section, Track, Word};
use stem_core::tempo::{GridKind, GridLevel, GridLine, Position, TempoMap};
use stem_core::{harmony, settings, theory};
use stem_separation::models::CATALOG;

use crate::actions::{ActionId, Step, tip};
use crate::backend::{Backend, format_time};

mod drum_editor;
mod spectrum;

use drum_editor::DrumEdit;
use spectrum::Spectrum;

/// How far Left and Right move the playhead.
const SEEK_STEP_S: f64 = 5.0;
/// Playback speed in percent: the range offered and the size of a step.
const SPEED_RANGE: std::ops::RangeInclusive<i32> = 50..=150;
const SPEED_STEP: i32 = 5;
/// How far a song can be moved up or down, in semitones.
const PITCH_RANGE: std::ops::RangeInclusive<i32> = -12..=12;
/// The size of a step of the metronome's volume, in dB.
const CLICK_VOLUME_STEP_DB: f64 = 3.0;

impl DawView {
    /// Does one of the song view's actions (see `actions.rs`); others are ignored.
    #[profiling::function]
    pub fn run_action(&mut self, id: ActionId, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            ActionId::TogglePlay => self.toggle_play(cx),
            ActionId::Rewind => self.rewind(cx),
            // Escape: out of the drum editor, if it is open (a list or a field in it that
            // is open or being typed in takes the key first, and gives it no further).
            ActionId::ClearSelection if self.drum_edit.is_some() => {
                self.drum_edit = None;
                cx.notify();
            }
            ActionId::ClearSelection => {
                self.deselect_markers();
                self.set_selection(None);
                cx.notify();
            }
            ActionId::SeekBack => self.seek_by(-SEEK_STEP_S, cx),
            ActionId::SeekForward => self.seek_by(SEEK_STEP_S, cx),
            ActionId::PreviousPosition | ActionId::NextPosition => {
                let step = Step::from_key(&self.backend.settings.borrow().arrow_step);
                self.jump(step, id == ActionId::NextPosition, cx);
            }
            ActionId::Jump(step, forward) => self.jump(step, forward, cx),
            ActionId::ZoomIn => {
                self.zoom_by(1.5, self.lane_width() / 2.0);
                cx.notify();
            }
            ActionId::ZoomOut => {
                self.zoom_by(1.0 / 1.5, self.lane_width() / 2.0);
                cx.notify();
            }
            ActionId::ZoomFit => {
                self.zoom_fit();
                cx.notify();
            }
            ActionId::OpenStems => self.open_stems_dialog(window, cx),
            ActionId::ShowStemsFolder => self.show_stems_folder(cx),
            ActionId::ExportTracks => self.open_export_dialog(window, cx),
            ActionId::ToggleNotes => self.toggle_all_notes(cx),
            ActionId::ToggleLyrics => self.toggle_lyrics(cx),
            ActionId::EditDrums => self.toggle_drum_editor(window, cx),
            ActionId::AcceptGuesses => self.accept_drum_guesses(cx),
            ActionId::ToggleClick => self.toggle_click(cx),
            ActionId::ToggleCountIn => self.toggle_count_in(cx),
            ActionId::ClickQuieter => self.step_click_volume(-1, cx),
            ActionId::ClickLouder => self.step_click_volume(1, cx),
            ActionId::CountInShorter => self.step_count_in_bars(-1, cx),
            ActionId::CountInLonger => self.step_count_in_bars(1, cx),
            ActionId::Slower => self.set_speed(self.speed_percent - SPEED_STEP, cx),
            ActionId::Faster => self.set_speed(self.speed_percent + SPEED_STEP, cx),
            ActionId::PitchDown => self.set_pitch(self.pitch_semitones - 1, cx),
            ActionId::PitchUp => self.set_pitch(self.pitch_semitones + 1, cx),
            ActionId::EditChord => self.chord_at_playhead(false, window, cx),
            ActionId::AddChord => self.chord_at_playhead(true, window, cx),
            ActionId::EditSection => self.section_at_playhead(false, window, cx),
            ActionId::AddSection => self.section_at_playhead(true, window, cx),
            ActionId::EditSignature => self.event_at_playhead(false, window, cx),
            ActionId::AddSignature => self.event_at_playhead(true, window, cx),
            ActionId::BarOneHere => self.set_downbeat_at_playhead(window, cx),
            ActionId::NudgeEarlier => self.nudge_selected(-1, false, cx),
            ActionId::NudgeLater => self.nudge_selected(1, false, cx),
            ActionId::ShortenMarker => self.nudge_selected(-1, true, cx),
            ActionId::LengthenMarker => self.nudge_selected(1, true, cx),
            ActionId::DeleteMarker => self.delete_selected_marker(cx),
            ActionId::ResetSpeed => self.set_speed(100, cx),
            ActionId::ResetPitch => self.set_pitch(0, cx),
            ActionId::MuteStem(i) => self.toggle_stem(i as usize, false, cx),
            ActionId::SoloStem(i) => self.toggle_stem(i as usize, true, cx),
            _ => {}
        }
    }
}

const HEADER_W: f32 = 200.0;
const RULER_H: f32 = 26.0;
const TEMPO_H: f32 = 24.0;
const SECTION_H: f32 = 28.0;
const CHORD_H: f32 = 24.0;
/// Height of the row under the chords that names the progressions known by a name; only
/// there in a song that has one.
const PROGRESSION_H: f32 = 18.0;
/// Chords narrower than this are drawn without their Roman numeral.
const MIN_NUMERAL_PX: f32 = 52.0;
const LYRICS_H: f32 = 24.0;
/// Height of the lane that offers to transcribe the lyrics: room for a button.
const LYRICS_PROMPT_H: f32 = 34.0;
/// Height of a stem that is nearly silent and shown folded up.
const FOLDED_H: f32 = 26.0;
/// Notes narrower than this are drawn without their name: zoomed out that far, the names
/// would cover the notes.
const MIN_NOTE_LABEL_PX: f32 = 6.0;
/// Chords narrower than this are drawn without their name.
const MIN_CHORD_LABEL_PX: f32 = 20.0;
/// Minimum distance between grid lines before the grid switches to a coarser level.
const MIN_GRID_PX: f64 = 12.0;
/// How close to the start or end of a section, in pixels, a time is pulled onto it.
const SECTION_MAGNET_PX: f64 = 6.0;

/// What the mouse is doing with a section or chord block, for how the block is drawn.
#[derive(Clone, Copy, PartialEq)]
enum Grab {
    /// Nothing is being dragged.
    Free,
    /// Something else is being dragged.
    Elsewhere,
    /// This block is held by one of its ends, to resize it.
    Edge { start: bool },
    /// This block is held to move it.
    Body,
}

/// The parts of a section or chord block that a drag takes hold of, as `block_drag`
/// decides: at each end one that resizes it, between them one that moves it. Each shows
/// as a small ridge (upright in the middle of a resize handle, lying at the bottom for
/// moving) that is seen only while the pointer is on the handle, and shows by the
/// pointer's shape what it does; the one that is held stays lit. The block is `xs` to `xe` in the lane and drawn
/// from `x0` to `x1`; an end that is out of view has no handle. `border` is the width of
/// the block's left border, which children are placed after. `key` tells the blocks
/// apart.
#[allow(clippy::too_many_arguments)]
fn block_handles(
    key: &str,
    xs: f32,
    xe: f32,
    x0: f32,
    x1: f32,
    border: f32,
    lit: Hsla,
    grab: Grab,
) -> Vec<Stateful<Div>> {
    // No resizing on a block too narrow for it: all of it moves.
    let edge = edge_grab_px(xe - xs).unwrap_or(0.0);
    // The handle is the area that takes the mouse; the ridge in it is what is seen.
    // While something is dragged, only what is held is lit, wherever the pointer is.
    let handle = |name: &'static str, held: bool, left: f32, width: f32, ridge: Div| {
        let group = SharedString::from(format!("{key}-{name}"));
        div()
            .id(name)
            .group(group.clone())
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(left - x0 - border))
            .w(px(width))
            .child(
                ridge
                    .absolute()
                    .rounded_full()
                    .when(held, |d| d.bg(lit))
                    .when(grab == Grab::Free, |d| {
                        d.group_hover(group, |style| style.bg(lit))
                    }),
            )
    };
    let mut handles = Vec::new();
    let (from, to) = ((xs + edge).max(x0), (xe - edge).min(x1));
    if to > from {
        let held = grab == Grab::Body;
        // Lying at the bottom, in the middle; none where there is no room for one.
        let width = (to - from - 8.0).clamp(0.0, MOVE_RIDGE_PX);
        let ridge = div()
            .bottom(px(1.5))
            .left(px((to - from - width) / 2.0))
            .w(px(width))
            .h(px(RIDGE_PX));
        handles.push(
            handle("move", held, from, to - from, ridge).cursor(if held {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            }),
        );
    }
    if edge > 0.0 {
        let resize = |name, start: bool, left: f32| {
            // Upright, near the end of the block: the handle reaches further in than
            // that, so that it is easy to hit.
            let inset = ridge_inset_px(edge);
            let middle = if start { inset } else { edge - inset };
            let ridge = div()
                .top(px(4.0))
                .bottom(px(4.0))
                .left(px(middle - RIDGE_PX / 2.0))
                .w(px(RIDGE_PX));
            handle(name, grab == Grab::Edge { start }, left, edge, ridge)
                .cursor(CursorStyle::ResizeLeftRight)
        };
        if xs >= x0 {
            handles.push(resize("resize-start", true, xs));
        }
        if xe <= x1 {
            handles.push(resize("resize-end", false, xe - edge));
        }
    }
    handles
}

/// Where the middle of a resize ridge is, from the end of its block, in a handle `edge`
/// pixels wide.
fn ridge_inset_px(edge: f32) -> f32 {
    RIDGE_INSET_PX.min(edge / 2.0)
}

/// How far in from each end of a section or chord block a drag resizes it, for a block
/// `width` pixels wide: `EDGE_GRAB_PX`, less on a narrow block so that a third in the
/// middle is left for moving it, and `None` for one too narrow to tell the two apart,
/// which is only moved.
fn edge_grab_px(width: f32) -> Option<f32> {
    (width > MIN_RESIZABLE_PX).then(|| EDGE_GRAB_PX.min(width / 3.0))
}

/// The place among `places` that comes next after `t`, or before it: the nearest one that
/// is more than `passed` seconds away in that direction.
fn neighbour(places: impl Iterator<Item = f64>, t: f64, forward: bool, passed: f64) -> Option<f64> {
    if forward {
        places.filter(|p| *p > t + 1e-3).min_by(f64::total_cmp)
    } else {
        places.filter(|p| *p < t - passed).max_by(f64::total_cmp)
    }
}

/// The edge nearest to `t` among `edges`, if one is within `reach` seconds.
fn section_edge_near(edges: impl Iterator<Item = f64>, t: f64, reach: f64) -> Option<f64> {
    edges
        .filter(|edge| (edge - t).abs() <= reach)
        .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
}
const MIN_LABEL_PX: f64 = 56.0;
const MIN_GAIN_DB: f32 = -40.0;
const MAX_GAIN_DB: f32 = 6.0;
const EDGE_GRAB_PX: f32 = 45.0;
/// How far in from the end of a block the middle of a resize ridge is, in pixels.
const RIDGE_INSET_PX: f32 = 7.5;
/// How thick the ridge of a handle is, and how long the one for moving, in pixels.
const RIDGE_PX: f32 = 3.0;
const MOVE_RIDGE_PX: f32 = 18.0;
/// A block narrower than this, in pixels, cannot be resized by its ends.
const MIN_RESIZABLE_PX: f32 = 18.0;

const STEM_COLORS: [u32; 6] = [0xE5484D, 0xF5A524, 0x30A46C, 0x3E8FEF, 0xAB6CF0, 0xE0619E];
const SECTION_COLORS: [u32; 6] = [0x3E8FEF, 0x30A46C, 0xF5A524, 0xAB6CF0, 0xE5484D, 0x12A594];

fn stem_color(name: &str, index: usize) -> Hsla {
    let i = match name {
        "drums" => 0,
        "bass" => 1,
        "other" => 2,
        "vocals" => 3,
        "guitar" => 4,
        "piano" => 5,
        _ => index % STEM_COLORS.len(),
    };
    rgb(STEM_COLORS[i]).into()
}

/// A toggle that is on, filled. A filled button has no border, an outlined one has: this
/// gives it the border an outlined button has at its place, `first` in its group or on its
/// own. So switching it on does not make it narrower and move what follows, and two that
/// are on next to each other keep the line between them.
fn filled(button: Button, first: bool, cx: &App) -> Button {
    let button = button
        .border_t_1()
        .border_b_1()
        .border_r_1()
        .border_color(cx.theme().border);
    if first { button.border_l_1() } else { button }
}

/// `path` with the extension of the format it is written in: added unless it is there.
fn with_extension(path: std::path::PathBuf, extension: &str) -> std::path::PathBuf {
    let has = path
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(extension));
    if has {
        return path;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{extension}"));
    path.with_file_name(name)
}

/// A volume the way it is shown and typed: `+1.5`, `-12.0`, `-∞` at the bottom of the range.
fn gain_text(db: f64) -> String {
    if db <= MIN_GAIN_DB as f64 {
        "-∞".to_string()
    } else {
        format!("{db:+.1}")
    }
}

/// A pitch change the way it is shown and typed: always with its sign, since it is an offset.
fn pitch_text(semitones: i32) -> String {
    format!("{semitones:+}")
}

/// A whole number as people type it: `+3`, `−2`, `95 %`, `3 st`, `2,0`. The unit is optional.
fn parse_whole(text: &str, unit: &[&str]) -> Option<i32> {
    let mut t = text
        .trim()
        .to_lowercase()
        .replace(',', ".")
        .replace('−', "-");
    for u in unit {
        if let Some(rest) = t.strip_suffix(u) {
            t = rest.to_string();
            break;
        }
    }
    let v = t.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some(v.round().clamp(-1e6, 1e6) as i32)
}

/// A time as `format_time` writes it (`1:23.4`), or plain seconds (`83.4`).
fn parse_time(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    let (minutes, seconds) = match t.split_once(':') {
        Some((m, s)) => (m.trim().parse::<u32>().ok()? as f64, s.trim()),
        None => (0.0, t.as_str()),
    };
    let seconds = seconds.parse::<f64>().ok().filter(|v| v.is_finite())?;
    (seconds >= 0.0).then_some(minutes * 60.0 + seconds)
}

/// A bar, or a bar and a beat in it, both counted from 1 as they are shown: `12`, `12.3`.
fn parse_bar_beat(text: &str) -> Option<Position> {
    let t = text.trim();
    let (bar, beat) = match t.split_once(['.', ' ', ':']) {
        Some((bar, beat)) => (bar, beat.trim().parse::<u32>().ok()?),
        None => (t, 1),
    };
    let bar = bar.trim().parse::<i64>().ok()?;
    (beat >= 1).then(|| Position {
        bar: bar - 1,
        beat: (beat - 1) as f64,
    })
}

/// Reads what `gain_text` writes, plus the usual variations (`3`, `-4,5 dB`, `-inf`).
fn parse_gain(text: &str) -> Option<f64> {
    let t = text
        .trim()
        .to_lowercase()
        .replace("db", "")
        .replace(',', ".")
        .replace('−', "-");
    let t = t.trim();
    if matches!(t, "-∞" | "-inf" | "-infinity" | "∞") {
        return Some(MIN_GAIN_DB as f64);
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn section_color(index: u32) -> Hsla {
    rgb(SECTION_COLORS[index as usize % SECTION_COLORS.len()]).into()
}

struct StemUi {
    name: String,
    gain_db: f64,
    muted: bool,
    soloed: bool,
    peaks: Arc<Peaks>,
    peaks_version: usize,
    slider: Entity<SliderState>,
    /// The same volume as text, for typing an exact value.
    gain_input: Entity<InputState>,
    color: Hsla,
    /// Detected time ranges in which the stem plays.
    active: Rc<Vec<(f64, f64)>>,
    /// The stem's file (the music file for the original recording).
    path: std::path::PathBuf,
    /// Detected notes (drums: hits drawn by hand), ordered by start.
    notes: Rc<Vec<StemNote>>,
    /// The drums: the pieces of the kit, a row each, top row first.
    kit: Rc<Vec<KitPiece>>,
    /// What the track shows.
    view: TrackView,
    spectrum: SpectrumState,
    /// Vocals: the lyrics lane under the track is shown.
    show_lyrics: bool,
    /// What the quality checks found about this stem.
    findings: Vec<Check>,
    /// A nearly silent stem is folded up until the user opens it.
    unfolded: bool,
    /// Not a stem: the original recording, the song's music file. It is the last track of
    /// the song and the first lane shown.
    original: bool,
}

#[derive(Clone, Copy)]
struct StemNote {
    start_s: f64,
    end_s: f64,
    pitch: u8,
    velocity: f32,
}

impl StemNote {
    fn to_note(self, stem: &str) -> Note {
        Note {
            stem: stem.to_string(),
            start_s: self.start_s,
            end_s: self.end_s,
            pitch: self.pitch,
            velocity: self.velocity as f64,
        }
    }
}

/// What a track shows in its lane: its notes (the hits, for the drums) or not, over its
/// waveform or its spectrum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackView {
    notes: bool,
    /// Which frequencies sound when (`spectrum`), in place of the waveform.
    spectrum: bool,
}

impl TrackView {
    /// As the song files have it.
    fn key(self) -> &'static str {
        match (self.notes, self.spectrum) {
            (false, false) => "wave",
            (true, false) => "notes",
            (false, true) => "spectrum",
            (true, true) => "notes+spectrum",
        }
    }

    fn from_key(key: &str) -> Self {
        Self {
            notes: key.starts_with("notes"),
            spectrum: key.ends_with("spectrum"),
        }
    }
}

/// The spectrum of a track, made the first time it is shown.
#[derive(Clone)]
enum SpectrumState {
    NotMade,
    Making,
    Ready(Arc<Spectrum>),
    Failed(String),
}

impl StemUi {
    fn silent(&self) -> bool {
        self.findings.iter().any(|c| c.kind == "silent")
    }

    /// The drums: their hits are drawn by hand, a row per piece of the kit.
    fn is_drums(&self) -> bool {
        self.name == "drums" && !self.original
    }

    /// Whether the track can show notes: it has some, or it is the drums, whose hits can
    /// be drawn.
    fn has_notes(&self) -> bool {
        !self.notes.is_empty() || self.is_drums()
    }
}

/// What the export dialog is set to.
#[derive(Default)]
struct ExportChoice {
    /// Which tracks to export, in the order of `stems`.
    tracks: Vec<bool>,
    /// A file for each track instead of one with all of them mixed.
    separate: bool,
    /// The file format; the one stems are stored in until another is picked.
    format: Option<StemFormat>,
    /// The bit rate of a lossy format; the one stems are stored at until another is picked.
    kbps: Option<u32>,
    /// The detected notes as a MIDI file instead of audio.
    midi: bool,
    /// The whole song although a part of it is selected.
    whole_song: bool,
    /// At the recorded speed and pitch although the song view plays at another.
    recorded_speed: bool,
}

enum LoadState {
    NoTrack,
    /// The song has no stems (made with the model shown). It still plays, through the
    /// original recording, if that could be loaded.
    NoStems,
    Loading,
    Ready,
    Error(String),
}

/// A block in the sections or the chords lane.
#[derive(Clone, Copy, PartialEq)]
enum Marker {
    Section(i64),
    Chord(i64),
}

/// What the lane of the original recording is called.
const ORIGINAL: &str = "original";

/// Shorter than this, a section or chord cannot be made.
const MIN_MARKER_S: f64 = 0.05;
/// The pointer has to travel this far before a press becomes a drag.
const DRAG_START_PX: f32 = 4.0;
/// Label of a chord that was added but not named yet.
const UNNAMED_CHORD: &str = "?";

#[derive(Clone, Copy)]
enum Drag {
    /// Dragging out a time range, either as the selection or as a new section.
    Range {
        anchor_x: f32,
        anchor_s: f64,
        moved: bool,
        new_section: bool,
    },
    /// Resizing a section or chord at one of its edges.
    Edge {
        marker: Marker,
        start_edge: bool,
        /// Where the handle was grabbed, in pixels from the edge (negative: left of it).
        grab_px: f32,
        anchor_x: f32,
        /// False for a click on the edge that moved nothing: that is no edit.
        moved: bool,
    },
    /// Moving a section or chord as a whole.
    Move {
        marker: Marker,
        /// Where in the block it was grabbed, in seconds after its start.
        grab_s: f64,
        anchor_x: f32,
        moved: bool,
    },
    /// Moving the marker at bar 1, and with it where bar 1 starts in the audio: the whole
    /// grid moves along.
    Downbeat {
        /// Where bar 1 started when the drag began; the marker snaps to the grid as it was.
        origin_s: f64,
        /// Where the marker was grabbed, in seconds after the start of bar 1.
        grab_s: f64,
        anchor_x: f32,
        moved: bool,
    },
    /// Moving a tempo / time signature marker to another bar.
    Event {
        /// The bar the marker is at by now.
        bar: u32,
        anchor_x: f32,
        moved: bool,
    },
    /// Moving along the song with the middle button held: the song follows the pointer.
    Pan {
        /// Where the pointer was at the last move, in window pixels.
        last_x: f32,
    },
}

/// Everything a lane needs to paint itself; cloned into the canvas closures.
#[derive(Clone)]
struct LanePaint {
    lines: Rc<Vec<GridLine>>,
    scroll_s: f64,
    pps: f64,
    selection: Option<(f64, f64)>,
    playhead_s: f64,
    duration_s: f64,
    grid: Hsla,
    selection_color: Hsla,
    playhead_color: Hsla,
    outside: Hsla,
}

impl LanePaint {
    fn x(&self, t: f64) -> f32 {
        ((t - self.scroll_s) * self.pps) as f32
    }

    /// Grid, selection and playhead. `ticks` draws short tick marks (ruler) instead of full lines.
    #[profiling::function]
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, ticks: bool, grid: bool) {
        let w = f32::from(bounds.size.width);
        let h = bounds.size.height;
        let (ox, oy) = (bounds.origin.x, bounds.origin.y);
        // Shade the area outside the song.
        let x0 = self.x(0.0).clamp(0.0, w);
        let x1 = self.x(self.duration_s).clamp(0.0, w);
        if x0 > 0.0 {
            window.paint_quad(fill(
                Bounds::new(bounds.origin, size(px(x0), h)),
                self.outside,
            ));
        }
        if x1 < w {
            window.paint_quad(fill(
                Bounds::new(point(ox + px(x1), oy), size(px(w - x1), h)),
                self.outside,
            ));
        }
        if grid {
            for line in self.lines.iter() {
                let x = self.x(line.time);
                if x < 0.0 || x > w {
                    continue;
                }
                let (alpha, frac) = match line.kind {
                    GridKind::Bar => (0.5, 1.0),
                    GridKind::Beat => (0.3, 0.5),
                    GridKind::Sub => (0.18, 0.25),
                };
                let alpha = if ticks { alpha } else { alpha * 0.4 };
                let lh = if ticks { h * frac } else { h };
                window.paint_quad(fill(
                    Bounds::new(point(ox + px(x.floor()), oy + h - lh), size(px(1.0), lh)),
                    self.grid.opacity(alpha),
                ));
            }
        }
        if let Some((a, b)) = self.selection {
            let (xa, xb) = (self.x(a).clamp(0.0, w), self.x(b).clamp(0.0, w));
            if xb > xa {
                window.paint_quad(fill(
                    Bounds::new(point(ox + px(xa), oy), size(px(xb - xa), h)),
                    self.selection_color,
                ));
            }
        }
        let xp = self.x(self.playhead_s);
        if xp >= 0.0 && xp <= w {
            window.paint_quad(fill(
                Bounds::new(point(ox + px(xp.floor()), oy), size(px(1.5), h)),
                self.playhead_color,
            ));
        }
    }
}

pub struct DawView {
    backend: Rc<Backend>,
    focus: FocusHandle,
    track: Option<Track>,
    state: LoadState,
    stems: Vec<StemUi>,
    duration_s: f64,
    tempo: TempoMap,
    sections: Vec<Section>,
    analysis: Option<Analysis>,
    chords: Vec<Chord>,
    /// Stretches in different keys; empty if the song stays in one.
    key_changes: Vec<KeyChange>,
    /// What the chords say when read against the key (`harmony_reading`), with a
    /// fingerprint of everything it was read from: it is read again only when that changed.
    reading: RefCell<Option<(u64, Rc<theory::Reading>)>>,
    lyrics: Rc<Vec<Word>>,
    /// `(language, model)` of the stored lyrics.
    lyrics_info: Option<(String, String)>,
    /// Findings of the quality checks, for all stems and the song.
    checks: Vec<Check>,
    /// The analysis results that are already on screen: the batch of analysis tasks, how
    /// many of them are done, and how many of those that store what can be selected.
    shown_analysis: Option<(u64, usize, usize)>,
    shown_lyrics_job: Option<u64>,
    /// Language for the next transcription; empty means the model decides.
    language_input: Entity<InputState>,
    /// What the last MIDI export did, and whether that was an error.
    midi_status: Option<(String, bool)>,
    export: ExportChoice,

    /// Zoom: pixels per second.
    pps: f64,
    /// Time at the left edge of the lanes.
    scroll_s: f64,
    /// Zoom to fit once the lane width is known.
    fit_pending: bool,
    lane_bounds: Rc<Cell<Bounds<Pixels>>>,

    selection: Option<(f64, f64)>,
    selected_section: Option<i64>,
    /// The section whose click, if it ends without a drag, deselects it: it was already
    /// selected when the button went down.
    deselect_on_release: Option<i64>,
    selected_event_bar: Option<u32>,
    selected_chord: Option<i64>,
    drag: Option<Drag>,
    /// The editor of the drum hits, in place of the tracks, while it is open.
    drum_edit: Option<DrumEdit>,

    bpm_input: Entity<InputState>,
    signature_input: Entity<InputState>,
    section_input: Entity<InputState>,
    chord_input: Entity<InputState>,
    /// Model whose stems are shown (or would be created) for the open song.
    model: String,
    /// Models the open song has stems for.
    separated_models: Vec<String>,
    /// A re-separation was started from this view: reload when it finishes.
    reload_on_done: bool,
    /// The model whose "Delete" in the analysis dialog was clicked once.
    confirm_delete: Option<String>,
    /// Playback speed in percent of the recorded one, and the pitch change in semitones.
    /// Each song has its own, kept in its folder (`Store::save_practice`).
    speed_percent: i32,
    pitch_semitones: i32,
    /// Where speed, pitch and the playhead (as time, and as bar and beat) are shown and
    /// typed. Each shows the current value whenever it is not being typed in.
    speed_input: Entity<InputState>,
    pitch_input: Entity<InputState>,
    time_input: Entity<InputState>,
    bar_input: Entity<InputState>,
    /// The same for the volume of the metronome and the bars of the count-in.
    click_volume_input: Entity<InputState>,
    count_in_input: Entity<InputState>,
    /// The lyrics lane was asked for while the song has no lyrics: it offers to make them.
    /// Which of the six fields above had the keyboard when they were last filled.
    typing_in: Option<usize>,
    lyrics_prompt: bool,
    /// A song without stems shows "Split Stems" and, only if this is set, what it will do.
    split_settings_open: bool,
    /// Choice for "Split Stems": the lyrics are transcribed once the stems are there.
    split_lyrics: bool,
    /// The tempo map and song length the metronome was last given the beats of.
    click_synced: Option<(TempoMap, f64)>,
    /// Choice in the analysis dialog: what analysing again may replace. Back to nothing
    /// once an analysis was started with it, and when another song is opened.
    overwrite: Overwrite,
    /// How the original recording is mixed, as `song.json` has it.
    original_mix: OriginalMix,
    /// Why the original recording cannot be played, if it cannot.
    original_error: Option<String>,
    /// Where the song was, and whether it played, when it was loaded again (its stems
    /// arrived, or others are shown): it goes on from there.
    resume: Option<(f64, bool)>,
    /// Set while the stems of the open song are still being decoded.
    loading: Option<Arc<loader::SongLoad>>,
    load_generation: u64,
    _subscriptions: Vec<Subscription>,
    stem_subscriptions: Vec<Subscription>,
}

impl DawView {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bpm_input = cx.new(|cx| InputState::new(window, cx).placeholder("BPM"));
        let signature_input = cx.new(|cx| InputState::new(window, cx).placeholder("4/4"));
        let section_input = cx.new(|cx| InputState::new(window, cx).placeholder("Section name"));
        let chord_input = cx.new(|cx| InputState::new(window, cx).placeholder("Chord"));
        let language_input = cx.new(|cx| InputState::new(window, cx).placeholder("auto"));
        // No mask: a sign, a unit or a colon may be typed; what was typed is read on Enter.
        let mut free = |cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).mask_pattern(MaskPattern::None))
        };
        let (speed_input, pitch_input, time_input, bar_input) =
            (free(cx), free(cx), free(cx), free(cx));
        let (click_volume_input, count_in_input) = (free(cx), free(cx));
        // Enter and leaving the field save what was typed; Enter also gives the keyboard back
        // to the song shortcuts.
        let mut subs = Vec::new();
        type Commit = fn(&mut DawView, &mut Context<DawView>);
        let fields: [(&Entity<InputState>, Commit); 4] = [
            (&bpm_input, Self::commit_event_inputs),
            (&signature_input, Self::commit_event_inputs),
            (&section_input, Self::commit_section_name),
            (&chord_input, Self::commit_chord_label),
        ];
        for (input, commit) in fields {
            subs.push(cx.subscribe_in(
                input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    let enter = matches!(event, InputEvent::PressEnter { .. });
                    if enter || matches!(event, InputEvent::Blur) {
                        commit(this, cx);
                    }
                    if enter {
                        this.focus.focus(window, cx);
                    }
                },
            ));
        }
        // What was typed counts on Enter. For speed and pitch also when the field is left,
        // which `fill_inputs` sees; not for the playhead: leaving the field must not send a
        // playing song back to where it was when the field was clicked.
        type Typed = fn(&mut DawView, &str, &mut Context<DawView>);
        let typed: [(&Entity<InputState>, Typed); 6] = [
            (&speed_input, Self::speed_typed),
            (&pitch_input, Self::pitch_typed),
            (&time_input, Self::time_typed),
            (&bar_input, Self::bar_typed),
            (&click_volume_input, Self::click_volume_typed),
            (&count_in_input, Self::count_in_typed),
        ];
        for (input, commit) in typed {
            subs.push(cx.subscribe_in(
                input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    // Typing replaces the number that is there.
                    if matches!(event, InputEvent::Focus) {
                        input.update(cx, |input, cx| input.select_all(window, cx));
                    }
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        let text = input.read(cx).value().to_string();
                        commit(this, &text, cx);
                        this.focus.focus(window, cx);
                    }
                    cx.notify();
                },
            ));
        }
        Self {
            backend,
            focus: cx.focus_handle(),
            track: None,
            state: LoadState::NoTrack,
            stems: Vec::new(),
            duration_s: 0.0,
            tempo: TempoMap::default(),
            sections: Vec::new(),
            analysis: None,
            chords: Vec::new(),
            key_changes: Vec::new(),
            reading: RefCell::new(None),
            lyrics: Rc::new(Vec::new()),
            lyrics_info: None,
            checks: Vec::new(),
            shown_analysis: None,
            shown_lyrics_job: None,
            language_input,
            midi_status: None,
            export: ExportChoice::default(),
            pps: 20.0,
            scroll_s: 0.0,
            fit_pending: false,
            lane_bounds: Rc::new(Cell::new(Bounds::default())),
            drum_edit: None,
            selection: None,
            selected_section: None,
            deselect_on_release: None,
            selected_event_bar: None,
            selected_chord: None,
            drag: None,
            bpm_input,
            signature_input,
            section_input,
            chord_input,
            model: String::new(),
            separated_models: Vec::new(),
            reload_on_done: false,
            confirm_delete: None,
            speed_percent: 100,
            pitch_semitones: 0,
            speed_input,
            pitch_input,
            click_volume_input,
            count_in_input,
            time_input,
            bar_input,
            typing_in: None,
            lyrics_prompt: false,
            split_settings_open: false,
            split_lyrics: false,
            click_synced: None,
            overwrite: Overwrite::NONE,
            original_mix: OriginalMix::default(),
            original_error: None,
            resume: None,
            loading: None,
            load_generation: 0,
            _subscriptions: subs,
            stem_subscriptions: Vec::new(),
        }
    }

    // ---- loading --------------------------------------------------------------------------

    /// The open song as the title bar and the window title name it: its title, and its
    /// artist if it has one.
    pub fn song_name(&self) -> Option<String> {
        let track = self.track.as_ref()?;
        Some(if track.artist.is_empty() {
            track.title.clone()
        } else {
            format!("{} · {}", track.title, track.artist)
        })
    }

    /// Opens a song with its most recently made stems.
    #[profiling::function]
    pub fn open_track(&mut self, track_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_on_done = false;
        if self.track.as_ref().map(|t| t.id) != Some(track_id) {
            // What suited the last song (its key, how hard it was) says nothing about this
            // one: each is played the way it was left.
            let practice = self.backend.store.practice(track_id).unwrap_or_default();
            self.speed_percent = practice
                .speed_percent
                .clamp(*SPEED_RANGE.start(), *SPEED_RANGE.end());
            self.pitch_semitones = practice
                .pitch_semitones
                .clamp(*PITCH_RANGE.start(), *PITCH_RANGE.end());
            self.apply_speed_and_pitch();
        }
        self.open(track_id, None, window, cx);
    }

    /// Keeps the song that was opened, to open it again when the app starts.
    fn remember_song(&self, path: &std::path::Path) {
        let mut settings = self.backend.settings.borrow_mut();
        if settings.last_song.as_deref() != Some(path) {
            settings.last_song = Some(path.to_path_buf());
            drop(settings);
            self.backend.save_settings();
        }
    }

    /// Whether the audio of the open song is still being read.
    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Opens a song showing the stems made with `model` (`None`: the most recent ones).
    #[profiling::function]
    fn open(
        &mut self,
        track_id: i64,
        model: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = &self.backend.transport;
        // The same song again, because its stems arrived or others are to be shown: it
        // goes on where it is, and the view and the selection stay.
        let again = self.playable() && self.track.as_ref().map(|t| t.id) == Some(track_id);
        self.resume = again.then(|| (t.position_s(), t.is_playing()));
        t.pause();
        t.load(None);
        if let Some(load) = self.loading.take() {
            load.cancel();
        }
        self.load_generation += 1;
        self.stems.clear();
        self.stem_subscriptions.clear();
        self.drum_edit = None;
        self.original_error = None;
        if !again {
            self.selection = None;
            self.scroll_s = 0.0;
        }
        self.selected_section = None;
        self.selected_event_bar = None;
        self.drag = None;
        self.overwrite = Overwrite::NONE;

        self.analysis = None;
        self.chords.clear();
        self.key_changes.clear();
        self.lyrics = Rc::new(Vec::new());
        self.lyrics_info = None;
        self.lyrics_prompt = false;
        self.checks.clear();
        self.midi_status = None;

        let store = self.backend.store.clone();
        self.track = store.track(track_id).ok().flatten();
        let Some(track) = self.track.clone() else {
            self.state = LoadState::NoTrack;
            cx.notify();
            return;
        };
        self.remember_song(&track.path);
        self.duration_s = track.duration_s;
        self.load_annotations();
        self.fit_pending = !again;

        self.separated_models = store.separated_models(track_id).unwrap_or_default();
        self.model = model
            .or_else(|| self.separated_models.first().cloned())
            .unwrap_or_else(|| {
                self.backend
                    .settings
                    .borrow()
                    .separation
                    .default_model
                    .clone()
            });

        let separation = match store.separation(track_id, Some(&self.model)) {
            Ok(separation) => separation,
            Err(e) => {
                self.state = LoadState::Error(format!("{e:#}"));
                cx.notify();
                return;
            }
        };

        // Without stems the song is its original recording alone, and what offers to
        // separate it stays on screen under that.
        self.state = if separation.is_some() {
            LoadState::Loading
        } else {
            LoadState::NoStems
        };
        self.focus.focus(window, cx);
        cx.notify();

        let generation = self.load_generation;
        let rate = self.backend.transport.sample_rate();
        let paths: Vec<_> = separation
            .iter()
            .flat_map(|s| s.stems.iter().map(|s| s.path.clone()))
            .collect();
        self.original_mix = store.original_mix(track_id).unwrap_or_default();
        let original = loader::Original {
            path: track.path.clone(),
            peaks_cache: store.original_peaks_cache(track_id).ok().flatten(),
        };
        // Opening the files is quick; decoding continues in the background after this returns.
        let start = cx.background_spawn(async move {
            loader::start_load_with_original(&paths, &original, rate)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = start.await;
            let mut load = None;
            this.update_in(cx, |this, window, cx| {
                if this.load_generation != generation {
                    if let Ok(l) = &result {
                        l.cancel(); // another song was opened meanwhile
                    }
                    return;
                }
                match result {
                    Ok(l) => {
                        this.show_loading_song(separation.as_ref(), &l, window, cx);
                        load = Some(l);
                    }
                    Err(e) if separation.is_some() => {
                        this.state = LoadState::Error(format!("Could not load stems: {e:#}"))
                    }
                    // No stems, and the music file cannot be played either.
                    Err(e) => this.original_error = Some(format!("{e:#}")),
                }
                cx.notify();
            })
            .ok();
            // Follow the loader: growing waveforms, the loaded part, and its end or failure.
            let Some(load) = load else { return };
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(40))
                    .await;
                let done = load.is_done();
                let current = this
                    .update(cx, |this, cx| {
                        if this.load_generation != generation {
                            return false;
                        }
                        this.refresh_peaks(&load);
                        this.original_error = load.original_error();
                        if done {
                            this.loading = None;
                            if let Some(e) = load.error() {
                                this.backend.transport.pause();
                                this.backend.transport.load(None);
                                this.state = LoadState::Error(format!("Could not load stems: {e}"));
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if done || !current {
                    break;
                }
            }
        })
        .detach();
    }

    /// Where Rewind goes from `from`: the start of the selection if there is one, else the
    /// first beat of the song, where playing along begins. From there it goes on to the
    /// very start, for what sounds before the first beat.
    fn rewind_target(selection: Option<f64>, first_beat_s: f64, duration_s: f64, from: f64) -> f64 {
        let target = selection
            .unwrap_or(first_beat_s)
            .clamp(0.0, duration_s.max(0.0));
        if (from - target).abs() < 0.01 {
            0.0
        } else {
            target
        }
    }

    fn rewind(&mut self, cx: &mut Context<Self>) {
        let transport = &self.backend.transport;
        let target = Self::rewind_target(
            self.selection.map(|s| s.0),
            self.tempo.first_downbeat_s(),
            self.duration_s,
            transport.position_s(),
        );
        transport.seek(target);
        // Bring it into view: the start of the song, or the selection if that is off to
        // the left.
        if self.selection.is_none() {
            self.scroll_s = 0.0;
        } else if target < self.scroll_s {
            self.scroll_s = target;
        }
        self.clamp_view();
        cx.notify();
    }

    /// Shows a song whose audio is still arriving: mixer, waveforms as far as known, playable.
    #[profiling::function]
    fn show_loading_song(
        &mut self,
        separation: Option<&stem_core::store::Separation>,
        load: &Arc<loader::SongLoad>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duration_s = load.song.frames as f64 / load.song.sample_rate as f64;
        self.stem_subscriptions.clear();
        // The tracks are made anew: the editor would point at one that is gone.
        self.drum_edit = None;
        self.original_error = load.original_error();
        let mut tracks: Vec<stem_core::store::Stem> =
            separation.map(|s| s.stems.clone()).unwrap_or_default();
        // The original recording comes after the stems, if it could be opened: muted
        // next to stems unless the user decided otherwise.
        if let (Some(_), Some(track)) = (load.original(), &self.track) {
            tracks.push(stem_core::store::Stem {
                name: ORIGINAL.to_string(),
                path: track.path.clone(),
                gain_db: self.original_mix.gain_db,
                muted: self.original_mix.is_muted(separation.is_some()),
                soloed: false,
                view: "wave".to_string(),
                show_lyrics: false,
            });
        }
        self.stems = tracks
            .iter()
            .enumerate()
            .map(|(i, stem)| {
                let slider = cx.new(|_| {
                    SliderState::new()
                        .min(MIN_GAIN_DB)
                        .max(MAX_GAIN_DB)
                        .step(0.5)
                        .default_value((stem.gain_db as f32).clamp(MIN_GAIN_DB, MAX_GAIN_DB))
                });
                let gain_input =
                    cx.new(|cx| InputState::new(window, cx).default_value(gain_text(stem.gain_db)));
                self.stem_subscriptions.push(cx.subscribe_in(
                    &slider,
                    window,
                    move |this, _, event: &SliderEvent, window, cx| {
                        let (value, release) = match event {
                            SliderEvent::Change(v) => (v.start(), false),
                            SliderEvent::Release(v) => (v.start(), true),
                        };
                        if let Some(stem) = this.stems.get_mut(i) {
                            stem.gain_db = value as f64;
                            stem.gain_input.update(cx, |input, cx| {
                                input.set_value(gain_text(value as f64), window, cx)
                            });
                        }
                        this.apply_mix(release.then_some(i));
                        cx.notify();
                    },
                ));
                self.stem_subscriptions.push(cx.subscribe_in(
                    &gain_input,
                    window,
                    move |this, input, event: &InputEvent, window, cx| {
                        let enter = matches!(event, InputEvent::PressEnter { .. });
                        if !enter && !matches!(event, InputEvent::Blur) {
                            return;
                        }
                        // Anything that is not a number puts the current value back.
                        let typed = parse_gain(&input.read(cx).value());
                        let current = this.stems.get(i).map(|s| s.gain_db).unwrap_or(0.0);
                        this.set_gain(i, typed.unwrap_or(current), window, cx);
                        if enter {
                            this.focus.focus(window, cx); // back to the transport shortcuts
                        }
                    },
                ));
                StemUi {
                    name: stem.name.clone(),
                    gain_db: stem.gain_db,
                    muted: stem.muted,
                    soloed: stem.soloed,
                    peaks: load.peaks(i),
                    peaks_version: load.peaks_version(i),
                    slider,
                    gain_input,
                    color: if load.original() == Some(i) {
                        cx.theme().muted_foreground
                    } else {
                        stem_color(&stem.name, i)
                    },
                    original: load.original() == Some(i),
                    active: Rc::new(Vec::new()),
                    path: stem.path.clone(),
                    notes: Rc::new(Vec::new()),
                    kit: Rc::new(Vec::new()),
                    view: TrackView::from_key(&stem.view),
                    spectrum: SpectrumState::NotMade,
                    show_lyrics: stem.show_lyrics,
                    findings: Vec::new(),
                    unfolded: false,
                }
            })
            .collect();
        self.load_annotations();
        if separation.is_some() {
            self.analyze_if_new();
            self.state = LoadState::Ready;
        }
        self.apply_mix(None);
        let transport = &self.backend.transport;
        transport.load(Some(load.song.clone()));
        match self.resume.take() {
            Some((position_s, playing)) => {
                transport.set_loop(self.selection);
                transport.seek(position_s.min(self.duration_s));
                if playing {
                    transport.play();
                }
            }
            None => self.fit_pending = true,
        }
        self.click_synced = None;
        self.loading = Some(load.clone());
    }

    /// Whether there is audio to play: the stems, or the original recording of a song
    /// that has none.
    fn playable(&self) -> bool {
        match self.state {
            LoadState::Ready => true,
            LoadState::NoStems => !self.stems.is_empty(),
            _ => false,
        }
    }

    /// Whether stems are shown, not only the original recording.
    fn has_stems(&self) -> bool {
        self.stems.iter().any(|s| !s.original)
    }

    /// Picks up waveforms that grew since the last look (stems without cached peaks).
    /// Starts making the spectrum of track `i` in the background, if it has none yet.
    fn ensure_spectrum(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(stem) = self.stems.get_mut(i) else {
            return;
        };
        if !matches!(stem.spectrum, SpectrumState::NotMade) {
            return;
        }
        stem.spectrum = SpectrumState::Making;
        let path = stem.path.clone();
        let generation = self.load_generation;
        let task = cx.background_spawn({
            let path = path.clone();
            let drums = stem.is_drums();
            async move { spectrum::compute(&path, drums) }
        });
        cx.spawn(async move |this, cx| {
            let made = task.await;
            this.update(cx, |this, cx| {
                // Unless another song was opened in the meantime.
                if this.load_generation != generation {
                    return;
                }
                if let Some(stem) = this.stems.get_mut(i).filter(|s| s.path == path) {
                    stem.spectrum = match made {
                        Ok(spectrum) => SpectrumState::Ready(Arc::new(spectrum)),
                        Err(e) => SpectrumState::Failed(format!("{e:#}")),
                    };
                    // The drum editor guesses hits from it.
                    this.drum_guesses_stale();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[profiling::function]
    fn refresh_peaks(&mut self, load: &loader::SongLoad) {
        for (i, stem) in self.stems.iter_mut().enumerate().take(load.stem_count()) {
            let version = load.peaks_version(i);
            if version != stem.peaks_version {
                stem.peaks = load.peaks(i);
                stem.peaks_version = version;
            }
        }
    }

    /// Reads everything stored about the open song besides its audio: tempo map, sections and
    /// the results of the analysis.
    #[profiling::function]
    fn load_annotations(&mut self) {
        let Some(track) = &self.track else { return };
        let store = &self.backend.store;
        self.tempo = store.load_tempo_map(track.id).unwrap_or_default();
        self.sections = store.sections(track.id).unwrap_or_default();
        self.analysis = store.analysis(track.id).ok().flatten();
        self.chords = store.chords(track.id).unwrap_or_default();
        self.key_changes = store.key_changes(track.id).unwrap_or_default();
        self.checks = store.checks(track.id).unwrap_or_default();
        self.lyrics = Rc::new(store.lyrics(track.id).unwrap_or_default());
        self.lyrics_info = store.lyrics_info(track.id).ok().flatten();
        let activity = store.stem_activity(track.id).unwrap_or_default();
        let notes = store.notes(track.id).unwrap_or_default();
        for stem in &mut self.stems {
            stem.active = Rc::new(
                activity
                    .iter()
                    .filter(|a| a.stem == stem.name)
                    .map(|a| (a.start_s, a.end_s))
                    .collect(),
            );
            stem.notes = Rc::new(
                notes
                    .iter()
                    .filter(|n| n.stem == stem.name)
                    .map(|n| StemNote {
                        start_s: n.start_s,
                        end_s: n.end_s,
                        pitch: n.pitch,
                        velocity: n.velocity as f32,
                    })
                    .collect(),
            );
            stem.findings = self
                .checks
                .iter()
                .filter(|c| c.stem == stem.name)
                .cloned()
                .collect();
        }
        // The drums show their kit; the others have none.
        let kits: Vec<Option<Vec<KitPiece>>> = self
            .stems
            .iter()
            .map(|s| s.is_drums().then(|| self.kit_for(&s.name, &s.notes)))
            .collect();
        for (stem, kit) in self.stems.iter_mut().zip(kits) {
            stem.kit = Rc::new(kit.unwrap_or_default());
        }
    }

    /// The key of the recording at a time, as it is stored: that of the stretch the time
    /// falls into, or the key of the whole song. The second value says that it is a guess.
    fn recorded_key_at(&self, time_s: f64) -> Option<(&str, bool)> {
        if let Some(k) = self.key_changes.iter().rev().find(|k| k.start_s <= time_s) {
            return Some((&k.key, false));
        }
        let a = self.analysis.as_ref().filter(|a| !a.key.is_empty())?;
        Some((&a.key, a.key_confidence < 0.1))
    }

    /// The key at a time, as it sounds at the pitch the song is played at. A weak song key
    /// is shown as a guess.
    fn key_at(&self, time_s: f64) -> Option<String> {
        let (key, guess) = self.recorded_key_at(time_s)?;
        let key = self.sounding_key(key);
        Some(if guess { format!("{key}?") } else { key })
    }

    /// A key of the recording as it sounds at the pitch the song is played at.
    fn sounding_key(&self, key: &str) -> String {
        harmony::transpose_key(key, self.pitch_semitones)
    }

    /// The name of a chord as it sounds at the pitch the song is played at, written for
    /// the key that sounds there. At the recorded pitch it is the label as it is stored.
    fn sounding_chord(&self, chord: &Chord) -> String {
        let key = self
            .parsed_key_at(chord.start_s)
            .map(|key| key.transposed(self.pitch_semitones));
        harmony::transpose_chord(&chord.label, self.pitch_semitones, key)
    }

    /// The other way: the chord of the recording at `time_s` for the name of the chord
    /// that sounds there, written for the key of the recording.
    fn recorded_chord(&self, sounding: &str, time_s: f64) -> String {
        harmony::transpose_chord(sounding, -self.pitch_semitones, self.parsed_key_at(time_s))
    }

    fn parsed_key_at(&self, time_s: f64) -> Option<harmony::Key> {
        let (key, _) = self.recorded_key_at(time_s)?;
        harmony::Key::parse(key)
    }

    /// Roman numerals, named progressions, cadences and the rest of what the chords say
    /// when read against the key (`stem_core::theory`), with names as they sound at the
    /// pitch the song is played at. Kept until the chords, the key, the sections, the bars,
    /// the sung notes or the pitch change, so drawing a frame only compares a fingerprint.
    #[profiling::function]
    fn harmony_reading(&self) -> Rc<theory::Reading> {
        let song_key = self
            .analysis
            .as_ref()
            .map(|a| a.key.as_str())
            .filter(|key| !key.is_empty());
        let melody = self.stems.iter().find(|s| s.name == "vocals");
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for c in &self.chords {
            (c.start_s.to_bits(), c.end_s.to_bits(), &c.label).hash(&mut hasher);
        }
        for s in &self.sections {
            (s.start_s.to_bits(), s.end_s.to_bits(), &s.name).hash(&mut hasher);
        }
        for k in &self.key_changes {
            (k.start_s.to_bits(), &k.key).hash(&mut hasher);
        }
        (song_key, self.pitch_semitones).hash(&mut hasher);
        self.tempo.first_downbeat_s().to_bits().hash(&mut hasher);
        for e in self.tempo.tempos() {
            (e.bar, e.bpm.to_bits()).hash(&mut hasher);
        }
        for e in self.tempo.signatures() {
            (e.bar, e.numerator, e.denominator).hash(&mut hasher);
        }
        // The notes of a stem are replaced as a whole, never changed in place.
        melody
            .map(|s| (Rc::as_ptr(&s.notes), s.notes.len()))
            .hash(&mut hasher);
        let fingerprint = hasher.finish();
        if let Some((known, reading)) = &*self.reading.borrow()
            && *known == fingerprint
        {
            return reading.clone();
        }

        // Where the bars start, up to the end of the last chord.
        let end_s = self.chords.iter().map(|c| c.end_s).fold(0.0, f64::max);
        let mut bars = Vec::new();
        for bar in 0..4000 {
            let t = self.tempo.time_of_bar(bar as f64);
            bars.push(t);
            if t >= end_s {
                break;
            }
        }
        let melody: Vec<theory::MelodyNote> = melody
            .map(|s| {
                s.notes
                    .iter()
                    .map(|n| theory::MelodyNote {
                        start_s: n.start_s,
                        end_s: n.end_s,
                        pitch: n.pitch,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let reading = Rc::new(theory::read(&theory::Input {
            chords: &self.chords,
            keys: &theory::Keys::new(song_key, &self.key_changes),
            sections: &self.sections,
            bars: &bars,
            melody: &melody,
            semitones: self.pitch_semitones,
        }));
        *self.reading.borrow_mut() = Some((fingerprint, reading.clone()));
        reading
    }

    /// What the tooltip of a chord says: its Roman numeral and the key it is counted in,
    /// what it is if it is not a chord of that key, and the named progressions it is part of.
    fn chord_tooltip(&self, index: usize, reading: &theory::Reading) -> Option<String> {
        let chord = self.chords.get(index)?;
        let read = reading.chords.get(index)?;
        let mut parts = Vec::new();
        if !read.numeral.is_empty()
            && let Some(key) = self.key_at(chord.start_s)
        {
            let mut text = format!("{} in {key}", read.numeral);
            if !read.note.is_empty() {
                text += &format!(", {}", read.note);
            }
            parts.push(text);
        }
        for p in reading.progressions_at(index) {
            parts.push(format!("Part of {}: {}", p.label, p.detail));
        }
        (!parts.is_empty()).then(|| parts.join(". "))
    }

    fn save_stem_view(&self, i: usize) {
        if let (Some(stem), Some(track)) = (self.stems.get(i), &self.track)
            && !stem.original
            && let Err(e) = self.backend.store.update_stem_view(
                track.id,
                &self.model,
                &stem.name,
                stem.view.key(),
                stem.show_lyrics,
            )
        {
            eprintln!("could not save the track view: {e:#}");
        }
    }

    fn set_stem_view(&mut self, i: usize, view: TrackView, cx: &mut Context<Self>) {
        if let Some(stem) = self.stems.get_mut(i) {
            stem.view = view;
        }
        self.save_stem_view(i);
        cx.notify();
    }

    /// Switches every track that has notes between notes and waveform: to notes unless all
    /// of them show notes already.
    fn toggle_all_notes(&mut self, cx: &mut Context<Self>) {
        let with_notes: Vec<usize> = (0..self.stems.len())
            .filter(|i| self.stems[*i].has_notes())
            .collect();
        let all = with_notes.iter().all(|i| self.stems[*i].view.notes);
        for i in with_notes {
            self.stems[i].view.notes = !all;
            self.save_stem_view(i);
        }
        cx.notify();
    }

    /// Shows or hides the lyrics under the vocal track.
    /// A song without lyrics gets a lane that offers to transcribe them instead.
    fn toggle_lyrics(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.stems.iter().position(|s| s.name == "vocals") {
            if self.lyrics.is_empty() {
                self.lyrics_prompt = !self.lyrics_prompt;
                // So that the words show as soon as there are some.
                self.stems[i].show_lyrics = true;
            } else {
                self.stems[i].show_lyrics = !self.stems[i].show_lyrics;
            }
            self.save_stem_view(i);
            cx.notify();
        }
    }

    /// Starts reading the lyrics from the vocal stem, in the language typed in the analysis
    /// dialog (none: the model decides).
    fn transcribe(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = &self.track {
            let language = self.language_input.read(cx).value().to_string();
            self.backend.transcribe(track.id, &track.title, &language);
        }
        cx.notify();
    }

    /// Where the lyrics stand, in a sentence, and whether that is a failure / still going on.
    #[profiling::function]
    fn lyrics_status(&self) -> (String, bool, bool) {
        let job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.jobs.find(&Backend::lyrics_key(t.id)));
        match &job {
            Some(j) if j.is_active() => (
                format!(
                    "{}{}",
                    if j.message.is_empty() {
                        "Transcribing…"
                    } else {
                        &j.message
                    },
                    j.fraction()
                        .map(|f| format!(" {:.0}%", f * 100.0))
                        .unwrap_or_default()
                ),
                false,
                true,
            ),
            Some(j) if j.status == JobStatus::Failed => (
                format!(
                    "Transcription failed: {}",
                    j.error.clone().unwrap_or_default()
                ),
                true,
                false,
            ),
            _ => (
                match &self.lyrics_info {
                    Some((language, _)) if self.lyrics.is_empty() => {
                        format!("No words found (language: {language})")
                    }
                    Some((language, _)) => {
                        format!("{} words · language: {language}", self.lyrics.len())
                    }
                    None => "Not transcribed yet".to_string(),
                },
                false,
                false,
            ),
        }
    }

    /// How many notes the tracks chosen in the export dialog have, and of how many tracks.
    fn midi_export_counts(&self) -> (usize, usize) {
        let chosen = self.stems.iter().enumerate().filter(|(i, s)| {
            self.export.tracks.get(*i).copied().unwrap_or(false) && !s.notes.is_empty()
        });
        chosen.fold((0, 0), |(notes, tracks), (_, s)| {
            (notes + s.notes.len(), tracks + 1)
        })
    }

    /// Asks where to save and writes the detected notes of the tracks chosen in the export
    /// dialog as MIDI: one file with a track per stem, or a file for each stem that has
    /// notes. Every file has the tempo map and is of the whole song.
    #[profiling::function]
    fn export_midi(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else {
            return;
        };
        // Only tracks with notes: an empty file helps nobody.
        let chosen: Vec<String> = self
            .stems
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                self.export.tracks.get(*i).copied().unwrap_or(false) && !s.notes.is_empty()
            })
            .map(|(_, s)| s.name.clone())
            .collect();
        let separate = self.export.separate;
        let song = stem_layout::folder_name(&track);
        // What goes into each file, and what it is called.
        let files: Vec<(Vec<String>, String)> = if separate {
            chosen
                .iter()
                .map(|name| {
                    let file = stem_layout::export_file_name(&song, name, "mid");
                    (vec![name.clone()], file)
                })
                .collect()
        } else {
            vec![(chosen, format!("{song}.mid"))]
        };
        let folder = track
            .path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        // For checking without a desktop: the headless session has no file dialogs.
        let preset = std::env::var_os("STEMSEP_EXPORT_TO").map(std::path::PathBuf::from);
        let asked = match (&preset, separate) {
            (Some(_), _) => None,
            (None, true) => Some(Err(cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Export here".into()),
            }))),
            (None, false) => Some(Ok(cx.prompt_for_new_path(&folder, Some(&files[0].1)))),
        };
        let store = self.backend.store.clone();
        let (map, duration_s) = (self.tempo.clone(), self.duration_s);
        cx.spawn(async move |this, cx| {
            // A folder (for separate files, and from the preset), or the one file.
            let (dir, file) = match asked {
                None => (preset, None),
                Some(Err(rx)) => match rx.await {
                    Ok(Ok(Some(paths))) => (paths.into_iter().next(), None),
                    _ => return,
                },
                Some(Ok(rx)) => match rx.await {
                    Ok(Ok(Some(path))) => (None, Some(with_extension(path, "mid"))),
                    _ => return,
                },
            };
            let result = store.notes(track.id).and_then(|notes| {
                let mut written = 0;
                for (stems, name) in &files {
                    let path = match (&dir, &file) {
                        // Never in place of a file that is there.
                        (Some(dir), _) => stem_layout::free_path(dir.join(name)),
                        // The save dialog has asked before replacing a file.
                        (None, Some(file)) => file.clone(),
                        (None, None) => continue,
                    };
                    let notes: Vec<_> = notes
                        .iter()
                        .filter(|n| stems.contains(&n.stem))
                        .cloned()
                        .collect();
                    stem_analysis::midi::write_midi(&path, &map, duration_s, &notes)?;
                    written += notes.len();
                }
                Ok(written)
            });
            let place = dir.or(file).unwrap_or_default();
            this.update(cx, |this, cx| {
                this.midi_status = Some(match result {
                    Ok(n) if files.len() == 1 => {
                        (format!("{n} notes saved to {}", place.display()), false)
                    }
                    Ok(n) => (
                        format!(
                            "{n} notes saved in {} files in {}",
                            files.len(),
                            place.display()
                        ),
                        false,
                    ),
                    Err(e) => (format!("Could not save the MIDI file: {e:#}"), true),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- audio export ---------------------------------------------------------------------

    /// Opens the dialog that exports tracks as audio files or their notes as a MIDI file,
    /// with the tracks that sound right now chosen.
    pub fn open_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        if self.stems.is_empty() {
            return;
        }
        self.export.tracks = (0..self.stems.len()).map(|i| self.is_audible(i)).collect();
        self.export.whole_song = false;
        self.export.recorded_speed = false;
        self.midi_status = None;
        let title = format!("Export tracks · {}", track.title);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let body = view
                .upgrade()
                .map(|v| v.read(cx).export_dialog_body(view.clone(), cx));
            dialog.title(title.clone()).w(px(560.0)).children(body)
        });
    }

    /// The bit rate an export to a lossy format is written at.
    fn export_kbps(&self) -> u32 {
        let kbps = self
            .export
            .kbps
            .unwrap_or_else(|| self.backend.settings.borrow().separation.stem_kbps);
        self.export_format().bit_rate(kbps)
    }

    fn export_format(&self) -> StemFormat {
        self.export.format.unwrap_or_else(|| {
            StemFormat::from_setting(&self.backend.settings.borrow().separation.stem_format)
        })
    }

    /// Whether the song view plays at another speed or pitch than the recording.
    fn speed_or_pitch_changed(&self) -> bool {
        self.speed_percent != 100 || self.pitch_semitones != 0
    }

    /// What the export dialog asks for, without the place to write to: the chosen tracks
    /// with their files and volumes, and what to call the result. An error says why
    /// nothing can be exported.
    fn planned_export(&self) -> Result<(Export, Vec<String>, Vec<String>), String> {
        let track = self.track.as_ref().ok_or("No song is open")?;
        let separation = self
            .backend
            .store
            .separation(track.id, Some(&self.model))
            .ok()
            .flatten();
        let (mut stems, mut chosen, mut left_out) = (Vec::new(), Vec::new(), Vec::new());
        for (i, stem) in self.stems.iter().enumerate() {
            if !self.export.tracks.get(i).copied().unwrap_or(false) {
                left_out.push(stem.name.clone());
                continue;
            }
            let path = if stem.original {
                track.path.clone()
            } else {
                separation
                    .iter()
                    .flat_map(|s| &s.stems)
                    .find(|s| s.name == stem.name)
                    .ok_or_else(|| format!("The file of the {} track is not known", stem.name))?
                    .path
                    .clone()
            };
            stems.push(ExportStem {
                name: stem.name.clone(),
                path,
                gain: if stem.gain_db <= MIN_GAIN_DB as f64 {
                    0.0
                } else {
                    10f64.powf(stem.gain_db / 20.0) as f32
                },
            });
            chosen.push(stem.name.clone());
        }
        if stems.is_empty() {
            return Err("Choose at least one track".to_string());
        }
        let stretch = self.speed_or_pitch_changed() && !self.export.recorded_speed;
        let export = Export {
            stems,
            range_s: self.selection.filter(|_| !self.export.whole_song),
            speed: if stretch {
                self.speed_percent as f64 / 100.0
            } else {
                1.0
            },
            pitch: if stretch {
                2f64.powf(self.pitch_semitones as f64 / 12.0)
            } else {
                1.0
            },
            format: self.export_format(),
            kbps: self.export_kbps(),
            // Filled in once the user has said where to.
            target: Target::Separate(Vec::new()),
        };
        Ok((export, chosen, left_out))
    }

    /// Asks where to save (a file for a mixdown, a folder for separate files) and queues
    /// the export.
    #[profiling::function]
    fn start_export(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else {
            return;
        };
        let (mut export, chosen, left_out) = match self.planned_export() {
            Ok(plan) => plan,
            Err(why) => {
                eprintln!("export: {why}");
                return;
            }
        };
        let song = stem_layout::folder_name(&track);
        let extension = export.format.id();
        let separate = self.export.separate;
        let names: Vec<String> = if separate {
            chosen
                .iter()
                .map(|name| stem_layout::export_file_name(&song, name, extension))
                .collect()
        } else {
            let (chosen, left_out): (Vec<&str>, Vec<&str>) = (
                chosen.iter().map(String::as_str).collect(),
                left_out.iter().map(String::as_str).collect(),
            );
            let label = stem_layout::mix_label(&chosen, &left_out);
            vec![stem_layout::export_file_name(&song, &label, extension)]
        };
        let folder = track
            .path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        // For checking without a desktop: the headless session has no file dialogs.
        let preset = std::env::var_os("STEMSEP_EXPORT_TO").map(std::path::PathBuf::from);
        let asked = match (&preset, separate) {
            (Some(_), _) => None,
            (None, true) => Some(Err(cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Export here".into()),
            }))),
            (None, false) => Some(Ok(cx.prompt_for_new_path(&folder, Some(&names[0])))),
        };
        cx.spawn(async move |this, cx| {
            // A folder for separate files (and from the preset), or the file of a mixdown.
            let (dir, file) = match asked {
                None => (preset, None),
                Some(Err(rx)) => match rx.await {
                    Ok(Ok(Some(paths))) => (paths.into_iter().next(), None),
                    _ => return,
                },
                Some(Ok(rx)) => match rx.await {
                    Ok(Ok(Some(path))) => (None, Some(path)),
                    _ => return,
                },
            };
            export.target = match (dir, file) {
                (Some(dir), _) => {
                    // Never in place of a file that is there.
                    let files = names
                        .iter()
                        .map(|name| stem_layout::free_path(dir.join(name)))
                        .collect::<Vec<_>>();
                    if separate {
                        Target::Separate(files)
                    } else {
                        Target::Mixdown(files.into_iter().next().unwrap_or_default())
                    }
                }
                // The save dialog has asked before replacing a file.
                (None, Some(path)) => Target::Mixdown(with_extension(path, extension)),
                (None, None) => return,
            };
            this.update(cx, |this, cx| {
                this.backend.export_tracks(track.id, &track.title, export);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the export of the open song is doing or did, whether that is an error, and the
    /// task if it is still going.
    fn export_status(&self) -> (String, bool, Option<u64>) {
        let job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.jobs.find(&Backend::export_key(t.id)));
        match job {
            Some(j) if j.is_active() => (
                format!(
                    "{}{}",
                    if j.status == JobStatus::Queued {
                        "Waiting to export…"
                    } else {
                        "Exporting…"
                    },
                    j.fraction()
                        .map(|f| format!(" {:.0}%", f * 100.0))
                        .unwrap_or_default()
                ),
                false,
                Some(j.id),
            ),
            Some(j) if j.status == JobStatus::Failed => (
                format!("The export failed: {}", j.error.unwrap_or_default()),
                true,
                None,
            ),
            Some(j) if j.status == JobStatus::Cancelled => {
                ("The export was cancelled".to_string(), false, None)
            }
            Some(j) if j.status == JobStatus::Done => (j.message, false, None),
            _ => (String::new(), false, None),
        }
    }

    #[profiling::function]
    fn export_dialog_body(&self, view: WeakEntity<Self>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (muted_fg, danger, hover) = (theme.muted_foreground, theme.danger, theme.list_hover);
        let (status, failed, running) = self.export_status();
        let busy = running.is_some();
        let plan = self.planned_export();
        let format = self.export_format();
        let separate = self.export.separate;
        let midi = self.export.midi;
        let chosen = self.export.tracks.iter().filter(|on| **on).count();

        // ---- which tracks ----
        let tracks =
            div()
                .v_flex()
                .gap_1()
                .child(div().text_sm().child("Tracks"))
                .child(div().h_flex().flex_wrap().gap_1().children(
                    self.stems.iter().enumerate().map(|(i, stem)| {
                        let view = view.clone();
                        Checkbox::new(("export-track", i))
                            .label(capitalize(&stem.name))
                            .checked(self.export.tracks.get(i).copied().unwrap_or(false))
                            .disabled(busy)
                            .px_2()
                            .py_1()
                            .when(!busy, |c| c.cursor_pointer().hover(move |s| s.bg(hover)))
                            .on_click(move |on: &bool, _, cx| {
                                view.update(cx, |this, cx| {
                                    if let Some(track) = this.export.tracks.get_mut(i) {
                                        *track = *on;
                                    }
                                    cx.notify();
                                })
                                .ok();
                            })
                    }),
                ))
                .child(div().text_xs().text_color(muted_fg).child(if midi {
                    "The notes of each chosen track become a track of the MIDI file. A track \
                     without notes (Original has none) adds nothing."
                } else {
                    "Chosen to begin with: the tracks that are heard. Each is exported at the \
                     volume it has in the song view. Original is the song as it was before it \
                     was separated."
                }));

        // ---- one file or several ----
        let modes = [
            (
                false,
                "One mixed file",
                "The chosen tracks mixed into one file.",
            ),
            (
                true,
                "A file per track",
                "Every chosen track in a file of its own, all of the same length. A file that \
                 exists is kept: the new one gets a number.",
            ),
        ];
        let midi_modes = [
            "One file with a track for each chosen track that has notes.",
            "Every chosen track that has notes in a file of its own, each with the tempo \
             map. A file that exists is kept: the new one gets a number.",
        ];
        let mode = div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(div().text_sm().mr_1().child("Export as"))
                    .children(modes.into_iter().enumerate().map(|(i, (value, label, _))| {
                        let view = view.clone();
                        let b = Button::new(("export-mode", i))
                            .small()
                            .label(if midi && !value { "One file" } else { label })
                            .disabled(busy);
                        (if value == separate {
                            filled(b.primary(), true, cx)
                        } else {
                            b
                        })
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.export.separate = value;
                                cx.notify();
                            })
                            .ok();
                        })
                    })),
            )
            .child(div().text_xs().text_color(muted_fg).child(if midi {
                midi_modes[separate as usize]
            } else {
                modes[separate as usize].2
            }));

        // ---- format ----
        let formats = div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(div().text_sm().mr_1().child("Format"))
                    .children(StemFormat::ALL.into_iter().enumerate().map(|(i, f)| {
                        let view = view.clone();
                        let b = Button::new(("export-format", i))
                            .small()
                            .label(f.label())
                            .disabled(busy);
                        (if f == format && !midi {
                            filled(b.primary(), true, cx)
                        } else {
                            b
                        })
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.export.format = Some(f);
                                this.export.midi = false;
                                cx.notify();
                            })
                            .ok();
                        })
                    }))
                    // Not audio: the detected notes.
                    .child({
                        let view = view.clone();
                        let b = Button::new("export-format-midi")
                            .small()
                            .label("MIDI")
                            .disabled(busy);
                        (if midi {
                            filled(b.primary(), true, cx)
                        } else {
                            b
                        })
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.export.midi = true;
                                cx.notify();
                            })
                            .ok();
                        })
                    }),
            )
            .when(!midi && format.is_lossy(), |d| {
                let kbps = self.export_kbps();
                d.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(div().text_sm().mr_1().child("Bit rate"))
                        .children(format.bit_rates().iter().copied().enumerate().map(
                            |(i, rate)| {
                                let view = view.clone();
                                let b = Button::new(("export-kbps", i))
                                    .small()
                                    .label(rate.to_string())
                                    .disabled(busy);
                                (if rate == kbps {
                                    filled(b.primary(), true, cx)
                                } else {
                                    b
                                })
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.export.kbps = Some(rate);
                                        cx.notify();
                                    })
                                    .ok();
                                })
                            },
                        ))
                        .child(div().text_xs().text_color(muted_fg).child("kbit/s")),
                )
            })
            .child(div().text_xs().text_color(muted_fg).child(if midi {
                "The detected notes with the tempo map, not audio. Always the whole song, at \
                 the recorded speed and pitch. Detected notes are estimates; drum hits are the ones \
                 drawn by hand."
                    .to_string()
            } else {
                format!("{} Stereo, 16 bit.", format.note(self.export_kbps()))
            }));

        // ---- what of the song: only asked when there is something to ask ----
        let option =
            |id: &'static str, label: String, checked: bool, set: fn(&mut ExportChoice, bool)| {
                let view = view.clone();
                Checkbox::new(id)
                    .label(label)
                    .checked(checked)
                    .disabled(busy)
                    .px_2()
                    .py_1()
                    .when(!busy, |c| c.cursor_pointer().hover(move |s| s.bg(hover)))
                    .on_click(move |on: &bool, _, cx| {
                        view.update(cx, |this, cx| {
                            set(&mut this.export, *on);
                            cx.notify();
                        })
                        .ok();
                    })
            };
        let range = self.selection.map(|(a, b)| {
            option(
                "export-selection",
                format!(
                    "Only the selection, {} – {}",
                    format_time(a),
                    format_time(b)
                ),
                !self.export.whole_song,
                |choice, on| choice.whole_song = !on,
            )
        });
        let speed = self.speed_or_pitch_changed().then(|| {
            option(
                "export-speed",
                format!(
                    "At the speed and pitch set here: {} % speed, pitch {} st",
                    self.speed_percent,
                    pitch_text(self.pitch_semitones)
                ),
                !self.export.recorded_speed,
                |choice, on| choice.recorded_speed = !on,
            )
        });
        let whole = (range.is_none() && speed.is_none()).then(|| {
            div().text_xs().text_color(muted_fg).child(
                "The whole song, as recorded. Select a part of the song, or change the speed \
                 or pitch, to export it that way.",
            )
        });

        // ---- go ----
        let (notes, with_notes) = self.midi_export_counts();
        let (hint, can_start) = match &plan {
            _ if midi && notes == 0 => (
                if self.stems.iter().any(|s| !s.notes.is_empty()) {
                    "None of the chosen tracks has notes".to_string()
                } else {
                    "No notes yet: analyse the song first".to_string()
                },
                false,
            ),
            _ if midi && separate => (
                format!("{notes} notes in {with_notes} files, into a folder you pick"),
                true,
            ),
            _ if midi => (
                format!(
                    "{notes} notes of {with_notes} {} in one file",
                    if with_notes == 1 { "track" } else { "tracks" }
                ),
                true,
            ),
            _ if busy => ("An export of this song is running".to_string(), false),
            Ok(_) if separate => (format!("{chosen} files, into a folder you pick"), true),
            Ok(_) => (
                format!(
                    "{chosen} {} in one file",
                    if chosen == 1 { "track" } else { "tracks" }
                ),
                true,
            ),
            Err(why) => (why.clone(), false),
        };
        let go = div()
            .h_flex()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(hint),
            )
            .children(running.map(|id| {
                let view = view.clone();
                Button::new("export-cancel")
                    .small()
                    .label("Cancel")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.backend.jobs.cancel(id);
                            cx.notify();
                        })
                        .ok();
                    })
            }))
            .child({
                let view = view.clone();
                Button::new("export-start")
                    .small()
                    .primary()
                    .label("Export…")
                    .tooltip(if separate {
                        "Asks for the folder to put the files in"
                    } else {
                        "Asks where to save the file"
                    })
                    .disabled(!can_start)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            if this.export.midi {
                                this.export_midi(cx)
                            } else {
                                this.start_export(cx)
                            }
                        })
                        .ok();
                    })
            });

        div()
            .v_flex()
            .gap_5()
            .child(tracks)
            .child(formats)
            .child(mode)
            // A MIDI file is always of the whole song.
            .when(!midi, |d| {
                d.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_sm().child("Part and speed"))
                        .children(range)
                        .children(speed)
                        .children(whole),
                )
            })
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(go)
                    // What the last export of this song did, under the button so that
                    // nothing above it moves.
                    .when(!midi && !status.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(if failed { danger } else { muted_fg })
                                .child(status),
                        )
                    })
                    .children(
                        self.midi_status
                            .as_ref()
                            .filter(|_| midi)
                            .map(|(text, failed)| {
                                div()
                                    .text_xs()
                                    .text_color(if *failed { danger } else { muted_fg })
                                    .child(text.clone())
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Starts the analysis of a song that has stems but was never analysed (and not tried in
    /// this session). An existing tempo map is kept.
    fn analyze_if_new(&mut self) {
        let Some(track) = &self.track else { return };
        let auto = self.backend.settings.borrow().analysis.auto;
        if auto && self.analysis.is_none() && self.backend.analysis_summary(track.id).is_none() {
            self.backend
                .analyze(track.id, &track.title, Overwrite::NONE);
        }
    }

    /// Called when the song folders were found changed from outside (see
    /// `Backend::songs_changed`). A song whose folder, or whose shown stems, were deleted is
    /// shown as what it is now; anything else that changed is read again.
    #[profiling::function]
    pub fn songs_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else {
            return;
        };
        let store = &self.backend.store;
        let models = store.separated_models(track.id).unwrap_or_default();
        let showing_stems = !matches!(self.state, LoadState::NoStems | LoadState::NoTrack);
        let stems_gone = showing_stems && !models.contains(&self.model);
        let stems_new = !showing_stems && !models.is_empty();
        if stems_gone || stems_new {
            // Jobs of the song that ended before it was reset say nothing about it now.
            self.shown_analysis = None;
            self.shown_lyrics_job = None;
            self.reload_on_done = false;
            self.selected_chord = None;
            self.open(track.id, None, window, cx);
            return;
        }
        self.separated_models = models;
        self.load_annotations();
        let known = |id: &i64| self.sections.iter().any(|s| s.id == *id);
        if self.selected_section.take_if(|id| !known(id)).is_some() {
            self.set_selection(None);
        }
        let known = |id: &i64| self.chords.iter().any(|c| c.id == *id);
        self.selected_chord.take_if(|id| !known(id));
        cx.notify();
    }

    /// Called when a background job finished: picks up a finished separation or analysis of the
    /// open song.
    #[profiling::function]
    pub fn jobs_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        // The analysis is several tasks; what each one found is shown as soon as it is done.
        if let Some((summary, editable)) = self.backend.analysis_progress(track.id) {
            let shown = (summary.batch, summary.finished, editable);
            let before = self.shown_analysis.replace(shown);
            if before != Some(shown) && summary.finished > 0 {
                // Only a step that may have replaced the tempo map, the chords or the
                // sections takes the selection away.
                if before.is_none_or(|b| (b.0, b.2) != (shown.0, shown.2)) && editable > 0 {
                    self.selected_event_bar = None;
                    self.selected_chord = None;
                    if self.selected_section.take().is_some() {
                        self.set_selection(None);
                    }
                }
                self.load_annotations();
            }
        }
        let Some(track) = &self.track else { return };
        if let Some(job) = self.backend.jobs.find(&Backend::lyrics_key(track.id))
            && job.status == JobStatus::Done
            && self.shown_lyrics_job != Some(job.id)
        {
            self.shown_lyrics_job = Some(job.id);
            self.load_annotations();
        }
        let Some(track) = &self.track else { return };
        let id = track.id;
        let status = self
            .backend
            .jobs
            .find(&Backend::separation_key(id))
            .map(|j| j.status);
        let waiting =
            self.reload_on_done || matches!(self.state, LoadState::NoStems | LoadState::Error(_));
        match status {
            Some(JobStatus::Done) if waiting => {
                self.reload_on_done = false;
                let has_stems = self
                    .backend
                    .store
                    .separation(id, Some(&self.model))
                    .ok()
                    .flatten()
                    .is_some();
                if has_stems {
                    self.open(id, Some(self.model.clone()), window, cx);
                }
            }
            Some(JobStatus::Failed | JobStatus::Cancelled) => self.reload_on_done = false,
            _ => {}
        }
        cx.notify();
    }

    fn start_separation(&mut self, cx: &mut Context<Self>) {
        if let Some(track) = &self.track {
            self.reload_on_done = true;
            self.backend.separate(track.id, &track.title, &self.model);
            cx.notify();
        }
    }

    /// "Split Stems" on a song without stems: separates it with the chosen model. The
    /// analysis follows if the settings say so, and the lyrics if they were asked for.
    fn split_stems(&mut self, cx: &mut Context<Self>) {
        self.start_separation(cx);
        if self.split_lyrics {
            // Waits for the separation: the lyrics are read from the vocal stem.
            self.transcribe(cx);
        }
    }

    /// What "Split Stems" will do, for a song without stems: the choices behind
    /// "Settings". Choosing here starts nothing.
    #[profiling::function]
    fn split_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (border, muted_fg, hover) = (theme.border, theme.muted_foreground, theme.list_hover);
        let (primary, active) = (theme.primary, theme.list_active);
        let models =
            CATALOG.iter().enumerate().map(|(i, m)| {
                let name = m.name;
                let chosen = self.model == name;
                let separated = self.separated_models.iter().any(|s| s == name);
                div()
                    .id(("split-model", i))
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .relative()
                    .when(i > 0, |d| d.border_t_1().border_color(border))
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(move |s| s.bg(hover))
                    .focus_visible(move |s| s.bg(hover))
                    .when(chosen, |d| {
                        d.bg(active).child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(2.0))
                                .bg(primary),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model = name.to_string();
                        cx.notify();
                    }))
                    .child(div().w(px(120.0)).flex_shrink_0().text_sm().child(
                        if m.focus.is_empty() {
                            format!("{} tracks", m.tracks)
                        } else {
                            format!("{} tracks · {}", m.tracks, m.focus)
                        },
                    ))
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
                            .text_xs()
                            .text_color(muted_fg)
                            .child(match (chosen, separated) {
                                (true, _) => "Chosen",
                                (false, true) => "Separated",
                                (false, false) => "",
                            }),
                    )
            });
        let analyse = self.backend.settings.borrow().analysis.auto;
        let format =
            StemFormat::from_setting(&self.backend.settings.borrow().separation.stem_format);
        let kbps = self.backend.settings.borrow().separation.stem_kbps;
        let note = |text: String| div().pl_2().text_xs().text_color(muted_fg).child(text);
        div()
            .v_flex()
            .gap_3()
            .child(div().text_sm().child("Model"))
            .child(
                div()
                    .v_flex()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .children(models),
            )
            .child(
                div()
                    .v_flex()
                    .child(
                        Checkbox::new("split-analyse")
                            .label("Analyse the song afterwards")
                            .checked(analyse)
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.backend.settings.borrow_mut().analysis.auto = *on;
                                this.backend.save_settings();
                                cx.notify();
                            })),
                    )
                    .child(note(
                        "Tempo and bars, key, chords, sections and the notes of each stem. The \
                         same setting as in Settings: it holds for every song."
                            .into(),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(
                                Checkbox::new("split-lyrics")
                                    .label("Transcribe the lyrics afterwards")
                                    .checked(self.split_lyrics)
                                    .px_2()
                                    .py_1()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                                        this.split_lyrics = *on;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xs().text_color(muted_fg).child("Language"))
                            .child(
                                div()
                                    .w(px(72.0))
                                    .child(Input::new(&self.language_input).small()),
                            ),
                    )
                    .child(note(
                        "Read from the vocal stem with Whisper; needs the lyrics model (about \
                         760 MB) and takes a minute or more. Language: a code such as en or de; \
                         empty lets the model decide."
                            .into(),
                    )),
            )
            .child(crate::wizard::stem_format_choice(
                format,
                kbps,
                crate::wizard::stems_per_song(&self.model, format, kbps),
                cx,
                |this, format| {
                    this.backend.settings.borrow_mut().separation.stem_format =
                        format.id().to_string();
                    this.backend.save_settings();
                },
                |this, kbps| {
                    this.backend.settings.borrow_mut().separation.stem_kbps = kbps;
                    this.backend.save_settings();
                },
            ))
            .child(note(
                "The format and the bit rate are used for every song separated from now on.".into(),
            ))
    }

    /// Separates the open song with `model`, switching the view to that model first.
    fn separate_with(&mut self, model: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.track.as_ref().map(|t| t.id) else {
            return;
        };
        if self.model != model {
            self.open(id, Some(model.to_string()), window, cx);
        }
        self.start_separation(cx);
    }

    /// "Delete" on a separation in the analysis dialog: armed by the first click, done by
    /// the second.
    fn delete_separation(
        &mut self,
        model: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.track.as_ref().map(|t| t.id) else {
            return;
        };
        if self.confirm_delete.as_deref() != Some(model) {
            self.confirm_delete = Some(model.to_string());
            cx.notify();
            return;
        }
        self.confirm_delete = None;
        if let Err(e) = self.backend.store.remove_separation(id, model) {
            eprintln!("could not delete the separation: {e:#}");
        }
        // Shows another separation of the song, or the song without stems.
        self.songs_changed(window, cx);
        cx.notify();
    }

    /// Opens the dialog that manages this song's separations. Everything that produces
    /// or replaces derived data for a song belongs here rather than in the transport bar.
    pub fn open_stems_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        self.confirm_delete = None;
        let title = format!("Analysis · {}", track.title);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let body = view
                .upgrade()
                .map(|v| v.read(cx).stems_dialog_body(view.clone(), cx));
            dialog.title(title.clone()).w(px(720.0)).children(body)
        });
    }

    #[profiling::function]
    fn stems_dialog_body(&self, view: WeakEntity<Self>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (border, muted_fg, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let hover = theme.list_hover;
        let (fg, primary, active) = (theme.foreground, theme.primary, theme.list_active);
        let job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.jobs.find(&Backend::separation_key(t.id)));
        let busy = job.as_ref().is_some_and(|j| j.is_active());

        let mut rows = div().v_flex().border_1().border_color(border).rounded_md();
        // The rows of the models with as many tracks as the one being added.
        let mut group = Vec::new();
        for (i, m) in CATALOG.iter().enumerate() {
            let name = m.name;
            let has_stems = self.separated_models.iter().any(|s| s == name);
            let current = self.model == name;
            // Nothing is being separated or read, so rows and buttons may act.
            let idle = !busy && self.loading.is_none();

            let (status, status_color) = match job.as_ref().filter(|_| current) {
                Some(j) if j.status == JobStatus::Queued => ("Queued".to_string(), muted_fg),
                Some(j) if j.status == JobStatus::Running => {
                    let pct = j.fraction().unwrap_or(0.0) * 100.0;
                    let eta = j
                        .eta
                        .map(|e| format!(" · {}", format_eta(e)))
                        .unwrap_or_default();
                    (format!("Separating… {pct:.0}%{eta}"), muted_fg)
                }
                Some(j) if j.status == JobStatus::Failed && !self.reload_on_done => {
                    ("Failed".to_string(), danger)
                }
                _ if current && has_stems => ("Showing".to_string(), fg),
                // With no button for it, the row says what a click on it does, unless
                // it does nothing just now.
                _ if has_stems && idle => ("Separated · click to show".to_string(), muted_fg),
                _ if has_stems => ("Separated".to_string(), muted_fg),
                _ if idle => ("Not separated · click to separate".to_string(), muted_fg),
                _ => ("Not separated".to_string(), muted_fg),
            };

            // Two clicks: the first arms the button, the second deletes.
            let delete = has_stems.then(|| {
                let view = view.clone();
                let armed = self.confirm_delete.as_deref() == Some(name);
                let b = Button::new(("stems-delete", i))
                    .small()
                    .label(if armed { "Really delete?" } else { "Delete" })
                    .tooltip(
                        "Delete the stems this model made of the song. What is known about \
                         the song stays, and it can be separated again.",
                    )
                    .disabled(busy || self.loading.is_some())
                    .on_click(move |_, window, cx| {
                        // Not a click on the row, which would show or separate.
                        cx.stop_propagation();
                        view.update(cx, |this, cx| this.delete_separation(name, window, cx))
                            .ok();
                    });
                if armed { b.danger() } else { b }
            });
            // Separating again replaces minutes of work, so it is a button of its own and
            // not what a click on the row does.
            let again = has_stems.then(|| {
                let view = view.clone();
                Button::new(("stems-separate", i))
                    .small()
                    .label("Separate again")
                    // Not while the stems are still being read: replacing files that are open
                    // fails on Windows and would cut the load short everywhere.
                    .disabled(busy || self.loading.is_some())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| this.separate_with(name, window, cx))
                            .ok();
                    })
            });

            // A table: the number of tracks, written once for the models that share it and
            // centred next to them, then what each of those is the choice for, then the
            // model itself. The line between two models with as many tracks stops short of
            // the first column.
            let new_group = i == 0 || CATALOG[i - 1].tracks != m.tracks;
            // A click anywhere on the row shows the stems the model made, or separates with
            // it when there are none; Tab reaches the row and Enter or Space click it. The
            // row of the model that is showing does nothing.
            let showing = current && has_stems;
            let row_acts = !showing && idle;
            let row_view = view.clone();
            group.push(
                div()
                    .id(("stems-row", i))
                    .h_flex()
                    .gap_3()
                    .pl_2()
                    .pr_3()
                    .py_2()
                    .when(!new_group, |d| d.border_t_1().border_color(border))
                    // The model that is showing: a filled row with a bar at its start, and
                    // "Showing" written as large as the model's name.
                    // The bar is an element of its own: as a border it would share its
                    // colour with the line above the row.
                    .relative()
                    .when(showing, |d| {
                        d.bg(active).child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(2.0))
                                .bg(primary),
                        )
                    })
                    .when(row_acts, |d| {
                        let act = std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                            row_view
                                .update(cx, |this, cx| {
                                    if has_stems {
                                        if let Some(id) = this.track.as_ref().map(|t| t.id) {
                                            this.open(id, Some(name.to_string()), window, cx);
                                        }
                                    } else {
                                        this.separate_with(name, window, cx);
                                    }
                                })
                                .ok();
                            if has_stems {
                                window.close_dialog(cx);
                            }
                        });
                        let on_enter = act.clone();
                        d.cursor_pointer()
                            .tab_index(0)
                            .hover(move |s| s.bg(hover))
                            .focus_visible(move |s| s.bg(hover))
                            // Enter is the dialog's key for closing it; on a row it is the
                            // row's instead. Space arrives as a click.
                            .on_action(move |_: &Confirm, window, cx| on_enter(window, cx))
                            .on_click(move |event, window, cx| {
                                let by_enter = matches!(
                                    event,
                                    ClickEvent::Keyboard(k) if k.button == KeyboardButton::Enter
                                );
                                if !by_enter {
                                    act(window, cx);
                                }
                            })
                    })
                    .child(div().w(px(56.0)).flex_shrink_0().text_sm().child(m.focus))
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
                            .text_color(status_color)
                            .map(|d| if showing { d.text_sm() } else { d.text_xs() })
                            .child(status),
                    )
                    .children(again)
                    .children(delete),
            );
            let last_of_group = CATALOG
                .get(i + 1)
                .is_none_or(|next| next.tracks != m.tracks);
            if last_of_group {
                let first_group = group.len() == i + 1;
                rows = rows.child(
                    div()
                        .flex()
                        .when(!first_group, |d| d.border_t_1().border_color(border))
                        .child(
                            div()
                                .w(px(84.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .px_3()
                                .text_sm()
                                .child(format!("{} tracks", m.tracks)),
                        )
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w_0()
                                .children(std::mem::take(&mut group)),
                        ),
                );
            }
        }

        // The same choice as in Settings, here because this is where a song is separated.
        // It is one setting for all songs, not one per song.
        let format =
            StemFormat::from_setting(&self.backend.settings.borrow().separation.stem_format);
        let stem_format = div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(div().text_sm().mr_1().child("Store stems as"))
                    .children(StemFormat::ALL.into_iter().enumerate().map(|(i, f)| {
                        let view = view.clone();
                        let b = Button::new(("stems-format", i)).small().label(f.label());
                        (if f == format {
                            filled(b.primary(), true, cx)
                        } else {
                            b
                        })
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.backend.settings.borrow_mut().separation.stem_format =
                                    f.id().to_string();
                                this.backend.save_settings();
                                cx.notify();
                            })
                            .ok();
                        })
                    })),
            )
            .when(format.is_lossy(), |d| {
                let kbps = format.bit_rate(self.backend.settings.borrow().separation.stem_kbps);
                d.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .child(div().text_sm().mr_1().child("Bit rate"))
                        .children(format.bit_rates().iter().copied().enumerate().map(
                            |(i, rate)| {
                                let view = view.clone();
                                let b = Button::new(("stems-kbps", i))
                                    .small()
                                    .label(rate.to_string());
                                (if rate == kbps {
                                    filled(b.primary(), true, cx)
                                } else {
                                    b
                                })
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.backend.settings.borrow_mut().separation.stem_kbps =
                                            rate;
                                        this.backend.save_settings();
                                        cx.notify();
                                    })
                                    .ok();
                                })
                            },
                        ))
                        .child(div().text_xs().text_color(muted_fg).child("kbit/s")),
                )
            })
            .child(div().text_xs().text_color(muted_fg).child(format!(
                "{} Used for every song separated from now on; stems that exist stay as they \
                 are until the song is separated again.",
                format.note(self.backend.settings.borrow().separation.stem_kbps)
            )));

        // ---- analysis ----
        let analysis_job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.analysis_summary(t.id));
        let analysing = analysis_job.as_ref().is_some_and(|j| j.is_active());
        let facts = self.analysis_facts();
        let (analysis_status, analysis_color) = match &analysis_job {
            Some(j) if analysing => (
                format!("Analysing… step {} of {}", j.finished + 1, j.total),
                muted_fg,
            ),
            Some(j) if j.status == JobStatus::Failed => (
                "A step of the last analysis failed (see the queue)".to_string(),
                danger,
            ),
            Some(j) if j.status == JobStatus::Cancelled => {
                ("The last analysis was cancelled".to_string(), muted_fg)
            }
            _ if self.analysis.is_some() => ("Analysed".to_string(), muted_fg),
            _ => ("Not analysed yet".to_string(), muted_fg),
        };
        let overwrite = self.overwrite;
        let has_stems = !self.separated_models.is_empty();
        let analysis = div()
            .v_flex()
            .gap_2()
            .child(div().text_sm().child("Analysis"))
            .child(div().text_xs().text_color(muted_fg).child(
                "Detects tempo and bars, key and key changes, chords, sections, loudness, the notes \
                 of each pitched stem, and checks the stems. The tempo and bars, sections \
                 and chords the song already has are kept as they are, with everything you \
                 changed by hand, unless you tick them below.",
            ))
            .when(!facts.is_empty(), |d| {
                d.child(div().h_flex().flex_wrap().gap_x_6().gap_y_1().px_3().py_2().rounded_md().border_1().border_color(border).children(
                    facts.into_iter().map(|(label, value)| {
                        div().v_flex().child(div().text_xs().text_color(muted_fg).child(label)).child(div().text_sm().child(value))
                    }),
                ))
            })
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child({
                        // One box per kind that can be edited by hand; all off by default.
                        type Flag = fn(&mut Overwrite) -> &mut bool;
                        let kinds: [(&str, &str, bool, Flag); 3] = [
                            (
                                "replace-tempo",
                                "Replace tempo and bars",
                                overwrite.tempo,
                                |o| &mut o.tempo,
                            ),
                            (
                                "replace-sections",
                                "Replace sections",
                                overwrite.sections,
                                |o| &mut o.sections,
                            ),
                            (
                                "replace-chords",
                                "Replace chords",
                                overwrite.chords,
                                |o| &mut o.chords,
                            ),
                        ];
                        div().v_flex().flex_1().min_w_0().children(kinds.map(
                            |(id, label, checked, flag)| {
                                let view = view.clone();
                                Checkbox::new(id)
                                    .label(label)
                                    .checked(checked)
                                    .disabled(analysing)
                                    .px_2()
                                    .py_1()
                                    .when(!analysing, |c| {
                                        c.cursor_pointer().hover(move |s| s.bg(hover))
                                    })
                                    .on_click(move |on: &bool, _, cx| {
                                        view.update(cx, |this, cx| {
                                            *flag(&mut this.overwrite) = *on;
                                            cx.notify();
                                        })
                                        .ok();
                                    })
                            },
                        ))
                    })
                    .child(div().text_xs().text_color(analysis_color).child(analysis_status))
                    .child({
                        let view = view.clone();
                        let b = Button::new("analyse")
                            .small()
                            .label(if self.analysis.is_some() { "Analyse again" } else { "Analyse" })
                            .disabled(analysing || !has_stems)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| {
                                    if let Some(track) = &this.track {
                                        this.backend.analyze(track.id, &track.title, this.overwrite);
                                        // Asked for once: the next run keeps everything again.
                                        this.overwrite = Overwrite::NONE;
                                    }
                                    cx.notify();
                                })
                                .ok();
                            });
                        if self.analysis.is_some() { b } else { b.primary() }
                    }),
            )
            .when(!has_stems, |d| d.child(div().text_xs().text_color(muted_fg).child("Separate the song first; the analysis works on its stems.")));

        // ---- harmony ----
        // Read from the chords and the key as they are now, edits by hand included.
        let reading = self.harmony_reading();
        let harmony_lines = reading.summary();
        let key_is_guess = self
            .analysis
            .as_ref()
            .is_some_and(|a| !a.key.is_empty() && a.key_confidence < 0.1)
            && self.key_changes.is_empty();
        let harmony = (!harmony_lines.is_empty()).then(|| {
            div()
                .v_flex()
                .gap_2()
                .child(div().text_sm().child("Harmony"))
                .child(div().text_xs().text_color(muted_fg).child(format!(
                    "What the chords say when they are counted from the key: a reading of what \
                     was detected, not a fact. A wrong chord or key gives a wrong answer here, \
                     and detected chords have no sevenths, which hides some of it; chords you \
                     correct or name more exactly are read as you wrote them.{}",
                    if key_is_guess {
                        " The key of this song is a guess, and so is all that is counted from it."
                    } else {
                        ""
                    }
                )))
                .child(
                    div()
                        .v_flex()
                        .gap_2()
                        .children(harmony_lines.into_iter().map(|(heading, lines)| {
                            div()
                                .v_flex()
                                .child(div().text_xs().text_color(muted_fg).child(heading))
                                .children(lines.into_iter().map(|line| div().text_sm().child(line)))
                        })),
                )
        });

        // ---- notes ----
        let mut note_counts: Vec<String> = Vec::new();
        for stem in &self.stems {
            if !stem.notes.is_empty() {
                note_counts.push(format!("{} {}", capitalize(&stem.name), stem.notes.len()));
            }
        }
        let has_notes = !note_counts.is_empty();
        let notes = div()
            .v_flex()
            .gap_2()
            .child(div().text_sm().child("Notes"))
            .child(div().text_xs().text_color(muted_fg).child(
                "Bass and vocals are followed with SwiftF0, the other pitched stems with Basic \
                 Pitch. Each track shows them with Notes, and Export saves them as a MIDI file, \
                 with the drum hits drawn by hand. They are estimates.",
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().text_sm().child(if has_notes {
                        note_counts.join("  ·  ")
                    } else {
                        "No notes yet: analyse the song.".to_string()
                    })),
            );

        // ---- lyrics ----
        let (lyrics_status, lyrics_failed, transcribing) = self.lyrics_status();
        let lyrics_color = if lyrics_failed { danger } else { muted_fg };
        let has_vocals = self.stems.iter().any(|s| s.name == "vocals");
        let lyrics = div()
            .v_flex()
            .gap_2()
            .child(div().text_sm().child("Lyrics"))
            .child(div().text_xs().text_color(muted_fg).child(
                "Words with their times, read from the vocal stem with Whisper. This needs the \
                 lyrics model (about 760 MB) and takes a minute or more. Expect \
                 wrong words, and times that are off by a few tenths of a second.",
            ))
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(lyrics_color)
                            .child(lyrics_status),
                    )
                    .child(div().text_xs().text_color(muted_fg).child("Language"))
                    .child(
                        div()
                            .w(px(72.0))
                            .child(Input::new(&self.language_input).small()),
                    )
                    .child({
                        let view = view.clone();
                        let b = Button::new("transcribe")
                            .small()
                            .label(if self.lyrics_info.is_some() {
                                "Transcribe again"
                            } else {
                                "Transcribe"
                            })
                            .tooltip(
                                "Language: a code such as en or de; empty lets the model decide",
                            )
                            .disabled(transcribing || !has_vocals)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| this.transcribe(cx)).ok();
                            });
                        if self.lyrics_info.is_some() {
                            b
                        } else {
                            b.primary()
                        }
                    }),
            )
            .when(!has_vocals, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("Lyrics are read from the vocal stem; this song has none loaded."),
                )
            });

        // ---- checks ----
        let checks = self.analysis.is_some().then(|| {
            div()
                .v_flex()
                .gap_2()
                .child(div().text_sm().child("Checks"))
                .child(if self.checks.is_empty() {
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No clipping, no silent stems and no sign of bleed found.")
                } else {
                    div().v_flex().gap_1().children(self.checks.iter().map(|c| {
                        div()
                            .h_flex()
                            .gap_3()
                            .text_sm()
                            .child(div().w(px(72.0)).text_color(muted_fg).child(
                                if c.stem.is_empty() {
                                    "Song".to_string()
                                } else {
                                    capitalize(&c.stem)
                                },
                            ))
                            .child(div().flex_1().min_w_0().child(c.message.clone()))
                    }))
                })
        });

        div()
            .v_flex()
            .gap_6()
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(div().flex_1().min_w_0().text_sm().child("Stems"))
                            .child({
                                let view = view.clone();
                                let folder = self.stems_folder();
                                Button::new("stems-folder")
                                    .small()
                                    .label("Stems folder")
                                    .tooltip(match &folder {
                                        Ok(dir) => tip(
                                            &format!("Open {} in the file manager", dir.display()),
                                            ActionId::ShowStemsFolder,
                                            cx,
                                        ),
                                        Err(why) => why.to_string(),
                                    })
                                    .disabled(folder.is_err())
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| this.show_stems_folder(cx)).ok();
                                    })
                            }),
                    )
                    .child(div().text_xs().text_color(muted_fg).child(
                        "Each model keeps its own stems, so you can switch between them. \
                         Separating again replaces that model's stems.",
                    ))
                    .child(rows)
                    .child(stem_format),
            )
            .child(analysis)
            .children(harmony)
            .child(notes)
            .child(lyrics)
            .children(checks)
            .into_any_element()
    }

    // ---- mixer ----------------------------------------------------------------------------

    /// Pushes the mixer state to the engine; `persist` saves that stem (or all with `usize::MAX`).
    /// Sets a stem's volume from outside the slider (typed value, reset) and saves it.
    #[profiling::function]
    fn set_gain(&mut self, i: usize, db: f64, window: &mut Window, cx: &mut Context<Self>) {
        let db = db.clamp(MIN_GAIN_DB as f64, MAX_GAIN_DB as f64);
        let Some(stem) = self.stems.get_mut(i) else {
            return;
        };
        stem.gain_db = db;
        stem.slider
            .update(cx, |slider, cx| slider.set_value(db as f32, window, cx));
        stem.gain_input
            .update(cx, |input, cx| input.set_value(gain_text(db), window, cx));
        self.apply_mix(Some(i));
        cx.notify();
    }

    #[profiling::function]
    fn apply_mix(&mut self, persist: Option<usize>) {
        let states: Vec<(f64, bool, bool)> = self
            .stems
            .iter()
            .map(|s| {
                (
                    if s.gain_db <= MIN_GAIN_DB as f64 {
                        f64::NEG_INFINITY
                    } else {
                        s.gain_db
                    },
                    s.muted,
                    s.soloed,
                )
            })
            .collect();
        for (i, g) in effective_gains(&states).into_iter().enumerate() {
            self.backend.transport.set_gain(i, g);
        }
        if let (Some(which), Some(track)) = (persist, &self.track) {
            let has_stems = self.has_stems();
            for (i, s) in self.stems.iter().enumerate() {
                if which != usize::MAX && which != i {
                    continue;
                }
                if s.original {
                    // Kept with the song, not with a separation; soloing it is not kept.
                    self.original_mix.gain_db = s.gain_db;
                    self.original_mix.set_muted(s.muted, has_stems);
                    if let Err(e) = self
                        .backend
                        .store
                        .save_original_mix(track.id, self.original_mix)
                    {
                        eprintln!("could not save the mix of the original: {e:#}");
                    }
                } else if let Err(e) = self.backend.store.update_stem_mix(
                    track.id,
                    &self.model,
                    &s.name,
                    s.gain_db,
                    s.muted,
                    s.soloed,
                ) {
                    eprintln!("could not save mixer state: {e:#}");
                }
            }
        }
    }

    fn is_audible(&self, i: usize) -> bool {
        let any_solo = self.stems.iter().any(|s| s.soloed);
        let s = &self.stems[i];
        // As in `effective_gains`: solo overrules mute.
        if any_solo { s.soloed } else { !s.muted }
    }

    // ---- timeline geometry ----------------------------------------------------------------

    fn lane_width(&self) -> f32 {
        f32::from(self.lane_bounds.get().size.width).max(1.0)
    }

    /// X relative to the left edge of the lanes for a window position.
    fn lane_x(&self, position: Point<Pixels>) -> f32 {
        f32::from(position.x - self.lane_bounds.get().origin.x)
    }

    fn time_at(&self, lane_x: f32) -> f64 {
        self.scroll_s + lane_x as f64 / self.pps
    }

    /// `t` moved to where things belong: the start or end of a section if one is within a
    /// few pixels, else the nearest grid line that is drawn at this zoom (so zooming in
    /// makes the steps finer), and never coarser than a bar. Holding Shift switches that
    /// off. `moving` is the marker that is being dragged: a section does not hold on to
    /// its own edges.
    fn snapped(&self, t: f64, modifiers: &Modifiers, moving: Option<Marker>) -> f64 {
        let t = if modifiers.shift {
            t
        } else {
            let edges = self
                .sections
                .iter()
                .filter(|s| moving != Some(Marker::Section(s.id)))
                .flat_map(|s| [s.start_s, s.end_s]);
            section_edge_near(edges, t, SECTION_MAGNET_PX / self.pps)
                .unwrap_or_else(|| self.tempo.snap(t, self.pps, MIN_GRID_PX))
        };
        t.clamp(0.0, self.duration_s.max(0.0))
    }

    fn min_pps(&self) -> f64 {
        (self.lane_width() as f64 / self.duration_s.max(1.0)) * 0.8
    }

    fn clamp_view(&mut self) {
        self.pps = self.pps.clamp(self.min_pps(), 4000.0);
        let visible = self.lane_width() as f64 / self.pps;
        let max_scroll = (self.duration_s - visible * 0.5).max(0.0);
        self.scroll_s = self.scroll_s.clamp(-visible * 0.05, max_scroll);
    }

    fn zoom_fit(&mut self) {
        let width = self.lane_width() as f64;
        self.pps = (width * 0.96) / self.duration_s.max(1.0);
        self.scroll_s = -(width * 0.02) / self.pps;
        self.clamp_view();
    }

    #[profiling::function]
    fn zoom_by(&mut self, factor: f64, anchor_x: f32) {
        let t = self.time_at(anchor_x);
        self.pps *= factor;
        self.pps = self.pps.clamp(self.min_pps(), 4000.0);
        self.scroll_s = t - anchor_x as f64 / self.pps;
        self.clamp_view();
    }

    // ---- transport ------------------------------------------------------------------------

    #[profiling::function]
    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if !self.playable() {
            return;
        }
        let t = &self.backend.transport;
        if t.is_playing() {
            t.pause()
        } else if self.backend.settings.borrow().audio.count_in {
            // Bars of clicks, in the tempo and time signature where playback starts.
            let start = match self.selection {
                Some((a, b)) if t.position_s() < a || t.position_s() >= b => a,
                _ => t.position_s(),
            };
            let bars = self.backend.settings.borrow().audio.bars_counted_in();
            let count = self.tempo.count_in(start, bars);
            // Counted in at the speed the song will play at.
            t.play_with_count_in(
                count.beats,
                count.beats_per_bar,
                count.beat_s * 100.0 / self.speed_percent as f64,
            );
        } else {
            t.play()
        }
        cx.notify();
    }

    fn apply_speed_and_pitch(&self) {
        self.backend.transport.set_speed_and_pitch(
            self.speed_percent as f64 / 100.0,
            self.pitch_semitones as f64,
        );
    }

    /// Playback speed in percent; the pitch stays.
    fn set_speed(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.set_speed_and_pitch(percent, self.pitch_semitones, cx);
    }

    /// Moves the song up or down by semitones; the speed stays.
    fn set_pitch(&mut self, semitones: i32, cx: &mut Context<Self>) {
        self.set_speed_and_pitch(self.speed_percent, semitones, cx);
    }

    /// Plays the open song at this speed and pitch from now on, and when it is opened
    /// again.
    #[profiling::function]
    fn set_speed_and_pitch(&mut self, percent: i32, semitones: i32, cx: &mut Context<Self>) {
        let before = (self.speed_percent, self.pitch_semitones);
        self.speed_percent = percent.clamp(*SPEED_RANGE.start(), *SPEED_RANGE.end());
        self.pitch_semitones = semitones.clamp(*PITCH_RANGE.start(), *PITCH_RANGE.end());
        self.apply_speed_and_pitch();
        if before != (self.speed_percent, self.pitch_semitones)
            && let Some(track) = &self.track
        {
            let practice = Practice {
                speed_percent: self.speed_percent,
                pitch_semitones: self.pitch_semitones,
            };
            if let Err(why) = self.backend.store.save_practice(track.id, practice) {
                eprintln!("could not remember speed and pitch: {why:#}");
            }
        }
        cx.notify();
    }

    fn click_volume_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(db) = parse_gain(text) {
            self.set_click_volume(db, cx);
        }
    }

    fn count_in_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(bars) = parse_whole(text, &["bars", "bar"]) {
            self.set_count_in_bars(bars, cx);
        }
    }

    fn speed_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(percent) = parse_whole(text, &["%", "percent"]) {
            self.set_speed(percent, cx);
        }
    }

    fn pitch_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(semitones) = parse_whole(text, &["semitones", "semitone", "st"]) {
            self.set_pitch(semitones, cx);
        }
    }

    fn time_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(t) = parse_time(text) {
            self.seek_to(t, cx);
        }
    }

    fn bar_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(position) = parse_bar_beat(text) {
            self.seek_to(self.tempo.time_of(position), cx);
        }
    }

    /// Moves the playhead to a typed place and brings it into view.
    #[profiling::function]
    fn seek_to(&mut self, t: f64, cx: &mut Context<Self>) {
        if !self.playable() {
            return;
        }
        let t = t.clamp(0.0, self.duration_s);
        self.backend.transport.seek(t);
        let visible = self.lane_width() as f64 / self.pps;
        if t < self.scroll_s || t > self.scroll_s + visible {
            self.scroll_s = t - visible / 2.0;
            self.clamp_view();
        }
        cx.notify();
    }

    /// Puts the current values into the fields for speed, pitch, the playhead and the
    /// metronome, except into one that is being typed in.
    #[profiling::function]
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_inputs(false, window, cx);
    }

    /// Escape in one of these fields: what was typed is dropped and the keyboard goes back
    /// to the song.
    fn escape_leaves_field(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" {
            // First the old values, so that leaving the field finds nothing new in it.
            self.fill_inputs(true, window, cx);
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// A click anywhere but in the field that is being typed in leaves it, as it would on a
    /// web page: buttons, lanes and empty space do not take the keyboard by themselves, so
    /// the field would keep it. Seen before what was clicked gets the click, which may be
    /// another field.
    fn click_leaves_field(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fields = [
            &self.speed_input,
            &self.pitch_input,
            &self.time_input,
            &self.bar_input,
            &self.click_volume_input,
            &self.count_in_input,
            &self.bpm_input,
            &self.signature_input,
            &self.section_input,
            &self.chord_input,
        ];
        let left = fields
            .into_iter()
            .chain(self.stems.iter().map(|s| &s.gain_input))
            .any(|field| {
                let state = field.read(cx);
                state.focus_handle(cx).is_focused(window)
                    && !state
                        .input_bounds()
                        .dilate(px(6.0))
                        .contains(&event.position)
            });
        if left {
            self.focus.focus(window, cx);
        }
    }

    /// `all`: also the field that is being typed in, whose text is dropped.
    #[profiling::function]
    fn fill_inputs(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let fields = [
            self.speed_input.clone(),
            self.pitch_input.clone(),
            self.time_input.clone(),
            self.bar_input.clone(),
            self.click_volume_input.clone(),
            self.count_in_input.clone(),
        ];
        let focused = fields
            .iter()
            .position(|f| f.read(cx).focus_handle(cx).is_focused(window));
        // A speed or pitch that was typed counts when its field is left, however that
        // happened (Tab, a click elsewhere). Taken here, before the field is filled anew.
        if let Some(i) = self.typing_in.filter(|i| !all && focused != Some(*i)) {
            let text = fields[i].read(cx).value().to_string();
            match i {
                0 => self.speed_typed(&text, cx),
                1 => self.pitch_typed(&text, cx),
                4 => self.click_volume_typed(&text, cx),
                5 => self.count_in_typed(&text, cx),
                _ => {}
            }
        }
        self.typing_in = focused.filter(|_| !all);
        let pos = self.backend.transport.position_s();
        let audio = self.backend.settings.borrow().audio.clone();
        // The playhead sits on whole samples, so a hair before the beat that was typed:
        // half a millisecond later is that beat, and what was typed reads back as typed.
        let musical = self.tempo.position_at(pos + 0.0005);
        let texts = [
            self.speed_percent.to_string(),
            pitch_text(self.pitch_semitones),
            format_time(pos),
            format!("{}.{}", musical.bar + 1, musical.beat.floor() as i64 + 1),
            gain_text(audio.click_db()),
            audio.bars_counted_in().to_string(),
        ];
        for (i, (input, text)) in fields.iter().zip(texts).enumerate() {
            if self.typing_in == Some(i) || input.read(cx).value() == text {
                continue;
            }
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// Metronome on or off (K). The choice is kept for all songs.
    fn toggle_click(&mut self, cx: &mut Context<Self>) {
        let on = {
            let mut settings = self.backend.settings.borrow_mut();
            settings.audio.metronome = !settings.audio.metronome;
            settings.audio.metronome
        };
        self.backend.save_settings();
        self.backend.transport.set_click(on);
        cx.notify();
    }

    /// Count-in before playback on or off (Shift+K). The choice is kept for all songs.
    fn toggle_count_in(&mut self, cx: &mut Context<Self>) {
        {
            let mut settings = self.backend.settings.borrow_mut();
            settings.audio.count_in = !settings.audio.count_in;
        }
        self.backend.save_settings();
        cx.notify();
    }

    /// The volume of the metronome in dB, 0 being the loudest. Kept for all songs, like
    /// whether it is on.
    #[profiling::function]
    fn set_click_volume(&mut self, db: f64, cx: &mut Context<Self>) {
        let range = settings::METRONOME_DB;
        // In tenths, as it is shown.
        let db = (db.clamp(*range.start(), *range.end()) * 10.0).round() / 10.0;
        let changed = {
            let mut settings = self.backend.settings.borrow_mut();
            let before = settings.audio.click_db();
            settings.audio.metronome_db = Some(db);
            before != db
        };
        if changed {
            self.backend.save_settings();
            self.backend.transport.set_click_gain_db(db);
        }
        cx.notify();
    }

    /// One step louder or quieter, to the next multiple of the step.
    fn step_click_volume(&mut self, steps: i32, cx: &mut Context<Self>) {
        let now = self.backend.settings.borrow().audio.click_db() / CLICK_VOLUME_STEP_DB;
        let next = if steps > 0 {
            (now + 1e-6).floor() + 1.0
        } else {
            (now - 1e-6).ceil() - 1.0
        };
        self.set_click_volume(next * CLICK_VOLUME_STEP_DB, cx);
    }

    /// How many bars are counted in. Kept for all songs, like whether they are.
    #[profiling::function]
    fn set_count_in_bars(&mut self, bars: i32, cx: &mut Context<Self>) {
        let range = settings::COUNT_IN_BARS;
        let bars = bars.clamp(*range.start() as i32, *range.end() as i32) as u32;
        let changed = {
            let mut settings = self.backend.settings.borrow_mut();
            std::mem::replace(&mut settings.audio.count_in_bars, bars) != bars
        };
        if changed {
            self.backend.save_settings();
        }
        cx.notify();
    }

    fn step_count_in_bars(&mut self, steps: i32, cx: &mut Context<Self>) {
        let now = self.backend.settings.borrow().audio.bars_counted_in() as i32;
        self.set_count_in_bars(now + steps, cx);
    }

    /// Tells the metronome where the beats are, whenever the tempo map or the song changed.
    fn sync_click_track(&mut self) {
        let now = (self.tempo.clone(), self.duration_s);
        if self.click_synced.as_ref() == Some(&now) {
            return;
        }
        let beats = self.tempo.beats(0.0, self.duration_s);
        self.backend.transport.set_click_track(&beats);
        self.click_synced = Some(now);
    }

    fn seek_by(&mut self, delta_s: f64, cx: &mut Context<Self>) {
        if !self.playable() {
            return;
        }
        let t = &self.backend.transport;
        t.seek((t.position_s() + delta_s).clamp(0.0, self.duration_s));
        cx.notify();
    }

    /// Moves the playhead to the next or previous bar line, grid line, section start or
    /// chord start, and brings it into view. Where there is none in that direction, the
    /// playhead stays.
    #[profiling::function]
    fn jump(&mut self, step: Step, forward: bool, cx: &mut Context<Self>) {
        if !self.playable() {
            return;
        }
        let transport = &self.backend.transport;
        let t = transport.position_s();
        // While the song plays it has moved on a little from the place it was sent to: a
        // press on "previous" soon after another goes one further back, not to the same.
        let passed = if transport.is_playing() { 0.3 } else { 1e-3 };
        let bars = |from: f64, to: f64| -> Vec<f64> {
            let first = self.tempo.bar_at(from).floor() as i64;
            let last = self.tempo.bar_at(to).ceil() as i64;
            (first..=last)
                .map(|bar| self.tempo.time_of_bar(bar as f64))
                .collect()
        };
        // A stretch around the playhead that holds the bar lines on both sides of it.
        let around = (self.tempo.time_of_bar(self.tempo.bar_at(t) + 2.0) - t).abs() + passed;
        let places: Vec<f64> = match step {
            Step::Bar => bars(t - around, t + around),
            Step::Grid => match self.tempo.grid_level(t, self.pps, MIN_GRID_PX) {
                // Zoomed out, lines are drawn every few bars only; as for snapping, a
                // step is never more than a bar.
                GridLevel::Bars(_) => bars(t - around, t + around),
                _ => self
                    .tempo
                    .grid_lines(t - around, t + around, self.pps, MIN_GRID_PX)
                    .iter()
                    .map(|line| line.time)
                    .collect(),
            },
            Step::Section => self.sections.iter().map(|s| s.start_s).collect(),
            Step::Chord => self.chords.iter().map(|c| c.start_s).collect(),
        };
        let Some(target) = neighbour(places.into_iter(), t, forward, passed) else {
            return;
        };
        let target = target.clamp(0.0, self.duration_s);
        transport.seek(target);
        // Into view, with some of the song on both sides, if it is not.
        let visible = self.lane_width() as f64 / self.pps;
        if target < self.scroll_s || target > self.scroll_s + visible {
            self.scroll_s = target - visible * if forward { 0.2 } else { 0.8 };
            self.clamp_view();
        }
        cx.notify();
    }

    /// Flips mute (or solo) of stem `i`; does nothing if the song has fewer stems.
    #[profiling::function]
    fn toggle_stem(&mut self, i: usize, solo: bool, cx: &mut Context<Self>) {
        let Some(stem) = self.stems.get_mut(i) else {
            return;
        };
        if solo {
            stem.soloed = !stem.soloed
        } else {
            stem.muted = !stem.muted
        }
        self.apply_mix(Some(i));
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn set_selection(&mut self, range: Option<(f64, f64)>) {
        self.selection = range.filter(|(a, b)| b - a > 0.02);
        self.backend.transport.set_loop(self.selection);
    }

    // ---- tempo / signature events -----------------------------------------------------------

    fn save_tempo(&self) {
        if let Some(track) = &self.track
            && let Err(e) = self.backend.store.save_tempo_map(track.id, &self.tempo)
        {
            eprintln!("could not save tempo map: {e:#}");
        }
    }

    fn deselect_markers(&mut self) {
        self.selected_event_bar = None;
        self.selected_section = None;
        self.selected_chord = None;
    }

    fn select_event(&mut self, bar: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.deselect_markers();
        self.selected_event_bar = Some(bar);
        let bpm = self.tempo.tempo_at_bar(bar as i64);
        let sig = self.tempo.signature_at_bar(bar as i64);
        let bpm_text = if bpm.fract() == 0.0 {
            format!("{bpm:.0}")
        } else {
            format!("{bpm:.2}")
        };
        self.bpm_input
            .update(cx, |input, cx| input.set_value(bpm_text, window, cx));
        self.signature_input.update(cx, |input, cx| {
            input.set_value(format!("{}/{}", sig.numerator, sig.denominator), window, cx)
        });
        cx.notify();
    }

    fn commit_event_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(bar) = self.selected_event_bar else {
            return;
        };
        let mut changed = false;
        if let Ok(bpm) = self
            .bpm_input
            .read(cx)
            .value()
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            && bpm > 0.0
            && (bpm - self.tempo.tempo_at_bar(bar as i64)).abs() > 1e-9
        {
            self.tempo.set_tempo(bar, bpm);
            changed = true;
        }
        let text = self.signature_input.read(cx).value();
        if let Some((n, d)) = text.trim().split_once('/')
            && let (Ok(n), Ok(d)) = (n.trim().parse::<u32>(), d.trim().parse::<u32>())
            && n > 0
            && d.is_power_of_two()
        {
            let cur = self.tempo.signature_at_bar(bar as i64);
            if (cur.numerator, cur.denominator) != (n, d) {
                self.tempo.set_signature(bar, n, d);
                changed = true;
            }
        }
        if changed {
            self.save_tempo();
            cx.notify();
        }
    }

    fn add_event_at(&mut self, t: f64, window: &mut Window, cx: &mut Context<Self>) {
        let bar = self.tempo.nearest_bar(t);
        if !self.tempo.event_bars().contains(&bar) {
            self.tempo
                .set_tempo(bar, self.tempo.tempo_at_bar(bar as i64));
            self.save_tempo();
        }
        self.select_event(bar, window, cx);
    }

    fn delete_selected_event(&mut self, cx: &mut Context<Self>) {
        // The marker at bar 1 cannot be removed.
        if let Some(bar) = self.selected_event_bar.filter(|bar| *bar > 0) {
            self.selected_event_bar = None;
            self.tempo.remove_events_at(bar);
            self.save_tempo();
            cx.notify();
        }
    }

    /// T: the selected marker, or else the one in effect at the playhead, ready for typing a
    /// time signature. With `add` (Shift+T), a new marker on the bar line nearest to the
    /// playhead.
    fn event_at_playhead(&mut self, add: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.track.is_none() {
            return;
        }
        let pos = self.backend.transport.position_s();
        if add {
            self.add_event_at(pos, window, cx);
        } else if self.selected_event_bar.is_none() {
            let at = self.tempo.bar_at(pos).floor().max(0.0) as u32;
            let bar = self
                .tempo
                .event_bars()
                .into_iter()
                .rev()
                .find(|bar| *bar <= at)
                .unwrap_or(0);
            self.select_event(bar, window, cx);
        }
        self.signature_input.focus_handle(cx).focus(window, cx);
    }

    /// Delete / Backspace: removes the selected marker, whichever lane it is in.
    fn delete_selected_marker(&mut self, cx: &mut Context<Self>) {
        if self.selected_event_bar.is_some() {
            self.delete_selected_event(cx);
        } else if self.selected_section.is_some() {
            self.delete_selected_section(cx);
        } else if self.selected_chord.is_some() {
            self.delete_selected_chord(cx);
        }
    }

    /// Alt+Left / Alt+Right: moves the selected marker, a section or chord by one beat and a
    /// tempo / time signature marker by one bar. With `resize` (and Shift) the end of the
    /// section or chord moves instead.
    fn nudge_selected(&mut self, direction: i64, resize: bool, cx: &mut Context<Self>) {
        if let Some(bar) = self.selected_event_bar {
            let to = bar as i64 + direction;
            if resize {
                return;
            }
            if bar == 0 {
                // The marker at bar 1 takes the grid with it: bar 1 starts a beat earlier or
                // later.
                let start = self.tempo.first_downbeat_s();
                self.tempo
                    .set_first_downbeat(self.tempo.step_beats(start, direction));
            } else if to >= 1 && self.tempo.move_events(bar, to as u32) {
                self.selected_event_bar = Some(to as u32);
            } else {
                return;
            }
            self.save_tempo();
            cx.notify();
            return;
        }
        let marker = match (self.selected_section, self.selected_chord) {
            (Some(id), _) => Marker::Section(id),
            (_, Some(id)) => Marker::Chord(id),
            _ => return,
        };
        let Some((start, end)) = self.marker_span(marker) else {
            return;
        };
        let (new_start, new_end) = if resize {
            let new_end = self.tempo.step_beats(end, direction).min(self.duration_s);
            (start, new_end)
        } else {
            let len = end - start;
            let new_start = self
                .tempo
                .step_beats(start, direction)
                .clamp(0.0, (self.duration_s - len).max(0.0));
            (new_start, new_start + len)
        };
        if new_end - new_start < MIN_MARKER_S || (new_start, new_end) == (start, end) {
            return;
        }
        self.set_marker_span(marker, new_start, new_end);
        self.save_marker(marker);
        if matches!(marker, Marker::Section(_)) {
            self.set_selection(Some((new_start, new_end)));
        }
        cx.notify();
    }

    // ---- sections and chords as blocks -------------------------------------------------------

    fn marker_span(&self, marker: Marker) -> Option<(f64, f64)> {
        match marker {
            Marker::Section(id) => self
                .sections
                .iter()
                .find(|s| s.id == id)
                .map(|s| (s.start_s, s.end_s)),
            Marker::Chord(id) => self
                .chords
                .iter()
                .find(|c| c.id == id)
                .map(|c| (c.start_s, c.end_s)),
        }
    }

    /// Moves a block on screen; [`Self::save_marker`] stores it.
    fn set_marker_span(&mut self, marker: Marker, start_s: f64, end_s: f64) {
        match marker {
            Marker::Section(id) => {
                if let Some(s) = self.sections.iter_mut().find(|s| s.id == id) {
                    (s.start_s, s.end_s) = (start_s, end_s);
                }
            }
            Marker::Chord(id) => {
                if let Some(c) = self.chords.iter_mut().find(|c| c.id == id) {
                    (c.start_s, c.end_s) = (start_s, end_s);
                }
            }
        }
    }

    /// Stores a section or chord after an edit.
    fn save_marker(&mut self, marker: Marker) {
        match marker {
            Marker::Section(id) => {
                if let Some(section) = self.sections.iter().find(|s| s.id == id)
                    && let Err(e) = self.backend.store.update_section(section)
                {
                    eprintln!("could not save section: {e:#}");
                }
                self.sections
                    .sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
            }
            Marker::Chord(id) => {
                if let Some(chord) = self.chords.iter().find(|c| c.id == id).cloned() {
                    self.put_chord(Some(id), chord.start_s, chord.end_s, &chord.label);
                }
            }
        }
    }

    // ---- chords ---------------------------------------------------------------------------

    /// Stores a chord of the user's and reads the chords again, since the chord cuts into
    /// whatever lay under it. Returns the chord's id.
    fn put_chord(&mut self, id: Option<i64>, start_s: f64, end_s: f64, label: &str) -> Option<i64> {
        let track_id = self.track.as_ref()?.id;
        let store = &self.backend.store;
        let id = match store.put_chord(track_id, id, start_s, end_s, label) {
            Ok(id) => Some(id),
            Err(e) => {
                eprintln!("could not save chord: {e:#}");
                None
            }
        };
        self.chords = store.chords(track_id).unwrap_or_default();
        id
    }

    fn select_chord(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chord) = self.chords.iter().find(|c| c.id == id) else {
            return;
        };
        // A chord without a name yet shows an empty field to type into.
        let text = if chord.label == UNNAMED_CHORD {
            String::new()
        } else {
            // As it is shown: the chord that sounds.
            self.sounding_chord(chord)
        };
        self.deselect_markers();
        self.selected_chord = Some(id);
        self.chord_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        cx.notify();
    }

    fn set_selected_chord_label(&mut self, label: &str, cx: &mut Context<Self>) {
        let Some(id) = self.selected_chord else {
            return;
        };
        let label: String = label.trim().chars().take(16).collect();
        if let Some(chord) = self.chords.iter().find(|c| c.id == id).cloned()
            && !label.is_empty()
            && chord.label != label
            // The field shows the chord that sounds: left as it was, nothing was renamed.
            && self.sounding_chord(&chord) != label
        {
            // What was typed is what sounds; stored is the chord of the recording.
            let label = self.recorded_chord(&label, chord.start_s);
            self.put_chord(Some(id), chord.start_s, chord.end_s, &label);
            cx.notify();
        }
    }

    fn commit_chord_label(&mut self, cx: &mut Context<Self>) {
        let label = self.chord_input.read(cx).value().to_string();
        self.set_selected_chord_label(&label, cx);
    }

    /// Adds a chord that starts on the beat at (or before) `t` and selects it for naming.
    /// Inside a chord, the new one takes the rest of it; on empty lane it lasts to the end of
    /// the bar or to the next chord. A chord that starts on that very beat is selected instead.
    fn add_chord_at(&mut self, t: f64, window: &mut Window, cx: &mut Context<Self>) {
        if self.track.is_none() {
            return;
        }
        let pos = self.tempo.position_at(t.clamp(0.0, self.duration_s));
        let start = self
            .tempo
            .time_of(Position {
                bar: pos.bar,
                beat: (pos.beat + 1e-6).floor(),
            })
            .max(0.0);
        let id = if let Some(c) = self
            .chords
            .iter()
            .find(|c| (c.start_s - start).abs() < 1e-3)
        {
            Some(c.id)
        } else {
            let inside = self
                .chords
                .iter()
                .find(|c| c.start_s < start && c.end_s > start + MIN_MARKER_S);
            let (end, label) = match inside {
                Some(c) => (c.end_s, c.label.clone()),
                None => {
                    let bar_end = self.tempo.time_of_bar((pos.bar + 1) as f64);
                    let next = self
                        .chords
                        .iter()
                        .map(|c| c.start_s)
                        .find(|s| *s > start + MIN_MARKER_S)
                        .unwrap_or(f64::INFINITY);
                    (
                        bar_end.min(next).min(self.duration_s),
                        UNNAMED_CHORD.to_string(),
                    )
                }
            };
            if end - start < MIN_MARKER_S {
                return;
            }
            let id = self.put_chord(None, start, end, &label);
            if let Some(id) = id {
                self.select_chord(id, window, cx);
                // The field starts empty: what is typed replaces the name.
                self.chord_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            id
        };
        if let Some(id) = id {
            if self.selected_chord != Some(id) {
                self.select_chord(id, window, cx);
            }
            self.chord_input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// C: the selected chord, or else the one at the playhead, ready for typing its name; a
    /// new one if there is none. With `add` (Shift+C), a new chord that starts at the playhead.
    fn chord_at_playhead(&mut self, add: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pos = self.backend.transport.position_s();
        let under = self.selected_chord.or_else(|| {
            self.chords
                .iter()
                .find(|c| c.start_s <= pos && pos < c.end_s)
                .map(|c| c.id)
        });
        match under {
            Some(id) if !add => {
                self.select_chord(id, window, cx);
                self.chord_input.focus_handle(cx).focus(window, cx);
            }
            _ => self.add_chord_at(pos, window, cx),
        }
    }

    fn delete_selected_chord(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_chord.take() {
            self.chords.retain(|c| c.id != id);
            if let Some(track) = &self.track
                && let Err(e) = self.backend.store.delete_chord(track.id, id)
            {
                eprintln!("could not delete chord: {e:#}");
            }
            cx.notify();
        }
    }

    #[profiling::function]
    fn on_chord_mouse_down(
        &mut self,
        id: i64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.focus.focus(window, cx);
        let x = self.lane_x(event.position);
        if event.click_count >= 2 {
            self.add_chord_at(self.time_at(x), window, cx);
            return;
        }
        let Some((start, end)) = self.marker_span(Marker::Chord(id)) else {
            return;
        };
        self.select_chord(id, window, cx);
        self.drag = Some(self.block_drag(Marker::Chord(id), start, end, x));
        cx.notify(); // the block shows that it is held
    }

    /// What the mouse is doing with the block of `marker` right now.
    fn grab_of(&self, marker: Marker) -> Grab {
        match self.drag {
            None => Grab::Free,
            Some(Drag::Edge {
                marker: held,
                start_edge,
                ..
            }) if held == marker => Grab::Edge { start: start_edge },
            Some(Drag::Move { marker: held, .. }) if held == marker => Grab::Body,
            Some(_) => Grab::Elsewhere,
        }
    }

    /// What pressing the mouse on a section or chord at lane position `x` starts: resizing at
    /// an edge, moving anywhere else.
    fn block_drag(&self, marker: Marker, start_s: f64, end_s: f64, x: f32) -> Drag {
        let xs = ((start_s - self.scroll_s) * self.pps) as f32;
        let xe = ((end_s - self.scroll_s) * self.pps) as f32;
        let grab = edge_grab_px(xe - xs).unwrap_or(-1.0);
        if (x - xs).abs() <= grab || (x - xe).abs() <= grab {
            Drag::Edge {
                marker,
                start_edge: (x - xs).abs() <= grab,
                grab_px: if (x - xs).abs() <= grab {
                    x - xs
                } else {
                    x - xe
                },
                anchor_x: x,
                moved: false,
            }
        } else {
            Drag::Move {
                marker,
                grab_s: self.time_at(x) - start_s,
                anchor_x: x,
                moved: false,
            }
        }
    }

    /// B: bar 1 starts at the playhead. Selects the marker at bar 1, which shows where that
    /// is and can be dragged or moved by beats from there.
    fn set_downbeat_at_playhead(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.playable() {
            return;
        }
        self.tempo
            .set_first_downbeat(self.backend.transport.position_s());
        self.save_tempo();
        self.select_event(0, window, cx);
    }

    // ---- sections -------------------------------------------------------------------------

    fn select_section(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(section) = self.sections.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        self.deselect_markers();
        self.selected_section = Some(id);
        self.set_selection(Some((section.start_s, section.end_s)));
        self.section_input.update(cx, |input, cx| {
            input.set_value(section.name.clone(), window, cx)
        });
        cx.notify();
    }

    fn commit_section_name(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_section else {
            return;
        };
        let name = self.section_input.read(cx).value().trim().to_string();
        if let Some(section) = self.sections.iter_mut().find(|s| s.id == id)
            && !name.is_empty()
            && section.name != name
        {
            section.name = name;
            if let Err(e) = self.backend.store.update_section(section) {
                eprintln!("could not save section: {e:#}");
            }
            cx.notify();
        }
    }

    fn create_section(
        &mut self,
        start: f64,
        end: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = &self.track else { return };
        let n = self.sections.len();
        let name = format!("Section {}", n + 1);
        match self
            .backend
            .store
            .insert_section(track.id, &name, start, end, n as u32)
        {
            Ok(section) => {
                let id = section.id;
                self.sections.push(section);
                self.sections
                    .sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
                self.select_section(id, window, cx);
            }
            Err(e) => eprintln!("could not create section: {e:#}"),
        }
    }

    /// S: the selected section, or else the one at the playhead, ready for typing its name.
    /// With `add` (Shift+S), or
    /// where there is none: a new section, made from the selected time range if there is one,
    /// otherwise starting on the bar line nearest to the playhead. That cuts a section it
    /// starts in short and takes the rest of it.
    fn section_at_playhead(&mut self, add: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.track.is_none() {
            return;
        }
        let known: Vec<i64> = self.sections.iter().map(|s| s.id).collect();
        let pos = self.backend.transport.position_s();
        let under = |t: f64| {
            self.sections
                .iter()
                .find(|s| s.start_s <= t && t < s.end_s)
                .map(|s| s.id)
        };
        if self.selected_section.is_some() && !add {
            // Its name is in the field already.
        } else if let Some(id) = under(pos).filter(|_| !add) {
            self.select_section(id, window, cx);
        } else if let Some((a, b)) = self.selection.filter(|_| self.selected_section.is_none()) {
            self.set_selection(None);
            self.create_section(a, b, window, cx);
        } else {
            let bar = self.tempo.nearest_bar(pos);
            let start = self
                .tempo
                .time_of_bar(bar as f64)
                .clamp(0.0, self.duration_s);
            let cut = self
                .sections
                .iter()
                .position(|s| s.start_s + MIN_MARKER_S < start && start + MIN_MARKER_S < s.end_s);
            let end = match cut {
                Some(i) => {
                    let end = self.sections[i].end_s;
                    self.sections[i].end_s = start;
                    self.save_marker(Marker::Section(self.sections[i].id));
                    end
                }
                None => self
                    .sections
                    .iter()
                    .map(|s| s.start_s)
                    .find(|s| *s > start + MIN_MARKER_S)
                    .unwrap_or(self.duration_s),
            };
            if end - start < MIN_MARKER_S {
                return;
            }
            self.create_section(start, end, window, cx);
        }
        // A new section has a name made up for it: the field starts empty, so that what is
        // typed replaces it.
        if self.selected_section.is_some_and(|id| !known.contains(&id)) {
            self.section_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.section_input.focus_handle(cx).focus(window, cx);
    }

    fn delete_selected_section(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_section.take() {
            self.sections.retain(|s| s.id != id);
            if let Some(track) = &self.track
                && let Err(e) = self.backend.store.delete_section(track.id, id)
            {
                eprintln!("could not delete section: {e:#}");
            }
            self.set_selection(None);
            cx.notify();
        }
    }

    // ---- mouse ----------------------------------------------------------------------------

    fn begin_range_drag(
        &mut self,
        event: &MouseDownEvent,
        new_section: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let x = self.lane_x(event.position);
        self.drag = Some(Drag::Range {
            anchor_x: x,
            anchor_s: self.snapped(self.time_at(x), &event.modifiers, None),
            moved: false,
            new_section,
        });
    }

    #[profiling::function]
    fn on_section_mouse_down(
        &mut self,
        id: i64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.focus.focus(window, cx);
        let Some(section) = self.sections.iter().find(|s| s.id == id) else {
            return;
        };
        let x = self.lane_x(event.position);
        let (start, end) = (section.start_s, section.end_s);
        let was_selected = self.selected_section == Some(id);
        self.select_section(id, window, cx);
        let drag = self.block_drag(Marker::Section(id), start, end, x);
        let on_body = matches!(drag, Drag::Move { .. });
        // A click on the section that is selected already takes the selection away again
        // (on release, since it may still become a drag) and leaves the playback alone.
        self.deselect_on_release = (was_selected && on_body).then_some(id);
        if on_body && !was_selected && self.backend.transport.is_playing() {
            // Choosing a section while the song plays jumps to it; grabbing an edge to resize
            // it does not.
            self.backend.transport.seek(start);
        }
        self.drag = Some(drag);
        cx.notify(); // the block shows that it is held
    }

    #[profiling::function]
    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(Drag::Pan { last_x }) = self.drag {
            if event.pressed_button != Some(MouseButton::Middle) {
                self.drag = None;
            } else {
                let x = f32::from(event.position.x);
                self.scroll_s -= (x - last_x) as f64 / self.pps;
                self.clamp_view();
                self.drag = Some(Drag::Pan { last_x: x });
            }
            cx.notify();
            return;
        }
        if self.drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            self.drag = None;
            cx.notify();
            return;
        }
        let x = self.lane_x(event.position);
        let raw = self.time_at(x);
        let Some(mut drag) = self.drag else { return };
        let started = |moved: bool, anchor_x: f32| moved || (x - anchor_x).abs() >= DRAG_START_PX;
        match &mut drag {
            Drag::Range {
                anchor_x,
                anchor_s,
                moved,
                ..
            } => {
                if !started(*moved, *anchor_x) {
                    return;
                }
                *moved = true;
                let t = self.snapped(raw, &event.modifiers, None);
                let (a, b) = (anchor_s.min(t), anchor_s.max(t));
                self.selected_section = None;
                self.selection = Some((a, b));
            }
            Drag::Edge {
                marker,
                start_edge,
                grab_px,
                anchor_x,
                moved,
            } => {
                if !started(*moved, *anchor_x) {
                    return;
                }
                if let Some((start, end)) = self.marker_span(*marker) {
                    // The edge keeps its distance to the pointer from when it was grabbed,
                    // so nothing jumps when the drag starts; from there it snaps.
                    let edge = raw - *grab_px as f64 / self.pps;
                    let t = self.snapped(edge, &event.modifiers, Some(*marker));
                    let span = if *start_edge {
                        (t.min(end - MIN_MARKER_S), end)
                    } else {
                        (start, t.max(start + MIN_MARKER_S))
                    };
                    *moved = true;
                    self.set_marker_span(*marker, span.0, span.1);
                    if matches!(marker, Marker::Section(_)) {
                        self.selection = Some(span);
                    }
                }
            }
            Drag::Move {
                marker,
                grab_s,
                anchor_x,
                moved,
            } => {
                if !started(*moved, *anchor_x) {
                    return;
                }
                if let Some((start, end)) = self.marker_span(*marker) {
                    let len = end - start;
                    // The start of the block snaps; its length stays.
                    let new_start = self
                        .snapped(raw - *grab_s, &event.modifiers, Some(*marker))
                        .min((self.duration_s - len).max(0.0));
                    *moved |= new_start != start;
                    self.set_marker_span(*marker, new_start, new_start + len);
                    if matches!(marker, Marker::Section(_)) {
                        self.selection = Some((new_start, new_start + len));
                    }
                }
            }
            Drag::Downbeat {
                origin_s,
                grab_s,
                anchor_x,
                moved,
            } => {
                if !started(*moved, *anchor_x) {
                    return;
                }
                // Snapping to the grid as it was moves bar 1 by whole beats (or bars, zoomed
                // out), which is what a grid that starts on the wrong beat needs; Shift
                // places it freely.
                let t = raw - *grab_s;
                let t = if event.modifiers.shift {
                    t
                } else {
                    let mut before = self.tempo.clone();
                    before.set_first_downbeat(*origin_s);
                    before.snap(t, self.pps, MIN_GRID_PX)
                };
                if t != self.tempo.first_downbeat_s() {
                    self.tempo.set_first_downbeat(t);
                    *moved = true;
                }
            }
            Drag::Event {
                bar,
                anchor_x,
                moved,
            } => {
                if !started(*moved, *anchor_x) {
                    return;
                }
                // The bar lines up to the pointer are those of the map without this marker,
                // wherever the marker is dropped.
                let mut without = self.tempo.clone();
                without.remove_events_at(*bar);
                let target = without.nearest_bar(raw);
                if target != *bar && self.tempo.move_events(*bar, target) {
                    *bar = target;
                    *moved = true;
                    self.selected_event_bar = Some(target);
                }
            }
            Drag::Pan { .. } => unreachable!("handled above"),
        }
        self.drag = Some(drag);
        cx.notify();
    }

    #[profiling::function]
    fn on_mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Range {
                moved: false,
                new_section,
                ..
            }) => {
                if new_section {
                    // Click on empty section lane: deselect.
                    self.selected_section = None;
                } else {
                    // Plain click: move the playhead to the grid line nearest to the pointer
                    // (with Shift, to the pointer itself), drop the selection.
                    let t = self.snapped(
                        self.time_at(self.lane_x(event.position)),
                        &event.modifiers,
                        None,
                    );
                    self.selected_section = None;
                    self.selected_chord = None;
                    self.set_selection(None);
                    self.backend.transport.seek(t);
                }
            }
            Some(Drag::Range {
                moved: true,
                new_section,
                ..
            }) => {
                let range = self.selection.filter(|(a, b)| b - a > 0.02);
                if new_section {
                    self.set_selection(None);
                    if let Some((a, b)) = range {
                        self.create_section(a, b, window, cx);
                    }
                } else {
                    self.set_selection(range);
                }
            }
            Some(Drag::Edge { marker, moved, .. } | Drag::Move { marker, moved, .. }) => {
                if moved {
                    self.save_marker(marker);
                }
                let deselect = self.deselect_on_release.take();
                match marker {
                    Marker::Section(id) if !moved && deselect == Some(id) => {
                        self.selected_section = None;
                        self.set_selection(None);
                    }
                    Marker::Section(_) => self.set_selection(self.marker_span(marker)),
                    // A click on a chord also puts the playhead there, as a click anywhere
                    // else in the lane does.
                    Marker::Chord(_) if !moved => {
                        let t = self.snapped(
                            self.time_at(self.lane_x(event.position)),
                            &event.modifiers,
                            None,
                        );
                        self.backend.transport.seek(t);
                    }
                    Marker::Chord(_) => {}
                }
            }
            Some(Drag::Event { moved, .. } | Drag::Downbeat { moved, .. }) => {
                if moved {
                    self.save_tempo();
                }
            }
            Some(Drag::Pan { .. }) | None => return,
        }
        cx.notify();
    }

    #[profiling::function]
    fn on_middle_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // A middle drag never takes over one that the left button started.
        if self.drag.is_none() {
            self.drag = Some(Drag::Pan {
                last_x: f32::from(event.position.x),
            });
            cx.notify();
        }
    }

    fn on_middle_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Some(Drag::Pan { .. })) {
            self.drag = None;
            cx.notify();
        }
    }

    #[profiling::function]
    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(24.0));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        // As in most audio editors: the wheel zooms around the pointer, Shift+wheel and a
        // sideways swipe of the touchpad move along the song. Some systems already turn
        // Shift+wheel into a sideways delta, others do not.
        if event.modifiers.shift {
            let d = if dx.abs() > dy.abs() { dx } else { dy };
            self.scroll_s -= d as f64 / self.pps;
            self.clamp_view();
        } else if dx.abs() > dy.abs() {
            self.scroll_s -= dx as f64 / self.pps;
            self.clamp_view();
        } else {
            let factor = (dy as f64 * 0.01).exp();
            self.zoom_by(factor, self.lane_x(event.position).max(0.0));
        }
        cx.notify();
    }

    // ---- rendering ------------------------------------------------------------------------

    #[profiling::function]
    fn lane_paint(&self, cx: &App) -> LanePaint {
        let theme = cx.theme();
        let visible = self.lane_width() as f64 / self.pps;
        let lines = self.tempo.grid_lines(
            self.scroll_s,
            self.scroll_s + visible,
            self.pps,
            MIN_GRID_PX,
        );
        LanePaint {
            lines: Rc::new(lines),
            scroll_s: self.scroll_s,
            pps: self.pps,
            selection: self.selection,
            playhead_s: self.backend.transport.position_s(),
            duration_s: self.duration_s,
            grid: theme.foreground,
            selection_color: theme.primary.opacity(0.18),
            playhead_color: theme.foreground,
            outside: theme.background.opacity(0.55),
        }
    }

    fn header_cell(&self, label: &'static str, height: f32, cx: &App) -> Div {
        let theme = cx.theme();
        div()
            .w(px(HEADER_W))
            .h(px(height))
            .flex_shrink_0()
            .h_flex()
            .px_3()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_r_1()
            .border_b_1()
            .border_color(theme.border)
            .child(label)
    }

    #[profiling::function]
    fn render_ruler(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted_fg, border) = (theme.muted_foreground, theme.border);
        let step = self.tempo.label_step(
            self.scroll_s.max(self.tempo.first_downbeat_s()),
            self.pps,
            MIN_LABEL_PX,
        );
        let labels: Vec<_> = paint
            .lines
            .iter()
            .filter(|l| l.kind == GridKind::Bar && l.bar >= 0 && l.bar % step == 0)
            .map(|l| {
                div()
                    .absolute()
                    .left(px(paint.x(l.time) + 4.0))
                    .top(px(2.0))
                    .text_xs()
                    .text_color(muted_fg)
                    .child((l.bar + 1).to_string())
            })
            .collect();
        let bounds_cell = self.lane_bounds.clone();
        let view = cx.entity_id();
        let p = paint.clone();
        div()
            .h_flex()
            .child(self.header_cell("Bars", RULER_H, cx))
            .child(
                div()
                    .id("ruler")
                    .relative()
                    .flex_1()
                    .h(px(RULER_H))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            this.begin_range_drag(e, false, w, cx)
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                // What was just laid out used the bounds of the frame
                                // before (bar lines, labels, what is in view): after a
                                // resize, lay it out again with the new ones.
                                if bounds_cell.replace(bounds) != bounds {
                                    // A notification is dropped while a frame is drawn.
                                    window.on_next_frame(move |_, cx| cx.notify(view));
                                }
                            },
                            move |bounds, _, window, _| p.paint(bounds, window, true, true),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(labels),
            )
    }

    #[profiling::function]
    fn render_tempo_lane(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, fg, secondary, primary, primary_fg) = (
            theme.border,
            theme.foreground,
            theme.secondary,
            theme.primary,
            theme.primary_foreground,
        );
        let width = self.lane_width();
        // Key changes sit on bar lines. One that falls on a tempo or signature marker is
        // named there; the others get a marker of their own, which cannot be edited.
        let keys: Vec<(u32, &KeyChange)> = self
            .key_changes
            .iter()
            .map(|k| (self.tempo.nearest_bar(k.start_s), k))
            .collect();
        let event_bars = self.tempo.event_bars();
        let key_markers: Vec<_> = keys
            .iter()
            .filter(|(bar, _)| !event_bars.contains(bar))
            .filter_map(|(bar, k)| {
                let x = paint.x(self.tempo.time_of_bar(*bar as f64));
                if x < -120.0 || x > width {
                    return None;
                }
                Some(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(3.0))
                        .h(px(TEMPO_H - 7.0))
                        .px_1p5()
                        .h_flex()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(fg)
                        .child(self.sounding_key(&k.key)),
                )
            })
            .collect();
        let markers: Vec<_> = event_bars
            .iter()
            .copied()
            .filter_map(|bar| {
                let x = paint.x(self.tempo.time_of_bar(bar as f64));
                if x < -120.0 || x > width {
                    return None;
                }
                let mut parts = Vec::new();
                if let Some(e) = self.tempo.tempos().iter().find(|e| e.bar == bar) {
                    parts.push(if e.bpm.fract() == 0.0 {
                        format!("{:.0}", e.bpm)
                    } else {
                        format!("{:.1}", e.bpm)
                    });
                }
                if let Some(e) = self.tempo.signatures().iter().find(|e| e.bar == bar) {
                    parts.push(format!("{}/{}", e.numerator, e.denominator));
                }
                if let Some((_, k)) = keys.iter().find(|(b, _)| *b == bar) {
                    parts.push(self.sounding_key(&k.key));
                }
                let selected = self.selected_event_bar == Some(bar);
                Some(
                    div()
                        .id(("tempo-event", bar as usize))
                        .absolute()
                        .left(px(x))
                        .top(px(3.0))
                        .h(px(TEMPO_H - 7.0))
                        .px_1p5()
                        .h_flex()
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .bg(if selected { primary } else { secondary })
                        .text_color(if selected { primary_fg } else { fg })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.focus.focus(window, cx);
                                this.select_event(bar, window, cx);
                                let x = this.lane_x(e.position);
                                this.drag = Some(if bar > 0 {
                                    Drag::Event {
                                        bar,
                                        anchor_x: x,
                                        moved: false,
                                    }
                                } else {
                                    // The marker at bar 1 is where bar 1 starts.
                                    let origin_s = this.tempo.first_downbeat_s();
                                    Drag::Downbeat {
                                        origin_s,
                                        grab_s: this.time_at(x) - origin_s,
                                        anchor_x: x,
                                        moved: false,
                                    }
                                });
                            }),
                        )
                        .child(parts.join("  ")),
                )
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            .child(self.header_cell(
                if self.key_changes.is_empty() {
                    "Tempo · Time signature"
                } else {
                    "Tempo · Signature · Key"
                },
                TEMPO_H,
                cx,
            ))
            .child(
                div()
                    .id("tempo-lane")
                    .relative()
                    .flex_1()
                    .h(px(TEMPO_H))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            this.focus.focus(window, cx);
                            if e.click_count >= 2 {
                                let t = this.time_at(this.lane_x(e.position));
                                this.add_event_at(t, window, cx);
                            } else if this.selected_event_bar.take().is_some() {
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| p.paint(bounds, window, false, false),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(key_markers)
                    .children(markers),
            )
    }

    #[profiling::function]
    fn render_sections_lane(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, fg) = (theme.border, theme.foreground);
        let width = self.lane_width();
        let blocks: Vec<_> = self
            .sections
            .iter()
            .filter_map(|s| {
                let x0 = paint.x(s.start_s).max(-4.0);
                let x1 = paint.x(s.end_s).min(width + 4.0);
                if x1 - x0 < 1.0 {
                    return None;
                }
                let id = s.id;
                let color = section_color(s.color);
                let selected = self.selected_section == Some(id);
                let grab = self.grab_of(Marker::Section(id));
                Some(
                    div()
                        .id(("section", id as usize))
                        .absolute()
                        .left(px(x0))
                        .top(px(3.0))
                        .w(px(x1 - x0))
                        .h(px(SECTION_H - 7.0))
                        .overflow_hidden()
                        .rounded_sm()
                        .border_l_2()
                        .border_color(color)
                        .bg(color.opacity(if selected { 0.6 } else { 0.3 }))
                        .text_xs()
                        .text_color(fg)
                        // The name starts after the resize handle.
                        .px(px(edge_grab_px(paint.x(s.end_s) - paint.x(s.start_s))
                            .map_or(6.0, |edge| ridge_inset_px(edge) + RIDGE_PX + 2.0)))
                        .h_flex()
                        // A drag moves it, or resizes it at its ends.
                        .cursor(if grab == Grab::Body {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                this.on_section_mouse_down(id, e, window, cx)
                            }),
                        )
                        .child(div().truncate().child(s.name.clone()))
                        .children(block_handles(
                            &format!("section-{id}"),
                            paint.x(s.start_s),
                            paint.x(s.end_s),
                            x0,
                            x1,
                            2.0,
                            fg.opacity(0.9),
                            grab,
                        )),
                )
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            .child(self.header_cell("Sections", SECTION_H, cx))
            .child(
                div()
                    .id("sections-lane")
                    .relative()
                    .flex_1()
                    .h(px(SECTION_H))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            this.begin_range_drag(e, true, w, cx)
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| p.paint(bounds, window, false, false),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(blocks),
            )
    }

    #[profiling::function]
    fn render_chords_lane(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, fg, muted_fg) = (theme.border, theme.foreground, theme.muted_foreground);
        let width = self.lane_width();
        let reading = self.harmony_reading();
        // A row under the chords for the progressions that are known by a name.
        let lane_h = if reading.progressions.is_empty() {
            CHORD_H
        } else {
            CHORD_H + PROGRESSION_H
        };
        let progressions: Vec<AnyElement> = reading
            .progressions
            .iter()
            .enumerate()
            .filter_map(|(n, p)| {
                let (x0, x1) = (paint.x(p.start_s), paint.x(p.end_s));
                if x1 < 0.0 || x0 > width || x1 - x0 < 4.0 {
                    return None;
                }
                // The name stays in view while its chords are.
                let left = x0.max(0.0);
                let label = match p.times {
                    1 => p.label.clone(),
                    times => format!("{} ×{times}", p.label),
                };
                let detail = format!("{}: {}", p.label, p.detail);
                Some(
                    div()
                        .id(("progression", n))
                        .absolute()
                        .left(px(left))
                        .top(px(CHORD_H - 3.0))
                        .w(px(x1 - left - 1.0))
                        .h(px(PROGRESSION_H - 2.0))
                        .overflow_hidden()
                        .border_t_1()
                        .border_r_1()
                        .when(x0 >= 0.0, |d| d.border_l_1())
                        .border_color(muted_fg.opacity(0.7))
                        .px_1()
                        .text_size(px(11.0))
                        .line_height(px(PROGRESSION_H - 4.0))
                        .text_color(muted_fg)
                        .whitespace_nowrap()
                        .child(label)
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(detail.clone())
                                .build(window, cx)
                        })
                        .into_any_element(),
                )
            })
            .collect();
        let blocks: Vec<AnyElement> = self
            .chords
            .iter()
            .enumerate()
            .filter_map(|(index, c)| {
                let (x0, x1) = (paint.x(c.start_s), paint.x(c.end_s));
                if x1 < 0.0 || x0 > width || x1 - x0 < 1.0 {
                    return None;
                }
                // Named as it sounds at the pitch the song is played at.
                let label = self.sounding_chord(c);
                // "No chord" and chords without a known root have no colour of their own.
                let color = chord_color(&label).unwrap_or(muted_fg);
                // Zoomed out, chords are too narrow to name: a quiet strip of colour instead of
                // a row of tiny boxes.
                if x1 - x0 < MIN_CHORD_LABEL_PX {
                    return Some(
                        div()
                            .absolute()
                            .left(px(x0))
                            .top(px(CHORD_H - 8.0))
                            .w(px(x1 - x0))
                            .h(px(4.0))
                            .bg(color.opacity(0.45))
                            .into_any_element(),
                    );
                }
                let id = c.id;
                let selected = self.selected_chord == Some(id);
                let grab = self.grab_of(Marker::Chord(id));
                let block = div()
                    .id(("chord", id as usize))
                    .absolute()
                    .left(px(x0))
                    .top(px(3.0))
                    .w(px(x1 - x0 - 1.0))
                    .h(px(CHORD_H - 7.0))
                    .overflow_hidden()
                    .rounded_sm()
                    .bg(color.opacity(if selected { 0.6 } else { 0.28 }))
                    .when(selected, |d| d.border_1().border_color(fg))
                    .text_xs()
                    .text_color(fg)
                    .h_flex()
                    .px_1()
                    .cursor(if grab == Grab::Body {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OpenHand
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                            this.on_chord_mouse_down(id, e, window, cx)
                        }),
                    );
                // The Roman numeral next to the name, where there is room for both.
                let numeral = reading
                    .chords
                    .get(index)
                    .map(|read| read.numeral.clone())
                    .filter(|numeral| !numeral.is_empty() && x1 - x0 >= MIN_NUMERAL_PX);
                let tooltip = self.chord_tooltip(index, &reading);
                Some(
                    block
                        .gap_1p5()
                        .child(label)
                        .children(
                            numeral.map(|numeral| div().text_color(fg.opacity(0.6)).child(numeral)),
                        )
                        .when_some(tooltip, |block, text| {
                            block.tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(text.clone())
                                    .build(window, cx)
                            })
                        })
                        .children(block_handles(
                            &format!("chord-{id}"),
                            paint.x(c.start_s),
                            paint.x(c.end_s),
                            x0,
                            x1 - 1.0,
                            0.0,
                            fg.opacity(0.9),
                            grab,
                        ))
                        .into_any_element(),
                )
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            // The detected key sits with the chords it explains. In a song that changes key,
            // this is the key at the playhead; a "?" marks a guess.
            .child(
                self.header_cell("Chords", lane_h, cx)
                    .id("chords-header")
                    .justify_between()
                    .gap_2()
                    .children(self.key_at(paint.playhead_s).map(|key| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(fg)
                            .child(format!("Key: {key}"))
                    }))
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(
                            "The detected key at the playhead; a question mark means it is a \
                             guess. With a pitch change, the key and the chords are named as \
                             they sound. The Roman numerals are counted from that key, and \
                             progressions known by a name are named under the chords; both \
                             are readings of the detected chords and key, not facts. More of \
                             what was detected is in Analysis",
                        )
                        .build(window, cx)
                    }),
            )
            .child(
                div()
                    .id("chords-lane")
                    .relative()
                    .flex_1()
                    .h(px(lane_h))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            if e.click_count >= 2 {
                                this.focus.focus(w, cx);
                                let t = this.time_at(this.lane_x(e.position));
                                this.add_chord_at(t, w, cx);
                            } else {
                                this.begin_range_drag(e, false, w, cx)
                            }
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| p.paint(bounds, window, false, false),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(blocks)
                    .children(progressions),
            )
    }

    /// What the analysis found about the open song, as label and value.
    #[profiling::function]
    fn analysis_facts(&self) -> Vec<(&'static str, String)> {
        let Some(a) = &self.analysis else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if !a.key.is_empty() {
            // A weak lead over the runner-up is shown as a guess.
            out.push((
                "Key",
                if a.key_confidence < 0.1 {
                    format!("{}?", a.key)
                } else {
                    a.key.clone()
                },
            ));
            if self.pitch_semitones != 0 {
                out.push(("Sounds in", self.sounding_key(&a.key)));
            }
        }
        if a.tuning_cents.abs() >= 10.0 {
            out.push(("Tuning", format!("{:+.0} cents", a.tuning_cents)));
        }
        if let Some(bpm) = a.bpm {
            out.push((
                "Detected tempo",
                if bpm.fract() == 0.0 {
                    format!("{bpm:.0} BPM")
                } else {
                    format!("{bpm:.1} BPM")
                },
            ));
        }
        if let Some(lufs) = a.loudness_lufs {
            out.push(("Loudness", format!("{lufs:.1} LUFS")));
            // A true peak, except in songs measured before the app measured those.
            let unit = if a.peak_is_true { "dBTP" } else { "dBFS" };
            out.push(("Peak", format!("{:.1} {unit}", a.peak_db)));
        }
        if !self.chords.is_empty() {
            out.push(("Chords", format!("{} changes", self.chords.len())));
        }
        if self.key_changes.len() > 1 {
            out.push(("Key changes", (self.key_changes.len() - 1).to_string()));
        }
        out
    }

    /// A nearly silent stem, folded up to one thin row.
    #[profiling::function]
    fn render_folded_track(&self, i: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg) = (theme.border, theme.muted_foreground);
        let stem = &self.stems[i];
        div()
            .h_flex()
            .h(px(FOLDED_H))
            .flex_shrink_0()
            .child(
                div()
                    .w(px(HEADER_W))
                    .h_full()
                    .flex_shrink_0()
                    .h_flex()
                    .gap_2()
                    .px_3()
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .size(px(10.0))
                            .rounded_full()
                            .bg(stem.color.opacity(0.4)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(format!("{} · nearly silent", capitalize(&stem.name))),
                    )
                    .child(
                        Button::new(("unfold", i))
                            .xsmall()
                            .label("Show")
                            .tooltip("Show this track in full")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(s) = this.stems.get_mut(i) {
                                    s.unfolded = true;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().h_full().border_b_1().border_color(border))
    }

    /// The sung words under the vocal track, each at its time.
    #[profiling::function]
    fn render_lyrics_lane(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, fg, primary) = (theme.border, theme.foreground, theme.primary);
        let width = self.lane_width();
        let playhead = paint.playhead_s;
        // Zoomed out, not every word fits: the first word of each line gets its place first,
        // the others fill what is left.
        let mut taken: Vec<(f32, f32)> = Vec::new();
        let mut shown: Vec<(f32, &Word)> = Vec::new();
        for first_pass in [true, false] {
            for w in self.lyrics.iter().filter(|w| w.line_start == first_pass) {
                let x = paint.x(w.start_s);
                let w_px = w.text.chars().count() as f32 * 6.5 + 6.0;
                if x + w_px < 0.0 || x > width {
                    continue;
                }
                if taken.iter().any(|(a, b)| x < *b && x + w_px > *a) {
                    continue;
                }
                taken.push((x, x + w_px));
                shown.push((x, w));
            }
        }
        let words: Vec<_> = shown
            .into_iter()
            .map(|(x, w)| {
                let current = playhead >= w.start_s && playhead < w.end_s;
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(3.0))
                    .h(px(LYRICS_H - 7.0))
                    .h_flex()
                    .text_xs()
                    // One colour for every word: where the transcription starts a new line
                    // is not something to see, it only decides which words stay when
                    // zoomed out.
                    .text_color(if current { primary } else { fg })
                    .child(w.text.clone())
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            .flex_shrink_0()
            .child(self.header_cell("Lyrics", LYRICS_H, cx))
            .child(
                div()
                    .id("lyrics-lane")
                    .relative()
                    .flex_1()
                    .h(px(LYRICS_H))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, w, cx| {
                            this.begin_range_drag(e, false, w, cx)
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| p.paint(bounds, window, false, false),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(words),
            )
    }

    /// The lyrics lane of a song without lyrics: says where they stand and offers to
    /// transcribe them, right where they will show.
    #[profiling::function]
    fn render_lyrics_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let (status, failed, transcribing) = self.lyrics_status();
        let installed = self.backend.lyrics_model_installed();
        let again = failed || self.lyrics_info.is_some();
        let hint = if transcribing {
            "The song stays playable meanwhile; the words show here when they are done."
        } else if installed {
            "Reads the words from the vocals with Whisper. Takes a minute or more; expect \
             some wrong words."
        } else {
            "About 760 MB. Reads the words from the vocals; expect some wrong ones."
        };
        div()
            .h_flex()
            .flex_shrink_0()
            .child(self.header_cell("Lyrics", LYRICS_PROMPT_H, cx))
            .child(
                div()
                    .id("lyrics-prompt")
                    .flex_1()
                    .min_w_0()
                    .h(px(LYRICS_PROMPT_H))
                    .h_flex()
                    .gap_3()
                    .px_3()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if failed { danger } else { muted_fg })
                            .child(status),
                    )
                    .children((!transcribing).then(|| {
                        Button::new("transcribe-here")
                            .xsmall()
                            .primary()
                            .label(match (again, installed) {
                                // Said first: it is what the click starts with.
                                (_, false) => "Download model and transcribe",
                                (true, true) => "Transcribe again",
                                (false, true) => "Transcribe",
                            })
                            .tooltip(
                                "The language is detected; to name it, or for the other \
                                 analysis options, open Analysis",
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.transcribe(cx)))
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(hint),
                    )
                    .child(
                        Button::new("lyrics-prompt-hide")
                            .xsmall()
                            .ghost()
                            .label("Hide")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lyrics_prompt = false;
                                cx.notify();
                            })),
                    ),
            )
    }

    /// In place of the lane of the original recording when that cannot be played: says
    /// why, in words.
    fn render_original_missing(&self, why: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg) = (theme.border, theme.muted_foreground);
        div()
            .h_flex()
            .h(px(FOLDED_H))
            .flex_shrink_0()
            .child(
                div()
                    .w(px(HEADER_W))
                    .h_full()
                    .flex_shrink_0()
                    .h_flex()
                    .px_3()
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Original · cannot be played"),
            )
            .child(
                div()
                    .id("original-missing")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .h_flex()
                    .px_3()
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .child(div().truncate().child(why.to_string()))
                    .tooltip({
                        let why = why.to_string();
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(why.clone())
                                .build(window, cx)
                        }
                    }),
            )
    }

    /// Mute and solo of track `i`.
    fn mix_buttons(&self, i: usize, cx: &mut Context<Self>) -> ButtonGroup {
        let stem = &self.stems[i];
        let (is_original, has_stems) = (stem.original, self.has_stems());
        ButtonGroup::new(("mix", i))
            .xsmall()
            .multiple(true)
            .child({
                let b = Button::new("mute")
                    .label("M")
                    .tooltip(tip(
                        if is_original && has_stems {
                            "Mute (the original is muted when a song is separated, so that \
                             it does not sound on top of its stems)"
                        } else {
                            "Mute"
                        },
                        ActionId::MuteStem(i as u8),
                        cx,
                    ))
                    .selected(stem.muted);
                if stem.muted {
                    filled(b.warning(), true, cx)
                } else {
                    b
                }
            })
            .child({
                let b = Button::new("solo")
                    .label("S")
                    .tooltip(tip("Solo", ActionId::SoloStem(i as u8), cx))
                    .selected(stem.soloed);
                if stem.soloed {
                    filled(b.primary(), false, cx)
                } else {
                    b
                }
            })
            .on_click(cx.listener(move |this, on: &Vec<usize>, _, cx| {
                if let Some(s) = this.stems.get_mut(i) {
                    s.muted = on.contains(&0);
                    s.soloed = on.contains(&1);
                }
                this.apply_mix(Some(i));
                cx.notify();
            }))
    }

    /// The volume of track `i`: a slider and the decibels typed in.
    fn gain_row(&self, i: usize, cx: &mut Context<Self>) -> Div {
        let stem = &self.stems[i];
        let muted_fg = cx.theme().muted_foreground;
        div()
            .h_flex()
            .gap_2()
            .child(
                div()
                    .id(("gain-slider", i))
                    .flex_1()
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new("Double-click to reset to 0 dB")
                            .build(window, cx)
                    })
                    // Seen before the slider gets the click, so a double-click never drags.
                    .capture_any_mouse_down(cx.listener(
                        move |this, e: &MouseDownEvent, window, cx| {
                            if e.button == MouseButton::Left && e.click_count == 2 {
                                this.set_gain(i, 0.0, window, cx);
                                cx.stop_propagation();
                            }
                        },
                    ))
                    .child(Slider::new(&stem.slider)),
            )
            .child(
                div()
                    .w(px(58.0))
                    .child(Input::new(&stem.gain_input).small()),
            )
            .child(div().text_xs().text_color(muted_fg).child("dB"))
    }

    #[profiling::function]
    fn render_track(
        &self,
        i: usize,
        paint: &LanePaint,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, bg, warning) = (
            theme.border,
            theme.muted_foreground,
            theme.background,
            theme.warning,
        );
        let stem = &self.stems[i];
        let is_original = stem.original;
        let has_stems = self.has_stems();
        let audible = self.is_audible(i);
        let color = if audible {
            stem.color
        } else {
            stem.color.opacity(0.3)
        };
        let peaks = stem.peaks.clone();
        // Peaks count frames at the rate of the stem file, which need not be the engine's.
        let rate = peaks.sample_rate.max(1) as f64;
        // While loading: where this stem's audio ends so far, in seconds.
        let loaded_s = self
            .loading
            .as_ref()
            .filter(|l| i < l.stem_count())
            .map(|l| l.loaded_frames(i) as f64 / l.song.sample_rate as f64);
        let active = stem.active.clone();
        let p = paint.clone();

        let is_drums = stem.is_drums();
        let is_vocals = stem.name == "vocals";
        let has_notes = stem.has_notes();
        let view = stem.view;
        let view_notes = view.notes && has_notes;
        let spectrum = view.spectrum.then(|| stem.spectrum.clone());
        // Over the spectrum, whose colours run from black through purple and red to yellow,
        // notes are cyan with a dark outline, a colour it never has; over the waveform they
        // are the track's colour.
        let (note_color, note_outline) = if view.spectrum {
            (
                hsla(188.0 / 360.0, 0.9, 0.68, 1.0),
                Some(hsla(0.0, 0.0, 0.0, 0.85)),
            )
        } else {
            (color, None)
        };
        let note_paint = move |bounds: Bounds<Pixels>, opacity: f32| {
            let q = fill(bounds, note_color.opacity(opacity));
            match note_outline {
                Some(outline) => q.border_widths(px(1.0)).border_color(outline),
                None => q,
            }
        };
        let has_lyrics = !self.lyrics.is_empty();

        // What the checks found, named in a word; the full text is in the tooltip.
        let findings: Vec<&Check> = stem
            .findings
            .iter()
            .filter(|c| c.kind != "silent")
            .collect();
        let finding_mark = (!findings.is_empty()).then(|| {
            let word = match findings[0].kind.as_str() {
                "clipping" => "Clipped",
                "bleed" => "Bleed?",
                _ => "Check",
            };
            let text = findings
                .iter()
                .map(|c| c.message.clone())
                .collect::<Vec<_>>()
                .join("\n");
            div()
                .id(("finding", i))
                .flex_shrink_0()
                .text_xs()
                .text_color(warning)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                })
                .child(word)
        });

        let mix_group = self.mix_buttons(i, cx);

        // What the lane shows: the notes or not, over the waveform or the spectrum.
        let notes_button = {
            let (label, tooltip) = if is_drums {
                (
                    "Hits",
                    "Show the drum hits, a row per piece of the kit (N switches all tracks)",
                )
            } else if has_notes {
                (
                    "Notes",
                    "Show the detected notes, over the waveform or the spectrum (N switches \
                     all tracks)",
                )
            } else {
                (
                    "Notes",
                    "No notes detected yet: analyse the song in Analysis",
                )
            };
            let b = Button::new(("notes", i));
            let b = if view_notes {
                filled(b.primary(), true, cx)
            } else {
                b
            };
            b.xsmall()
                .label(label)
                .tooltip(tooltip)
                .disabled(!has_notes)
                .selected(view_notes)
                .toggled(view_notes)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let view = this.stems.get(i).map(|s| s.view);
                    if let Some(view) = view {
                        this.set_stem_view(
                            i,
                            TrackView {
                                notes: !view.notes,
                                ..view
                            },
                            cx,
                        );
                    }
                }))
        };
        let backdrops = [
            ("Wave", "Show the waveform", false),
            (
                "Spectrum",
                "Show which frequencies sound when: low at the bottom, high at the top, a \
                 semitone as high as a row of notes; loud is bright",
                true,
            ),
        ];
        let view_group = ButtonGroup::new(("view", i))
            .xsmall()
            .children(
                backdrops
                    .iter()
                    .enumerate()
                    .map(|(k, (label, tooltip, on_spectrum))| {
                        let on = *on_spectrum == view.spectrum;
                        let b = Button::new(*label)
                            .label(*label)
                            .tooltip(*tooltip)
                            .selected(on);
                        if on {
                            filled(b.primary(), k == 0, cx)
                        } else {
                            b
                        }
                    }),
            )
            .on_click(cx.listener(move |this, clicked: &Vec<usize>, _, cx| {
                let view = this.stems.get(i).map(|s| s.view);
                if let (Some(view), Some(k)) = (view, clicked.first()) {
                    this.set_stem_view(
                        i,
                        TrackView {
                            spectrum: *k == 1,
                            ..view
                        },
                        cx,
                    );
                }
            }));
        let edit_button = is_drums.then(|| {
            Button::new(("edit-drums", i))
                .xsmall()
                .label("Edit")
                .tooltip(tip(
                    "Draw the hits, and change the pieces of the kit and their MIDI notes",
                    ActionId::EditDrums,
                    cx,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_drum_editor(i, window, cx);
                    cx.notify();
                }))
        });

        let lyrics_shown = if has_lyrics {
            stem.show_lyrics
        } else {
            self.lyrics_prompt
        };
        let lyrics_button = is_vocals.then(|| {
            let b = Button::new(("lyrics", i));
            let b = if lyrics_shown {
                filled(b.primary(), true, cx)
            } else {
                b
            };
            b.xsmall()
                .label("Lyrics")
                .tooltip(tip(
                    if has_lyrics {
                        "Show or hide the lyrics under this track"
                    } else {
                        "No lyrics yet: shows how to get them, under this track"
                    },
                    ActionId::ToggleLyrics,
                    cx,
                ))
                .selected(lyrics_shown)
                .toggled(lyrics_shown)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_lyrics(cx)))
        });
        let fold_button = stem.silent().then(|| {
            Button::new(("fold", i))
                .xsmall()
                .label("Fold")
                .tooltip("This stem is nearly silent: fold it up again")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(s) = this.stems.get_mut(i) {
                        s.unfolded = false;
                    }
                    cx.notify();
                }))
        });

        let header = div()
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
                    .children(finding_mark)
                    .children(edit_button)
                    .children(lyrics_button)
                    .child(mix_group),
            )
            .child(self.gain_row(i, cx))
            .child(if is_original {
                // No notes, lyrics or checks here: those are made from the stems.
                div()
                    .truncate()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(if !has_stems {
                        "Not separated yet"
                    } else if stem.muted {
                        "Before separation · muted"
                    } else {
                        "Before separation"
                    })
            } else {
                div()
                    .h_flex()
                    .gap_1()
                    .child(notes_button)
                    .child(view_group)
                    .child(div().flex_1())
                    .children(fold_button)
            });

        // Pitch range of the piano roll: the stem's own notes with a little room, at least
        // an octave.
        let notes = stem.notes.clone();
        // A few stray notes far from the rest would squeeze the others into a strip: the range
        // covers the middle 96 % and the strays are drawn at its edge.
        let mut pitches: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        pitches.sort_unstable();
        let (mut low, mut high) = match pitches.len() {
            0 => (48, 60),
            n => (pitches[n / 50], pitches[n - 1 - n / 50]),
        };
        while high - low < 12 {
            low = low.saturating_sub(1);
            high = (high + 1).min(127);
        }
        let (low, high) = (low.saturating_sub(1), (high + 1).min(127));
        let rows = (high - low + 1) as f32;
        // Where a pitch sits in the lane, as a share of its height (centre of its row).
        let pitch_y =
            move |pitch: u8| (high.saturating_sub(pitch.clamp(low, high)) as f32 + 0.5) / rows;
        // A row per piece of the kit, in the kit's order.
        let kit = stem.kit.clone();
        let drum_row_count = kit.len().max(1) as f32;
        let drum_row = {
            let kit = kit.clone();
            move |pitch: u8| kit.iter().position(|k| k.pitch == pitch).map(|r| r as f32)
        };

        // Names: every note that is wide enough, the pieces of the kit once at the left.
        let width = self.lane_width();
        let mut labels: Vec<Div> = Vec::new();
        if view_notes && is_drums {
            for (row, piece) in kit.iter().enumerate() {
                labels.push(
                    div()
                        .absolute()
                        .left(px(4.0))
                        .top(relative(row as f32 / drum_row_count))
                        .text_size(px(10.0))
                        .line_height(px(11.0))
                        .text_color(muted_fg)
                        .when(view.spectrum, |d| {
                            d.px(px(2.0)).rounded_sm().bg(hsla(0.0, 0.0, 0.0, 0.6))
                        })
                        .child(piece.name.clone()),
                );
            }
        } else if view_notes {
            // The lane's height is not known here; rows are told apart as in a lane of
            // middling height.
            let row_px = 130.0 / rows;
            let mut placed: Vec<(f32, f32, f32)> = Vec::new();
            for n in notes.iter() {
                let (x0, x1) = (paint.x(n.start_s), paint.x(n.end_s));
                if x1 < 0.0 || x0 > width || x1 - x0 < MIN_NOTE_LABEL_PX {
                    continue;
                }
                // Every note is named, unless its name would run into one already placed.
                let name = note_name(n.pitch);
                let (xa, xb) = (x0.max(0.0), x0.max(0.0) + name.len() as f32 * 6.0 + 3.0);
                let row = (high.saturating_sub(n.pitch.clamp(low, high))) as f32 * row_px;
                if placed
                    .iter()
                    .rev()
                    .take(24)
                    .any(|(a, b, r)| xa < *b && xb > *a && (row - r).abs() < 11.0)
                {
                    continue;
                }
                placed.push((xa, xb, row));
                labels.push(
                    div()
                        .absolute()
                        .left(px(x0.max(0.0)))
                        .top(relative(pitch_y(n.pitch)))
                        .mt(px(-16.0))
                        .text_size(px(10.0))
                        .text_color(muted_fg)
                        .when(view.spectrum, |d| {
                            d.px(px(2.0))
                                .rounded_sm()
                                .bg(hsla(0.0, 0.0, 0.0, 0.6))
                                .text_color(note_color)
                        })
                        .child(name),
                );
                if labels.len() >= 400 {
                    break;
                }
            }
        }

        let lane = div()
            .id(("track-lane", i))
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .border_b_1()
            .border_color(border)
            .bg(bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| {
                    this.begin_range_drag(e, false, w, cx)
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        profiling::scope!("paint waveform");
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let mid = bounds.origin.y + px(h / 2.0);
                        let half = h / 2.0 - 3.0;
                        let frames_per_px = rate / p.pps;
                        // The spectrum fills the lane, the grid over it; otherwise the grid
                        // is below the waveform.
                        if let Some(SpectrumState::Ready(spectrum)) = &spectrum {
                            // Over notes, the same pitch at the same height.
                            let pitches = (view_notes && !is_drums)
                                .then_some((high as f32 + 0.5, low as f32 - 0.5));
                            spectrum.paint(&p, bounds, pitches, window);
                        }
                        p.paint(bounds, window, false, true);
                        // a strip along the top wherever the stem plays
                        for (start, end) in active.iter() {
                            let (xa, xb) = (p.x(*start).clamp(0.0, w), p.x(*end).clamp(0.0, w));
                            if xb > xa {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(xa), bounds.origin.y),
                                        size(px(xb - xa), px(2.0)),
                                    ),
                                    color.opacity(0.7),
                                ));
                            }
                        }
                        // Behind notes the waveform stays as a faint backdrop.
                        let wave_color = if view_notes {
                            color.opacity(0.16)
                        } else {
                            color
                        };
                        let mut x = if spectrum.is_some() { w } else { 0.0f32 };
                        while x < w {
                            let f0 = (p.scroll_s + x as f64 / p.pps) * rate;
                            if let Some((lo, hi)) =
                                peaks.range(f0, f0 + frames_per_px, frames_per_px)
                            {
                                let top = -hi.clamp(-1.0, 1.0) * half;
                                let bottom = -lo.clamp(-1.0, 1.0) * half;
                                let height = (bottom - top).max(1.0);
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(x), mid + px(top)),
                                        size(px(1.0), px(height)),
                                    ),
                                    wave_color,
                                ));
                            }
                            x += 1.0;
                        }
                        if view_notes && is_drums {
                            // A row per piece of the kit; a louder hit is a taller mark.
                            let row_h = h / drum_row_count;
                            for n in notes.iter() {
                                let x = p.x(n.start_s);
                                if x < -3.0 || x > w {
                                    continue;
                                }
                                let Some(row) = drum_row(n.pitch) else {
                                    continue;
                                };
                                let mark = (row_h - 3.0).max(2.0) * (0.35 + 0.65 * n.velocity);
                                let bottom = (row + 1.0) * row_h - 1.0;
                                let width = if note_outline.is_some() { 4.0 } else { 2.0 };
                                window.paint_quad(note_paint(
                                    Bounds::new(
                                        point(
                                            bounds.origin.x + px(x),
                                            bounds.origin.y + px(bottom - mark),
                                        ),
                                        size(px(width), px(mark)),
                                    ),
                                    1.0,
                                ));
                            }
                        } else if view_notes {
                            // Outlined, a bar needs room for its fill between the lines.
                            let min_h = if note_outline.is_some() { 4.0 } else { 2.0 };
                            let bar_h = (h / rows).clamp(min_h, 7.0);
                            for n in notes.iter() {
                                let (xa, xb) = (p.x(n.start_s), p.x(n.end_s));
                                if xb < 0.0 || xa > w {
                                    continue;
                                }
                                let (xa, xb) = (xa.max(0.0), xb.min(w));
                                window.paint_quad(note_paint(
                                    Bounds::new(
                                        point(
                                            bounds.origin.x + px(xa),
                                            bounds.origin.y
                                                + px(pitch_y(n.pitch) * h - bar_h / 2.0),
                                        ),
                                        size(px((xb - xa - 1.0).max(min_h)), px(bar_h)),
                                    ),
                                    0.45 + 0.55 * n.velocity,
                                ));
                            }
                        }
                        // Veil over the part that cannot be heard yet.
                        if let Some(loaded_s) = loaded_s {
                            let x0 = (((loaded_s - p.scroll_s) * p.pps) as f32).clamp(0.0, w);
                            if x0 < w {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x + px(x0), bounds.origin.y),
                                        size(px(w - x0), px(h)),
                                    ),
                                    bg.opacity(0.6),
                                ));
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(labels);

        let row = div().h_flex().child(header).child(lane);
        if is_original && has_stems {
            // Next to the stems it is there to compare with: the room goes to them.
            row.flex_none().h(px(86.0))
        } else {
            row.flex_1().min_h(px(86.0)).max_h(px(200.0))
        }
    }

    /// The folder with the stem files of the song as it is shown (this model's separation),
    /// or why there is none to open.
    fn stems_folder(&self) -> Result<std::path::PathBuf, &'static str> {
        let track = self.track.as_ref().ok_or("No song is open")?;
        let separation = self
            .backend
            .store
            .separation(track.id, Some(&self.model))
            .ok()
            .flatten()
            .ok_or("This song has no stems yet: separate it first")?;
        let paths: Vec<_> = separation.stems.into_iter().map(|s| s.path).collect();
        stem_core::stem_layout::folder_to_open(&paths)
            .ok_or("The folder with this song's stems is missing")
    }

    /// Opens the stems of the song in the system's file manager.
    fn show_stems_folder(&mut self, cx: &mut Context<Self>) {
        match self.stems_folder() {
            Ok(dir) => {
                // For checking without a desktop: the headless session has no file manager.
                if std::env::var_os("STEMSEP_LOG_OPENED").is_some() {
                    eprintln!("opening {}", dir.display());
                }
                cx.open_with_system(&dir);
            }
            Err(why) => eprintln!("stems folder: {why}"),
        }
    }

    /// A number that can be typed, with its unit, between a button to lower and one to
    /// raise it, in one frame.
    fn stepper(
        input: &Entity<InputState>,
        unit: &'static str,
        width: f32,
        lower: Button,
        raise: Button,
        cx: &App,
    ) -> Div {
        let theme = cx.theme();
        div()
            .h_flex()
            .flex_shrink_0()
            .border_1()
            .border_color(theme.input)
            .rounded(theme.radius)
            .child(lower.xsmall().ghost().label("−"))
            .child(
                div().w(px(width)).child(
                    Input::new(input)
                        .xsmall()
                        .appearance(false)
                        .text_align(TextAlign::Right)
                        .suffix(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(unit),
                        ),
                ),
            )
            .child(raise.xsmall().ghost().label("+"))
    }

    /// The speed and pitch controls of the transport bar.
    #[profiling::function]
    fn render_speed_and_pitch(&self, cx: &mut Context<Self>) -> Div {
        let muted_fg = cx.theme().muted_foreground;
        let (speed, pitch) = (self.speed_percent, self.pitch_semitones);
        let label = |text: &'static str| div().text_xs().text_color(muted_fg).child(text);
        let hint = |id: &'static str, text: String, stepper: Div| {
            div()
                .id(id)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                })
                .child(stepper)
        };
        let speed_stepper = Self::stepper(
            &self.speed_input,
            "%",
            46.0,
            Button::new("slower")
                .tooltip(tip("Slower, at the same pitch", ActionId::Slower, cx))
                .disabled(speed <= *SPEED_RANGE.start())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_speed(this.speed_percent - SPEED_STEP, cx)
                })),
            Button::new("faster")
                .tooltip(tip("Faster, at the same pitch", ActionId::Faster, cx))
                .disabled(speed >= *SPEED_RANGE.end())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_speed(this.speed_percent + SPEED_STEP, cx)
                })),
            cx,
        );
        let pitch_stepper = Self::stepper(
            &self.pitch_input,
            "st",
            46.0,
            Button::new("pitch-down")
                .tooltip(tip(
                    "A semitone down, at the same speed",
                    ActionId::PitchDown,
                    cx,
                ))
                .disabled(pitch <= *PITCH_RANGE.start())
                .on_click(
                    cx.listener(|this, _, _, cx| this.set_pitch(this.pitch_semitones - 1, cx)),
                ),
            Button::new("pitch-up")
                .tooltip(tip(
                    "A semitone up, at the same speed",
                    ActionId::PitchUp,
                    cx,
                ))
                .disabled(pitch >= *PITCH_RANGE.end())
                .on_click(
                    cx.listener(|this, _, _, cx| this.set_pitch(this.pitch_semitones + 1, cx)),
                ),
            cx,
        );
        div()
            .h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                div().h_flex().gap_1().child(label("Speed")).child(
                    hint(
                        "speed-field",
                        format!(
                            "Speed in percent of the recorded one, {} to {}. Type a number and \
                             press Enter; Escape leaves the field",
                            SPEED_RANGE.start(),
                            SPEED_RANGE.end()
                        ),
                        speed_stepper,
                    )
                    .capture_key_down(cx.listener(Self::escape_leaves_field)),
                ),
            )
            .child(
                div().h_flex().gap_1().child(label("Pitch")).child(
                    hint(
                        "pitch-field",
                        format!(
                            "Pitch change in semitones (st), {} to {:+}. Type a number and \
                             press Enter; Escape leaves the field",
                            PITCH_RANGE.start(),
                            PITCH_RANGE.end()
                        ),
                        pitch_stepper,
                    )
                    .capture_key_down(cx.listener(Self::escape_leaves_field)),
                ),
            )
            // After both fields, so that neither moves when it shows.
            .children((speed != 100 || pitch != 0).then(|| {
                Button::new("speed-pitch-reset")
                    .xsmall()
                    .ghost()
                    .label("Reset")
                    .tooltip("Back to the recorded speed and pitch")
                    .on_click(cx.listener(|this, _, _, cx| this.set_speed_and_pitch(100, 0, cx)))
            }))
    }

    /// The metronome's part of the transport bar: the click with its volume, the count-in
    /// with its number of bars. Each number shows while what it belongs to is on, so that
    /// the bar is no wider than it has to be.
    #[profiling::function]
    fn render_metronome(&self, cx: &mut Context<Self>) -> Div {
        let audio = self.backend.settings.borrow().audio.clone();
        let (volume, bars) = (audio.click_db(), audio.bars_counted_in());
        let (volumes, lengths) = (settings::METRONOME_DB, settings::COUNT_IN_BARS);
        let hint = |id: &'static str, text: String, stepper: Div| {
            div()
                .id(id)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                })
                .child(stepper)
        };
        // On is filled, off is outlined: a difference that needs no eye for shades.
        let toggle = |button: Button, on: bool, cx: &App| {
            let button = button.small().selected(on);
            if on {
                filled(button.primary(), true, cx)
            } else {
                button
            }
        };
        let click = toggle(
            Button::new("click")
                .label("Click")
                .tooltip(tip(
                    "Metronome: a click on every beat of the tempo map",
                    ActionId::ToggleClick,
                    cx,
                ))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_click(cx))),
            audio.metronome,
            cx,
        );
        let count_in = toggle(
            Button::new("count-in")
                .label("Count-in")
                .tooltip(tip(
                    "Clicks before playback starts, for as many bars as set next to this \
                     while it is on",
                    ActionId::ToggleCountIn,
                    cx,
                ))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_count_in(cx))),
            audio.count_in,
            cx,
        );
        let volume_stepper = Self::stepper(
            &self.click_volume_input,
            "dB",
            62.0,
            Button::new("click-quieter")
                .tooltip(tip("Metronome quieter", ActionId::ClickQuieter, cx))
                .disabled(volume <= *volumes.start())
                .on_click(cx.listener(|this, _, _, cx| this.step_click_volume(-1, cx))),
            Button::new("click-louder")
                .tooltip(tip("Metronome louder", ActionId::ClickLouder, cx))
                .disabled(volume >= *volumes.end())
                .on_click(cx.listener(|this, _, _, cx| this.step_click_volume(1, cx))),
            cx,
        );
        let bars_stepper = Self::stepper(
            &self.count_in_input,
            if bars == 1 { "bar" } else { "bars" },
            52.0,
            Button::new("count-in-shorter")
                .tooltip(tip("Count in a bar less", ActionId::CountInShorter, cx))
                .disabled(bars <= *lengths.start())
                .on_click(cx.listener(|this, _, _, cx| this.step_count_in_bars(-1, cx))),
            Button::new("count-in-longer")
                .tooltip(tip("Count in a bar more", ActionId::CountInLonger, cx))
                .disabled(bars >= *lengths.end())
                .on_click(cx.listener(|this, _, _, cx| this.step_count_in_bars(1, cx))),
            cx,
        );
        div()
            .h_flex()
            .flex_shrink_0()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .child(click)
                    .children(audio.metronome.then(|| {
                        hint(
                            "click-volume-field",
                            format!(
                                "Volume of the metronome in dB, {} to {}; 0 is the loudest. Type \
                                 a number and press Enter; Escape leaves the field",
                                volumes.start(),
                                volumes.end()
                            ),
                            volume_stepper,
                        )
                        .capture_key_down(cx.listener(Self::escape_leaves_field))
                    })),
            )
            .child(
                div()
                    .h_flex()
                    .gap_1()
                    .child(count_in)
                    .children(audio.count_in.then(|| {
                        hint(
                            "count-in-field",
                            format!(
                                "How many bars are counted in, {} to {}. Type a number and press \
                             Enter; Escape leaves the field",
                                lengths.start(),
                                lengths.end()
                            ),
                            bars_stepper,
                        )
                        .capture_key_down(cx.listener(Self::escape_leaves_field))
                    })),
            )
    }

    #[profiling::function]
    fn render_transport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let speed_and_pitch = self.render_speed_and_pitch(cx);
        let metronome = self.render_metronome(cx);
        let theme = cx.theme();
        let (border, muted_fg) = (theme.border, theme.muted_foreground);
        let t = &self.backend.transport;
        let ready = self.playable();

        let playing = t.is_playing();
        // What sets the groups of the bar apart, and names one.
        let separator = || div().flex_shrink_0().w(px(1.0)).h(px(20.0)).bg(border);
        let group_label = |text: &'static str| {
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(muted_fg)
                .child(text)
        };
        let mut bar = div()
            .h_flex()
            .h(px(46.0))
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(border)
            // Icons here, where every player has them. Their names are in the tooltip and
            // are what a screen reader says; the shape, not a colour, tells play from pause.
            .child(
                ButtonGroup::new("transport")
                    .small()
                    .child(
                        Button::new("rewind")
                            .icon(Icon::new(gpui_kit::assets::IconName::SkipBack))
                            .accessibility_label("Rewind")
                            .tooltip(tip(
                                "Rewind: back to the start of the selection, else to the first \
                                 beat; from there, to the very start",
                                ActionId::Rewind,
                                cx,
                            ))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.rewind(cx))),
                    )
                    .child(filled(
                        Button::new("play")
                            .primary()
                            .icon(if playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .accessibility_label(if playing { "Pause" } else { "Play" })
                            .tooltip(tip(
                                if playing { "Pause" } else { "Play" },
                                ActionId::TogglePlay,
                                cx,
                            ))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
                        false,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("position")
                    .capture_key_down(cx.listener(Self::escape_leaves_field))
                    .h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .tooltip(|window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(
                            "The playhead as time and as bar.beat. Type a place in either \
                             (1:23.4 or 83, 12 or 12.3) and press Enter to go there; Escape leaves the field",
                        )
                        .build(window, cx)
                    })
                    .child(
                        div()
                            .w(px(64.0))
                            .child(Input::new(&self.time_input).small().disabled(!ready)),
                    )
                    .child(
                        div()
                            .w(px(54.0))
                            .child(Input::new(&self.bar_input).small().disabled(!ready)),
                    ),
            )
            .child(separator())
            .child(group_label("Zoom"))
            .child(
                ButtonGroup::new("zoom")
                    .small()
                    .child(
                        Button::new("zoom-out")
                            .label("−")
                            .tooltip(tip("Zoom out", ActionId::ZoomOut, cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_by(1.0 / 1.5, this.lane_width() / 2.0);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("zoom-in")
                            .label("+")
                            .tooltip(tip("Zoom in", ActionId::ZoomIn, cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_by(1.5, this.lane_width() / 2.0);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("zoom-fit")
                            .label("Fit")
                            .tooltip(tip("Show the whole song", ActionId::ZoomFit, cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom_fit();
                                cx.notify();
                            })),
                    ),
            )
            .child(separator())
            .child(metronome)
            .child(separator())
            .child(speed_and_pitch);

        if let Some((a, b)) = self.selection {
            // Gives way first when the window is narrow: the loop is in the timeline too.
            bar = bar.child(
                div()
                    .flex_shrink(1.0)
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(format!("Loop {} – {}", format_time(a), format_time(b))),
            );
        }
        // The song's name is in the title bar; what follows keeps to the right.
        bar = bar.child(div().flex_1().min_w_0());
        // One slot for what is going on in the background, then the door to everything that
        // is derived from the song (stems, analysis), which lives in a dialog.
        if let Some(track) = &self.track {
            let separation = self.backend.jobs.find(&Backend::separation_key(track.id));
            let analysis = self.backend.analysis_summary(track.id);
            let percent = |j: &stem_core::jobs::JobSnapshot| {
                j.fraction()
                    .map(|f| format!(" {:.0}%", f * 100.0))
                    .unwrap_or_default()
            };
            let status = if let Some(l) = &self.loading {
                Some((
                    format!("Loading stems… {:.0}%", l.fraction() * 100.0),
                    muted_fg,
                ))
            } else {
                match (&separation, &analysis) {
                    (Some(j), _) if j.status == JobStatus::Queued => {
                        Some(("Separation queued".to_string(), muted_fg))
                    }
                    (Some(j), _) if j.status == JobStatus::Running => {
                        Some((format!("Separating…{}", percent(j)), muted_fg))
                    }
                    (_, Some(j)) if j.is_active() => {
                        Some((format!("Analysing… {:.0}%", j.fraction * 100.0), muted_fg))
                    }
                    (Some(j), _) if j.status == JobStatus::Failed && !self.reload_on_done => {
                        Some(("Separation failed".to_string(), theme.danger))
                    }
                    (_, Some(j)) if j.status == JobStatus::Failed => {
                        Some(("Analysis failed".to_string(), theme.danger))
                    }
                    _ => None,
                }
            };
            bar = bar.children(status.map(|(text, color)| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(color)
                    .child(text)
            }));
            bar = bar.child(
                Button::new("stems-dialog")
                    .small()
                    .label("Analysis")
                    .tooltip(tip(
                        "Stems and analysis: switch model, separate, analyse, open the stems folder",
                        ActionId::OpenStems,
                        cx,
                    ))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_stems_dialog(window, cx)),
                    ),
            );
            bar = bar.child(
                Button::new("export-dialog")
                    .small()
                    .label("Export")
                    .tooltip(if self.stems.is_empty() {
                        "This song has no tracks to export".to_string()
                    } else {
                        tip(
                            "Export tracks as audio files: mixed into one, or a file each",
                            ActionId::ExportTracks,
                            cx,
                        )
                    })
                    .disabled(self.stems.is_empty())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_export_dialog(window, cx)),
                    ),
            );
        }

        bar.children(self.render_inspector(cx))
    }

    /// The fields and buttons for the selected tempo / time signature marker, section or
    /// chord, shown in the transport bar.
    #[profiling::function]
    fn render_inspector(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted_fg = cx.theme().muted_foreground;
        let label = |text: String| {
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(text)
                .into_any_element()
        };
        let field = |input: &Entity<InputState>, width: f32| {
            div()
                .w(px(width))
                .child(Input::new(input).small())
                .into_any_element()
        };
        let delete = |id: &'static str| {
            Button::new(id)
                .small()
                .label("Delete")
                .tooltip("Delete or Backspace")
        };
        if let Some(event_bar) = self.selected_event_bar {
            // Where bar 1 starts is set with its marker; say how, since nothing else does.
            let name = if event_bar == 0 {
                "Bar 1 (drag it, or B at the playhead)".to_string()
            } else {
                format!("Bar {}", event_bar + 1)
            };
            vec![
                label(name),
                field(&self.bpm_input, 76.0),
                field(&self.signature_input, 64.0),
                delete("delete-event")
                    .disabled(event_bar == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected_event(cx)))
                    .into_any_element(),
            ]
        } else if self.selected_section.is_some() {
            vec![
                field(&self.section_input, 180.0),
                delete("delete-section")
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected_section(cx)))
                    .into_any_element(),
            ]
        } else if self.selected_chord.is_some() {
            vec![
                label("Chord".to_string()),
                field(&self.chord_input, 84.0),
                Button::new("no-chord")
                    .small()
                    .label("No chord")
                    .tooltip("Names the chord N.C.: nothing is played here")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.set_selected_chord_label(NO_CHORD, cx);
                        if let Some(id) = this.selected_chord {
                            this.select_chord(id, window, cx);
                        }
                    }))
                    .into_any_element(),
                delete("delete-chord")
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected_chord(cx)))
                    .into_any_element(),
            ]
        } else {
            Vec::new()
        }
    }

    #[profiling::function]
    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted_fg, hover) = (theme.muted_foreground, theme.list_hover);
        // The wheel anywhere on this area belongs to what it shows (the options of a song
        // without stems scroll), never to the timeline it sits in.
        let base = div()
            .id("song-placeholder")
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .flex_1()
            .min_h_0()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_3()
            .text_sm()
            .text_color(muted_fg);
        match &self.state {
            LoadState::NoTrack => base
                .child("Select a song from the library")
                .into_any_element(),
            LoadState::Loading => base.child("Loading stems…").into_any_element(),
            LoadState::Error(e) => base.child(e.clone()).into_any_element(),
            LoadState::Ready => base.into_any_element(),
            LoadState::NoStems => {
                let Some(track) = self.track.clone() else {
                    return base.into_any_element();
                };
                let job = self.backend.jobs.find(&Backend::separation_key(track.id));
                match job {
                    Some(j) if j.is_active() => {
                        let mut status = if j.status != JobStatus::Queued {
                            j.message.clone()
                        } else {
                            crate::queue_panel::waiting_text(&j)
                        };
                        if let Some(eta) = j.eta {
                            status = format!("{status} — about {} left", format_eta(eta));
                        }
                        base.child(status)
                            .child(
                                div().w(px(320.0)).child(
                                    Progress::new("separation-progress")
                                        .value(j.fraction().unwrap_or(0.0) * 100.0),
                                ),
                            )
                            .child(
                                Button::new("cancel-separation")
                                    .small()
                                    .label("Cancel")
                                    .disabled(j.cancelling)
                                    .tooltip("Cancels the separation and what waits for it")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.backend.jobs.cancel(j.id);
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    }
                    other => {
                        let failed = other
                            .filter(|j| j.status == JobStatus::Failed)
                            .and_then(|j| j.error);
                        let model = self.model.clone();
                        let text = if self.separated_models.is_empty() {
                            "This song has not been separated yet.".to_string()
                        } else {
                            format!("This song has not been separated with {model} yet.")
                        };
                        base.children(failed.map(|e| {
                            div()
                                .max_w(px(520.0))
                                .text_color(theme.danger)
                                .child(format!("Separation failed: {e}"))
                        }))
                        .child(text)
                        .child(
                            Button::new("split-stems")
                                .primary()
                                .label("Split Stems")
                                .tooltip(format!(
                                    "Separate the song into stems with {model}. What else \
                                     happens is under Settings."
                                ))
                                .on_click(cx.listener(|this, _, _, cx| this.split_stems(cx))),
                        )
                        // What the button does is chosen here, out of the way of someone
                        // who only wants the stems.
                        .child(
                            div()
                                .id("split-settings-toggle")
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .tab_index(0)
                                .hover(move |s| s.bg(hover))
                                .focus_visible(move |s| s.bg(hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.split_settings_open = !this.split_settings_open;
                                    cx.notify();
                                }))
                                .child(if self.split_settings_open {
                                    "▾ Settings"
                                } else {
                                    "▸ Settings"
                                }),
                        )
                        .when(self.split_settings_open, |d| {
                            d.child(
                                div()
                                    .id("split-settings")
                                    .w(px(620.0))
                                    .max_w_full()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .pb_4()
                                    .text_color(cx.theme().foreground)
                                    .child(self.split_settings(cx)),
                            )
                        })
                        .into_any_element()
                    }
                }
            }
        }
    }
}

/// One colour per chord root, minor chords a little darker. `None` for a label that does not
/// start with a note name ("N.C.", "?").
fn chord_color(label: &str) -> Option<Hsla> {
    let mut chars = label.chars();
    let mut index: i32 = match chars.next()? {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let mut quality = chars.as_str();
    match chars.next() {
        Some('#' | '♯') => (index, quality) = (index + 1, chars.as_str()),
        Some('b' | '♭') => (index, quality) = (index - 1, chars.as_str()),
        _ => {}
    }
    let minor = quality.starts_with('m') && !quality.starts_with("maj");
    // Step through the circle of fifths so that related chords get neighbouring hues.
    Some(hsla(
        (index.rem_euclid(12) * 7 % 12) as f32 / 12.0,
        0.6,
        if minor { 0.45 } else { 0.6 },
        1.0,
    ))
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

impl Render for DawView {
    #[profiling::function]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_click_track();
        self.sync_inputs(window, cx);
        for i in 0..self.stems.len() {
            if self.stems[i].view.spectrum {
                self.ensure_spectrum(i, cx);
            }
        }
        self.refresh_drum_guesses(cx);
        let playing = self.backend.transport.is_playing();
        if self.fit_pending && self.lane_bounds.get().size.width > px(1.0) {
            self.fit_pending = false;
            self.zoom_fit();
        } else if self.fit_pending {
            // Lane width is known only after the first paint.
            window.request_animation_frame();
        }
        if playing {
            // Keep the playhead in view (page-flip) and keep repainting.
            let pos = self.backend.transport.position_s();
            let visible = self.lane_width() as f64 / self.pps;
            if self.drag.is_none() && (pos < self.scroll_s || pos > self.scroll_s + visible) {
                self.scroll_s = pos - visible * 0.05;
                self.clamp_view();
            }
            window.request_animation_frame();
        }

        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;
        let danger = theme.danger;
        let ready = matches!(self.state, LoadState::Ready);
        let playable = self.playable();
        let paint = self.lane_paint(cx);

        let mut timeline = div()
            .id("timeline")
            .track_focus(&self.focus)
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_down))
            .flex_1()
            .min_h_0()
            .v_flex();

        if self.track.is_some() {
            timeline = timeline
                .child(self.render_ruler(&paint, cx))
                .child(self.render_tempo_lane(&paint, cx))
                .child(self.render_sections_lane(&paint, cx));
            timeline = timeline.child(self.render_chords_lane(&paint, cx));
        }
        if self.track.is_some()
            && let Some(why) = &self.original_error
        {
            timeline = timeline.child(self.render_original_missing(why, cx));
        }
        if playable && self.drum_edit.is_some() {
            timeline = timeline.child(self.render_drum_editor(&paint, cx));
        } else if playable {
            // The original recording is the last track of the song and the first lane.
            let original = self.stems.iter().position(|s| s.original);
            let stems = (0..self.stems.len()).filter(|i| Some(*i) != original);
            for i in original.into_iter().chain(stems) {
                let stem = &self.stems[i];
                if stem.silent() && !stem.unfolded {
                    timeline = timeline.child(self.render_folded_track(i, cx));
                    continue;
                }
                timeline = timeline.child(self.render_track(i, &paint, cx));
                // The lyrics belong to the voice: they sit right under the vocal track.
                if stem.name == "vocals" {
                    if self.lyrics.is_empty() && self.lyrics_prompt {
                        timeline = timeline.child(self.render_lyrics_prompt(cx));
                    } else if stem.show_lyrics && !self.lyrics.is_empty() {
                        timeline = timeline.child(self.render_lyrics_lane(&paint, cx));
                    }
                }
            }
        }
        if !ready {
            timeline = timeline.child(self.render_placeholder(cx));
        }

        // While a block is dragged the pointer keeps the shape of what it holds, wherever
        // it is: over the handle or, after a snap, next to it.
        let drag_cursor = match self.drag {
            Some(Drag::Edge { .. }) => Some(CursorStyle::ResizeLeftRight),
            Some(Drag::Move { .. } | Drag::Pan { .. }) => Some(CursorStyle::ClosedHand),
            _ => None,
        };
        div()
            .id("daw")
            .relative()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(bg)
            .text_color(fg)
            .capture_any_mouse_down(cx.listener(Self::click_leaves_field))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_middle_up))
            .child(self.render_transport(cx))
            .children(self.backend.audio_error.as_ref().map(|e| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(danger)
                    .child(format!("No audio output: {e}"))
            }))
            .child(timeline)
            .children(drag_cursor.map(|cursor| div().absolute().inset_0().cursor(cursor)))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DawView, Position, format_time, parse_bar_beat, parse_time, parse_whole, pitch_text,
    };

    #[test]
    fn rewind_goes_to_the_first_beat_and_then_to_the_very_start() {
        let to = |selection, from| DawView::rewind_target(selection, 1.5, 200.0, from);
        assert_eq!(to(None, 80.0), 1.5);
        assert_eq!(to(None, 0.7), 1.5);
        // Already there: on to the start of the file.
        assert_eq!(to(None, 1.5), 0.0);
        assert_eq!(to(None, 0.0), 1.5);
        // A selection comes first.
        assert_eq!(to(Some(30.0), 80.0), 30.0);
        assert_eq!(to(Some(30.0), 30.0), 0.0);
        // A first beat outside the song (a grid moved by hand) stays inside it.
        assert_eq!(DawView::rewind_target(None, -0.4, 200.0, 50.0), 0.0);
        assert_eq!(DawView::rewind_target(None, 0.0, 200.0, 0.0), 0.0);
    }

    #[test]
    fn the_resize_areas_leave_room_to_move_a_block() {
        use super::{EDGE_GRAB_PX, edge_grab_px};
        assert_eq!(edge_grab_px(200.0), Some(EDGE_GRAB_PX));
        // A narrow block: a third at each end.
        assert_eq!(edge_grab_px(30.0), Some(10.0));
        // The ridge stays near the end of the block, in the middle of a narrow handle.
        assert_eq!(super::ridge_inset_px(EDGE_GRAB_PX), super::RIDGE_INSET_PX);
        assert_eq!(super::ridge_inset_px(10.0), 5.0);
        // Too narrow to tell resizing from moving.
        assert_eq!(edge_grab_px(12.0), None);
    }

    #[test]
    fn the_next_and_the_previous_place_are_found() {
        use super::neighbour;
        let places = || [0.0, 2.0, 4.0, 6.0].into_iter();
        assert_eq!(neighbour(places(), 2.0, true, 1e-3), Some(4.0));
        assert_eq!(neighbour(places(), 2.0, false, 1e-3), Some(0.0));
        assert_eq!(neighbour(places(), 3.1, true, 1e-3), Some(4.0));
        assert_eq!(neighbour(places(), 3.1, false, 1e-3), Some(2.0));
        // While playing: just past a place, "previous" goes to the one before it.
        assert_eq!(neighbour(places(), 4.2, false, 0.3), Some(2.0));
        assert_eq!(neighbour(places(), 4.5, false, 0.3), Some(4.0));
        // Nothing further in that direction.
        assert_eq!(neighbour(places(), 6.0, true, 1e-3), None);
        assert_eq!(neighbour(places(), 0.0, false, 1e-3), None);
    }

    #[test]
    fn a_section_edge_close_by_is_found() {
        let edges = || [10.0, 31.5, 33.0].into_iter();
        assert_eq!(super::section_edge_near(edges(), 31.0, 1.0), Some(31.5));
        assert_eq!(super::section_edge_near(edges(), 32.4, 1.0), Some(33.0));
        assert_eq!(super::section_edge_near(edges(), 20.0, 1.0), None);
        assert_eq!(super::section_edge_near(edges(), 31.0, 0.2), None);
    }

    #[test]
    fn typed_numbers_are_read_with_or_without_their_unit() {
        assert_eq!(parse_whole("95", &["%"]), Some(95));
        assert_eq!(parse_whole(" 95 % ", &["%"]), Some(95));
        assert_eq!(parse_whole("+3 st", &["st"]), Some(3));
        assert_eq!(parse_whole("−2", &["st"]), Some(-2));
        assert_eq!(parse_whole("2,4", &["st"]), Some(2));
        assert_eq!(parse_whole("fast", &["%"]), None);
        assert_eq!(pitch_text(0), "+0");
        assert_eq!(pitch_text(-5), "-5");
        assert_eq!(parse_whole(&pitch_text(7), &["st"]), Some(7));
    }

    #[test]
    fn typed_places_are_read_as_time_or_as_bar_and_beat() {
        assert_eq!(parse_time("1:23.5"), Some(83.5));
        assert_eq!(parse_time("83,5"), Some(83.5));
        assert_eq!(parse_time(&format_time(61.2)), Some(61.2));
        assert_eq!(parse_time("-3"), None);
        assert_eq!(parse_time("soon"), None);
        let at = |bar, beat| Some(Position { bar, beat });
        assert_eq!(parse_bar_beat("12"), at(11, 0.0));
        assert_eq!(parse_bar_beat("12.3"), at(11, 2.0));
        assert_eq!(parse_bar_beat("12.0"), None);
        assert_eq!(parse_bar_beat("x"), None);
    }
}
