//! The shortcuts page: every action of `actions.rs` with its shortcuts, which can be
//! removed, added (by pressing the keys, or by sending the MIDI event) and put back to
//! the defaults. A change applies at once and is written to the settings file.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputState};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{self, ActionId, KeyCombo, MidiTrigger, Shortcuts, Trigger, hint};
use crate::backend::Backend;
use crate::midi::MidiDevices;

/// The page was left.
pub struct ShortcutsClosed;

/// What the page waits for after "Add key" or "Add MIDI".
#[derive(Clone, Copy, PartialEq)]
enum Waiting {
    Key,
    Midi,
}

pub struct ShortcutsView {
    backend: Rc<Backend>,
    focus: FocusHandle,
    filter: Entity<InputState>,
    /// The action that gets the next key combination or MIDI event.
    recording: Option<(ActionId, Waiting)>,
    /// What the last change did besides what was asked for.
    notice: Option<String>,
    _keys: Subscription,
}

impl EventEmitter<ShortcutsClosed> for ShortcutsView {}

impl ShortcutsView {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter the actions"));
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        // While a shortcut is being recorded, the keys must reach neither the app's
        // shortcuts nor a text field: they are taken before anything else sees them.
        let view = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            let taken = view
                .update(cx, |view, cx| view.record_key(&event.keystroke, cx))
                .unwrap_or(false);
            if taken {
                cx.stop_propagation();
            }
        });
        // The list of MIDI devices is shown as it is now.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        // The page's own shortcuts need the focus inside it.
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            backend,
            focus,
            filter,
            recording: None,
            notice: None,
            _keys: keys,
        }
    }

    /// Does one of this page's actions (see `actions.rs`).
    #[profiling::function]
    pub fn run_action(&mut self, id: ActionId, cx: &mut Context<Self>) {
        if id == ActionId::ShortcutsClose {
            cx.emit(ShortcutsClosed);
        }
    }

    /// Changes the shortcuts and writes them to the settings file.
    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Shortcuts)) {
        change(cx.global_mut::<Shortcuts>());
        self.backend.settings.borrow_mut().shortcuts = cx.global::<Shortcuts>().changed();
        self.backend.save_settings();
        cx.notify();
    }

    fn assign(&mut self, id: ActionId, trigger: Trigger, cx: &mut Context<Self>) {
        let label = trigger.label();
        let mut taken = Vec::new();
        self.change(cx, |shortcuts| taken = shortcuts.assign(id, trigger));
        self.notice = (!taken.is_empty()).then(|| {
            let names: Vec<String> = taken
                .iter()
                .map(|id| format!("“{}”", actions::info(*id).name))
                .collect();
            format!(
                "{label} was the shortcut of {} and has been taken from it.",
                names.join(" and ")
            )
        });
    }

    /// A keystroke while the page may be recording. True if the page used it.
    fn record_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some((id, waiting)) = self.recording else {
            return false;
        };
        // A modifier alone is not a shortcut; the key that follows is.
        let Some(combo) = KeyCombo::from_keystroke(keystroke) else {
            return false;
        };
        self.recording = None;
        let escape =
            combo.key == "escape" && !(combo.ctrl || combo.alt || combo.shift || combo.cmd);
        if waiting == Waiting::Key && !escape {
            self.assign(id, Trigger::Key(combo), cx);
        }
        cx.notify();
        true
    }

    /// A MIDI event while the page is shown. True if it was recorded as a shortcut.
    pub fn record_midi(&mut self, midi: MidiTrigger, cx: &mut Context<Self>) -> bool {
        let Some((id, Waiting::Midi)) = self.recording else {
            return false;
        };
        self.recording = None;
        self.assign(id, Trigger::Midi(midi), cx);
        true
    }

    fn start_recording(
        &mut self,
        id: ActionId,
        waiting: Waiting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording = Some((id, waiting));
        self.notice = None;
        // Out of the filter field, so it does not look as if the keys went there.
        self.focus.focus(window, cx);
        cx.notify();
    }

    #[profiling::function]
    fn render_action(
        &self,
        index: usize,
        info: &'static actions::ActionInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted_fg, primary) = (theme.border, theme.muted_foreground, theme.primary);
        let id = info.id;
        let shortcuts = cx.global::<Shortcuts>();
        let triggers = shortcuts.of(id).to_vec();
        let is_default = shortcuts.is_default(id);
        let recording = self.recording.filter(|(action, _)| *action == id);

        // The "×" that removes a shortcut is in its box, but seen only while the pointer
        // is on the box: always there, it reads as one of the keys. Its room is kept, so
        // nothing moves when it shows.
        let chips = triggers.into_iter().enumerate().map(|(t, trigger)| {
            let n = index * 32 + t;
            let group = SharedString::from(format!("shortcut-{n}"));
            div()
                .id(("shortcut", n))
                .group(group.clone())
                .h_flex()
                .gap_1()
                .pl_2()
                .border_1()
                .border_color(border)
                .rounded_md()
                .text_xs()
                .child(trigger.label())
                .child(
                    div()
                        .invisible()
                        .group_hover(group, |style| style.visible())
                        .child(
                            Button::new(("remove-shortcut", n))
                                .xsmall()
                                .ghost()
                                .label("×")
                                .tooltip(format!("Remove {}", trigger.label()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let trigger = trigger.clone();
                                    this.notice = None;
                                    this.change(cx, |shortcuts| shortcuts.remove(id, &trigger));
                                })),
                        ),
                )
        });

        let controls = match recording {
            Some((_, waiting)) => div()
                .h_flex()
                .gap_2()
                .child(div().text_xs().text_color(primary).child(match waiting {
                    Waiting::Key => "Press the keys…",
                    Waiting::Midi => {
                        "Play the note, press the pedal or button, or send the program…"
                    }
                }))
                .child(
                    Button::new(("cancel-recording", index))
                        .xsmall()
                        .label("Cancel")
                        .tooltip("Esc")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.recording = None;
                            cx.notify();
                        })),
                ),
            None => div()
                .h_flex()
                .gap_1()
                .child(
                    Button::new(("add-key", index))
                        .xsmall()
                        .label("Add key")
                        .tooltip("Then press the key, with Ctrl, Alt or Shift if you like")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_recording(id, Waiting::Key, window, cx)
                        })),
                )
                .child(
                    Button::new(("add-midi", index))
                        .xsmall()
                        .label("Add MIDI")
                        .tooltip(
                            "Then play a note, press a pedal or button, or send a program \
                             change on any connected MIDI device",
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_recording(id, Waiting::Midi, window, cx)
                        })),
                )
                .when(!is_default, |d| {
                    d.child(
                        Button::new(("reset-shortcut", index))
                            .xsmall()
                            .label("Reset")
                            .tooltip("Back to the shortcuts this action comes with")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.notice = None;
                                this.change(cx, |shortcuts| shortcuts.reset(id));
                            })),
                    )
                }),
        };

        // The explanation is a quiet line under the row, as wide as the page: one line for
        // most, and no room taken where an action has none.
        div()
            .v_flex()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .h_flex()
                    .gap_3()
                    .child(
                        div()
                            .v_flex()
                            .w(px(330.0))
                            .flex_shrink_0()
                            .child(div().text_sm().child(info.name.clone()))
                            .children(
                                info.scope
                                    .note()
                                    .map(|note| div().text_xs().text_color(muted_fg).child(note)),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1()
                            .children(chips),
                    )
                    .child(controls),
            )
            .children(
                info.help
                    .map(|help| div().text_xs().text_color(muted_fg).child(help)),
            )
    }
}

impl Render for ShortcutsView {
    #[profiling::function]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, border, muted_fg, warning) = (
            theme.background,
            theme.foreground,
            theme.border,
            theme.muted_foreground,
            theme.warning,
        );
        let words: Vec<String> = self
            .filter
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let shortcuts = cx.global::<Shortcuts>();
        let any_changed = actions::all().iter().any(|a| !shortcuts.is_default(a.id));
        // An action is listed if its name, group or one of its shortcuts has every word.
        let shown: Vec<(usize, &'static actions::ActionInfo)> = actions::all()
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                let mut text = format!("{} {}", a.name, a.group);
                for trigger in shortcuts.of(a.id) {
                    text.push(' ');
                    text.push_str(&trigger.label());
                }
                let text = text.to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect();

        let devices = cx
            .try_global::<MidiDevices>()
            .map(|devices| devices.names())
            .unwrap_or_default();
        let midi_line = if devices.is_empty() {
            "No MIDI device is connected. One that is plugged in is found within a few seconds."
                .to_string()
        } else {
            format!("Listening to MIDI from: {}.", devices.join(", "))
        };
        let mut list = div()
            .id("shortcuts-list")
            .v_flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pb_8()
            // The explanation is the start of the list and scrolls away with it: only the
            // title, the filter and the buttons stay in place.
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .px_3()
                    .pt_3()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(
                        "An action can have several shortcuts: keys, and events of a MIDI device \
                         (a note, a pedal or button, a program change; from any device, on any \
                         channel). A shortcut belongs to one action: giving it to another takes \
                         it from the first. Changes apply at once.",
                    )
                    .child(midi_line),
            );
        let mut group = "";
        for (index, info) in shown {
            if info.group != group {
                group = info.group;
                list = list.child(
                    div()
                        .px_3()
                        .pt_5()
                        .pb_2()
                        .text_sm()
                        .text_color(muted_fg)
                        .child(group),
                );
            }
            list = list.child(self.render_action(index, info, cx));
        }
        if group.is_empty() {
            list = list.child(
                div()
                    .p_6()
                    .text_sm()
                    .text_color(muted_fg)
                    .child("No action with these words"),
            );
        }

        div()
            .key_context("Shortcuts")
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .h_flex()
            .justify_center()
            .bg(bg)
            .text_color(fg)
            .child(
                div()
                    .v_flex()
                    .w(px(900.0))
                    .max_w_full()
                    .h_full()
                    .px_4()
                    .pt_6()
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .gap_3()
                            .child(div().text_xl().child("Shortcuts"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    // Esc in the field gives the keyboard back to the page,
                                    // where the page's own shortcuts work.
                                    .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                                        this.focus.focus(window, cx);
                                        cx.stop_propagation();
                                    }))
                                    .child(Input::new(&self.filter).cleanable(true)),
                            )
                            .child(
                                Button::new("reset-all")
                                    .small()
                                    .label("Reset all")
                                    .tooltip("Every action gets the shortcuts it comes with")
                                    .disabled(!any_changed)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.notice = None;
                                        this.recording = None;
                                        this.change(cx, |shortcuts| {
                                            for action in actions::all() {
                                                shortcuts.reset(action.id);
                                            }
                                        });
                                    })),
                            )
                            .child(
                                Button::new("shortcuts-done")
                                    .small()
                                    .primary()
                                    .label("Done")
                                    .when_some(hint(ActionId::ShortcutsClose, cx), |b, key| {
                                        b.tooltip(key)
                                    })
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ShortcutsClosed))),
                            ),
                    )
                    // Always there, so the list does not jump when a notice comes.
                    .child(
                        div()
                            .h(px(16.0))
                            .text_xs()
                            .text_color(warning)
                            .children(self.notice.clone()),
                    )
                    .child(div().border_b_1().border_color(border))
                    .child(list),
            )
    }
}
