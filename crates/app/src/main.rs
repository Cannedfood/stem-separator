use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::*;
use gpui_kit::*;

struct Spike {
    input: Entity<InputState>,
    slider: Entity<SliderState>,
}

impl Render for Spike {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fg = cx.theme().foreground;
        div()
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .gap_2()
            .p_2()
            .child(Input::new(&self.input))
            .child(Slider::new(&self.slider))
            .child(Button::new("ok").label("Button"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let n = 2000;
                        let w = bounds.size.width / n as f32;
                        for i in 0..n {
                            let h = bounds.size.height * (0.5 + 0.5 * ((i as f32) * 0.05).sin());
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(bounds.origin.x + w * i as f32, bounds.origin.y),
                                    size(w.max(px(1.)), h),
                                ),
                                fg,
                            ));
                        }
                    },
                )
                .flex_1()
                .w_full(),
            )
    }
}

fn main() {
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Spike {
                input: cx.new(|cx| InputState::new(window, cx).placeholder("Search")),
                slider: cx.new(|_| SliderState::new().min(0.).max(1.).default_value(0.5)),
            })
        })
        .expect("window");
    });
}
