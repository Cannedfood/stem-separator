//! The processing queue, shown below the library in the main window while there is something
//! in it. The tasks are a tree: an album, its songs, the tasks of each song; a task that
//! belongs to no song stands for itself. A line says little (what it is, and how it stands
//! in a word); the line under the pointer or the keyboard is told in full below the list:
//! what it does, what it waits for, what it uses. An album or a song is one line until it
//! is opened, unless its tasks stand differently and one of them runs or failed. Cancelling a task cancels what depends on it;
//! the queue itself is `stem_core::jobs`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use stem_core::jobs::{JobSnapshot, JobStatus, Jobs, Priority, Resources, WaitingFor, format_eta};

use crate::actions::{ActionId, hint};
use crate::backend::Backend;

/// Side of an album's cover in its line.
const COVER_PX: f32 = 20.0;
/// Height of the progress bar under a line.
const BAR_PX: f32 = 2.0;
/// How far a line is moved in for each group it is in.
const INDENT_PX: f32 = 14.0;

/// The tasks the panel shows: everything that has not been cleared away.
pub fn visible(jobs: &Jobs) -> Vec<JobSnapshot> {
    jobs.snapshot().into_iter().filter(|j| !j.hidden).collect()
}

/// What a waiting task waits for, in words.
pub fn waiting_text(task: &JobSnapshot) -> String {
    waiting_for_text(&task.waiting_for)
}

fn waiting_for_text(waiting_for: &[WaitingFor]) -> String {
    if waiting_for.is_empty() {
        return "Waiting for its turn".to_string();
    }
    let names: Vec<String> = waiting_for.iter().map(|w| w.to_string()).collect();
    format!("Waiting for: {}", names.join(", "))
}

/// What a task said it uses, in words; nothing for a task that uses nothing.
fn uses_text(uses: &Resources) -> Option<String> {
    let parts: Vec<String> = [
        (uses.cores > 0).then_some(WaitingFor::Cores(uses.cores)),
        (uses.ram_mb > 0).then_some(WaitingFor::Ram(uses.ram_mb)),
        (uses.gpu > 0).then_some(WaitingFor::Gpu),
        (uses.io > 0).then_some(WaitingFor::Io),
    ]
    .into_iter()
    .flatten()
    .map(|w| w.to_string())
    .collect();
    (!parts.is_empty()).then(|| format!("Uses {}", parts.join(", ")))
}

/// The state of a task in full, and whether that is bad news.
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
        JobStatus::Queued => (waiting_text(task), false),
        JobStatus::Done if !task.message.is_empty() => (task.message.clone(), false),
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

/// What a line of the queue is: a group (by the keys of the groups down to it) or a task.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Group(String),
    Task(u64),
}

enum Item {
    Group(Node),
    Task(JobSnapshot),
}

/// An album or a song, with what is in it.
struct Node {
    /// The keys of the groups down to this one, joined.
    key: String,
    title: String,
    image: Option<PathBuf>,
    items: Vec<Item>,
}

/// How the tasks of a node stand, together.
#[derive(Default)]
struct Standing {
    running: usize,
    queued: usize,
    done: usize,
    failed: usize,
    cancelled: usize,
    /// Progress of the running tasks, each from 0 to 1, added up.
    partial: f32,
    /// Tasks that run or wait, and tasks that have ended.
    active: Vec<u64>,
    ended: Vec<u64>,
    /// What the waiting tasks wait for, each thing once.
    waiting_for: Vec<WaitingFor>,
    /// The title of the task, if there is only one.
    only: Option<String>,
}

impl Standing {
    fn add(&mut self, task: &JobSnapshot) {
        match task.status {
            JobStatus::Running => {
                self.running += 1;
                self.partial += task.fraction().unwrap_or(0.0);
            }
            JobStatus::Queued => {
                self.queued += 1;
                for w in &task.waiting_for {
                    if !self.waiting_for.contains(w) {
                        self.waiting_for.push(w.clone());
                    }
                }
            }
            JobStatus::Done => self.done += 1,
            JobStatus::Failed => self.failed += 1,
            JobStatus::Cancelled => self.cancelled += 1,
        }
        if task.is_active() {
            self.active.push(task.id);
        } else {
            self.ended.push(task.id);
        }
        self.only = (self.total() == 1).then(|| task.title.clone());
    }

    fn total(&self) -> usize {
        self.running + self.queued + self.done + self.failed + self.cancelled
    }

    /// As for a batch of tasks: running if any runs, waiting if some wait; otherwise
    /// failed if one failed, cancelled if one was cancelled, else done.
    fn status(&self) -> JobStatus {
        if self.running > 0 {
            JobStatus::Running
        } else if self.queued > 0 {
            JobStatus::Queued
        } else if self.failed > 0 {
            JobStatus::Failed
        } else if self.cancelled > 0 {
            JobStatus::Cancelled
        } else {
            JobStatus::Done
        }
    }

    /// Whether every task stands the same, so that listing them says nothing more.
    fn uniform(&self) -> bool {
        [
            self.running,
            self.queued,
            self.done,
            self.failed,
            self.cancelled,
        ]
        .iter()
        .filter(|n| **n > 0)
        .count()
            <= 1
    }

    /// Whether the tasks are listed without being asked for: when they stand differently
    /// and one of them runs or failed. Tasks that wait next to tasks that have ended are
    /// not: in a long queue that is most songs, and none of it is news.
    fn worth_opening(&self) -> bool {
        !self.uniform() && (self.running > 0 || self.failed > 0)
    }

    fn fraction(&self) -> f32 {
        ((self.done as f32 + self.partial) / self.total().max(1) as f32).clamp(0.0, 1.0)
    }

    /// The counts in words: "2 running, 5 waiting, 3 done".
    fn counts(&self) -> String {
        [
            (self.running, "running"),
            (self.queued, "waiting"),
            (self.done, "done"),
            (self.failed, "failed"),
            (self.cancelled, "cancelled"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

impl Node {
    fn standing(&self) -> Standing {
        let mut standing = Standing::default();
        self.count(&mut standing);
        standing
    }

    fn count(&self, standing: &mut Standing) {
        for item in &self.items {
            match item {
                Item::Group(node) => node.count(standing),
                Item::Task(task) => standing.add(task),
            }
        }
    }
}

/// Where a line comes in the list: what runs first, then what failed (it waits for the
/// user), what waits, and what has ended.
fn rank(status: JobStatus) -> u8 {
    match status {
        JobStatus::Running => 0,
        JobStatus::Failed => 1,
        JobStatus::Queued => 2,
        JobStatus::Done | JobStatus::Cancelled => 3,
    }
}

/// The tasks as a tree of their groups. Groups and tasks that stand for themselves are in
/// the order of [`rank`], and within that in the order of the queue; the tasks of a song
/// stay in the order of the queue.
fn tree(tasks: Vec<JobSnapshot>) -> Vec<Item> {
    fn insert(items: &mut Vec<Item>, prefix: &str, depth: usize, task: JobSnapshot) {
        let Some(group) = task.path.get(depth) else {
            items.push(Item::Task(task));
            return;
        };
        let key = format!("{prefix}/{}", group.key);
        let at = items
            .iter()
            .position(|item| matches!(item, Item::Group(node) if node.key == key));
        let at = at.unwrap_or_else(|| {
            items.push(Item::Group(Node {
                key: key.clone(),
                title: group.title.clone(),
                image: None,
                items: Vec::new(),
            }));
            items.len() - 1
        });
        let Item::Group(node) = &mut items[at] else {
            unreachable!()
        };
        if node.image.is_none() {
            node.image = group.image.clone();
        }
        insert(&mut node.items, &key, depth + 1, task);
    }
    fn sort(items: &mut [Item], top: bool) {
        let has_groups = items.iter().any(|item| matches!(item, Item::Group(_)));
        if top || has_groups {
            items.sort_by_cached_key(|item| match item {
                Item::Group(node) => rank(node.standing().status()),
                Item::Task(task) => rank(task.status),
            });
        }
        for item in items {
            if let Item::Group(node) = item {
                sort(&mut node.items, false);
            }
        }
    }
    let mut items = Vec::new();
    for task in tasks {
        insert(&mut items, "", 0, task);
    }
    sort(&mut items, true);
    items
}

/// A line of the list.
struct Row {
    key: RowKey,
    depth: usize,
    title: String,
    /// For a group: the picture, whether it is open, and how its tasks stand.
    group: Option<(Option<PathBuf>, bool, Standing)>,
    /// For a task: the task.
    task: Option<JobSnapshot>,
}

impl Row {
    fn status(&self) -> JobStatus {
        match (&self.group, &self.task) {
            (Some((.., standing)), _) => standing.status(),
            (_, Some(task)) => task.status,
            _ => JobStatus::Done,
        }
    }

    fn active(&self) -> Vec<u64> {
        match (&self.group, &self.task) {
            (Some((.., standing)), _) => standing.active.clone(),
            (_, Some(task)) if task.is_active() => vec![task.id],
            _ => Vec::new(),
        }
    }

    fn ended(&self) -> Vec<u64> {
        match (&self.group, &self.task) {
            (Some((.., standing)), _) => standing.ended.clone(),
            (_, Some(task)) if !task.is_active() => vec![task.id],
            _ => Vec::new(),
        }
    }

    fn fraction(&self) -> f32 {
        match (&self.group, &self.task) {
            (Some((.., standing)), _) => standing.fraction(),
            (_, Some(task)) => task.fraction().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    /// How it stands in a word or two, and whether that is bad news.
    fn brief(&self) -> (String, bool) {
        let cancelling = self.task.as_ref().is_some_and(|t| t.cancelling);
        match self.status() {
            JobStatus::Running if cancelling => ("Stopping…".into(), false),
            JobStatus::Running => (format!("{:.0}%", self.fraction() * 100.0), false),
            JobStatus::Queued => ("Waiting".into(), false),
            JobStatus::Done => ("Done".into(), false),
            JobStatus::Failed => ("Failed".into(), true),
            JobStatus::Cancelled => match self.task.as_ref().map(|t| &t.blocked_by) {
                Some(Some(b)) => ("Not run".into(), b.failed),
                _ => ("Cancelled".into(), false),
            },
        }
    }

    /// Everything about it, for the line that is pointed at: lines of text, the first of
    /// which may be bad news.
    fn detail(&self) -> (Vec<String>, bool) {
        if let Some(task) = &self.task {
            let (state, bad) = state_text(task);
            let mut lines = vec![state];
            let mut uses: Vec<String> = uses_text(&task.uses).into_iter().collect();
            if task.is_active() {
                match task.priority {
                    Priority::Low => uses.push("low priority".into()),
                    Priority::Normal => {}
                    Priority::High => uses.push("high priority".into()),
                }
            }
            if !uses.is_empty() {
                lines.push(uses.join(" · "));
            }
            return (lines, bad);
        }
        let Some((.., standing)) = &self.group else {
            return (Vec::new(), false);
        };
        let total = standing.total();
        let mut lines = vec![format!(
            "{total} {}: {}",
            if total == 1 { "task" } else { "tasks" },
            standing.counts()
        )];
        if standing.queued > 0 && standing.running == 0 {
            lines.push(waiting_for_text(&standing.waiting_for));
        }
        (lines, standing.failed > 0)
    }
}

/// The keyboard should leave the queue.
pub struct QueueLeft;

pub struct QueuePanel {
    backend: Rc<Backend>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// The line the keyboard acts on.
    selected: Option<RowKey>,
    /// The line under the pointer.
    hovered: Option<RowKey>,
    /// The groups that were opened or closed by hand: those are the other way round from
    /// how they would be on their own (see [`Standing::worth_opening`]).
    flipped: HashSet<String>,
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
            hovered: None,
            flipped: HashSet::new(),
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
            ActionId::QueueToggle => {
                if let Some(RowKey::Group(key)) = self.selected.clone() {
                    self.toggle(key, cx);
                }
            }
            ActionId::QueueCancel => self.cancel_selected(cx),
            _ => {}
        }
    }

    /// Gives the panel the keyboard, with a line selected if there is one.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let rows = self.rows();
        if !rows.iter().any(|r| Some(&r.key) == self.selected.as_ref()) {
            self.selected = rows.first().map(|r| r.key.clone());
        }
        cx.notify();
    }

    fn toggle(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.flipped.remove(&key) {
            self.flipped.insert(key);
        }
        cx.notify();
    }

    /// The lines that are listed, in the order they are listed: what is in a closed group
    /// is not among them.
    #[profiling::function]
    fn rows(&self) -> Vec<Row> {
        fn walk(items: Vec<Item>, depth: usize, flipped: &HashSet<String>, rows: &mut Vec<Row>) {
            for item in items {
                match item {
                    Item::Task(task) => rows.push(Row {
                        key: RowKey::Task(task.id),
                        depth,
                        title: task.title.clone(),
                        group: None,
                        task: Some(task),
                    }),
                    Item::Group(node) => {
                        let standing = node.standing();
                        let open = standing.worth_opening() != flipped.contains(&node.key);
                        rows.push(Row {
                            key: RowKey::Group(node.key),
                            depth,
                            title: node.title,
                            group: Some((node.image, open, standing)),
                            task: None,
                        });
                        if open {
                            walk(node.items, depth + 1, flipped, rows);
                        }
                    }
                }
            }
        }
        let mut rows = Vec::new();
        walk(
            tree(visible(&self.backend.jobs)),
            0,
            &self.flipped,
            &mut rows,
        );
        rows
    }

    fn select_by(&mut self, step: isize, cx: &mut Context<Self>) {
        let rows = self.rows();
        if rows.is_empty() {
            return;
        }
        let at = rows
            .iter()
            .position(|r| Some(&r.key) == self.selected.as_ref());
        let next = match at {
            Some(i) => (i as isize + step).clamp(0, rows.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(rows[next].key.clone());
        self.scroll.scroll_to_item(next);
        cx.notify();
    }

    fn cancel_selected(&mut self, cx: &mut Context<Self>) {
        let rows = self.rows();
        if let Some(row) = rows.iter().find(|r| Some(&r.key) == self.selected.as_ref()) {
            self.backend.jobs.cancel_many(&row.active());
            cx.notify();
        }
    }

    #[profiling::function]
    fn render_row(
        &self,
        index: usize,
        row: &Row,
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
        let (track, fill) = (theme.border, theme.muted_foreground);
        let key = row.key.clone();
        let selected = self.selected.as_ref() == Some(&key);
        let pointed = selected || self.hovered.as_ref() == Some(&key);
        let status = row.status();
        let ended = !matches!(status, JobStatus::Queued | JobStatus::Running);
        let (brief, bad) = row.brief();
        let (active, done) = (row.active(), row.ended());

        // What opens a group, or the same room for a task, so the titles line up.
        let mark = match &row.group {
            Some((_, open, _)) => {
                if *open {
                    "▾"
                } else {
                    "▸"
                }
            }
            None => "",
        };
        let open = matches!(&row.group, Some((_, true, _)));
        let mut title = row.title.clone();
        if let Some((_, false, standing)) = &row.group
            && let Some(only) = &standing.only
        {
            title = format!("{title} — {only}");
        }
        let (select_key, hover_key, toggle_key) = (key.clone(), key.clone(), key.clone());
        div()
            .id(("queue-row", index))
            .v_flex()
            .mx_2()
            .pl(px(4.0 + INDENT_PX * row.depth as f32))
            .pr_1()
            .rounded_md()
            .border_1()
            .border_color(if selected && focused {
                ring
            } else {
                gpui_kit::transparent_black()
            })
            .when(pointed, |d| d.bg(muted))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered = Some(hover_key.clone());
                } else if this.hovered.as_ref() == Some(&hover_key) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = Some(select_key.clone());
                this.focus.focus(window, cx);
                if let RowKey::Group(key) = &toggle_key {
                    this.toggle(key.clone(), cx);
                }
                cx.notify();
            }))
            .child(
                div()
                    .h_flex()
                    .h(px(26.))
                    .gap_1p5()
                    .child(
                        div()
                            .w(px(10.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(mark),
                    )
                    .when_some(
                        row.group.as_ref().and_then(|(image, ..)| image.clone()),
                        |d, image| {
                            d.child(
                                div()
                                    .size(px(COVER_PX))
                                    .flex_shrink_0()
                                    .rounded_sm()
                                    .overflow_hidden()
                                    .child(
                                        img(image).size(px(COVER_PX)).object_fit(ObjectFit::Cover),
                                    ),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .when(ended, |d| d.text_color(muted_fg))
                            .child(title),
                    )
                    // The buttons only on the line that is pointed at; the word otherwise.
                    .when(!pointed || (active.is_empty() && done.is_empty()), |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(if bad { danger } else { muted_fg })
                                .child(brief.clone()),
                        )
                    })
                    .when(pointed && !active.is_empty(), |d| {
                        let stopping = row.task.as_ref().is_some_and(|t| t.cancelling);
                        d.child(
                            Button::new(("queue-cancel", index))
                                .xsmall()
                                .label("Cancel")
                                .disabled(stopping)
                                .tooltip(if row.group.is_some() {
                                    "Cancels every task in here that runs or waits"
                                } else {
                                    "Cancels this task and every task that waits for it"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.backend.jobs.cancel_many(&active);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(
                        pointed && row.active().is_empty() && !done.is_empty(),
                        |d| {
                            d.child(
                                Button::new(("queue-clear", index))
                                    .xsmall()
                                    .label("Clear")
                                    .tooltip("Removes this from the list")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.backend.jobs.hide(&done);
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
            // A thin bar for a task and for a closed group that runs (an open group has
            // those of what is in it). Its room is there on every line, so that a line
            // is as tall whether it runs or not and the list does not move.
            .child(
                div()
                    .ml(px(16.))
                    .h(px(BAR_PX))
                    .rounded_full()
                    .overflow_hidden()
                    .when(status == JobStatus::Running && !open, |d| {
                        d.bg(track).child(
                            div()
                                .h_full()
                                .w(relative(row.fraction().clamp(0.0, 1.0)))
                                .bg(fill),
                        )
                    }),
            )
    }
}

impl Render for QueuePanel {
    #[profiling::function]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows();
        if rows.is_empty() {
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

        // What is in the queue, whether listed or inside a closed group.
        let mut all = Standing::default();
        for task in visible(&self.backend.jobs) {
            all.add(&task);
        }
        let (active, ended) = (all.active.clone(), all.ended.clone());
        let heading = div()
            .h_flex()
            .gap_2()
            .px_3()
            .pt_2()
            .pb_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(all.counts()),
            )
            .when(!ended.is_empty(), |d| {
                d.child(
                    Button::new("queue-clear-all")
                        .xsmall()
                        .label("Clear")
                        .tooltip("Removes the tasks that have ended from the list")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.backend.jobs.hide(&ended);
                            cx.notify();
                        })),
                )
            })
            .when(active.len() > 1, |d| {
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
            });

        let mut list = div()
            .id("queue-list")
            .track_scroll(&self.scroll)
            // As tall as its lines, up to a part of the column; beyond that it scrolls.
            .max_h(px(320.))
            .overflow_y_scroll()
            .pb_1()
            .v_flex();
        for (index, row) in rows.iter().enumerate() {
            list = list.child(self.render_row(index, row, focused, cx));
        }

        // The line under the pointer, else the one the keyboard is on, in full. A failure
        // that is neither is still told: it waits for someone to read it.
        let pointed = self.hovered.as_ref().or(self.selected.as_ref());
        let told = pointed
            .and_then(|key| rows.iter().find(|r| &r.key == key))
            .or_else(|| {
                rows.iter().find(|r| {
                    r.task
                        .as_ref()
                        .is_some_and(|t| t.status == JobStatus::Failed)
                })
            });
        // Always as tall as its three lines, so the list does not move while the pointer
        // goes over it.
        let mut detail = div()
            .v_flex()
            .h(px(62.))
            .flex_shrink_0()
            .overflow_hidden()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted_fg);
        match told {
            Some(row) => {
                let (lines, bad) = row.detail();
                detail = detail.child(div().truncate().child(row.title.clone()));
                for (i, line) in lines.into_iter().enumerate() {
                    detail = detail.child(
                        div()
                            .truncate()
                            .when(i == 0 && bad, |d| d.text_color(danger))
                            .child(line),
                    );
                }
            }
            None => detail = detail.child("Point at a line to read more about it"),
        }

        // The keys as they are set on the shortcuts page.
        let key = |id| hint(id, cx);
        let select = match (key(ActionId::QueuePrevious), key(ActionId::QueueNext)) {
            (Some(up), Some(down)) => Some(format!("{up} and {down} select")),
            _ => None,
        };
        let hints = [
            select,
            key(ActionId::QueueToggle).map(|key| format!("{key} opens and closes")),
            key(ActionId::QueueCancel).map(|key| format!("{key} cancels")),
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
            .child(heading)
            .child(list)
            .child(detail)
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
    use super::{Item, RowKey, tree, uses_text, waiting_for_text};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use stem_core::jobs::{Group, JobStatus, Jobs, Resources, Task, WaitingFor};

    fn titles(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Item::Group(node) => format!("{}[{}]", node.title, titles(&node.items).join(" ")),
                Item::Task(task) => task.title.clone(),
            })
            .collect()
    }

    #[test]
    fn tasks_are_a_tree_of_album_song_and_task_with_what_runs_first() {
        // One core: the first task runs, the others wait.
        let jobs = Jobs::with_capacity(Resources::cores(1));
        let release = Arc::new(AtomicBool::new(false));
        let add = |title: &str, path: &[(&str, &str)]| {
            let release = release.clone();
            let path: Vec<Group> = path.iter().map(|(k, t)| Group::new(*k, *t)).collect();
            jobs.add(
                Task::new(title, title)
                    .uses(Resources::cores(1))
                    .within(path),
                move |_| {
                    while !release.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                },
            );
        };
        let (a, b) = (("album:a", "A"), ("album:b", "B"));
        add("scan", &[]);
        add("a1.x", &[a, ("song:1", "A1")]);
        add("b1.x", &[b, ("song:2", "B1")]);
        add("b1.y", &[b, ("song:2", "B1")]);
        add("a2.x", &[a, ("song:3", "A2")]);
        let items = tree(jobs.snapshot());
        // The scan runs and comes first; the albums keep the order of the queue.
        assert_eq!(
            titles(&items),
            ["scan", "A[A1[a1.x] A2[a2.x]]", "B[B1[b1.x b1.y]]"]
        );
        let Item::Group(album) = &items[1] else {
            panic!()
        };
        let standing = album.standing();
        assert!(standing.uniform() && !standing.worth_opening());
        assert_eq!(standing.status(), JobStatus::Queued);
        assert_eq!(standing.counts(), "2 waiting");
        assert_eq!(standing.waiting_for, [WaitingFor::Cores(1)]);
        assert_ne!(RowKey::Group(album.key.clone()), RowKey::Task(1));
        release.store(true, Ordering::Relaxed);
        while jobs.has_active() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn what_a_task_waits_for_and_uses_is_said_in_words() {
        assert_eq!(waiting_for_text(&[]), "Waiting for its turn");
        assert_eq!(
            waiting_for_text(&[
                WaitingFor::Cores(4),
                WaitingFor::Ram(1024),
                WaitingFor::Task("Separate with htdemucs".into())
            ]),
            "Waiting for: 4 cores, 1 GB RAM, Separate with htdemucs"
        );
        assert_eq!(
            uses_text(&Resources::cores(2).ram_gb(4).gpu()).as_deref(),
            Some("Uses 2 cores, 4 GB RAM, the graphics card")
        );
        assert_eq!(uses_text(&Resources::NONE), None);
    }
}
