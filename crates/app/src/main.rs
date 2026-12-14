// No console window next to the app in Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod backend;
mod daw;
mod library;
mod midi;
mod queue_panel;
mod search_bar;
mod settings_view;
mod shortcuts_view;
mod storage_view;
mod wizard;

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{
    ActionId, KeyCombo, MidiTrigger, Shortcuts, Trigger, hint, scopes_of, typing,
};
use crate::backend::{Backend, BulkWork};
use crate::daw::DawView;
use crate::library::{LibraryPanel, OpenStorage, OpenTrack};
use crate::queue_panel::{QueueLeft, QueuePanel};
use crate::search_bar::{SearchBar, SearchEvent};
use crate::settings_view::{SettingsClosed, SettingsView};
use crate::shortcuts_view::{ShortcutsClosed, ShortcutsView};
use crate::storage_view::{StorageChanged, StorageView};
use crate::wizard::{SetupFinished, Wizard};
use gpui_kit::component::button::Button;
use stem_core::Settings;

/// An action was chosen in the search: the window root does it, as for a key.
struct RunAction(ActionId);

impl EventEmitter<RunAction> for Workspace {}

struct Workspace {
    backend: Rc<Backend>,
    /// Shown in the title bar by the window root.
    search: Entity<SearchBar>,
    library: Entity<LibraryPanel>,
    daw: Entity<DawView>,
    queue: Entity<QueuePanel>,
    storage: Entity<StorageView>,
    last_generation: u64,
    /// `Store::songs_generation` as of the last tick.
    last_songs: u64,
    was_active: bool,
    /// With `STEMSEP_LOG_IDLE`: whether the last tick found nothing left to wait for.
    was_idle: bool,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    #[profiling::function]
    fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(|cx| LibraryPanel::new(backend.clone(), window, cx));
        let daw = cx.new(|cx| DawView::new(backend.clone(), window, cx));
        let queue = cx.new(|cx| QueuePanel::new(backend.clone(), cx));
        let storage = cx.new(|_| StorageView::new(backend.clone()));
        let open_storage_sub =
            cx.subscribe_in(&library, window, |this, _, _: &OpenStorage, window, cx| {
                this.open_storage(window, cx)
            });
        let storage_sub = cx.subscribe_in(
            &storage,
            window,
            |this, _, _: &StorageChanged, window, cx| {
                this.library.update(cx, |library, cx| library.refresh(cx));
                this.daw.update(cx, |daw, cx| daw.songs_changed(window, cx));
            },
        );
        let search = cx.new(|cx| SearchBar::new(backend.clone(), window, cx));
        let search_sub = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &SearchEvent, window, cx| {
                // The keyboard goes back to the song either way.
                this.daw.update(cx, |daw, cx| daw.focus(window, cx));
                match event {
                    SearchEvent::Open(id) => {
                        let id = *id;
                        this.daw
                            .update(cx, |daw, cx| daw.open_track(id, window, cx));
                        this.library
                            .update(cx, |library, cx| library.show_opened(id, cx));
                    }
                    SearchEvent::Run(id) => cx.emit(RunAction(*id)),
                    SearchEvent::Left => {}
                }
            },
        );
        let queue_sub = cx.subscribe_in(&queue, window, |this, _, _: &QueueLeft, window, cx| {
            this.daw.update(cx, |daw, cx| daw.focus(window, cx));
        });
        let sub = cx.subscribe_in(
            &library,
            window,
            |this, _, event: &OpenTrack, window, cx| {
                let id = event.0;
                this.daw.update(cx, |daw, cx| {
                    daw.open_track(id, window, cx);
                    // Space plays the song that was just opened, also after a search.
                    daw.focus(window, cx);
                });
            },
        );

        // Poll background jobs: cheap, and keeps progress displays moving.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| this.tick(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        backend.scan_library();
        backend.watch_library();
        // The song open when the app was last used; for development, the one named instead.
        let last_song = backend.settings.borrow().last_song.clone();
        let open = match std::env::var("STEMSEP_OPEN_TRACK") {
            Ok(id) => id.parse::<i64>().ok(),
            Err(_) => last_song.and_then(|path| backend.store.track_id(&path).ok().flatten()),
        };
        if let Some(id) = open {
            daw.update(cx, |daw, cx| daw.open_track(id, window, cx));
            if std::env::var_os("STEMSEP_OPEN_STEMS_DIALOG").is_some() {
                let daw = daw.clone();
                cx.defer_in(window, move |_, window, cx| {
                    daw.update(cx, |daw, cx| daw.open_stems_dialog(window, cx))
                });
            }
        }
        // Shortcuts need the focus somewhere inside the workspace.
        daw.update(cx, |daw, cx| daw.focus(window, cx));
        Self {
            last_songs: backend.store.songs_generation(),
            backend,
            search,
            library,
            daw,
            queue,
            storage,
            last_generation: 0,
            was_active: false,
            was_idle: false,
            _subscriptions: vec![sub, queue_sub, open_storage_sub, storage_sub, search_sub],
        }
    }

    /// Does one of the main screen's actions (see `actions.rs`). What is not the
    /// workspace's own goes to the song view.
    #[profiling::function]
    fn run_action(&mut self, id: ActionId, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            ActionId::ToggleSidebar => self.toggle_sidebar(window, cx),
            ActionId::FocusSearch => self
                .search
                .update(cx, |search, cx| search.focus(window, cx)),
            ActionId::ToggleQueue => self.toggle_queue_focus(window, cx),
            ActionId::QueueClose
            | ActionId::QueuePrevious
            | ActionId::QueueNext
            | ActionId::QueueToggle
            | ActionId::QueueCancel => self.queue.update(cx, |queue, cx| queue.run_action(id, cx)),
            ActionId::RescanLibrary => self.backend.scan_library(),
            ActionId::SeparateLibrary => self
                .library
                .update(cx, |library, cx| library.work(BulkWork::Separate, cx)),
            ActionId::AnalyseLibrary => self
                .library
                .update(cx, |library, cx| library.work(BulkWork::Analyse, cx)),
            ActionId::SelectAllSongs => self
                .library
                .update(cx, |library, cx| library.select_all(cx)),
            ActionId::AddFolder => self
                .library
                .update(cx, |library, cx| library.add_folder(cx)),
            ActionId::OpenStorage => self.open_storage(window, cx),
            ActionId::SortLibrary(order) => self
                .library
                .update(cx, |library, cx| library.set_order(order, cx)),
            _ => self
                .daw
                .update(cx, |daw, cx| daw.run_action(id, window, cx)),
        }
    }

    fn open_storage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.storage.update(cx, |storage, cx| storage.opened(cx));
        let storage = self.storage.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Storage").w(px(720.0)).child(storage.clone())
        });
    }

    /// Gives the keyboard to the song view, where the shortcuts of the main screen work.
    fn focus_song(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.daw.update(cx, |daw, cx| daw.focus(window, cx));
    }

    fn sidebar_collapsed(&self) -> bool {
        self.backend.settings.borrow().sidebar_collapsed
    }

    /// Hides or shows the library and the queue. The choice is kept across launches.
    fn set_sidebar_collapsed(
        &mut self,
        collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_collapsed() == collapsed {
            return;
        }
        self.backend.settings.borrow_mut().sidebar_collapsed = collapsed;
        self.backend.save_settings();
        if collapsed {
            // The keyboard must not stay in a search field or queue that is no longer there.
            self.daw.update(cx, |daw, cx| daw.focus(window, cx));
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_sidebar_collapsed(!self.sidebar_collapsed(), window, cx);
    }

    /// Moves the keyboard into the queue, or back to the song view when it is there already.
    fn toggle_queue_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let queue = self.queue.read(cx);
        // Hidden while empty: then there is nothing to move the keyboard to.
        if queue.is_focused(window, cx) || !queue.shown() {
            self.daw.update(cx, |daw, cx| daw.focus(window, cx));
        } else {
            self.set_sidebar_collapsed(false, window, cx);
            self.queue.update(cx, |queue, cx| queue.focus(window, cx));
        }
        cx.notify();
    }

    #[profiling::function]
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backend.housekeeping();
        // Song folders deleted or changed behind the app's back: drop what was queued for
        // songs that were reset, and show every song as it is now.
        let songs = self.backend.store.songs_generation();
        if songs != self.last_songs {
            self.last_songs = songs;
            self.backend.songs_changed();
            self.library.update(cx, |library, cx| library.refresh(cx));
            self.daw.update(cx, |daw, cx| daw.songs_changed(window, cx));
        }
        let generation = self.backend.jobs.generation();
        let active = self.backend.jobs.has_active();
        if generation != self.last_generation {
            self.last_generation = generation;
            self.library.update(cx, |library, cx| library.refresh(cx));
            self.daw.update(cx, |daw, cx| daw.jobs_changed(window, cx));
            self.queue.update(cx, |_, cx| cx.notify());
            self.storage.update(cx, |_, cx| cx.notify());
            cx.notify();
        } else if active || self.was_active {
            self.library.update(cx, |_, cx| cx.notify());
            self.daw.update(cx, |_, cx| cx.notify());
            self.queue.update(cx, |_, cx| cx.notify());
            self.storage.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
        // The queue hides itself when its last task ends; the keyboard must not stay in it.
        let queue = self.queue.read(cx);
        if queue.is_focused(window, cx) && !queue.shown() {
            self.daw.update(cx, |daw, cx| daw.focus(window, cx));
        }
        self.was_active = active;
        // For taking pictures without a person watching (tools/screenshots.sh): says when
        // the song is loaded, no task runs and the queue view has gone.
        let idle = !active && !self.queue.read(cx).shown() && !self.daw.read(cx).is_loading();
        if idle && !self.was_idle && std::env::var_os("STEMSEP_LOG_IDLE").is_some() {
            eprintln!("idle");
        }
        self.was_idle = idle;
    }
}

impl Render for Workspace {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h_flex()
            .flex_1()
            .min_h_0()
            // The library with the queue below it: what runs in the background is always in
            // the same place, next to the songs it is about.
            .when(!self.sidebar_collapsed(), |d| {
                d.child(
                    div()
                        .v_flex()
                        .w(px(300.))
                        .h_full()
                        .flex_shrink_0()
                        .child(div().flex_1().min_h_0().child(self.library.clone()))
                        .child(self.queue.clone()),
                )
            })
            .child(self.daw.clone())
    }
}

enum Screen {
    Wizard(Entity<Wizard>),
    Workspace(Entity<Workspace>),
    /// Settings shown over a workspace that is kept for "Cancel".
    Settings(Entity<SettingsView>, Entity<Workspace>),
    /// The shortcuts page, over the workspace it goes back to.
    Shortcuts(Entity<ShortcutsView>, Entity<Workspace>),
    Failed(String),
}

/// Window root: the setup wizard on first launch, the workspace afterwards.
/// The name of the app.
const APP_NAME: &str = "Stem Separator";

/// What the title bar and the window are called: the app, and the open song if there is one.
fn app_title(song: Option<String>) -> String {
    match song {
        Some(song) => format!("{APP_NAME} - {song}"),
        None => APP_NAME.to_string(),
    }
}

struct Shell {
    screen: Screen,
    /// Shown in the title bar; the window has the same title.
    title: SharedString,
    _subscription: Option<Subscription>,
    _keys: Subscription,
}

impl Shell {
    #[profiling::function]
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Every keystroke comes by here once gpui has resolved it.
        let keys =
            cx.observe_keystrokes(|shell, event, window, cx| shell.on_keystroke(event, window, cx));
        // MIDI events come by here too.
        let (mut midi, devices) = midi::listen();
        cx.set_global(devices);
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(event) = midi.next().await {
                if this
                    .update_in(cx, |this, window, cx| this.on_midi(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let path = Settings::default_path();
        let force_wizard = std::env::var_os("STEMSEP_WIZARD").is_some();
        match Settings::load(&path) {
            Ok(settings) if settings.setup_completed && !force_wizard => {
                // Development aid: start on the settings screen.
                if std::env::var_os("STEMSEP_OPEN_SETTINGS").is_some() {
                    cx.defer_in(window, |this, window, cx| this.open_settings(window, cx));
                }
                Self {
                    screen: Self::workspace(window, cx),
                    _subscription: None,
                    title: APP_NAME.into(),
                    _keys: keys,
                }
            }
            Ok(settings) => {
                let wizard = cx.new(|cx| Wizard::new(path, settings, window, cx));
                let sub = cx.subscribe_in(
                    &wizard,
                    window,
                    |this, _, done: &SetupFinished, window, cx| {
                        this.screen = Self::workspace(window, cx);
                        // What setup left to do: tasks of the queue, like any other.
                        if let Screen::Workspace(workspace) = &this.screen {
                            let backend = &workspace.read(cx).backend;
                            for model in &done.models {
                                backend.download_model(model);
                            }
                            if done.separate_library {
                                backend.separate_library_after_scan();
                            }
                        }
                        cx.notify();
                    },
                );
                Self {
                    screen: Screen::Wizard(wizard),
                    _subscription: Some(sub),
                    title: APP_NAME.into(),
                    _keys: keys,
                }
            }
            Err(e) => Self {
                screen: Screen::Failed(format!("{e:#}")),
                _subscription: None,
                title: APP_NAME.into(),
                _keys: keys,
            },
        }
    }

    /// The app's shortcuts: a keystroke that no text field, list or dialog had a use for
    /// is looked up among them, for the place the keyboard is in.
    #[profiling::function]
    fn on_keystroke(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.action.is_some() {
            return;
        }
        let Some(pressed) = KeyCombo::from_keystroke(&event.keystroke) else {
            return;
        };
        let scopes = scopes_of(&event.context_stack);
        let typing = typing(&event.context_stack);
        let Some(shortcuts) = cx.try_global::<Shortcuts>() else {
            return;
        };
        let id = [Some(pressed), KeyCombo::typed(&event.keystroke)]
            .into_iter()
            .flatten()
            // Plain keys belong to the text field the keyboard is in.
            .filter(|combo| !typing || combo.works_while_typing())
            .find_map(|combo| shortcuts.find(&Trigger::Key(combo), &scopes));
        if let Some(id) = id {
            self.run_action(id, window, cx);
        }
    }

    /// A MIDI event: the shortcuts page may be waiting for one to record; else it is a
    /// shortcut like a key, for the place the keyboard is in.
    #[profiling::function]
    fn on_midi(&mut self, event: MidiTrigger, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Shortcuts(view, _) = &self.screen
            && view.update(cx, |view, cx| view.record_midi(event, cx))
        {
            return;
        }
        let scopes = scopes_of(&window.context_stack());
        let id = cx
            .try_global::<Shortcuts>()
            .and_then(|shortcuts| shortcuts.find(&Trigger::Midi(event), &scopes));
        if let Some(id) = id {
            self.run_action(id, window, cx);
        }
    }

    /// Does an action (see `actions.rs`), whoever asked for it: a key, a MIDI event or
    /// the search. Each screen does its own; the rest belongs to the main screen.
    #[profiling::function]
    fn run_action(&mut self, id: ActionId, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.screen, id) {
            (_, ActionId::Quit) => cx.quit(),
            (Screen::Workspace(_), ActionId::OpenSettings) => self.open_settings(window, cx),
            (Screen::Workspace(_), ActionId::OpenShortcuts) => self.open_shortcuts(window, cx),
            (Screen::Workspace(workspace), _) => {
                let workspace = workspace.clone();
                workspace.update(cx, |workspace, cx| workspace.run_action(id, window, cx));
                // The title bar names what its buttons will do next.
                cx.notify();
            }
            (Screen::Settings(view, _), _) => {
                let view = view.clone();
                view.update(cx, |view, cx| view.run_action(id, cx));
            }
            (Screen::Shortcuts(view, _), _) => {
                let view = view.clone();
                view.update(cx, |view, cx| view.run_action(id, cx));
            }
            _ => {}
        }
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Workspace(workspace) = &self.screen else {
            return;
        };
        let workspace = workspace.clone();
        workspace.read(cx).backend.transport.pause();
        let backend = workspace.read(cx).backend.clone();
        let view = cx.new(|cx| SettingsView::new(backend, window, cx));
        self._subscription = Some(cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SettingsClosed, window, cx| {
                let Screen::Settings(_, workspace) = &this.screen else {
                    return;
                };
                this.screen = match event {
                    SettingsClosed::Cancelled => {
                        workspace.update(cx, |workspace, cx| workspace.focus_song(window, cx));
                        Screen::Workspace(workspace.clone())
                    }
                    // Rebuild everything from the saved settings: storage locations may have changed.
                    SettingsClosed::Saved => {
                        // The queue goes with the old workspace, and what runs in it is
                        // stopped. A model download is taken along: it goes on from what
                        // was fetched, by the settings as they are now.
                        let downloading = workspace.read(cx).backend.models_downloading();
                        let screen = Self::workspace(window, cx);
                        if let Screen::Workspace(new) = &screen {
                            let backend = new.read(cx).backend.clone();
                            for model in &downloading {
                                backend.download_model(model);
                            }
                        }
                        screen
                    }
                };
                cx.notify();
            },
        ));
        self.screen = Screen::Settings(view, workspace);
        cx.notify();
    }

    fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Workspace(workspace) = &self.screen else {
            return;
        };
        let workspace = workspace.clone();
        // Space will not stop it from that page.
        workspace.read(cx).backend.transport.pause();
        let backend = workspace.read(cx).backend.clone();
        let view = cx.new(|cx| ShortcutsView::new(backend, window, cx));
        self._subscription =
            Some(
                cx.subscribe_in(&view, window, |this, _, _: &ShortcutsClosed, window, cx| {
                    let Screen::Shortcuts(_, workspace) = &this.screen else {
                        return;
                    };
                    let workspace = workspace.clone();
                    workspace.update(cx, |workspace, cx| workspace.focus_song(window, cx));
                    this.screen = Screen::Workspace(workspace);
                    cx.notify();
                }),
            );
        self.screen = Screen::Shortcuts(view, workspace);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Workspace(workspace) = &self.screen {
            workspace.update(cx, |workspace, cx| workspace.toggle_sidebar(window, cx));
            // The button in the title bar names what it will do next.
            cx.notify();
        }
    }

    fn workspace(window: &mut Window, cx: &mut Context<Self>) -> Screen {
        match Backend::new() {
            Ok(backend) => {
                cx.set_global(Shortcuts::new(&backend.settings.borrow().shortcuts));
                let workspace = cx.new(|cx| Workspace::new(Rc::new(backend), window, cx));
                // The title bar and the window are named after the open song.
                let daw = workspace.read(cx).daw.clone();
                cx.observe_in(&daw, window, |this, daw, window, cx| {
                    let title = app_title(daw.read(cx).song_name());
                    if this.title != title {
                        window.set_window_title(&title);
                        this.title = title.into();
                        cx.notify();
                    }
                })
                .detach();
                // A song that was opened with the workspace is named right away.
                daw.update(cx, |_, cx| cx.notify());
                cx.subscribe_in(
                    &workspace,
                    window,
                    |this, _, run: &RunAction, window, cx| this.run_action(run.0, window, cx),
                )
                .detach();
                Screen::Workspace(workspace)
            }
            Err(e) => Screen::Failed(format!("{e:#}")),
        }
    }
}

impl Render for Shell {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GNOME does not draw decorations for Wayland clients, so the app draws its own title
        // bar; the border, shadow and resize handles come from the `Root` that `open_window` adds.
        div()
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // Where the keyboard is, for the shortcuts (`actions::scopes_of`).
            .when(matches!(self.screen, Screen::Workspace(_)), |d| {
                d.key_context("Workspace")
            })
            .child(
                TitleBar::new()
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_3()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(self.title.clone()),
                            )
                            .children(match &self.screen {
                                Screen::Workspace(workspace) => Some(
                                    Button::new("toggle-sidebar")
                                        .xsmall()
                                        .label(if workspace.read(cx).sidebar_collapsed() {
                                            "Show library"
                                        } else {
                                            "Hide library"
                                        })
                                        .when_some(hint(ActionId::ToggleSidebar, cx), |b, key| {
                                            b.tooltip(key)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            // Or the title bar takes a second quick click for a double click on
                                            // itself and maximizes the window.
                                            cx.stop_propagation();
                                            this.toggle_sidebar(window, cx);
                                        })),
                                ),
                                _ => None,
                            }),
                    )
                    // In the middle, whatever the sides hold.
                    .children(match &self.screen {
                        Screen::Workspace(workspace) => Some(workspace.read(cx).search.clone()),
                        _ => None,
                    })
                    .child(div().h_flex().flex_1().min_w_0().justify_end().children(
                        matches!(self.screen, Screen::Workspace(_)).then(|| {
                            div()
                                .h_flex()
                                .gap_2()
                                .pr_2()
                                .child(
                                    Button::new("shortcuts")
                                        .xsmall()
                                        .label("Shortcuts")
                                        .when_some(hint(ActionId::OpenShortcuts, cx), |b, key| {
                                            b.tooltip(key)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            // Or the title bar takes a second quick click for a double click on
                                            // itself and maximizes the window.
                                            cx.stop_propagation();
                                            this.open_shortcuts(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("settings")
                                        .xsmall()
                                        .label("Settings")
                                        .when_some(hint(ActionId::OpenSettings, cx), |b, key| {
                                            b.tooltip(key)
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            // Or the title bar takes a second quick click for a double click on
                                            // itself and maximizes the window.
                                            cx.stop_propagation();
                                            this.open_settings(window, cx);
                                        })),
                                )
                        }),
                    )),
            )
            .child(match &self.screen {
                Screen::Wizard(w) => w.clone().into_any_element(),
                Screen::Workspace(w) => w.clone().into_any_element(),
                Screen::Settings(s, _) => s.clone().into_any_element(),
                Screen::Shortcuts(s, _) => s.clone().into_any_element(),
                Screen::Failed(e) => div()
                    .flex_1()
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(format!("Stem Separator could not start: {e}"))
                    .into_any_element(),
            })
    }
}

// The icons the components draw, plus the ones only this app uses.
gpui_kit::assets::icon_assets!(ExtraIcons, [SkipBack]);

struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

fn main() {
    stem_core::profiler::start();
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1400.), px(820.)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Stem Separator".into()),
                    ..TitleBar::title_bar_options()
                }),
                window_decorations: Some(WindowDecorations::Client),
                // On Linux the shadow around a client-decorated window is drawn inside the
                // window, which therefore must be see-through; elsewhere the system draws it.
                window_background: if cfg!(target_os = "linux") {
                    WindowBackgroundAppearance::Transparent
                } else {
                    WindowBackgroundAppearance::Opaque
                },
                window_min_size: Some(size(px(900.), px(500.))),
                ..TitleBar::window_options()
            };
            // The window opens in the background. Without one there is nothing to show
            // an error in, so the app says why on the terminal and ends.
            let opening = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Shell::new(window, cx))
            });
            cx.spawn(async move |cx| {
                if let Err(e) = opening.await {
                    eprintln!("failed to open window: {e:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}
