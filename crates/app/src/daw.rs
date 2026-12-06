//! DAW-style view of one song: transport, rulers (bars, tempo/signature, sections) and one
//! track per stem.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stemsep_audio::engine::effective_gains;
use stemsep_audio::loader;
use stemsep_audio::peaks::Peaks;
use stemsep_core::jobs::{JobStatus, format_eta};
use stemsep_core::store::{Analysis, Chord, Section, Track};
use stemsep_core::tempo::{GridKind, GridLine, TempoMap};
use stemsep_separator::models::CATALOG;

use crate::backend::{Backend, format_time};

actions!(
    daw,
    [
        TogglePlay,
        Rewind,
        ClearSelection,
        SeekBack,
        SeekForward,
        ZoomIn,
        ZoomOut,
        ZoomFit,
        OpenStems,
        Mute1,
        Mute2,
        Mute3,
        Mute4,
        Mute5,
        Mute6,
        Mute7,
        Mute8,
        Mute9,
        Solo1,
        Solo2,
        Solo3,
        Solo4,
        Solo5,
        Solo6,
        Solo7,
        Solo8,
        Solo9
    ]
);

/// Seconds that the arrow keys move the playhead.
const SEEK_STEP_S: f64 = 5.0;

pub fn init(cx: &mut App) {
    let ctx = Some("Workspace");
    cx.bind_keys([
        KeyBinding::new("space", TogglePlay, ctx),
        KeyBinding::new("home", Rewind, ctx),
        KeyBinding::new("escape", ClearSelection, ctx),
        KeyBinding::new("left", SeekBack, ctx),
        KeyBinding::new("right", SeekForward, ctx),
        KeyBinding::new("=", ZoomIn, ctx),
        KeyBinding::new("+", ZoomIn, ctx),
        KeyBinding::new("-", ZoomOut, ctx),
        KeyBinding::new("f", ZoomFit, ctx),
        KeyBinding::new(primary!("r"), OpenStems, ctx),
    ]);
    macro_rules! stem_keys {
        ($($n:literal $mute:ident $solo:ident),*) => {
            cx.bind_keys([
                $(KeyBinding::new(concat!($n), $mute, ctx), KeyBinding::new(concat!("alt-", $n), $solo, ctx),)*
            ]);
        };
    }
    stem_keys!("1" Mute1 Solo1, "2" Mute2 Solo2, "3" Mute3 Solo3, "4" Mute4 Solo4, "5" Mute5 Solo5,
               "6" Mute6 Solo6, "7" Mute7 Solo7, "8" Mute8 Solo8, "9" Mute9 Solo9);
}

/// True while the keyboard belongs to a text field, where plain keys must type.
fn typing(window: &Window) -> bool {
    window.context_stack().iter().any(|c| c.contains("Input"))
}

/// Attaches the song shortcuts to `el` (which needs the key context `Workspace`), so they
/// work wherever the focus is in the main window, except while typing in a text field.
pub fn bind_shortcuts(mut el: Div, daw: &Entity<DawView>) -> Div {
    fn on<A: Action>(
        el: Div,
        daw: &Entity<DawView>,
        run: fn(&mut DawView, &mut Window, &mut Context<DawView>),
    ) -> Div {
        let daw = daw.clone();
        el.on_action(move |_: &A, window, cx| {
            if typing(window) {
                cx.propagate();
            } else {
                daw.update(cx, |daw, cx| run(daw, window, cx));
            }
        })
    }
    el = on::<TogglePlay>(el, daw, |d, _, cx| d.toggle_play(cx));
    el = on::<Rewind>(el, daw, |d, _, cx| {
        d.backend.transport.seek(0.0);
        d.scroll_s = 0.0;
        d.clamp_view();
        cx.notify();
    });
    el = on::<ClearSelection>(el, daw, |d, _, cx| {
        d.selected_section = None;
        d.selected_event_bar = None;
        d.set_selection(None);
        cx.notify();
    });
    el = on::<SeekBack>(el, daw, |d, _, cx| d.seek_by(-SEEK_STEP_S, cx));
    el = on::<SeekForward>(el, daw, |d, _, cx| d.seek_by(SEEK_STEP_S, cx));
    el = on::<ZoomIn>(el, daw, |d, _, cx| {
        d.zoom_by(1.5, d.lane_width() / 2.0);
        cx.notify();
    });
    el = on::<ZoomOut>(el, daw, |d, _, cx| {
        d.zoom_by(1.0 / 1.5, d.lane_width() / 2.0);
        cx.notify();
    });
    el = on::<ZoomFit>(el, daw, |d, _, cx| {
        d.zoom_fit();
        cx.notify();
    });
    el = on::<OpenStems>(el, daw, |d, window, cx| d.open_stems_dialog(window, cx));
    macro_rules! stem_keys {
        ($($i:literal $mute:ident $solo:ident),*) => {$(
            el = on::<$mute>(el, daw, |d, _, cx| d.toggle_stem($i, false, cx));
            el = on::<$solo>(el, daw, |d, _, cx| d.toggle_stem($i, true, cx));
        )*};
    }
    stem_keys!(0 Mute1 Solo1, 1 Mute2 Solo2, 2 Mute3 Solo3, 3 Mute4 Solo4, 4 Mute5 Solo5,
               5 Mute6 Solo6, 6 Mute7 Solo7, 7 Mute8 Solo8, 8 Mute9 Solo9);
    el
}

const HEADER_W: f32 = 200.0;
const RULER_H: f32 = 26.0;
const TEMPO_H: f32 = 24.0;
const SECTION_H: f32 = 28.0;
const CHORD_H: f32 = 24.0;
/// Chords narrower than this are drawn without their name.
const MIN_CHORD_LABEL_PX: f32 = 20.0;
/// Minimum distance between grid lines before the grid switches to a coarser level.
const MIN_GRID_PX: f64 = 12.0;
const MIN_LABEL_PX: f64 = 56.0;
const MIN_GAIN_DB: f32 = -40.0;
const MAX_GAIN_DB: f32 = 6.0;
const EDGE_GRAB_PX: f32 = 6.0;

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

/// A volume the way it is shown and typed: `+1.5`, `-12.0`, `-∞` at the bottom of the range.
fn gain_text(db: f64) -> String {
    if db <= MIN_GAIN_DB as f64 {
        "-∞".to_string()
    } else {
        format!("{db:+.1}")
    }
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
    id: i64,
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
}

enum LoadState {
    NoTrack,
    NoStems,
    Loading,
    Ready,
    Error(String),
}

enum Drag {
    /// Dragging out a time range, either as the selection or as a new section.
    Range {
        anchor_x: f32,
        anchor_s: f64,
        moved: bool,
        new_section: bool,
    },
    SectionEdge {
        id: i64,
        start_edge: bool,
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
    /// The analysis job whose results are already on screen.
    shown_analysis_job: Option<u64>,

    /// Zoom: pixels per second.
    pps: f64,
    /// Time at the left edge of the lanes.
    scroll_s: f64,
    /// Zoom to fit once the lane width is known.
    fit_pending: bool,
    lane_bounds: Rc<Cell<Bounds<Pixels>>>,

    selection: Option<(f64, f64)>,
    selected_section: Option<i64>,
    selected_event_bar: Option<u32>,
    drag: Option<Drag>,

    bpm_input: Entity<InputState>,
    signature_input: Entity<InputState>,
    section_input: Entity<InputState>,
    /// Model whose stems are shown (or would be created) for the open song.
    model: String,
    /// Models the open song has stems for.
    separated_models: Vec<String>,
    /// A re-separation was started from this view: reload when it finishes.
    reload_on_done: bool,
    /// Choice in the song data dialog: a manual analysis overwrites the tempo map.
    replace_tempo: bool,
    /// Set while the stems of the open song are still being decoded.
    loading: Option<Arc<loader::SongLoad>>,
    load_generation: u64,
    _subscriptions: Vec<Subscription>,
    stem_subscriptions: Vec<Subscription>,
}

impl DawView {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bpm_input = cx.new(|cx| InputState::new(window, cx).placeholder("BPM"));
        let signature_input = cx.new(|cx| InputState::new(window, cx).placeholder("4/4"));
        let section_input = cx.new(|cx| InputState::new(window, cx).placeholder("Section name"));
        let commit =
            |event: &InputEvent| matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur);
        let subs = vec![
            cx.subscribe_in(
                &bpm_input,
                window,
                move |this, _, event: &InputEvent, _, cx| {
                    if commit(event) {
                        this.commit_event_inputs(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &signature_input,
                window,
                move |this, _, event: &InputEvent, _, cx| {
                    if commit(event) {
                        this.commit_event_inputs(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &section_input,
                window,
                move |this, _, event: &InputEvent, _, cx| {
                    if commit(event) {
                        this.commit_section_name(cx);
                    }
                },
            ),
        ];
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
            shown_analysis_job: None,
            pps: 20.0,
            scroll_s: 0.0,
            fit_pending: false,
            lane_bounds: Rc::new(Cell::new(Bounds::default())),
            selection: None,
            selected_section: None,
            selected_event_bar: None,
            drag: None,
            bpm_input,
            signature_input,
            section_input,
            model: String::new(),
            separated_models: Vec::new(),
            reload_on_done: false,
            replace_tempo: false,
            loading: None,
            load_generation: 0,
            _subscriptions: subs,
            stem_subscriptions: Vec::new(),
        }
    }

    // ---- loading --------------------------------------------------------------------------

    /// Opens a song with its most recently made stems.
    pub fn open_track(&mut self, track_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_on_done = false;
        self.open(track_id, None, window, cx);
    }

    /// Opens a song showing the stems made with `model` (`None`: the most recent ones).
    fn open(
        &mut self,
        track_id: i64,
        model: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = &self.backend.transport;
        t.pause();
        t.load(None);
        if let Some(load) = self.loading.take() {
            load.cancel();
        }
        self.load_generation += 1;
        self.stems.clear();
        self.stem_subscriptions.clear();
        self.selection = None;
        self.selected_section = None;
        self.selected_event_bar = None;
        self.drag = None;
        self.scroll_s = 0.0;

        self.analysis = None;
        self.chords.clear();

        let store = self.backend.store.clone();
        self.track = store.track(track_id).ok().flatten();
        let Some(track) = self.track.clone() else {
            self.state = LoadState::NoTrack;
            cx.notify();
            return;
        };
        self.duration_s = track.duration_s;
        self.load_annotations();
        self.fit_pending = true;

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
            Ok(Some(s)) => s,
            Ok(None) => {
                self.state = LoadState::NoStems;
                cx.notify();
                return;
            }
            Err(e) => {
                self.state = LoadState::Error(format!("{e:#}"));
                cx.notify();
                return;
            }
        };

        self.state = LoadState::Loading;
        self.focus.focus(window, cx);
        cx.notify();

        let generation = self.load_generation;
        let rate = self.backend.transport.sample_rate();
        let paths: Vec<_> = separation.stems.iter().map(|s| s.path.clone()).collect();
        // Opening the files is quick; decoding continues in the background after this returns.
        let start = cx.background_spawn(async move { loader::start_load(&paths, rate) });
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
                        this.show_loading_song(&separation, &l, window, cx);
                        load = Some(l);
                    }
                    Err(e) => this.state = LoadState::Error(format!("Could not load stems: {e:#}")),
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

    /// Shows a song whose audio is still arriving: mixer, waveforms as far as known, playable.
    fn show_loading_song(
        &mut self,
        separation: &stemsep_core::store::Separation,
        load: &Arc<loader::SongLoad>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.duration_s = load.song.frames as f64 / load.song.sample_rate as f64;
        self.stem_subscriptions.clear();
        self.stems = separation
            .stems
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
                    id: stem.id,
                    name: stem.name.clone(),
                    gain_db: stem.gain_db,
                    muted: stem.muted,
                    soloed: stem.soloed,
                    peaks: load.peaks(i),
                    peaks_version: load.peaks_version(i),
                    slider,
                    gain_input,
                    color: stem_color(&stem.name, i),
                    active: Rc::new(Vec::new()),
                }
            })
            .collect();
        self.load_annotations();
        self.analyze_if_new();
        self.apply_mix(None);
        self.backend.transport.load(Some(load.song.clone()));
        self.loading = Some(load.clone());
        self.state = LoadState::Ready;
        self.fit_pending = true;
    }

    /// Picks up waveforms that grew since the last look (stems without cached peaks).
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
    fn load_annotations(&mut self) {
        let Some(track) = &self.track else { return };
        let store = &self.backend.store;
        self.tempo = store.load_tempo_map(track.id).unwrap_or_default();
        self.sections = store.sections(track.id).unwrap_or_default();
        self.analysis = store.analysis(track.id).ok().flatten();
        self.chords = store.chords(track.id).unwrap_or_default();
        let activity = store.stem_activity(track.id).unwrap_or_default();
        for stem in &mut self.stems {
            stem.active = Rc::new(
                activity
                    .iter()
                    .filter(|a| a.stem == stem.name)
                    .map(|a| (a.start_s, a.end_s))
                    .collect(),
            );
        }
    }

    /// Starts the analysis of a song that has stems but was never analysed (and not tried in
    /// this session). An existing tempo map is kept.
    fn analyze_if_new(&mut self) {
        let Some(track) = &self.track else { return };
        let auto = self.backend.settings.borrow().analysis.auto;
        if auto
            && self.analysis.is_none()
            && self
                .backend
                .jobs
                .find(&Backend::analysis_key(track.id))
                .is_none()
        {
            self.backend.analyze(track.id, &track.title, false);
        }
    }

    /// Called when a background job finished: picks up a finished separation or analysis of the
    /// open song.
    pub fn jobs_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        if let Some(job) = self.backend.jobs.find(&Backend::analysis_key(track.id))
            && job.status == JobStatus::Done
            && self.shown_analysis_job != Some(job.id)
        {
            self.shown_analysis_job = Some(job.id);
            self.selected_event_bar = None;
            if self.selected_section.take().is_some() {
                self.set_selection(None);
            }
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

    /// Opens the dialog that manages this song's separations. Everything that produces
    /// or replaces derived data for a song belongs here rather than in the transport bar.
    pub fn open_stems_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        let title = format!("Song data · {}", track.title);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let body = view
                .upgrade()
                .map(|v| v.read(cx).stems_dialog_body(view.clone(), cx));
            dialog.title(title.clone()).w(px(620.0)).children(body)
        });
    }

    fn stems_dialog_body(&self, view: WeakEntity<Self>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (border, muted_fg, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.jobs.find(&Backend::separation_key(t.id)));
        let busy = job.as_ref().is_some_and(|j| j.is_active());

        let mut rows = div().v_flex().border_1().border_color(border).rounded_md();
        for (i, m) in CATALOG.iter().enumerate() {
            let name = m.name;
            let has_stems = self.separated_models.iter().any(|s| s == name);
            let current = self.model == name;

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
                _ if current && has_stems => ("Showing".to_string(), muted_fg),
                _ if has_stems => ("Separated".to_string(), muted_fg),
                _ => ("Not separated".to_string(), muted_fg),
            };

            let show = (has_stems && !current).then(|| {
                let view = view.clone();
                Button::new(("stems-show", i))
                    .small()
                    .label("Show")
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            if let Some(id) = this.track.as_ref().map(|t| t.id) {
                                this.open(id, Some(name.to_string()), window, cx);
                            }
                        })
                        .ok();
                        window.close_dialog(cx);
                    })
            });
            let separate = {
                let view = view.clone();
                let b = Button::new(("stems-separate", i))
                    .small()
                    .label(if has_stems {
                        "Separate again"
                    } else {
                        "Separate"
                    })
                    // Not while the stems are still being read: replacing files that are open
                    // fails on Windows and would cut the load short everywhere.
                    .disabled(busy || self.loading.is_some())
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.separate_with(name, window, cx))
                            .ok();
                    });
                if has_stems { b } else { b.primary() }
            };

            rows = rows.child(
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
                    .child(div().text_xs().text_color(status_color).child(status))
                    .children(show)
                    .child(separate),
            );
        }

        // ---- analysis ----
        let analysis_job = self
            .track
            .as_ref()
            .and_then(|t| self.backend.jobs.find(&Backend::analysis_key(t.id)));
        let analysing = analysis_job.as_ref().is_some_and(|j| j.is_active());
        let facts = self.analysis_facts();
        let (analysis_status, analysis_color) = match &analysis_job {
            Some(j) if analysing => (
                format!(
                    "Analysing…{}",
                    j.fraction()
                        .map(|f| format!(" {:.0}%", f * 100.0))
                        .unwrap_or_default()
                ),
                muted_fg,
            ),
            Some(j) if j.status == JobStatus::Failed => {
                ("The last analysis failed".to_string(), danger)
            }
            _ if self.analysis.is_some() => ("Analysed".to_string(), muted_fg),
            _ => ("Not analysed yet".to_string(), muted_fg),
        };
        let replace_tempo = self.replace_tempo;
        let has_stems = !self.separated_models.is_empty();
        let analysis = div()
            .v_flex()
            .gap_2()
            .child(div().text_sm().child("Analysis"))
            .child(div().text_xs().text_color(muted_fg).child(
                "Detects tempo and bars, key, chords, sections, loudness and where each stem plays. \
                 Sections you made or edited yourself are kept.",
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
                        let view = view.clone();
                        div().flex_1().min_w_0().child(
                            Checkbox::new("replace-tempo")
                                .label("Replace the tempo map with the detected one")
                                .checked(replace_tempo)
                                .disabled(analysing)
                                .on_click(move |on: &bool, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.replace_tempo = *on;
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        )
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
                                        this.backend.analyze(track.id, &track.title, this.replace_tempo);
                                    }
                                    cx.notify();
                                })
                                .ok();
                            });
                        if self.analysis.is_some() { b } else { b.primary() }
                    }),
            )
            .when(!has_stems, |d| d.child(div().text_xs().text_color(muted_fg).child("Separate the song first; the analysis works on its stems.")));

        div()
            .v_flex()
            .gap_6()
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(div().text_sm().child("Stems"))
                    .child(div().text_xs().text_color(muted_fg).child(
                        "Each model keeps its own stems, so you can switch between them. \
                         Separating again replaces that model's stems.",
                    ))
                    .child(rows),
            )
            .child(analysis)
            .into_any_element()
    }

    // ---- mixer ----------------------------------------------------------------------------

    /// Pushes the mixer state to the engine; `persist` saves that stem (or all with `usize::MAX`).
    /// Sets a stem's volume from outside the slider (typed value, reset) and saves it.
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
        if let Some(which) = persist {
            for (i, s) in self.stems.iter().enumerate() {
                if (which == usize::MAX || which == i)
                    && let Err(e) = self
                        .backend
                        .store
                        .update_stem_mix(s.id, s.gain_db, s.muted, s.soloed)
                {
                    eprintln!("could not save mixer state: {e:#}");
                }
            }
        }
    }

    fn is_audible(&self, i: usize) -> bool {
        let any_solo = self.stems.iter().any(|s| s.soloed);
        let s = &self.stems[i];
        !s.muted && (!any_solo || s.soloed)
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

    fn snapped(&self, t: f64, modifiers: &Modifiers) -> f64 {
        let t = if modifiers.shift {
            t
        } else {
            self.tempo.snap(t, self.pps, MIN_GRID_PX)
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

    fn zoom_by(&mut self, factor: f64, anchor_x: f32) {
        let t = self.time_at(anchor_x);
        self.pps *= factor;
        self.pps = self.pps.clamp(self.min_pps(), 4000.0);
        self.scroll_s = t - anchor_x as f64 / self.pps;
        self.clamp_view();
    }

    // ---- transport ------------------------------------------------------------------------

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, LoadState::Ready) {
            return;
        }
        let t = &self.backend.transport;
        if t.is_playing() {
            t.pause()
        } else {
            t.play()
        }
        cx.notify();
    }

    fn seek_by(&mut self, delta_s: f64, cx: &mut Context<Self>) {
        if !matches!(self.state, LoadState::Ready) {
            return;
        }
        let t = &self.backend.transport;
        t.seek((t.position_s() + delta_s).clamp(0.0, self.duration_s));
        cx.notify();
    }

    /// Flips mute (or solo) of stem `i`; does nothing if the song has fewer stems.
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

    fn select_event(&mut self, bar: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_event_bar = Some(bar);
        self.selected_section = None;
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
        if let Some(bar) = self.selected_event_bar.take() {
            self.tempo.remove_events_at(bar);
            self.save_tempo();
            cx.notify();
        }
    }

    fn set_downbeat_at_playhead(&mut self, cx: &mut Context<Self>) {
        self.tempo
            .set_first_downbeat(self.backend.transport.position_s());
        self.save_tempo();
        cx.notify();
    }

    // ---- sections -------------------------------------------------------------------------

    fn select_section(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(section) = self.sections.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        self.selected_section = Some(id);
        self.selected_event_bar = None;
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

    fn delete_selected_section(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_section.take() {
            self.sections.retain(|s| s.id != id);
            if let Err(e) = self.backend.store.delete_section(id) {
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
            anchor_s: self.snapped(self.time_at(x), &event.modifiers),
            moved: false,
            new_section,
        });
    }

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
        let xs = ((section.start_s - self.scroll_s) * self.pps) as f32;
        let xe = ((section.end_s - self.scroll_s) * self.pps) as f32;
        let wide_enough = xe - xs > EDGE_GRAB_PX * 3.0;
        let section_start = section.start_s;
        self.select_section(id, window, cx);
        if wide_enough && (x - xs).abs() <= EDGE_GRAB_PX {
            self.drag = Some(Drag::SectionEdge {
                id,
                start_edge: true,
            });
        } else if wide_enough && (x - xe).abs() <= EDGE_GRAB_PX {
            self.drag = Some(Drag::SectionEdge {
                id,
                start_edge: false,
            });
        } else if self.backend.transport.is_playing() {
            // Choosing a section while the song plays jumps to it; grabbing an edge to resize
            // it does not.
            self.backend.transport.seek(section_start);
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The button was released outside the window.
            self.drag = None;
            return;
        }
        let x = self.lane_x(event.position);
        let t = self.snapped(self.time_at(x), &event.modifiers);
        match self.drag.as_mut() {
            Some(Drag::Range {
                anchor_x,
                anchor_s,
                moved,
                ..
            }) => {
                if !*moved && (x - *anchor_x).abs() < 4.0 {
                    return;
                }
                *moved = true;
                let (a, b) = (anchor_s.min(t), anchor_s.max(t));
                self.selected_section = None;
                self.selection = Some((a, b));
            }
            Some(Drag::SectionEdge { id, start_edge }) => {
                let (id, start_edge) = (*id, *start_edge);
                if let Some(section) = self.sections.iter_mut().find(|s| s.id == id) {
                    if start_edge {
                        section.start_s = t.min(section.end_s - 0.05);
                    } else {
                        section.end_s = t.max(section.start_s + 0.05);
                    }
                    self.selection = Some((section.start_s, section.end_s));
                }
            }
            None => {}
        }
        cx.notify();
    }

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
                    // Plain click: move the playhead, drop the selection.
                    let t = self
                        .time_at(self.lane_x(event.position))
                        .clamp(0.0, self.duration_s);
                    self.selected_section = None;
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
            Some(Drag::SectionEdge { id, .. }) => {
                if let Some(section) = self.sections.iter().find(|s| s.id == id) {
                    if let Err(e) = self.backend.store.update_section(section) {
                        eprintln!("could not save section: {e:#}");
                    }
                    let range = (section.start_s, section.end_s);
                    self.set_selection(Some(range));
                }
                self.sections
                    .sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
            }
            None => return,
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(24.0));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if event.modifiers.control || event.modifiers.platform {
            let factor = (dy as f64 * 0.01).exp();
            self.zoom_by(factor, self.lane_x(event.position).max(0.0));
        } else {
            let d = if dx.abs() > dy.abs() { dx } else { dy };
            self.scroll_s -= d as f64 / self.pps;
            self.clamp_view();
        }
        cx.notify();
    }

    // ---- rendering ------------------------------------------------------------------------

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
                            move |bounds, _, _| bounds_cell.set(bounds),
                            move |bounds, _, window, _| p.paint(bounds, window, true, true),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(labels),
            )
    }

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
        let markers: Vec<_> = self
            .tempo
            .event_bars()
            .into_iter()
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
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.select_event(bar, window, cx);
                            }),
                        )
                        .child(parts.join("  ")),
                )
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            .child(self.header_cell("Tempo · Time signature", TEMPO_H, cx))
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
                    .children(markers),
            )
    }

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
                        .px_1p5()
                        .h_flex()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                this.on_section_mouse_down(id, e, window, cx)
                            }),
                        )
                        .child(div().truncate().child(s.name.clone())),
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

    fn render_chords_lane(&self, paint: &LanePaint, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, fg) = (theme.border, theme.foreground);
        let width = self.lane_width();
        let blocks: Vec<_> = self
            .chords
            .iter()
            .filter_map(|c| {
                let (x0, x1) = (paint.x(c.start_s), paint.x(c.end_s));
                if x1 < 0.0 || x0 > width || x1 - x0 < 1.0 {
                    return None;
                }
                let color = chord_color(&c.label);
                // Zoomed out, chords are too narrow to name: a quiet strip of colour instead of
                // a row of tiny boxes.
                if x1 - x0 < MIN_CHORD_LABEL_PX {
                    return Some(
                        div()
                            .absolute()
                            .left(px(x0))
                            .bottom(px(4.0))
                            .w(px(x1 - x0))
                            .h(px(4.0))
                            .bg(color.opacity(0.45)),
                    );
                }
                let block = div()
                    .absolute()
                    .left(px(x0))
                    .top(px(3.0))
                    .w(px(x1 - x0 - 1.0))
                    .h(px(CHORD_H - 7.0))
                    .overflow_hidden()
                    .rounded_sm()
                    .bg(color.opacity(0.28))
                    .text_xs()
                    .text_color(fg)
                    .h_flex()
                    .px_1();
                Some(block.child(c.label.clone()))
            })
            .collect();
        let p = paint.clone();
        div()
            .h_flex()
            .child(self.header_cell("Chords", CHORD_H, cx))
            .child(
                div()
                    .id("chords-lane")
                    .relative()
                    .flex_1()
                    .h(px(CHORD_H))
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
                    .children(blocks),
            )
    }

    /// What the analysis found about the open song, as label and value.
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
            out.push(("Peak", format!("{:.1} dBFS", a.peak_db)));
        }
        if !self.chords.is_empty() {
            out.push(("Chords", format!("{} changes", self.chords.len())));
        }
        out
    }

    fn render_track(
        &self,
        i: usize,
        paint: &LanePaint,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, bg) = (theme.border, theme.muted_foreground, theme.background);
        let stem = &self.stems[i];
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

        let header = div()
            .w(px(HEADER_W))
            .h_full()
            .flex_shrink_0()
            .v_flex()
            .justify_center()
            .gap_2()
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
                    .child({
                        let b = Button::new(("mute", i))
                            .xsmall()
                            .label("M")
                            .tooltip(format!("Mute ({})", i + 1));
                        (if stem.muted { b.warning() } else { b }).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(s) = this.stems.get_mut(i) {
                                    s.muted = !s.muted;
                                }
                                this.apply_mix(Some(i));
                                cx.notify();
                            },
                        ))
                    })
                    .child({
                        let b = Button::new(("solo", i))
                            .xsmall()
                            .label("S")
                            .tooltip(format!("Solo (Alt+{})", i + 1));
                        (if stem.soloed { b.primary() } else { b }).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(s) = this.stems.get_mut(i) {
                                    s.soloed = !s.soloed;
                                }
                                this.apply_mix(Some(i));
                                cx.notify();
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        div()
                            .id(("gain-slider", i))
                            .flex_1()
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(
                                    "Double-click to reset to 0 dB",
                                )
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
                    .child(div().text_xs().text_color(muted_fg).child("dB")),
            );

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
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let mid = bounds.origin.y + px(h / 2.0);
                        let half = h / 2.0 - 3.0;
                        let frames_per_px = rate / p.pps;
                        // grid below the waveform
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
                        let mut x = 0.0f32;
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
                                    color,
                                ));
                            }
                            x += 1.0;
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
            );

        div()
            .h_flex()
            .flex_1()
            .min_h(px(56.0))
            .max_h(px(180.0))
            .child(header)
            .child(lane)
    }

    fn render_transport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg) = (theme.border, theme.muted_foreground);
        let t = &self.backend.transport;
        let ready = matches!(self.state, LoadState::Ready);
        let pos = t.position_s();
        let musical = self.tempo.position_at(pos);
        let title = self
            .track
            .as_ref()
            .map(|t| {
                if t.artist.is_empty() {
                    t.title.clone()
                } else {
                    format!("{} — {}", t.title, t.artist)
                }
            })
            .unwrap_or_default();
        // The detected key rides along with the title; the rest is in the song data dialog
        // (the tempo is in the tempo lane, where it can differ from the detected one).
        let title = match self.analysis_facts().into_iter().find(|f| f.0 == "Key") {
            Some((_, key)) => format!("{title}  ·  {key}"),
            None => title,
        };

        let mut bar = div()
            .h_flex()
            .h(px(46.0))
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new("play")
                    .small()
                    .primary()
                    .label(if t.is_playing() { "Pause" } else { "Play" })
                    .tooltip("Space")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                Button::new("rewind")
                    .small()
                    .label("Rewind")
                    .tooltip("Back to start (Home)")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.backend
                            .transport
                            .seek(this.selection.map(|s| s.0).unwrap_or(0.0));
                        cx.notify();
                    })),
            )
            .child(div().w(px(64.0)).text_sm().child(format_time(pos)))
            .child(
                div()
                    .w(px(72.0))
                    .text_sm()
                    .text_color(muted_fg)
                    .child(format!(
                        "{}.{}",
                        musical.bar + 1,
                        musical.beat.floor() as i64 + 1
                    )),
            )
            .child(
                Button::new("zoom-out")
                    .small()
                    .label("−")
                    .tooltip("Zoom out (-)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_by(1.0 / 1.5, this.lane_width() / 2.0);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("zoom-in")
                    .small()
                    .label("+")
                    .tooltip("Zoom in (+)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_by(1.5, this.lane_width() / 2.0);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("zoom-fit")
                    .small()
                    .label("Fit")
                    .tooltip("Show the whole song (F)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.zoom_fit();
                        cx.notify();
                    })),
            );

        if let Some((a, b)) = self.selection {
            bar = bar.child(div().text_xs().text_color(muted_fg).child(format!(
                "Loop {} – {}",
                format_time(a),
                format_time(b)
            )));
        }
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(muted_fg)
                .child(title),
        );
        // One slot for what is going on in the background, then the door to everything that
        // is derived from the song (stems, analysis), which lives in a dialog.
        if let Some(track) = &self.track {
            let separation = self.backend.jobs.find(&Backend::separation_key(track.id));
            let analysis = self.backend.jobs.find(&Backend::analysis_key(track.id));
            let percent = |j: &stemsep_core::jobs::JobSnapshot| {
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
                        Some((format!("Analysing…{}", percent(j)), muted_fg))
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
                    .label("Song data")
                    .tooltip(format!(
                        "Stems and analysis: switch model, separate, analyse ({})",
                        crate::shortcut("R")
                    ))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_stems_dialog(window, cx)),
                    ),
            );
        }

        // Inspector for the selected tempo event / section.
        if let Some(event_bar) = self.selected_event_bar {
            bar = bar
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(format!("Bar {}", event_bar + 1)),
                )
                .child(div().w(px(76.0)).child(Input::new(&self.bpm_input).small()))
                .child(
                    div()
                        .w(px(64.0))
                        .child(Input::new(&self.signature_input).small()),
                )
                .child(
                    Button::new("delete-event")
                        .small()
                        .label("Delete")
                        .disabled(event_bar == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.delete_selected_event(cx))),
                );
        } else if self.selected_section.is_some() {
            bar = bar
                .child(
                    div()
                        .w(px(180.0))
                        .child(Input::new(&self.section_input).small()),
                )
                .child(
                    Button::new("delete-section")
                        .small()
                        .label("Delete")
                        .on_click(cx.listener(|this, _, _, cx| this.delete_selected_section(cx))),
                );
        }
        bar.child(
            Button::new("downbeat")
                .small()
                .label("Set bar 1 here")
                .tooltip("Bar 1 starts at the playhead")
                .disabled(!ready)
                .on_click(cx.listener(|this, _, _, cx| this.set_downbeat_at_playhead(cx))),
        )
    }

    fn render_placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let base = div()
            .flex_1()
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
                        let mut status = if j.status == JobStatus::Queued {
                            "Waiting for other songs…".to_string()
                        } else {
                            j.message.clone()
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
                            Button::new("separate")
                                .primary()
                                .label(format!("Separate with {model}"))
                                .on_click(cx.listener(|this, _, _, cx| this.start_separation(cx))),
                        )
                        .into_any_element()
                    }
                }
            }
        }
    }
}

/// One colour per chord root, minor chords a little darker.
fn chord_color(label: &str) -> Hsla {
    const ROOTS: [&str; 12] = [
        "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
    ];
    let minor = label.ends_with('m');
    let root = label.trim_end_matches('m');
    let index = ROOTS.iter().position(|r| *r == root).unwrap_or(0);
    // Step through the circle of fifths so that related chords get neighbouring hues.
    hsla(
        (index * 7 % 12) as f32 / 12.0,
        0.6,
        if minor { 0.45 } else { 0.6 },
        1.0,
    )
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

impl Render for DawView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let paint = self.lane_paint(cx);

        let mut timeline = div()
            .id("timeline")
            .track_focus(&self.focus)
            .on_scroll(cx.listener(Self::on_scroll))
            .flex_1()
            .min_h_0()
            .v_flex();

        if self.track.is_some() {
            timeline = timeline
                .child(self.render_ruler(&paint, cx))
                .child(self.render_tempo_lane(&paint, cx))
                .child(self.render_sections_lane(&paint, cx));
            if !self.chords.is_empty() {
                timeline = timeline.child(self.render_chords_lane(&paint, cx));
            }
        }
        if ready {
            for i in 0..self.stems.len() {
                timeline = timeline.child(self.render_track(i, &paint, cx));
            }
        } else {
            timeline = timeline.child(self.render_placeholder(cx));
        }

        div()
            .id("daw")
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(bg)
            .text_color(fg)
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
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
    }
}
