// No console window next to the app in Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// A keystroke with the platform's main modifier: `primary!("s")` is `cmd-s` on macOS and
/// `ctrl-s` elsewhere. (gpui's own `secondary-` prefix is not resolved by `KeyBinding::new`.)
#[cfg(target_os = "macos")]
macro_rules! primary {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! primary {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

mod backend;
mod daw;
mod library;
mod queue_panel;
mod settings_view;
mod wizard;

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::*;
use gpui_kit::*;

use crate::backend::Backend;
use crate::daw::DawView;
use crate::library::{LibraryPanel, OpenTrack};
use crate::queue_panel::{QueueClosed, QueuePanel, ToggleQueue};
use crate::settings_view::{SettingsClosed, SettingsView};
use crate::wizard::{SetupFinished, Wizard};
use gpui_kit::component::button::Button;
use stemsep_core::Settings;

/// How a shortcut with the platform's main modifier is written: Cmd on macOS, Ctrl elsewhere.
/// The bindings themselves use `primary!`, which follows the same rule.
pub(crate) fn shortcut(key: &str) -> String {
    format!(
        "{}+{key}",
        if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        }
    )
}

gpui_kit::actions!(app, [OpenSettings, FocusSearch, Quit]);

struct Workspace {
    backend: Rc<Backend>,
    library: Entity<LibraryPanel>,
    daw: Entity<DawView>,
    queue: Entity<QueuePanel>,
    queue_open: bool,
    last_generation: u64,
    was_active: bool,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(|cx| LibraryPanel::new(backend.clone(), window, cx));
        let daw = cx.new(|cx| DawView::new(backend.clone(), window, cx));
        let queue = cx.new(|cx| QueuePanel::new(backend.clone(), cx));
        let queue_sub = cx.subscribe_in(&queue, window, |this, _, _: &QueueClosed, window, cx| {
            this.set_queue_open(false, window, cx)
        });
        let sub = cx.subscribe_in(
            &library,
            window,
            |this, _, event: &OpenTrack, window, cx| {
                let id = event.0;
                this.daw
                    .update(cx, |daw, cx| daw.open_track(id, window, cx));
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
        // Development aid: open a track straight away.
        if let Some(id) = std::env::var("STEMSEP_OPEN_TRACK")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
        {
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
            backend,
            library,
            daw,
            queue,
            // Development aid: start with the queue open.
            queue_open: std::env::var_os("STEMSEP_OPEN_QUEUE").is_some(),
            last_generation: 0,
            was_active: false,
            _subscriptions: vec![sub, queue_sub],
        }
    }

    /// Shows or hides the queue panel. Shown, it takes the keyboard; hidden, the song view
    /// gets it back.
    fn set_queue_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.queue_open = open;
        if open {
            self.queue.update(cx, |queue, cx| queue.focus(window, cx));
        } else {
            self.daw.update(cx, |daw, cx| daw.focus(window, cx));
        }
        cx.notify();
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backend.housekeeping();
        let generation = self.backend.jobs.generation();
        let active = self.backend.jobs.has_active();
        if generation != self.last_generation {
            self.last_generation = generation;
            self.library.update(cx, |library, cx| library.refresh(cx));
            self.daw.update(cx, |daw, cx| daw.jobs_changed(window, cx));
            self.queue.update(cx, |_, cx| cx.notify());
            cx.notify();
        } else if active || self.was_active {
            self.library.update(cx, |_, cx| cx.notify());
            self.daw.update(cx, |_, cx| cx.notify());
            self.queue.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
        self.was_active = active;
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let library = self.library.clone();
        let theme = cx.theme();
        let (border, muted_fg, bar_bg) = (theme.border, theme.muted_foreground, theme.sidebar);
        let tasks = queue_panel::visible(&self.backend.jobs);
        let open = self.queue_open;
        daw::bind_shortcuts(div().key_context("Workspace"), &self.daw)
            .on_action(move |_: &FocusSearch, window, cx| {
                library.update(cx, |library, cx| library.focus_search(window, cx))
            })
            .on_action(cx.listener(|this, _: &ToggleQueue, window, cx| {
                this.set_queue_open(!this.queue_open, window, cx)
            }))
            .v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.library.clone())
                    .child(self.daw.clone())
                    .children(open.then(|| self.queue.clone())),
            )
            // What runs in the background, always in the same place, and the door to the queue.
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .flex_shrink_0()
                    .bg(bar_bg)
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(queue_panel::summary_line(&tasks)),
                    )
                    .child(
                        Button::new("queue-toggle")
                            .xsmall()
                            .label(if open { "Hide queue" } else { "Show queue" })
                            .tooltip(format!(
                                "Running and waiting tasks, with cancel ({})",
                                shortcut("J")
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_queue_open(!this.queue_open, window, cx)
                            })),
                    ),
            )
    }
}

enum Screen {
    Wizard(Entity<Wizard>),
    Workspace(Entity<Workspace>),
    /// Settings shown over a workspace that is kept for "Cancel".
    Settings(Entity<SettingsView>, Entity<Workspace>),
    Failed(String),
}

/// Window root: the setup wizard on first launch, the workspace afterwards.
struct Shell {
    screen: Screen,
    _subscription: Option<Subscription>,
}

impl Shell {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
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
                }
            }
            Ok(settings) => {
                let wizard = cx.new(|cx| Wizard::new(path, settings, window, cx));
                let sub =
                    cx.subscribe_in(&wizard, window, |this, _, _: &SetupFinished, window, cx| {
                        this.screen = Self::workspace(window, cx);
                        cx.notify();
                    });
                Self {
                    screen: Screen::Wizard(wizard),
                    _subscription: Some(sub),
                }
            }
            Err(e) => Self {
                screen: Screen::Failed(format!("{e:#}")),
                _subscription: None,
            },
        }
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Workspace(workspace) = &self.screen else {
            return;
        };
        let workspace = workspace.clone();
        workspace.read(cx).backend.transport.pause();
        let path = workspace.read(cx).backend.settings_path.clone();
        let settings = workspace.read(cx).backend.settings.borrow().clone();
        let view = cx.new(|cx| SettingsView::new(path, settings, window, cx));
        self._subscription = Some(cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SettingsClosed, window, cx| {
                let Screen::Settings(_, workspace) = &this.screen else {
                    return;
                };
                this.screen = match event {
                    SettingsClosed::Cancelled => Screen::Workspace(workspace.clone()),
                    // Rebuild everything from the saved settings: storage locations may have changed.
                    SettingsClosed::Saved => Self::workspace(window, cx),
                };
                cx.notify();
            },
        ));
        self.screen = Screen::Settings(view, workspace);
        cx.notify();
    }

    fn workspace(window: &mut Window, cx: &mut Context<Self>) -> Screen {
        match Backend::new() {
            Ok(backend) => {
                Screen::Workspace(cx.new(|cx| Workspace::new(Rc::new(backend), window, cx)))
            }
            Err(e) => Screen::Failed(format!("{e:#}")),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GNOME does not draw decorations for Wayland clients, so the app draws its own title
        // bar; the border, shadow and resize handles come from the `Root` that `open_window` adds.
        div()
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .child(
                TitleBar::new()
                    .child(div().text_sm().child("Stem Separator"))
                    .children(matches!(self.screen, Screen::Workspace(_)).then(|| {
                        div().pr_2().child(
                            Button::new("settings")
                                .xsmall()
                                .label("Settings")
                                .tooltip(shortcut(","))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings(window, cx)
                                })),
                        )
                    })),
            )
            .child(match &self.screen {
                Screen::Wizard(w) => w.clone().into_any_element(),
                Screen::Workspace(w) => w.clone().into_any_element(),
                Screen::Settings(s, _) => s.clone().into_any_element(),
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

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            daw::init(cx);
            queue_panel::init(cx);
            settings_view::bind_keys(cx);
            cx.bind_keys([
                KeyBinding::new(primary!(","), OpenSettings, Some("Workspace")),
                KeyBinding::new(primary!("f"), FocusSearch, Some("Workspace")),
                KeyBinding::new(primary!("q"), Quit, None),
            ]);
            cx.on_action(|_: &Quit, cx| cx.quit());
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
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Shell::new(window, cx))
            })
            .expect("failed to open window");
            cx.activate(true);
        });
}
