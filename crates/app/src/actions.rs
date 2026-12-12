//! Everything the app can be told to do, in one list: each action with its name, where it
//! applies and its default shortcuts. The search in the title bar, the shortcuts page,
//! the tooltips and the keyboard and MIDI handling all read this list, so an action is
//! added here once and is then found, shown and bound everywhere.
//!
//! The app's shortcuts do not go through gpui's key bindings: `Shortcuts` maps triggers
//! (a key combination or a MIDI event) to actions, can be changed while the app runs, and
//! is asked by the window root for every keystroke that no text field, list or dialog
//! took (`Shell::on_keystroke` in `main.rs`). What an action does is in `run_action` of
//! the view it belongs to.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use gpui_kit::{App, Global, KeyContext, Keystroke};
use stemsep_core::store::TrackOrder;

/// One thing the app can be told to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionId {
    // Playback
    TogglePlay,
    Rewind,
    SeekBack,
    SeekForward,
    ClearSelection,
    ToggleClick,
    ToggleCountIn,
    Slower,
    Faster,
    ResetSpeed,
    PitchDown,
    PitchUp,
    ResetPitch,
    // View
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ToggleNotes,
    ToggleLyrics,
    ToggleSidebar,
    // Song
    OpenStems,
    ShowStemsFolder,
    // Markers
    EditChord,
    AddChord,
    EditSection,
    AddSection,
    EditSignature,
    AddSignature,
    BarOneHere,
    NudgeEarlier,
    NudgeLater,
    ShortenMarker,
    LengthenMarker,
    DeleteMarker,
    // Mixer; the number is the track, counted from 0.
    MuteStem(u8),
    SoloStem(u8),
    // Library
    FocusSearch,
    RescanLibrary,
    AddFolder,
    OpenStorage,
    SortLibrary(TrackOrder),
    // Queue
    ToggleQueue,
    QueueClose,
    QueuePrevious,
    QueueNext,
    QueueCancel,
    // App
    OpenSettings,
    OpenShortcuts,
    Quit,
    SettingsCancel,
    SettingsSave,
    ShortcutsClose,
}

/// Where an action applies. A shortcut only works there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Everywhere in the window.
    App,
    /// The main screen: library, queue and song.
    Main,
    /// While the queue has the keyboard.
    Queue,
    /// The settings screen.
    Settings,
    /// The shortcuts page.
    Shortcuts,
}

impl Scope {
    /// For the shortcuts page; nothing for the main screen, where most actions live.
    pub fn note(self) -> Option<&'static str> {
        match self {
            Scope::App | Scope::Main => None,
            Scope::Queue => Some("while the queue has the keyboard"),
            Scope::Settings => Some("on the settings screen"),
            Scope::Shortcuts => Some("on this page"),
        }
    }

    /// Whether a shortcut in `self` and one in `other` can be meant at the same moment
    /// with nothing to tell them apart. (The queue's keys win over the main screen's.)
    fn clashes_with(self, other: Scope) -> bool {
        self == other || self == Scope::App || other == Scope::App
    }
}

/// The scopes that apply for a focus, from its key contexts; the most specific first.
pub fn scopes_of(stack: &[KeyContext]) -> Vec<Scope> {
    let has = |name: &str| stack.iter().any(|c| c.contains(name));
    let mut scopes = Vec::new();
    if has("Queue") {
        scopes.push(Scope::Queue);
    }
    if has("Workspace") {
        scopes.push(Scope::Main);
    }
    if has("Settings") {
        scopes.push(Scope::Settings);
    }
    if has("Shortcuts") {
        scopes.push(Scope::Shortcuts);
    }
    scopes.push(Scope::App);
    scopes
}

/// True while the keyboard belongs to a text field, where plain keys must type.
pub fn typing(stack: &[KeyContext]) -> bool {
    stack.iter().any(|c| c.contains("Input"))
}

pub struct ActionInfo {
    pub id: ActionId,
    /// The name in the settings file. Never changes once released.
    pub key: String,
    /// What the user reads.
    pub name: String,
    pub group: &'static str,
    pub scope: Scope,
    defaults: Vec<&'static str>,
}

/// Every action, in the order the shortcuts page lists them.
pub fn all() -> &'static [ActionInfo] {
    static ALL: LazyLock<Vec<ActionInfo>> = LazyLock::new(build);
    &ALL
}

pub fn info(id: ActionId) -> &'static ActionInfo {
    all()
        .iter()
        .find(|a| a.id == id)
        .expect("every action is in the list")
}

fn build() -> Vec<ActionInfo> {
    use ActionId::*;
    use Scope::*;
    let mut list = Vec::new();
    let mut add = |id, key: &str, name: &str, group, scope, defaults: &[&'static str]| {
        list.push(ActionInfo {
            id,
            key: key.to_string(),
            name: name.to_string(),
            group,
            scope,
            defaults: defaults.to_vec(),
        });
    };
    let g = "Playback";
    add(TogglePlay, "play", "Play or pause", g, Main, &["space"]);
    add(
        Rewind,
        "rewind",
        "Back to the first beat",
        g,
        Main,
        &["home"],
    );
    add(SeekBack, "seek-back", "Jump back", g, Main, &["left"]);
    add(
        SeekForward,
        "seek-forward",
        "Jump forward",
        g,
        Main,
        &["right"],
    );
    add(
        ClearSelection,
        "clear-selection",
        "Clear the loop and the selection",
        g,
        Main,
        &["escape"],
    );
    add(
        ToggleClick,
        "metronome",
        "Metronome on or off",
        g,
        Main,
        &["k"],
    );
    add(
        ToggleCountIn,
        "count-in",
        "Count-in on or off",
        g,
        Main,
        &["shift-k"],
    );
    add(Slower, "slower", "Play slower", g, Main, &[","]);
    add(Faster, "faster", "Play faster", g, Main, &["."]);
    add(
        ResetSpeed,
        "reset-speed",
        "Play at the recorded speed",
        g,
        Main,
        &[],
    );
    add(
        PitchDown,
        "pitch-down",
        "Pitch a semitone down",
        g,
        Main,
        &["shift-down"],
    );
    add(
        PitchUp,
        "pitch-up",
        "Pitch a semitone up",
        g,
        Main,
        &["shift-up"],
    );
    add(
        ResetPitch,
        "reset-pitch",
        "Play at the recorded pitch",
        g,
        Main,
        &[],
    );

    let g = "View";
    add(ZoomIn, "zoom-in", "Zoom in", g, Main, &["=", "+"]);
    add(ZoomOut, "zoom-out", "Zoom out", g, Main, &["-"]);
    add(ZoomFit, "zoom-fit", "Show the whole song", g, Main, &["f"]);
    add(
        ToggleNotes,
        "notes",
        "Show or hide the notes of all tracks",
        g,
        Main,
        &["n"],
    );
    add(
        ToggleLyrics,
        "lyrics",
        "Show or hide the lyrics",
        g,
        Main,
        &["l"],
    );
    add(
        ToggleSidebar,
        "sidebar",
        "Show or hide the library",
        g,
        Main,
        &["primary-b"],
    );

    let g = "Song";
    add(
        OpenStems,
        "analysis",
        "Analysis: stems, analysis, notes and lyrics of the song",
        g,
        Main,
        &["primary-r"],
    );
    add(
        ShowStemsFolder,
        "stems-folder",
        "Show the stems folder",
        g,
        Main,
        &["primary-shift-r"],
    );

    let g = "Markers";
    add(
        EditChord,
        "edit-chord",
        "Edit the chord at the playhead",
        g,
        Main,
        &["c"],
    );
    add(
        AddChord,
        "add-chord",
        "Add a chord at the playhead",
        g,
        Main,
        &["shift-c"],
    );
    add(
        EditSection,
        "edit-section",
        "Edit the section at the playhead",
        g,
        Main,
        &["s"],
    );
    add(
        AddSection,
        "add-section",
        "Add a section at the playhead",
        g,
        Main,
        &["shift-s"],
    );
    add(
        EditSignature,
        "edit-tempo",
        "Edit tempo and time signature at the playhead",
        g,
        Main,
        &["t"],
    );
    add(
        AddSignature,
        "add-tempo",
        "Add a tempo or time signature change at the playhead",
        g,
        Main,
        &["shift-t"],
    );
    add(
        BarOneHere,
        "bar-one",
        "Bar 1 starts at the playhead",
        g,
        Main,
        &["b"],
    );
    add(
        NudgeEarlier,
        "nudge-earlier",
        "Move the selected marker earlier",
        g,
        Main,
        &["alt-left"],
    );
    add(
        NudgeLater,
        "nudge-later",
        "Move the selected marker later",
        g,
        Main,
        &["alt-right"],
    );
    add(
        ShortenMarker,
        "shorten-marker",
        "Shorten the selected marker",
        g,
        Main,
        &["alt-shift-left"],
    );
    add(
        LengthenMarker,
        "lengthen-marker",
        "Lengthen the selected marker",
        g,
        Main,
        &["alt-shift-right"],
    );
    add(
        DeleteMarker,
        "delete-marker",
        "Delete the selected marker",
        g,
        Main,
        &["delete", "backspace"],
    );

    const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
    const ALT_DIGITS: [&str; 9] = [
        "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7", "alt-8", "alt-9",
    ];
    for i in 0..9u8 {
        let n = i as usize;
        add(
            MuteStem(i),
            &format!("mute-{}", n + 1),
            &format!("Mute track {}", n + 1),
            "Mixer",
            Main,
            &[DIGITS[n]],
        );
    }
    for i in 0..9u8 {
        let n = i as usize;
        add(
            SoloStem(i),
            &format!("solo-{}", n + 1),
            &format!("Solo track {}", n + 1),
            "Mixer",
            Main,
            &[ALT_DIGITS[n]],
        );
    }

    let g = "Library";
    add(
        FocusSearch,
        "search",
        "Search songs and actions",
        g,
        Main,
        &["primary-f"],
    );
    add(
        RescanLibrary,
        "rescan",
        "Rescan the library folders",
        g,
        Main,
        &[],
    );
    add(
        AddFolder,
        "add-folder",
        "Add a folder to the library…",
        g,
        Main,
        &[],
    );
    add(
        OpenStorage,
        "storage",
        "Storage: disk usage, models, removing stems",
        g,
        Main,
        &[],
    );

    for (order, name) in [
        (TrackOrder::Title, "Sort the library by title"),
        (TrackOrder::Artist, "Sort the library by artist"),
        (TrackOrder::Album, "Sort the library by album"),
        (
            TrackOrder::Added,
            "Sort the library by when songs were added",
        ),
    ] {
        add(
            SortLibrary(order),
            &format!("sort-{}", order.key()),
            name,
            g,
            Main,
            &[],
        );
    }

    let g = "Queue";
    add(
        ToggleQueue,
        "queue",
        "Move the keyboard to the queue and back",
        g,
        Main,
        &["primary-j"],
    );
    add(
        QueuePrevious,
        "queue-previous",
        "Select the task above",
        g,
        Queue,
        &["up"],
    );
    add(
        QueueNext,
        "queue-next",
        "Select the task below",
        g,
        Queue,
        &["down"],
    );
    add(
        QueueCancel,
        "queue-cancel",
        "Cancel the selected task",
        g,
        Queue,
        &["delete", "backspace"],
    );
    add(
        QueueClose,
        "queue-close",
        "Leave the queue",
        g,
        Queue,
        &["escape"],
    );

    let g = "App";
    add(
        OpenSettings,
        "settings",
        "Settings",
        g,
        Main,
        &["primary-,"],
    );
    add(
        OpenShortcuts,
        "shortcuts",
        "Keyboard and MIDI shortcuts",
        g,
        Main,
        &["f1"],
    );
    add(Quit, "quit", "Quit", g, App, &["primary-q"]);
    add(
        SettingsSave,
        "settings-save",
        "Save the settings",
        g,
        Settings,
        &["primary-s"],
    );
    add(
        SettingsCancel,
        "settings-cancel",
        "Leave the settings without saving",
        g,
        Settings,
        &["escape"],
    );
    add(
        ShortcutsClose,
        "shortcuts-close",
        "Leave the shortcuts page",
        g,
        Shortcuts,
        &["escape"],
    );
    list
}

/// A key with its modifiers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    /// Lower case, as gpui names keys: `a`, `space`, `left`, `f1`, `,`.
    pub key: String,
}

impl KeyCombo {
    /// The combination a keystroke stands for; `None` for a modifier pressed alone.
    pub fn from_keystroke(keystroke: &Keystroke) -> Option<Self> {
        let key = keystroke.key.to_lowercase();
        if key.is_empty()
            || matches!(
                key.as_str(),
                "shift" | "control" | "alt" | "platform" | "function"
            )
        {
            return None;
        }
        Some(Self {
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            shift: keystroke.modifiers.shift,
            cmd: keystroke.modifiers.platform,
            key,
        })
    }

    /// What the keystroke typed, as a combination, if that differs from its key: on a US
    /// keyboard Shift with `=` is `+`, and a shortcut on `+` means that too.
    pub fn typed(keystroke: &Keystroke) -> Option<Self> {
        let typed = keystroke.key_char.as_ref()?;
        if typed.eq_ignore_ascii_case(&keystroke.key) || typed.trim().is_empty() {
            return None;
        }
        Some(Self {
            ctrl: keystroke.modifiers.control,
            alt: false,
            shift: false,
            cmd: keystroke.modifiers.platform,
            key: typed.to_lowercase(),
        })
    }

    /// Whether it does something other than type in a text field.
    pub fn works_while_typing(&self) -> bool {
        self.ctrl || self.cmd || (self.key.len() > 1 && self.key.starts_with('f'))
    }

    fn parse(text: &str) -> Option<Self> {
        let mut combo = Self {
            ctrl: false,
            alt: false,
            shift: false,
            cmd: false,
            key: String::new(),
        };
        let mut rest = text;
        while let Some((modifier, after)) = rest.split_once('-') {
            // "-" itself is a key: "ctrl--".
            if after.is_empty() {
                break;
            }
            match modifier {
                "ctrl" => combo.ctrl = true,
                "alt" => combo.alt = true,
                "shift" => combo.shift = true,
                "cmd" => combo.cmd = true,
                // The platform's main modifier, for the defaults.
                "primary" if cfg!(target_os = "macos") => combo.cmd = true,
                "primary" => combo.ctrl = true,
                _ => break,
            }
            rest = after;
        }
        if rest.is_empty() {
            return None;
        }
        combo.key = rest.to_lowercase();
        Some(combo)
    }

    fn write(&self) -> String {
        let mut out = String::new();
        for (on, name) in [
            (self.ctrl, "ctrl-"),
            (self.alt, "alt-"),
            (self.shift, "shift-"),
            (self.cmd, "cmd-"),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(&self.key);
        out
    }

    fn label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (on, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.cmd, "Cmd"),
        ] {
            if on {
                parts.push(name.to_string());
            }
        }
        parts.push(match self.key.as_str() {
            "space" => "Space".into(),
            "escape" => "Esc".into(),
            "delete" => "Del".into(),
            "backspace" => "Backspace".into(),
            "enter" => "Enter".into(),
            "tab" => "Tab".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            "pageup" => "Page Up".into(),
            "pagedown" => "Page Down".into(),
            "left" => "Left".into(),
            "right" => "Right".into(),
            "up" => "Up".into(),
            "down" => "Down".into(),
            key => key.to_uppercase(),
        });
        parts.join("+")
    }
}

/// Something a MIDI device sends that can stand for an action. Channel and device are not
/// told apart: a foot switch works wherever it is plugged in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MidiTrigger {
    /// A key or pad pressed.
    Note(u8),
    /// A controller moved into its upper half: a pedal pressed, a button pushed.
    Control(u8),
    Program(u8),
}

impl MidiTrigger {
    fn label(self) -> String {
        match self {
            MidiTrigger::Note(n) => {
                const NAMES: [&str; 12] = [
                    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
                ];
                // Middle C, note 60, is C4.
                format!("MIDI note {}{}", NAMES[n as usize % 12], n as i32 / 12 - 1)
            }
            MidiTrigger::Control(n) => format!("MIDI controller {n}"),
            MidiTrigger::Program(n) => format!("MIDI program {}", n as u32 + 1),
        }
    }
}

/// What sets an action off.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    Key(KeyCombo),
    Midi(MidiTrigger),
}

impl Trigger {
    /// Reads the form used in the settings file: `ctrl-shift-k`, `midi:note:60`,
    /// `midi:control:64`, `midi:program:0`.
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(midi) = text.strip_prefix("midi:") {
            let (kind, number) = midi.split_once(':')?;
            let number: u8 = number.parse().ok().filter(|n| *n < 128)?;
            return Some(Trigger::Midi(match kind {
                "note" => MidiTrigger::Note(number),
                "control" => MidiTrigger::Control(number),
                "program" => MidiTrigger::Program(number),
                _ => return None,
            }));
        }
        KeyCombo::parse(text).map(Trigger::Key)
    }

    pub fn write(&self) -> String {
        match self {
            Trigger::Key(combo) => combo.write(),
            Trigger::Midi(MidiTrigger::Note(n)) => format!("midi:note:{n}"),
            Trigger::Midi(MidiTrigger::Control(n)) => format!("midi:control:{n}"),
            Trigger::Midi(MidiTrigger::Program(n)) => format!("midi:program:{n}"),
        }
    }

    /// For reading: "Ctrl+Shift+K", "MIDI note C4".
    pub fn label(&self) -> String {
        match self {
            Trigger::Key(combo) => combo.label(),
            Trigger::Midi(midi) => midi.label(),
        }
    }

    pub fn is_midi(&self) -> bool {
        matches!(self, Trigger::Midi(_))
    }
}

/// The shortcuts in use: the defaults, with what the user changed.
pub struct Shortcuts {
    triggers: HashMap<ActionId, Vec<Trigger>>,
}

impl Global for Shortcuts {}

fn defaults_of(info: &ActionInfo) -> Vec<Trigger> {
    info.defaults
        .iter()
        .filter_map(|text| Trigger::parse(text))
        .collect()
}

impl Shortcuts {
    /// `changed` is what the settings file holds: for each action that does not have its
    /// default shortcuts, all of its shortcuts. Unknown names and unreadable shortcuts
    /// (from a newer version, or a typo) are left out.
    pub fn new(changed: &BTreeMap<String, Vec<String>>) -> Self {
        let triggers = all()
            .iter()
            .map(|info| {
                let triggers = match changed.get(&info.key) {
                    Some(list) => list.iter().filter_map(|t| Trigger::parse(t)).collect(),
                    None => defaults_of(info),
                };
                (info.id, triggers)
            })
            .collect();
        Self { triggers }
    }

    /// For the settings file: see `new`.
    pub fn changed(&self) -> BTreeMap<String, Vec<String>> {
        all()
            .iter()
            .filter(|info| !self.is_default(info.id))
            .map(|info| {
                (
                    info.key.clone(),
                    self.of(info.id).iter().map(Trigger::write).collect(),
                )
            })
            .collect()
    }

    pub fn of(&self, id: ActionId) -> &[Trigger] {
        self.triggers.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn is_default(&self, id: ActionId) -> bool {
        self.of(id) == defaults_of(info(id))
    }

    pub fn reset(&mut self, id: ActionId) {
        self.triggers.insert(id, defaults_of(info(id)));
    }

    pub fn remove(&mut self, id: ActionId, trigger: &Trigger) {
        if let Some(list) = self.triggers.get_mut(&id) {
            list.retain(|t| t != trigger);
        }
    }

    /// Gives `trigger` to an action, taking it from the actions it would clash with.
    /// Returns those.
    pub fn assign(&mut self, id: ActionId, trigger: Trigger) -> Vec<ActionId> {
        let scope = info(id).scope;
        let mut taken = Vec::new();
        for other in all() {
            if other.id != id
                && other.scope.clashes_with(scope)
                && self.of(other.id).contains(&trigger)
            {
                self.remove(other.id, &trigger);
                taken.push(other.id);
            }
        }
        let list = self.triggers.entry(id).or_default();
        if !list.contains(&trigger) {
            list.push(trigger);
        }
        taken
    }

    /// The action a trigger stands for where `scopes` apply (the most specific first).
    pub fn find(&self, trigger: &Trigger, scopes: &[Scope]) -> Option<ActionId> {
        scopes.iter().find_map(|scope| {
            all()
                .iter()
                .find(|info| info.scope == *scope && self.of(info.id).contains(trigger))
                .map(|info| info.id)
        })
    }

    /// The first shortcut of an action, for a tooltip or the search: keys before MIDI.
    pub fn hint(&self, id: ActionId) -> Option<String> {
        let triggers = self.of(id);
        triggers
            .iter()
            .find(|t| !t.is_midi())
            .or(triggers.first())
            .map(Trigger::label)
    }
}

/// The first shortcut of an action, if it has one.
pub fn hint(id: ActionId, cx: &App) -> Option<String> {
    cx.try_global::<Shortcuts>().and_then(|s| s.hint(id))
}

/// A tooltip that names the action's shortcut: "Zoom in (+)".
pub fn tip(text: &str, id: ActionId, cx: &App) -> String {
    match hint(id, cx) {
        Some(hint) => format!("{text} ({hint})"),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Trigger {
        Trigger::parse(text).unwrap()
    }

    #[test]
    fn names_in_the_settings_file_are_unique_and_defaults_can_be_read() {
        let mut keys: Vec<&str> = all().iter().map(|a| a.key.as_str()).collect();
        keys.sort();
        let count = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), count);
        for info in all() {
            assert_eq!(defaults_of(info).len(), info.defaults.len(), "{}", info.key);
        }
    }

    #[test]
    fn no_two_defaults_clash() {
        let shortcuts = Shortcuts::new(&BTreeMap::new());
        for a in all() {
            for trigger in shortcuts.of(a.id) {
                for b in all() {
                    if a.id != b.id && a.scope.clashes_with(b.scope) {
                        assert!(
                            !shortcuts.of(b.id).contains(trigger),
                            "{} and {} share {}",
                            a.key,
                            b.key,
                            trigger.label()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn triggers_are_written_as_they_are_read() {
        for text in [
            "space",
            "ctrl-shift-k",
            "alt-1",
            "-",
            "ctrl--",
            "f1",
            "midi:note:60",
            "midi:control:64",
            "midi:program:0",
        ] {
            assert_eq!(key(text).write(), text);
        }
        assert_eq!(key("ctrl-shift-k").label(), "Ctrl+Shift+K");
        assert_eq!(key("escape").label(), "Esc");
        assert_eq!(key("midi:note:60").label(), "MIDI note C4");
        assert_eq!(key("midi:program:0").label(), "MIDI program 1");
        assert_eq!(Trigger::parse("midi:note:200"), None);
        assert_eq!(Trigger::parse("midi:wheel:1"), None);
        assert_eq!(Trigger::parse(""), None);
    }

    #[test]
    fn the_most_specific_scope_wins() {
        let shortcuts = Shortcuts::new(&BTreeMap::new());
        let escape = key("escape");
        assert_eq!(
            shortcuts.find(&escape, &[Scope::Queue, Scope::Main, Scope::App]),
            Some(ActionId::QueueClose)
        );
        assert_eq!(
            shortcuts.find(&escape, &[Scope::Main, Scope::App]),
            Some(ActionId::ClearSelection)
        );
        assert_eq!(
            shortcuts.find(&escape, &[Scope::Settings, Scope::App]),
            Some(ActionId::SettingsCancel)
        );
        // Nothing of the main screen works on the settings screen.
        assert_eq!(
            shortcuts.find(&key("space"), &[Scope::Settings, Scope::App]),
            None
        );
    }

    #[test]
    fn changes_are_kept_and_a_shortcut_belongs_to_one_action() {
        let mut shortcuts = Shortcuts::new(&BTreeMap::new());
        assert!(shortcuts.changed().is_empty());
        // A second shortcut and a MIDI pedal for play.
        assert!(shortcuts.assign(ActionId::TogglePlay, key("p")).is_empty());
        shortcuts.assign(ActionId::TogglePlay, key("midi:control:64"));
        // K is the metronome's: it moves to the count-in.
        let taken = shortcuts.assign(ActionId::ToggleCountIn, key("k"));
        assert_eq!(taken, [ActionId::ToggleClick]);
        assert!(shortcuts.of(ActionId::ToggleClick).is_empty());
        // The queue may use a key of the main screen: where it applies, it wins.
        assert!(
            shortcuts
                .assign(ActionId::QueueNext, key("space"))
                .is_empty()
        );

        let changed = shortcuts.changed();
        assert_eq!(changed["play"], ["space", "p", "midi:control:64"]);
        assert_eq!(changed["metronome"], Vec::<String>::new());
        let again = Shortcuts::new(&changed);
        let main = [Scope::Main, Scope::App];
        assert_eq!(again.find(&key("p"), &main), Some(ActionId::TogglePlay));
        assert_eq!(
            again.find(&key("midi:control:64"), &main),
            Some(ActionId::TogglePlay)
        );
        assert_eq!(again.find(&key("k"), &main), Some(ActionId::ToggleCountIn));
        assert_eq!(again.hint(ActionId::TogglePlay).as_deref(), Some("Space"));

        shortcuts.reset(ActionId::ToggleClick);
        assert!(shortcuts.is_default(ActionId::ToggleClick));
        // Names this version does not know are ignored.
        let odd = BTreeMap::from([("teleport".to_string(), vec!["x".to_string()])]);
        assert!(Shortcuts::new(&odd).changed().is_empty());
    }
}
