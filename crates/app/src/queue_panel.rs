//! The processing queue as a side panel of the main window: every task with its state, what
//! it waits for and its progress, and a way to cancel it. Cancelling a task cancels what
//! depends on it; the queue itself is `stemsep_core::jobs`.

use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stemsep_core::jobs::{JobSnapshot, JobStatus, Jobs, format_eta};

use crate::backend::Backend;

gpui_kit::actions!(
    queue,
    [
        ToggleQueue,
        CloseQueue,
        SelectPrevious,
        SelectNext,
        CancelSelected
    ]
);

pub fn init(cx: &mut App) {
    let ctx = Some("Queue");
    cx.bind_keys([
        KeyBinding::new(primary!("j"), ToggleQueue, Some("Workspace")),
        KeyBinding::new("escape", CloseQueue, ctx),
        KeyBinding::new("up", SelectPrevious, ctx),
        KeyBinding::new("down", SelectNext, ctx),
        KeyBinding::new("delete", CancelSelected, ctx),
        KeyBinding::new("backspace", CancelSelected, ctx),
    ]);
}

/// The tasks the panel shows: everything that has not been cleared away.
pub fn visible(jobs: &Jobs) -> Vec<JobSnapshot> {
    jobs.snapshot().into_iter().filter(|j| !j.hidden).collect()
}

/// One line on the whole queue, for the bar at the bottom of the window.
pub fn summary_line(tasks: &[JobSnapshot]) -> String {
    let running: Vec<&JobSnapshot> = tasks
        .iter()
        .filter(|t| t.status == JobStatus::Running)
        .collect();
    let waiting = tasks
        .iter()
        .filter(|t| t.status == JobStatus::Queued)
        .count();
    let failed = tasks
        .iter()
        .filter(|t| t.status == JobStatus::Failed)
        .count();
    let mut parts = Vec::new();
    match running.as_slice() {
        [] => {}
        [one] => {
            let percent = one
                .fraction()
                .map(|f| format!(" {:.0}%", f * 100.0))
                .unwrap_or_default();
            parts.push(format!("{}{percent}", described(one)));
        }
        many => parts.push(format!("{} tasks running", many.len())),
    }
    if waiting > 0 {
        parts.push(format!("{waiting} waiting"));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if parts.is_empty() {
        "Nothing running or waiting".to_string()
    } else {
        parts.join(" · ")
    }
}

/// A task with what it belongs to: "Chords · Song title".
fn described(task: &JobSnapshot) -> String {
    if task.group.is_empty() {
        task.title.clone()
    } else {
        format!("{} · {}", task.title, task.group)
    }
}

/// The state of a task in words, and whether that is bad news.
fn state_text(task: &JobSnapshot) -> (String, bool) {
    match task.status {
        JobStatus::Running if task.cancelling => ("Stopping…".to_string(), false),
        JobStatus::Running => {
            let mut text = if task.message.is_empty() {
                "Running".to_string()
            } else {
                task.message.clone()
            };
            if let Some(f) = task.fraction() {
                text = format!("{text} · {:.0}%", f * 100.0);
            }
            if let Some(eta) = task.eta {
                text = format!("{text} · about {} left", format_eta(eta));
            }
            (text, false)
        }
        JobStatus::Queued if task.waiting_on.is_empty() => {
            ("Waiting for its turn".to_string(), false)
        }
        JobStatus::Queued => (
            format!("Waiting for: {}", task.waiting_on.join(", ")),
            false,
        ),
        JobStatus::Done => ("Done".to_string(), false),
        JobStatus::Failed => (
            format!("Failed: {}", task.error.clone().unwrap_or_default()),
            true,
        ),
        JobStatus::Cancelled => match &task.blocked_by {
            Some(b) if b.not_run => (format!("Not run: “{}” did not run", b.title), b.failed),
            Some(b) if b.failed => (format!("Not run: “{}” failed", b.title), true),
            Some(b) => (format!("Not run: “{}” was cancelled", b.title), false),
            None => ("Cancelled".to_string(), false),
        },
    }
}

pub struct QueueClosed;

pub struct QueuePanel {
    backend: Rc<Backend>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// The task the keyboard acts on.
    selected: Option<u64>,
}

impl EventEmitter<QueueClosed> for QueuePanel {}

impl QueuePanel {
    pub fn new(backend: Rc<Backend>, cx: &mut Context<Self>) -> Self {
        Self {
            backend,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            selected: None,
        }
    }

    /// Gives the panel the keyboard, with a task selected if there is one.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let tasks = self.rows();
        if !tasks.iter().any(|t| Some(t.id) == self.selected) {
            // The first task that can still be cancelled, else the first.
            self.selected = tasks
                .iter()
                .find(|t| t.is_active())
                .or(tasks.first())
                .map(|t| t.id);
        }
        cx.notify();
    }

    /// The visible tasks in the order they are listed: grouped, groups in order of their
    /// first task.
    fn rows(&self) -> Vec<JobSnapshot> {
        let tasks = visible(&self.backend.jobs);
        let mut groups: Vec<&str> = Vec::new();
        for t in &tasks {
            if !groups.contains(&t.group.as_str()) {
                groups.push(&t.group);
            }
        }
        groups
            .iter()
            .flat_map(|g| tasks.iter().filter(move |t| t.group == *g).cloned())
            .collect()
    }

    fn select_by(&mut self, step: isize, cx: &mut Context<Self>) {
        let tasks = self.rows();
        if tasks.is_empty() {
            return;
        }
        let at = tasks.iter().position(|t| Some(t.id) == self.selected);
        let next = match at {
            Some(i) => (i as isize + step).clamp(0, tasks.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(tasks[next].id);
        // Rows and group headings are children of the list in one sequence.
        let mut child = 0;
        let mut group: Option<&str> = None;
        for (i, t) in tasks.iter().enumerate() {
            if group != Some(t.group.as_str()) {
                group = Some(&t.group);
                child += 1;
            }
            if i == next {
                break;
            }
            child += 1;
        }
        self.scroll.scroll_to_item(child);
        cx.notify();
    }

    fn cancel_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.backend.jobs.cancel(id);
            cx.notify();
        }
    }
}

impl Render for QueuePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.contains_focused(window, cx);
        let theme = cx.theme();
        let (border, muted, muted_fg, danger, bg) = (
            theme.border,
            theme.muted,
            theme.muted_foreground,
            theme.danger,
            theme.sidebar,
        );
        let tasks = self.rows();
        let finished = tasks.iter().any(|t| !t.is_active());

        let mut list = div()
            .id("queue-list")
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .v_flex();
        let mut group: Option<String> = None;
        for task in &tasks {
            if group.as_deref() != Some(task.group.as_str()) {
                group = Some(task.group.clone());
                let name = if task.group.is_empty() {
                    "Library".to_string()
                } else {
                    task.group.clone()
                };
                let active: Vec<u64> = tasks
                    .iter()
                    .filter(|t| t.group == task.group && t.is_active())
                    .map(|t| t.id)
                    .collect();
                list = list.child(
                    div()
                        .h_flex()
                        .gap_2()
                        .px_3()
                        .pt_3()
                        .pb_1()
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                        .when(active.len() > 1, |d| {
                            d.child(
                                Button::new(("queue-cancel-group", task.id))
                                    .xsmall()
                                    .label("Cancel all")
                                    .tooltip("Cancels every task of this group that has not ended")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.backend.jobs.cancel_many(&active);
                                        cx.notify();
                                    })),
                            )
                        }),
                );
            }
            let id = task.id;
            let selected = self.selected == Some(id);
            let (state, bad) = state_text(task);
            list = list.child(
                div()
                    .id(("queue-task", id))
                    .v_flex()
                    .gap_1()
                    .mx_2()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected && focused {
                        theme.ring
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .when(selected, |d| d.bg(muted))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.selected = Some(id);
                        this.focus.focus(window, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(!task.is_active(), |d| d.text_color(muted_fg))
                                    .child(task.title.clone()),
                            )
                            .when(task.is_active(), |d| {
                                d.child(
                                    Button::new(("queue-cancel", id))
                                        .xsmall()
                                        .label("Cancel")
                                        .disabled(task.cancelling)
                                        .tooltip(
                                            "Cancels this task and every task that waits for it",
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.backend.jobs.cancel(id);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if bad { danger } else { muted_fg })
                            .child(state),
                    )
                    .when(task.status == JobStatus::Running, |d| {
                        d.child(
                            Progress::new(("queue-progress", id))
                                .value(task.fraction().unwrap_or(0.0) * 100.0),
                        )
                    }),
            );
        }
        if tasks.is_empty() {
            list = list.child(div().p_4().text_sm().text_color(muted_fg).child(
                "Nothing in the queue. Separating, analysing and transcribing a song show up here.",
            ));
        }

        div()
            .key_context("Queue")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &CloseQueue, _, cx| cx.emit(QueueClosed)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select_by(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select_by(1, cx)))
            .on_action(cx.listener(|this, _: &CancelSelected, _, cx| this.cancel_selected(cx)))
            .v_flex()
            .w(px(360.))
            .h_full()
            .flex_shrink_0()
            .bg(bg)
            .border_l_1()
            .border_color(border)
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().text_sm().child("Queue"))
                    .child(
                        Button::new("queue-clear")
                            .xsmall()
                            .label("Clear finished")
                            .disabled(!finished)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.backend.jobs.hide_finished();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("queue-close")
                            .xsmall()
                            .label("Close")
                            .tooltip("Esc")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(QueueClosed))),
                    ),
            )
            .child(list)
            .child(
                div()
                    .p_2()
                    .border_t_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Up/Down select a task · Delete cancels it and what waits for it · Esc closes"),
            )
    }
}
