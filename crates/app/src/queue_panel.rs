//! The processing queue, shown below the library in the main window while there is something
//! in it: the tasks that failed, those that run, those that wait and those that have ended,
//! each with its state, what it waits for and its progress, and a way to cancel it.
//! Cancelling a task cancels what depends on it; the queue itself is `stem_core::jobs`.

use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_core::jobs::{JobSnapshot, JobStatus, Jobs, format_eta};

use crate::actions::{ActionId, hint};
use crate::backend::Backend;

/// The tasks the panel shows: everything that has not been cleared away.
pub fn visible(jobs: &Jobs) -> Vec<JobSnapshot> {
    jobs.snapshot().into_iter().filter(|j| !j.hidden).collect()
}

/// The parts the queue is split into, in the order they are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    /// First: a failure is the one thing in the queue that waits for the user.
    Failed,
    Running,
    Pending,
    Done,
}

impl Section {
    const ALL: [Section; 4] = [
        Section::Failed,
        Section::Running,
        Section::Pending,
        Section::Done,
    ];

    fn of(status: JobStatus) -> Self {
        match status {
            JobStatus::Running => Section::Running,
            JobStatus::Queued => Section::Pending,
            JobStatus::Failed => Section::Failed,
            // Finished, cancelled, or not run because of another task (whose failure, if
            // that was the reason, is listed under "Failed").
            JobStatus::Done | JobStatus::Cancelled => Section::Done,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Section::Failed => "Failed",
            Section::Running => "Running",
            Section::Pending => "Pending",
            Section::Done => "Done",
        }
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

/// The keyboard should leave the queue.
pub struct QueueLeft;

pub struct QueuePanel {
    backend: Rc<Backend>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// The task the keyboard acts on.
    selected: Option<u64>,
    /// Which sections are folded to their heading, by position in [`Section::ALL`]. What has
    /// ended well is folded until someone wants to see it.
    collapsed: [bool; 4],
}

impl EventEmitter<QueueLeft> for QueuePanel {}

impl QueuePanel {
    #[profiling::function]
    pub fn new(backend: Rc<Backend>, cx: &mut Context<Self>) -> Self {
        Self {
            backend,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            selected: None,
            collapsed: [false, false, false, true],
        }
    }

    /// Whether there is anything to show. Without a task the queue takes no room.
    pub fn shown(&self) -> bool {
        !visible(&self.backend.jobs).is_empty()
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Does one of the queue's actions (see `actions.rs`).
    #[profiling::function]
    pub fn run_action(&mut self, id: ActionId, cx: &mut Context<Self>) {
        match id {
            ActionId::QueueClose => cx.emit(QueueLeft),
            ActionId::QueuePrevious => self.select_by(-1, cx),
            ActionId::QueueNext => self.select_by(1, cx),
            ActionId::QueueCancel => self.cancel_selected(cx),
            _ => {}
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

    fn is_collapsed(&self, section: Section) -> bool {
        self.collapsed[section as usize]
    }

    /// The sections that have tasks, each with its tasks in the order of the queue.
    fn sections(&self) -> Vec<(Section, Vec<JobSnapshot>)> {
        let tasks = visible(&self.backend.jobs);
        Section::ALL
            .into_iter()
            .map(|section| {
                let own = tasks
                    .iter()
                    .filter(|t| Section::of(t.status) == section)
                    .cloned()
                    .collect::<Vec<_>>();
                (section, own)
            })
            .filter(|(_, own)| !own.is_empty())
            .collect()
    }

    /// The tasks that are listed, in the order they are listed: those of a folded section
    /// are not among them.
    fn rows(&self) -> Vec<JobSnapshot> {
        self.sections()
            .into_iter()
            .filter(|(section, _)| !self.is_collapsed(*section))
            .flat_map(|(_, tasks)| tasks)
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
        let id = tasks[next].id;
        self.selected = Some(id);
        // Headings and rows are children of the list in one sequence.
        let mut child = 0;
        'sections: for (section, tasks) in self.sections() {
            child += 1;
            if self.is_collapsed(section) {
                continue;
            }
            for task in tasks {
                if task.id == id {
                    break 'sections;
                }
                child += 1;
            }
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

    #[profiling::function]
    fn render_task(
        &self,
        task: &JobSnapshot,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let (muted, muted_fg, danger, ring) = (
            theme.muted,
            theme.muted_foreground,
            theme.danger,
            theme.ring,
        );
        let id = task.id;
        let selected = self.selected == Some(id);
        let (state, bad) = state_text(task);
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
                ring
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
                                .tooltip("Cancels this task and every task that waits for it")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.backend.jobs.cancel(id);
                                    cx.notify();
                                })),
                        )
                    }),
            )
            // Which song it is for: the sections mix the tasks of all songs.
            .when(!task.group.is_empty(), |d| {
                d.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(task.group.clone()),
                )
            })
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
            })
    }
}

impl Render for QueuePanel {
    #[profiling::function]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections = self.sections();
        if sections.is_empty() {
            return div().into_any_element();
        }
        let focused = self.focus.contains_focused(window, cx);
        let theme = cx.theme();
        let (border, muted_fg, danger, bg) = (
            theme.border,
            theme.muted_foreground,
            theme.danger,
            theme.sidebar,
        );

        let mut list = div()
            .id("queue-list")
            .track_scroll(&self.scroll)
            // As tall as its tasks, up to a part of the column; beyond that it scrolls.
            .max_h(px(320.))
            .overflow_y_scroll()
            .pb_1()
            .v_flex();
        // One button cancels everything that runs or waits; it is on the first heading of
        // such tasks.
        let is_ended = |section: Section| matches!(section, Section::Failed | Section::Done);
        let active: Vec<u64> = sections
            .iter()
            .filter(|(section, _)| !is_ended(*section))
            .flat_map(|(_, tasks)| tasks.iter().map(|t| t.id))
            .collect();
        let cancel_all_at = sections
            .iter()
            .map(|(section, _)| *section)
            .find(|section| !is_ended(*section));
        for (section, tasks) in &sections {
            let section = *section;
            let collapsed = self.is_collapsed(section);
            let heading = format!(
                "{} {} · {}",
                if collapsed { "▸" } else { "▾" },
                section.title(),
                tasks.len()
            );
            let ended = is_ended(section);
            let active = active.clone();
            let ids: Vec<u64> = tasks.iter().map(|t| t.id).collect();
            list = list.child(
                div()
                    .h_flex()
                    .gap_2()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .child(
                        div()
                            .id(("queue-section", section as usize))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .cursor_pointer()
                            .when(section == Section::Failed, |d| d.text_color(danger))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let at = section as usize;
                                this.collapsed[at] = !this.collapsed[at];
                                cx.notify();
                            }))
                            .child(heading),
                    )
                    .when(ended, |d| {
                        let ids = ids.clone();
                        d.child(
                            Button::new(("queue-clear", section as usize))
                                .xsmall()
                                .label("Clear")
                                .tooltip("Removes these tasks from the list")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.backend.jobs.hide(&ids);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(cancel_all_at == Some(section) && active.len() > 1, |d| {
                        d.child(
                            Button::new("queue-cancel-all")
                                .xsmall()
                                .label("Cancel all")
                                .tooltip("Cancels every task that runs or waits")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.backend.jobs.cancel_many(&active);
                                    cx.notify();
                                })),
                        )
                    }),
            );
            if !collapsed {
                for task in tasks {
                    list = list.child(self.render_task(task, focused, cx));
                }
            }
        }

        // The keys as they are set on the shortcuts page.
        let key = |id| hint(id, cx);
        let select = match (key(ActionId::QueuePrevious), key(ActionId::QueueNext)) {
            (Some(up), Some(down)) => Some(format!("{up} and {down} select")),
            _ => None,
        };
        let hints = [
            select,
            key(ActionId::QueueCancel)
                .map(|key| format!("{key} cancels a task and what waits for it")),
            key(ActionId::QueueClose).map(|key| format!("{key} leaves")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        div()
            .key_context("Queue")
            .track_focus(&self.focus)
            .v_flex()
            .w_full()
            .flex_shrink_0()
            .bg(bg)
            .border_r_1()
            .border_t_1()
            .border_color(border)
            .child(list)
            // The keys only matter while the queue has the keyboard.
            .when(focused, |d| {
                d.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted_fg)
                        .child(hints),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the UI toolkit's prelude has a `test` attribute of its own.
    use super::Section;
    use stem_core::jobs::JobStatus;

    #[test]
    fn tasks_are_sorted_into_sections_by_how_they_stand() {
        assert_eq!(Section::of(JobStatus::Running), Section::Running);
        assert_eq!(Section::of(JobStatus::Queued), Section::Pending);
        assert_eq!(Section::of(JobStatus::Failed), Section::Failed);
        for ended in [JobStatus::Done, JobStatus::Cancelled] {
            assert_eq!(Section::of(ended), Section::Done);
        }
        // Failures come first, and only what ended without one starts folded.
        assert_eq!(Section::ALL[0], Section::Failed);
    }
}
