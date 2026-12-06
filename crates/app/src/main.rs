mod backend;
mod daw;
mod library;

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::*;
use gpui_kit::*;

use crate::backend::Backend;
use crate::daw::DawView;
use crate::library::{LibraryPanel, OpenTrack};

struct Workspace {
    backend: Rc<Backend>,
    library: Entity<LibraryPanel>,
    daw: Entity<DawView>,
    last_generation: u64,
    was_active: bool,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(|cx| LibraryPanel::new(backend.clone(), window, cx));
        let daw = cx.new(|cx| DawView::new(backend.clone(), window, cx));
        let sub = cx.subscribe_in(&library, window, |this, _, event: &OpenTrack, window, cx| {
            let id = event.0;
            this.daw.update(cx, |daw, cx| daw.open_track(id, window, cx));
        });

        // Poll background jobs: cheap, and keeps progress displays moving.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        backend.scan_library();
        // Development aid: open a track straight away.
        if let Some(id) = std::env::var("STEMSEP_OPEN_TRACK").ok().and_then(|v| v.parse::<i64>().ok()) {
            daw.update(cx, |daw, cx| daw.open_track(id, window, cx));
        }
        Self { backend, library, daw, last_generation: 0, was_active: false, _subscriptions: vec![sub] }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.backend.housekeeping();
        let generation = self.backend.jobs.generation();
        let active = self.backend.jobs.has_active();
        if generation != self.last_generation {
            self.last_generation = generation;
            self.library.update(cx, |library, cx| library.refresh(cx));
            self.daw.update(cx, |daw, cx| daw.jobs_changed(window, cx));
        } else if active || self.was_active {
            self.library.update(cx, |_, cx| cx.notify());
            self.daw.update(cx, |_, cx| cx.notify());
        }
        self.was_active = active;
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GNOME does not draw decorations for Wayland clients, so the app draws its own title
        // bar; the border, shadow and resize handles come from the `Root` that `open_window` adds.
        div()
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(TitleBar::new().child(div().text_sm().child("Stem Separator")))
            .child(div().h_flex().flex_1().min_h_0().child(self.library.clone()).child(self.daw.clone()))
    }
}

fn main() {
    let backend = match Backend::new() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("stem-separator could not start: {e:#}");
            std::process::exit(1);
        }
    };
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        daw::init(cx);
        let backend = Rc::new(backend);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1400.), px(820.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("Stem Separator".into()), ..TitleBar::title_bar_options() }),
            window_decorations: Some(WindowDecorations::Client),
            // The shadow around a client-decorated window is drawn inside the window.
            window_background: WindowBackgroundAppearance::Transparent,
            window_min_size: Some(size(px(900.), px(500.))),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(backend, window, cx)))
            .expect("failed to open window");
        cx.activate(true);
    });
}
