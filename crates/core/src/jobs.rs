//! The processing queue: background tasks with dependencies, progress and ETA.
//!
//! A task runs on its own thread and reports through a [`JobHandle`]; the UI polls
//! [`Jobs::snapshot`]. A task says what it expects to use of the machine ([`Resources`]:
//! cores, memory, the graphics card, disk and network) and how urgent it is ([`Priority`]).
//! It starts once every task it depends on is done and what it uses is free. The tasks are
//! looked at by priority, then in the order they were submitted; one that is ready but has
//! to wait for something keeps the tasks behind it from taking that same thing, so a large
//! task is not passed over for ever by small ones. What a task uses is what it declared,
//! an estimate: nothing is measured while it runs.
//!
//! Cancelling a task cancels every task that depends on it, directly or through others, at
//! once; tasks that do not depend on it are left alone. A task that fails does the same to
//! its dependents. A running task is asked to stop through [`JobHandle::is_cancelled`], which
//! its body has to poll; it counts as cancelled when the body has returned.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    /// Waiting for the tasks it depends on, or for a place in its lane.
    Queued,
    Running,
    Done,
    Failed,
    /// Cancelled by the user, or not run because a task it depends on failed or was
    /// cancelled ([`JobSnapshot::blocked_by`] says which).
    Cancelled,
}

/// What a task expects to use while it runs. The queue starts a task only when all of it
/// is free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    /// Processor cores it keeps busy.
    pub cores: u32,
    /// Memory, in megabytes.
    pub ram_mb: u64,
    /// The graphics card: 1 for a task that computes on it. One such task runs at a time.
    pub gpu: u32,
    /// Disk and network: 1 for a task that mostly reads, writes or downloads.
    pub io: u32,
}

/// The kinds of [`Resources`], in the order they are named to the user.
const KINDS: usize = 4;

impl Resources {
    /// For a task that uses next to nothing: it never waits for the machine.
    pub const NONE: Self = Self {
        cores: 0,
        ram_mb: 0,
        gpu: 0,
        io: 0,
    };

    pub const fn cores(cores: u32) -> Self {
        Self {
            cores,
            ..Self::NONE
        }
    }

    pub const fn ram_gb(mut self, gb: u64) -> Self {
        self.ram_mb = gb * 1024;
        self
    }

    pub const fn gpu(mut self) -> Self {
        self.gpu = 1;
        self
    }

    pub const fn io(mut self) -> Self {
        self.io = 1;
        self
    }

    /// What this machine has to give: every core, three quarters of its memory (the rest
    /// is for the app itself and everything else that runs), one graphics card, and two
    /// tasks on disk and network at a time.
    pub fn of_this_machine() -> Self {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let ram_mb = system.total_memory() / (1024 * 1024);
        Self {
            cores: cores as u32,
            // A machine that does not say how much it has is taken to have 8 GB.
            ram_mb: if ram_mb == 0 { 8192 } else { ram_mb } * 3 / 4,
            gpu: 1,
            io: 2,
        }
    }

    /// This with only `cores_percent` of the cores and `ram_percent` of the memory (each
    /// taken as between 1 and 100), but never less than one core and one gigabyte, or all
    /// the memory if that is less: with nothing to give out, nothing could run well.
    pub fn limited(&self, cores_percent: u32, ram_percent: u32) -> Self {
        let part = |all: u64, percent: u32, least: u64| {
            (all * u64::from(percent.clamp(1, 100)) / 100).clamp(least.min(all), all)
        };
        Self {
            cores: part(u64::from(self.cores), cores_percent, 1) as u32,
            ram_mb: part(self.ram_mb, ram_percent, 1024),
            ..*self
        }
    }

    fn amounts(&self) -> [u64; KINDS] {
        [
            u64::from(self.cores),
            self.ram_mb,
            u64::from(self.gpu),
            u64::from(self.io),
        ]
    }

    fn from_amounts(a: [u64; KINDS]) -> Self {
        Self {
            cores: a[0] as u32,
            ram_mb: a[1],
            gpu: a[2] as u32,
            io: a[3] as u32,
        }
    }

    /// No more of anything than `all` has: a task that asks for more than the machine has
    /// runs when it has the machine to itself.
    fn at_most(&self, all: &Self) -> Self {
        let (a, b) = (self.amounts(), all.amounts());
        Self::from_amounts(std::array::from_fn(|k| a[k].min(b[k])))
    }

    fn plus(&self, other: &Self) -> Self {
        let (a, b) = (self.amounts(), other.amounts());
        Self::from_amounts(std::array::from_fn(|k| a[k] + b[k]))
    }

    fn minus(&self, other: &Self) -> Self {
        let (a, b) = (self.amounts(), other.amounts());
        Self::from_amounts(std::array::from_fn(|k| a[k].saturating_sub(b[k])))
    }

    /// What a task that needs `self` waits for, as the user is told: the kinds `lacking`.
    fn waits(&self, lacking: [bool; KINDS]) -> Vec<WaitingFor> {
        let all = [
            WaitingFor::Cores(self.cores),
            WaitingFor::Ram(self.ram_mb),
            WaitingFor::Gpu,
            WaitingFor::Io,
        ];
        all.into_iter()
            .zip(lacking)
            .filter_map(|(w, lacking)| lacking.then_some(w))
            .collect()
    }
}

/// How urgent a task is. Among the tasks that could start, the more urgent goes first; a
/// task that runs is never stopped for another. A task is at least as urgent as the most
/// urgent task that waits for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Work on the whole library that nobody waits for.
    Low,
    #[default]
    Normal,
    /// Something the user asked for and is looking at.
    High,
}

impl Priority {
    fn from_u8(n: u8) -> Self {
        match n {
            0 => Self::Low,
            1 => Self::Normal,
            _ => Self::High,
        }
    }
}

/// One thing a queued task waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitingFor {
    /// Another task (its title) that has to be done first.
    Task(String),
    /// This many cores to be free.
    Cores(u32),
    /// This much memory to be free, in megabytes.
    Ram(u64),
    /// The graphics card.
    Gpu,
    /// A turn at disk and network.
    Io,
}

impl std::fmt::Display for WaitingFor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Task(title) => write!(f, "{title}"),
            Self::Cores(1) => write!(f, "1 core"),
            Self::Cores(n) => write!(f, "{n} cores"),
            Self::Ram(mb) if *mb >= 1024 => {
                write!(f, "{} GB RAM", (*mb as f64 / 1024.0 * 10.0).round() / 10.0)
            }
            Self::Ram(mb) => write!(f, "{mb} MB RAM"),
            Self::Gpu => write!(f, "the graphics card"),
            Self::Io => write!(f, "disk and network"),
        }
    }
}

/// What a task belongs to, for showing the queue as a tree: an album, a song.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// Tells groups apart; two tasks are in the same group if the keys are the same.
    pub key: String,
    pub title: String,
    /// A picture for it (the cover of an album).
    pub image: Option<std::path::PathBuf>,
}

impl Group {
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            image: None,
        }
    }

    pub fn image(mut self, image: Option<std::path::PathBuf>) -> Self {
        self.image = image;
        self
    }
}

/// Why a task was not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedBy {
    pub id: u64,
    pub title: String,
    /// True if that task did not run itself, because of yet another task.
    pub not_run: bool,
    /// True if a failure is behind it (of that task, or of the one that kept it from
    /// running, and so on); false if the user cancelled something.
    pub failed: bool,
}

#[derive(Clone, Debug)]
pub struct JobSnapshot {
    pub id: u64,
    pub title: String,
    /// Free-form key the UI uses to find a task (e.g. `separate:42`).
    pub key: String,
    /// The groups the task is in, outermost first (an album, then a song); none for a
    /// task that stands for itself.
    pub path: Arc<Vec<Group>>,
    /// Tasks submitted together share a batch number (0: none).
    pub batch: u64,
    pub uses: Resources,
    pub priority: Priority,
    pub status: JobStatus,
    /// Running, but asked to stop.
    pub cancelling: bool,
    pub message: String,
    pub done: u64,
    /// 0 when the total is unknown.
    pub total: u64,
    pub eta: Option<Duration>,
    pub error: Option<String>,
    /// The tasks this one depends on.
    pub deps: Vec<u64>,
    /// What a queued task waits for: the tasks that have to be done first, or, once they
    /// are, what of the machine is not free. Empty for a moment between the two.
    pub waiting_for: Vec<WaitingFor>,
    /// Set if it was not run because of another task.
    pub blocked_by: Option<BlockedBy>,
    /// Finished and cleared from the queue view.
    pub hidden: bool,
}

impl JobSnapshot {
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f32 / self.total as f32).clamp(0.0, 1.0))
    }

    pub fn is_active(&self) -> bool {
        matches!(self.status, JobStatus::Queued | JobStatus::Running)
    }
}

/// Several tasks seen as one piece of work, e.g. all analysis steps of a song.
#[derive(Clone, Debug)]
pub struct Summary {
    /// The batch the tasks belong to.
    pub batch: u64,
    /// Running if any task runs, queued if some wait; otherwise failed if one failed,
    /// cancelled if one was cancelled, else done.
    pub status: JobStatus,
    pub total: usize,
    /// Tasks that are done.
    pub finished: usize,
    /// Finished tasks plus the progress of the running ones, over all tasks.
    pub fraction: f32,
    /// Title of a running task, if any.
    pub current: Option<String>,
    /// Error of the first failed task.
    pub error: Option<String>,
}

impl Summary {
    pub fn is_active(&self) -> bool {
        matches!(self.status, JobStatus::Queued | JobStatus::Running)
    }
}

struct JobState {
    id: u64,
    title: String,
    key: String,
    path: Arc<Vec<Group>>,
    batch: u64,
    uses: Resources,
    priority: std::sync::atomic::AtomicU8,
    /// What of the machine it waits for, as the scheduler last found it.
    waiting: Mutex<Vec<WaitingFor>>,
    deps: Vec<Arc<JobState>>,
    status: Mutex<JobStatus>,
    message: Mutex<String>,
    error: Mutex<Option<String>>,
    blocked_by: Mutex<Option<BlockedBy>>,
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    hidden: AtomicBool,
    /// When the task ended (done, failed, cancelled or not run).
    ended: Mutex<Option<Instant>>,
    /// Dropped from the queue with [`Jobs::forget`]; it may still be running to its end.
    forgotten: AtomicBool,
    eta: Mutex<EtaEstimator>,
    /// For a handle made by [`JobHandle::part`]: the task it reports to and the stretch of
    /// that task's progress it covers.
    part_of: Option<(Arc<JobState>, f32, f32)>,
}

impl JobState {
    fn new(task: Task, id: u64, deps: Vec<Arc<JobState>>, status: JobStatus) -> Self {
        Self {
            id,
            title: task.title,
            key: task.key,
            path: Arc::new(task.path),
            batch: task.batch,
            uses: task.uses,
            priority: std::sync::atomic::AtomicU8::new(task.priority as u8),
            waiting: Mutex::new(Vec::new()),
            deps,
            status: Mutex::new(status),
            message: Mutex::new(String::new()),
            error: Mutex::new(None),
            blocked_by: Mutex::new(None),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            hidden: AtomicBool::new(false),
            ended: Mutex::new(None),
            forgotten: AtomicBool::new(false),
            eta: Mutex::new(EtaEstimator::default()),
            part_of: None,
        }
    }

    fn status(&self) -> JobStatus {
        *self.status.lock()
    }

    fn priority(&self) -> Priority {
        Priority::from_u8(self.priority.load(Ordering::Relaxed))
    }

    fn set_status(&self, status: JobStatus) {
        if !matches!(status, JobStatus::Queued | JobStatus::Running) {
            *self.ended.lock() = Some(Instant::now());
        }
        *self.status.lock() = status;
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
            || self
                .part_of
                .as_ref()
                .is_some_and(|(p, ..)| p.is_cancelled())
    }
}

/// Passed to the task body for reporting progress.
#[derive(Clone)]
pub struct JobHandle(Arc<JobState>);

impl JobHandle {
    /// A handle that is not attached to any queue (for CLI use and tests).
    pub fn detached() -> Self {
        Self(Arc::new(JobState::new(
            Task::new("", ""),
            0,
            Vec::new(),
            JobStatus::Running,
        )))
    }

    /// A handle for one step of this task: its progress from 0 to 1 moves this task's from
    /// `from` to `to`, its messages become this task's, and it is cancelled with this task.
    pub fn part(&self, from: f32, to: f32) -> Self {
        let mut state = JobState::new(Task::new("", ""), 0, Vec::new(), JobStatus::Running);
        state.part_of = Some((self.0.clone(), from, to));
        Self(Arc::new(state))
    }

    fn report(&self, done: u64) {
        self.0.eta.lock().observe(done, Instant::now());
        if let Some((parent, from, to)) = &self.0.part_of {
            let total = self.0.total.load(Ordering::Relaxed);
            if total > 0 {
                let f = (done as f32 / total as f32).clamp(0.0, 1.0);
                Self(parent.clone()).set_fraction(from + (to - from) * f);
            }
        }
    }

    pub fn set_message(&self, message: impl Into<String>) {
        let message = message.into();
        if let Some((parent, ..)) = &self.0.part_of {
            Self(parent.clone()).set_message(message.clone());
        }
        *self.0.message.lock() = message;
    }

    pub fn set_total(&self, total: u64) {
        self.0.total.store(total, Ordering::Relaxed);
    }

    pub fn set_done(&self, done: u64) {
        self.0.done.store(done, Ordering::Relaxed);
        self.report(done);
    }

    pub fn inc(&self, n: u64) {
        let done = self.0.done.fetch_add(n, Ordering::Relaxed) + n;
        self.report(done);
    }

    /// Progress as a fraction, for work without natural units.
    pub fn set_fraction(&self, f: f32) {
        self.set_total(1000);
        self.set_done((f.clamp(0.0, 1.0) * 1000.0) as u64);
    }

    /// True once the task was asked to stop. A body polls this and returns (with any error;
    /// the task counts as cancelled either way) without storing a result.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// An error for a body to return when it stops because of [`JobHandle::is_cancelled`].
    pub fn check_cancelled(&self) -> anyhow::Result<()> {
        if self.is_cancelled() {
            anyhow::bail!("cancelled")
        }
        Ok(())
    }

    pub fn message(&self) -> String {
        self.0.message.lock().clone()
    }

    /// Asks the body to stop. Only for handles that are not in a queue; in a queue, use
    /// [`Jobs::cancel`], which also cancels the dependents.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    /// False once the queue was told to forget the task.
    fn known(&self) -> bool {
        !self.0.forgotten.load(Ordering::Relaxed)
    }

    #[profiling::function]
    pub fn snapshot(&self) -> JobSnapshot {
        let done = self.0.done.load(Ordering::Relaxed);
        let total = self.0.total.load(Ordering::Relaxed);
        let status = self.0.status();
        JobSnapshot {
            id: self.0.id,
            title: self.0.title.clone(),
            key: self.0.key.clone(),
            path: self.0.path.clone(),
            batch: self.0.batch,
            uses: self.0.uses,
            priority: self.0.priority(),
            status,
            cancelling: status == JobStatus::Running && self.is_cancelled(),
            message: self.0.message.lock().clone(),
            done,
            total,
            eta: if status == JobStatus::Running {
                self.0.eta.lock().eta(done, total, Instant::now())
            } else {
                None
            },
            error: self.0.error.lock().clone(),
            deps: self.0.deps.iter().map(|d| d.id).collect(),
            waiting_for: if status == JobStatus::Queued {
                let tasks: Vec<WaitingFor> = self
                    .0
                    .deps
                    .iter()
                    .filter(|d| d.status() != JobStatus::Done)
                    .map(|d| WaitingFor::Task(d.title.clone()))
                    .collect();
                if tasks.is_empty() {
                    self.0.waiting.lock().clone()
                } else {
                    tasks
                }
            } else {
                Vec::new()
            },
            blocked_by: self.0.blocked_by.lock().clone(),
            hidden: self.0.hidden.load(Ordering::Relaxed),
        }
    }
}

/// Estimates remaining time from a smoothed progress rate.
#[derive(Default)]
pub struct EtaEstimator {
    start: Option<(Instant, u64)>,
    last: Option<(Instant, u64)>,
    /// Units per second, exponentially smoothed.
    rate: Option<f64>,
}

impl EtaEstimator {
    pub fn observe(&mut self, done: u64, now: Instant) {
        let Some((t0, d0)) = self.last else {
            self.start = Some((now, done));
            self.last = Some((now, done));
            return;
        };
        let dt = now.duration_since(t0).as_secs_f64();
        if dt < 0.25 || done <= d0 {
            return;
        }
        let instant = (done - d0) as f64 / dt;
        self.rate = Some(match self.rate {
            Some(r) => r * 0.7 + instant * 0.3,
            None => instant,
        });
        self.last = Some((now, done));
    }

    pub fn eta(&self, done: u64, total: u64, _now: Instant) -> Option<Duration> {
        let rate = self.rate?;
        if total == 0 || done >= total || rate <= 0.0 {
            return None;
        }
        Some(Duration::from_secs_f64((total - done) as f64 / rate))
    }
}

/// A task to put in the queue; the work itself is given to [`Jobs::add`].
#[derive(Clone, Debug)]
pub struct Task {
    uses: Resources,
    priority: Priority,
    key: String,
    title: String,
    path: Vec<Group>,
    batch: u64,
    after: Vec<u64>,
}

impl Task {
    /// A task that uses nothing of the machine, until [`Task::uses`] says what it does.
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            uses: Resources::NONE,
            priority: Priority::Normal,
            key: key.into(),
            title: title.into(),
            path: Vec::new(),
            batch: 0,
            after: Vec::new(),
        }
    }

    /// What the task expects to use while it runs.
    pub fn uses(mut self, uses: Resources) -> Self {
        self.uses = uses;
        self
    }

    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }

    /// The groups the task is in, outermost first (an album, then a song).
    pub fn within(mut self, path: impl IntoIterator<Item = Group>) -> Self {
        self.path = path.into_iter().collect();
        self
    }

    /// A number from [`Jobs::new_batch`], shared by tasks that are submitted together.
    pub fn batch(mut self, batch: u64) -> Self {
        self.batch = batch;
        self
    }

    /// The tasks (ids from [`Jobs::add`]) that must be done before this one starts.
    pub fn after(mut self, ids: impl IntoIterator<Item = u64>) -> Self {
        self.after.extend(ids);
        self
    }
}

type JobFn = Box<dyn FnOnce(&JobHandle) -> anyhow::Result<()> + Send + 'static>;

struct Sched {
    /// Every task ever submitted, in submission order (a dependency always comes before its
    /// dependents).
    jobs: Vec<JobHandle>,
    /// Tasks that have not started, in submission order.
    pending: Vec<(JobHandle, JobFn)>,
    /// What the running tasks use, together.
    in_use: Resources,
}

struct Inner {
    next_id: AtomicU64,
    next_batch: AtomicU64,
    /// What there is to give out.
    capacity: Resources,
    sched: Mutex<Sched>,
    /// Bumped whenever a task starts or ends; lets the UI notice changes cheaply.
    generation: AtomicU64,
}

impl Drop for Inner {
    /// A queue nobody holds any more cannot be seen or cancelled: stop what still runs. The
    /// tasks that had not started go with the queue.
    fn drop(&mut self) {
        for job in &self.sched.get_mut().jobs {
            job.0.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub struct Jobs(Arc<Inner>);

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}

impl Jobs {
    pub fn new() -> Self {
        Self::with_capacity(Resources::of_this_machine())
    }

    /// A queue that gives out `capacity`, whatever the machine has.
    pub fn with_capacity(capacity: Resources) -> Self {
        Self(Arc::new(Inner {
            next_id: AtomicU64::new(1),
            next_batch: AtomicU64::new(1),
            capacity,
            sched: Mutex::new(Sched {
                jobs: Vec::new(),
                pending: Vec::new(),
                in_use: Resources::NONE,
            }),
            generation: AtomicU64::new(0),
        }))
    }

    pub fn capacity(&self) -> Resources {
        self.0.capacity
    }

    /// A number for [`Task::batch`].
    pub fn new_batch(&self) -> u64 {
        self.0.next_batch.fetch_add(1, Ordering::Relaxed)
    }

    /// Queues a task without dependencies.
    #[profiling::function]
    pub fn submit(
        &self,
        uses: Resources,
        key: impl Into<String>,
        title: impl Into<String>,
        body: impl FnOnce(&JobHandle) -> anyhow::Result<()> + Send + 'static,
    ) -> u64 {
        self.add(Task::new(key, title).uses(uses), body)
    }

    /// Makes the tasks of `batch` that have not started at least as urgent as `priority`.
    pub fn raise_priority(&self, batch: u64, priority: Priority) {
        let mut sched = self.0.sched.lock();
        for (job, _) in &sched.pending {
            if job.0.batch == batch {
                job.0.priority.fetch_max(priority as u8, Ordering::Relaxed);
            }
        }
        Self::schedule(&self.0, &mut sched);
        self.0.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Queues a task and returns its id. A dependency that is not in the queue counts as
    /// failed.
    #[profiling::function]
    pub fn add(
        &self,
        task: Task,
        body: impl FnOnce(&JobHandle) -> anyhow::Result<()> + Send + 'static,
    ) -> u64 {
        let mut sched = self.0.sched.lock();
        // Ids are given out under the lock, so the list stays sorted by id.
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let mut deps = Vec::new();
        let mut unknown = None;
        for dep in &task.after {
            match sched.jobs.iter().find(|j| j.0.id == *dep) {
                Some(j) => deps.push(j.0.clone()),
                None => unknown = Some(*dep),
            }
        }
        let handle = JobHandle(Arc::new(JobState::new(task, id, deps, JobStatus::Queued)));
        sched.jobs.push(handle.clone());
        if let Some(dep) = unknown {
            *handle.0.blocked_by.lock() = Some(BlockedBy {
                id: dep,
                title: "a task that is no longer in the queue".into(),
                not_run: false,
                failed: true,
            });
            handle.0.set_status(JobStatus::Cancelled);
            self.0.generation.fetch_add(1, Ordering::Relaxed);
        } else {
            sched.pending.push((handle, Box::new(body)));
            Self::schedule(&self.0, &mut sched);
        }
        id
    }

    /// Drops the pending tasks that can no longer run and starts those that can. Called
    /// with the lock held after every change.
    fn schedule(inner: &Arc<Inner>, sched: &mut Sched) {
        let mut i = 0;
        while i < sched.pending.len() {
            let job = sched.pending[i].0.0.clone();
            // One pass is enough for chains: a dependency comes before its dependents, so
            // it is already marked when they are looked at.
            let blocker = job.deps.iter().find(|d| {
                d.is_cancelled() || matches!(d.status(), JobStatus::Failed | JobStatus::Cancelled)
            });
            if job.is_cancelled() || blocker.is_some() {
                if let Some(d) = blocker {
                    let behind = d.blocked_by.lock().clone();
                    *job.blocked_by.lock() = Some(BlockedBy {
                        id: d.id,
                        title: d.title.clone(),
                        not_run: behind.is_some(),
                        failed: d.status() == JobStatus::Failed || behind.is_some_and(|b| b.failed),
                    });
                    job.cancelled.store(true, Ordering::Relaxed);
                }
                job.set_status(JobStatus::Cancelled);
                drop(sched.pending.remove(i));
                inner.generation.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            i += 1;
        }

        // How urgent each waiting task is: as urgent as the most urgent task that waits
        // for it. Dependents come after their dependencies, so going backwards passes it
        // all the way down a chain.
        let mut urgency: std::collections::HashMap<u64, Priority> = sched
            .pending
            .iter()
            .map(|(job, _)| (job.0.id, job.0.priority()))
            .collect();
        for (job, _) in sched.pending.iter().rev() {
            let own = urgency[&job.0.id];
            for dep in &job.0.deps {
                if let Some(p) = urgency.get_mut(&dep.id) {
                    *p = (*p).max(own);
                }
            }
        }
        let mut order: Vec<(Priority, u64)> = urgency.into_iter().map(|(id, p)| (p, id)).collect();
        order.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        // What is free, and the kinds a task further up is waiting for: those are not
        // given to the tasks behind it.
        let capacity = inner.capacity;
        let mut free = capacity.minus(&sched.in_use);
        let mut kept = [false; KINDS];
        let mut failed_to_start = false;
        for (_, id) in order {
            let Some(at) = sched.pending.iter().position(|(job, _)| job.0.id == id) else {
                continue;
            };
            let job = sched.pending[at].0.0.clone();
            if !job.deps.iter().all(|d| d.status() == JobStatus::Done) {
                continue;
            }
            // A task that asks for more than there is (more cores than the limit, say)
            // runs all the same, once it can have all there is.
            let need = job.uses.at_most(&capacity);
            let (needs, has) = (need.amounts(), free.amounts());
            let lacking: [bool; KINDS] =
                std::array::from_fn(|k| needs[k] > 0 && (needs[k] > has[k] || kept[k]));
            if lacking.contains(&true) {
                for k in 0..KINDS {
                    kept[k] |= lacking[k];
                }
                *job.waiting.lock() = need.waits(lacking);
                continue;
            }
            let (handle, body) = sched.pending.remove(at);
            job.waiting.lock().clear();
            free = free.minus(&need);
            sched.in_use = sched.in_use.plus(&need);
            job.set_status(JobStatus::Running);
            inner.generation.fetch_add(1, Ordering::Relaxed);
            let weak = Arc::downgrade(inner);
            let spawned = std::thread::Builder::new()
                .name("stem-task".into())
                .spawn(move || Self::run(weak, handle, body));
            if let Err(e) = spawned {
                *job.error.lock() = Some(format!("could not start a thread: {e}"));
                job.set_status(JobStatus::Failed);
                sched.in_use = sched.in_use.minus(&need);
                free = free.plus(&need);
                failed_to_start = true;
            }
        }
        // What waited for a task that could not be started has to go too.
        if failed_to_start {
            Self::schedule(inner, sched);
        }
    }

    fn run(queue: Weak<Inner>, handle: JobHandle, body: JobFn) {
        profiling::scope!("task", &handle.0.title);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&handle)));
        let job = &handle.0;
        let status = match result {
            // Also when the body got to its end: its dependents are gone already.
            _ if job.is_cancelled() => JobStatus::Cancelled,
            Ok(Ok(())) => JobStatus::Done,
            Ok(Err(e)) => {
                *job.error.lock() = Some(format!("{e:#}"));
                JobStatus::Failed
            }
            Err(_) => {
                *job.error.lock() = Some("internal error (panic)".into());
                JobStatus::Failed
            }
        };
        match queue.upgrade() {
            Some(inner) => {
                let mut sched = inner.sched.lock();
                job.set_status(status);
                sched.in_use = sched.in_use.minus(&job.uses.at_most(&inner.capacity));
                inner.generation.fetch_add(1, Ordering::Relaxed);
                Self::schedule(&inner, &mut sched);
            }
            None => job.set_status(status),
        }
    }

    /// Cancels a task and every task that depends on it, directly or through others. Tasks
    /// that have not started are cancelled at once; a running one is asked to stop and is
    /// cancelled when its body returns. Does nothing to a task that has ended.
    pub fn cancel(&self, id: u64) {
        self.cancel_many(&[id]);
    }

    #[profiling::function]
    pub fn cancel_many(&self, ids: &[u64]) {
        let mut sched = self.0.sched.lock();
        for j in &sched.jobs {
            if ids.contains(&j.0.id)
                && matches!(j.0.status(), JobStatus::Queued | JobStatus::Running)
            {
                j.0.cancelled.store(true, Ordering::Relaxed);
            }
        }
        Self::schedule(&self.0, &mut sched);
        self.0.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Every task, in submission order.
    #[profiling::function]
    pub fn snapshot(&self) -> Vec<JobSnapshot> {
        let sched = self.0.sched.lock();
        sched
            .jobs
            .iter()
            .filter(|j| j.known())
            .map(|j| j.snapshot())
            .collect()
    }

    /// The most recent task with this key, if any.
    #[profiling::function]
    pub fn find(&self, key: &str) -> Option<JobSnapshot> {
        let sched = self.0.sched.lock();
        sched
            .jobs
            .iter()
            .rev()
            .find(|j| j.known() && j.0.key == key)
            .map(|j| j.snapshot())
    }

    /// The tasks whose key starts with `prefix`, of the most recent batch that has any, as
    /// one piece of work.
    #[profiling::function]
    pub fn summary(&self, prefix: &str) -> Option<Summary> {
        let sched = self.0.sched.lock();
        let batch = sched
            .jobs
            .iter()
            .rev()
            .find(|j| j.known() && j.0.key.starts_with(prefix))?
            .0
            .batch;
        let tasks: Vec<JobSnapshot> = sched
            .jobs
            .iter()
            .filter(|j| j.known() && j.0.batch == batch && j.0.key.starts_with(prefix))
            .map(|j| j.snapshot())
            .collect();
        let count = |s: JobStatus| tasks.iter().filter(|t| t.status == s).count();
        let (running, queued) = (count(JobStatus::Running), count(JobStatus::Queued));
        let finished = count(JobStatus::Done);
        let status = if running > 0 {
            JobStatus::Running
        } else if queued > 0 {
            JobStatus::Queued
        } else if count(JobStatus::Failed) > 0 {
            JobStatus::Failed
        } else if count(JobStatus::Cancelled) > 0 {
            JobStatus::Cancelled
        } else {
            JobStatus::Done
        };
        let partial: f32 = tasks
            .iter()
            .filter(|t| t.status == JobStatus::Running)
            .filter_map(|t| t.fraction())
            .sum();
        Some(Summary {
            batch,
            status,
            total: tasks.len(),
            finished,
            fraction: ((finished as f32 + partial) / tasks.len() as f32).clamp(0.0, 1.0),
            current: tasks
                .iter()
                .find(|t| t.status == JobStatus::Running)
                .map(|t| t.title.clone()),
            error: tasks.iter().find_map(|t| t.error.clone()),
        })
    }

    #[profiling::function]
    pub fn has_active(&self) -> bool {
        let sched = self.0.sched.lock();
        sched
            .jobs
            .iter()
            .any(|j| matches!(j.0.status(), JobStatus::Queued | JobStatus::Running))
    }

    pub fn generation(&self) -> u64 {
        self.0.generation.load(Ordering::Relaxed)
    }

    /// Drops the tasks whose key `matches` from the queue, as if they had never been added:
    /// those that have not ended are cancelled (with what depends on them), and none of them
    /// is listed, found by key or counted in a summary any more. For work on something that
    /// no longer exists.
    #[profiling::function]
    pub fn forget(&self, matches: impl Fn(&str) -> bool) {
        let mut sched = self.0.sched.lock();
        let mut any = false;
        for j in sched.jobs.iter().filter(|j| matches(&j.0.key)) {
            j.0.cancelled.store(true, Ordering::Relaxed);
            j.0.forgotten.store(true, Ordering::Relaxed);
            any = true;
        }
        if any {
            Self::schedule(&self.0, &mut sched);
            self.0.generation.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Marks the tasks among `ids` that have ended as hidden: the queue view leaves those
    /// out. They can still be found by key.
    pub fn hide(&self, ids: &[u64]) {
        let sched = self.0.sched.lock();
        for j in &sched.jobs {
            if ids.contains(&j.0.id)
                && !matches!(j.0.status(), JobStatus::Queued | JobStatus::Running)
            {
                j.0.hidden.store(true, Ordering::Relaxed);
            }
        }
        self.0.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl Jobs {
    /// Hides the tasks that ended without a failure (done, cancelled, or not run because of
    /// another task) at least `age` ago, as [`Jobs::hide`] does. A failed task stays: it
    /// waits for someone to read it.
    #[profiling::function]
    pub fn hide_done_older_than(&self, age: Duration) {
        let sched = self.0.sched.lock();
        let now = Instant::now();
        let mut any = false;
        for j in &sched.jobs {
            let old = (*j.0.ended.lock()).is_some_and(|at| now.duration_since(at) >= age);
            if old
                && matches!(j.0.status(), JobStatus::Done | JobStatus::Cancelled)
                && !j.0.hidden.swap(true, Ordering::Relaxed)
            {
                any = true;
            }
        }
        if any {
            self.0.generation.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn format_eta(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IO: Resources = Resources::NONE.io();
    const HEAVY: Resources = Resources::NONE.gpu();
    const CPU: Resources = Resources::cores(1);

    fn wait_idle(jobs: &Jobs) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while jobs.has_active() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!jobs.has_active(), "the queue did not finish");
    }

    fn wait_for(what: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn status(jobs: &Jobs, key: &str) -> JobStatus {
        jobs.find(key).unwrap().status
    }

    type Log = Arc<Mutex<Vec<&'static str>>>;

    /// A task that writes its key to the log and succeeds.
    fn logged(jobs: &Jobs, uses: Resources, key: &'static str, after: &[u64], log: &Log) -> u64 {
        let log = log.clone();
        jobs.add(
            Task::new(key, key).uses(uses).after(after.iter().copied()),
            move |_| {
                log.lock().push(key);
                Ok(())
            },
        )
    }

    /// A task that runs until `release` is set or it is cancelled.
    fn held(jobs: &Jobs, uses: Resources, key: &'static str, release: &Arc<AtomicBool>) -> u64 {
        let release = release.clone();
        jobs.add(Task::new(key, key).uses(uses), move |h| {
            while !release.load(Ordering::Relaxed) {
                h.check_cancelled()?;
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        })
    }

    #[test]
    fn eta_from_steady_rate() {
        let mut e = EtaEstimator::default();
        let t0 = Instant::now();
        for i in 0..=10u64 {
            e.observe(i * 10, t0 + Duration::from_secs(i));
        }
        let eta = e.eta(100, 200, t0).unwrap();
        assert!((eta.as_secs_f64() - 10.0).abs() < 0.5, "{eta:?}");
        assert!(e.eta(200, 200, t0).is_none());
        assert!(e.eta(5, 0, t0).is_none());
    }

    #[test]
    fn a_part_reports_into_its_task() {
        let task = JobHandle::detached();
        let part = task.part(0.5, 0.75);
        part.set_message("second half");
        part.set_fraction(0.5);
        assert_eq!(task.message(), "second half");
        assert_eq!(task.snapshot().fraction(), Some(0.625));
        assert!(!part.is_cancelled());
        task.cancel();
        assert!(part.is_cancelled());
        assert!(part.check_cancelled().is_err());
    }

    #[test]
    fn jobs_run_in_order_and_report_failures() {
        let jobs = Jobs::with_capacity(Resources {
            io: 1,
            gpu: 1,
            cores: 1,
            ram_mb: 0,
        });
        let order = Arc::new(Mutex::new(Vec::new()));
        for i in 0..3 {
            let order = order.clone();
            jobs.submit(IO, format!("k{i}"), "job", move |h| {
                h.set_total(1);
                h.inc(1);
                order.lock().push(i);
                if i == 1 {
                    anyhow::bail!("boom")
                } else {
                    Ok(())
                }
            });
        }
        wait_idle(&jobs);
        assert_eq!(*order.lock(), vec![0, 1, 2]);
        assert_eq!(status(&jobs, "k0"), JobStatus::Done);
        let failed = jobs.find("k1").unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("boom"));
    }

    #[test]
    fn a_task_starts_only_after_its_dependencies() {
        let jobs = Jobs::new();
        let log: Log = Default::default();
        let release = Arc::new(AtomicBool::new(false));
        // A diamond behind a task that is held back: a → (b, c) → d, the steps in three
        // different lanes so that only the dependencies order them.
        let a = held(&jobs, HEAVY, "a", &release);
        let b = logged(&jobs, CPU, "b", &[a], &log);
        let c = logged(&jobs, IO, "c", &[a], &log);
        logged(&jobs, CPU, "d", &[b, c], &log);
        wait_for("a to run", || status(&jobs, "a") == JobStatus::Running);
        std::thread::sleep(Duration::from_millis(30));
        assert!(log.lock().is_empty(), "nothing may run before a is done");
        let d = jobs.find("d").unwrap();
        assert_eq!(d.status, JobStatus::Queued);
        assert_eq!(
            d.waiting_for,
            [WaitingFor::Task("b".into()), WaitingFor::Task("c".into())]
        );
        assert_eq!(d.deps, [b, c]);

        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        let log = log.lock();
        assert_eq!(log.len(), 3);
        assert_eq!(log[2], "d", "{log:?}");
        for key in ["a", "b", "c", "d"] {
            assert_eq!(status(&jobs, key), JobStatus::Done);
        }
    }

    #[test]
    fn cancelling_takes_direct_and_indirect_dependents_along() {
        let jobs = Jobs::new();
        let log: Log = Default::default();
        let release = Arc::new(AtomicBool::new(false));
        let a = held(&jobs, HEAVY, "a", &release);
        let b = logged(&jobs, CPU, "b", &[a], &log);
        let c = logged(&jobs, CPU, "c", &[b], &log);
        logged(&jobs, IO, "d", &[c], &log);
        // Not depending on a: one that is waiting for something else, one that runs.
        let other = held(&jobs, IO, "other", &release);
        logged(&jobs, CPU, "after-other", &[other], &log);
        logged(&jobs, CPU, "alone", &[], &log);
        wait_for("a to run", || status(&jobs, "a") == JobStatus::Running);

        jobs.cancel(a);
        // The dependents are cancelled at once, before the running task has stopped.
        for key in ["b", "c", "d"] {
            assert_eq!(status(&jobs, key), JobStatus::Cancelled, "{key}");
        }
        assert_eq!(
            jobs.find("b").unwrap().blocked_by,
            Some(BlockedBy {
                id: a,
                title: "a".into(),
                not_run: false,
                failed: false
            })
        );
        let d = jobs.find("d").unwrap().blocked_by.unwrap();
        assert_eq!((d.id, d.not_run, d.failed), (c, true, false));
        // The running task really stops, without being released.
        wait_for("a to stop", || status(&jobs, "a") == JobStatus::Cancelled);
        assert!(jobs.find("a").unwrap().blocked_by.is_none());

        // Everything that does not depend on it goes on.
        assert_ne!(status(&jobs, "other"), JobStatus::Cancelled);
        assert_eq!(status(&jobs, "after-other"), JobStatus::Queued);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        for key in ["other", "after-other", "alone"] {
            assert_eq!(status(&jobs, key), JobStatus::Done, "{key}");
        }
        let mut ran = log.lock().clone();
        ran.sort();
        assert_eq!(ran, ["after-other", "alone"]);
    }

    #[test]
    fn cancelling_a_waiting_task_leaves_what_it_depends_on() {
        let jobs = Jobs::new();
        let log: Log = Default::default();
        let release = Arc::new(AtomicBool::new(false));
        let a = held(&jobs, HEAVY, "a", &release);
        let b = logged(&jobs, CPU, "b", &[a], &log);
        logged(&jobs, CPU, "c", &[b], &log);
        logged(&jobs, CPU, "sibling", &[a], &log);
        jobs.cancel(b);
        assert_eq!(status(&jobs, "b"), JobStatus::Cancelled);
        assert_eq!(status(&jobs, "c"), JobStatus::Cancelled);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(status(&jobs, "a"), JobStatus::Done);
        assert_eq!(status(&jobs, "sibling"), JobStatus::Done);
        assert_eq!(*log.lock(), ["sibling"]);
        // Cancelling something that has ended changes nothing.
        jobs.cancel(a);
        assert_eq!(status(&jobs, "a"), JobStatus::Done);
    }

    #[test]
    fn a_failure_stops_the_dependents_and_nothing_else() {
        let jobs = Jobs::new();
        let log: Log = Default::default();
        let a = jobs.add(Task::new("a", "Task A"), |_| anyhow::bail!("no space left"));
        let b = logged(&jobs, CPU, "b", &[a], &log);
        logged(&jobs, CPU, "c", &[b], &log);
        logged(&jobs, CPU, "alone", &[], &log);
        let p = jobs.add(Task::new("p", "p"), |_| panic!("oops"));
        logged(&jobs, IO, "after-p", &[p], &log);
        wait_idle(&jobs);

        let failed = jobs.find("a").unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("no space left"));
        let b = jobs.find("b").unwrap();
        assert_eq!(b.status, JobStatus::Cancelled);
        assert_eq!(
            b.blocked_by,
            Some(BlockedBy {
                id: a,
                title: "Task A".into(),
                not_run: false,
                failed: true
            })
        );
        assert!(b.error.is_none());
        // The indirect dependent names the task right before it, which did not run, and
        // knows that a failure is behind it.
        let c = jobs.find("c").unwrap();
        assert_eq!(c.status, JobStatus::Cancelled);
        let by = c.blocked_by.unwrap();
        assert_eq!((by.id, by.not_run, by.failed), (b.id, true, true));
        assert_eq!(status(&jobs, "p"), JobStatus::Failed);
        assert_eq!(status(&jobs, "after-p"), JobStatus::Cancelled);
        assert_eq!(status(&jobs, "alone"), JobStatus::Done);
        assert_eq!(*log.lock(), ["alone"]);

        // A dependency that is not in the queue.
        logged(&jobs, IO, "orphan", &[9999], &log);
        assert_eq!(status(&jobs, "orphan"), JobStatus::Cancelled);
    }

    #[test]
    fn lanes_limit_how_many_run_and_do_not_block_each_other() {
        let jobs = Jobs::with_capacity(Resources {
            io: 1,
            gpu: 1,
            cores: 2,
            ram_mb: 0,
        });
        let release = Arc::new(AtomicBool::new(false));
        for key in ["h1", "h2"] {
            held(&jobs, HEAVY, key, &release);
        }
        for key in ["c1", "c2", "c3"] {
            held(&jobs, CPU, key, &release);
        }
        wait_for("the first tasks to run", || {
            ["h1", "c1", "c2"]
                .iter()
                .all(|k| status(&jobs, k) == JobStatus::Running)
        });
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(status(&jobs, "h2"), JobStatus::Queued);
        assert_eq!(status(&jobs, "c3"), JobStatus::Queued);
        assert_eq!(jobs.find("c3").unwrap().waiting_for, [WaitingFor::Cores(1)]);
        assert_eq!(jobs.find("h2").unwrap().waiting_for, [WaitingFor::Gpu]);
        // Cancelling a running task frees its place for the next one.
        jobs.cancel(jobs.find("h1").unwrap().id);
        wait_for("h2 to run", || status(&jobs, "h2") == JobStatus::Running);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(status(&jobs, "h1"), JobStatus::Cancelled);
        assert_eq!(status(&jobs, "c3"), JobStatus::Done);
    }

    /// A queue with two cores and one graphics card, and a task that holds both cores.
    fn busy_queue(release: &Arc<AtomicBool>) -> Jobs {
        let jobs = Jobs::with_capacity(Resources {
            cores: 2,
            ram_mb: 1024,
            gpu: 1,
            io: 1,
        });
        held(&jobs, Resources::cores(2), "busy", release);
        wait_for("busy to run", || {
            status(&jobs, "busy") == JobStatus::Running
        });
        jobs
    }

    #[test]
    fn the_more_urgent_task_starts_first_and_takes_what_it_waits_for_along() {
        let release = Arc::new(AtomicBool::new(false));
        let jobs = busy_queue(&release);
        let log: Log = Default::default();
        let add = |key: &'static str, priority, after: &[u64]| {
            let log = log.clone();
            jobs.add(
                Task::new(key, key)
                    .uses(Resources::cores(2))
                    .priority(priority)
                    .after(after.iter().copied()),
                move |_| {
                    log.lock().push(key);
                    Ok(())
                },
            )
        };
        add("low", Priority::Low, &[]);
        add("normal", Priority::Normal, &[]);
        // A low task that an urgent one waits for is as urgent as that one.
        let first = add("needed", Priority::Low, &[]);
        add("high", Priority::High, &[first]);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(*log.lock(), ["needed", "high", "normal", "low"]);
    }

    #[test]
    fn raising_the_priority_of_a_batch_moves_it_ahead() {
        let release = Arc::new(AtomicBool::new(false));
        let jobs = busy_queue(&release);
        let log: Log = Default::default();
        let batch = jobs.new_batch();
        for (key, batch) in [("a", 0), ("b", batch)] {
            let log = log.clone();
            jobs.add(
                Task::new(key, key)
                    .uses(Resources::cores(2))
                    .priority(Priority::Low)
                    .batch(batch),
                move |_| {
                    log.lock().push(key);
                    Ok(())
                },
            );
        }
        jobs.raise_priority(batch, Priority::High);
        assert_eq!(jobs.find("b").unwrap().priority, Priority::High);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(*log.lock(), ["b", "a"]);
    }

    #[test]
    fn a_waiting_task_says_what_for_and_is_not_passed_over_for_it() {
        let release = Arc::new(AtomicBool::new(false));
        let jobs = busy_queue(&release);
        // Wants the graphics card, which is free, and a core and memory, which are not
        // all there: it waits for the core, and says so.
        let big = Resources::cores(1).ram_gb(1).gpu();
        held(&jobs, big, "big", &release);
        assert_eq!(
            jobs.find("big").unwrap().waiting_for,
            [WaitingFor::Cores(1)]
        );
        // Behind it: a task that wants only the graphics card runs, one that wants a core
        // does not get ahead even once a core is free... which none is here; so check with
        // a task that needs nothing the first one waits for.
        held(&jobs, Resources::NONE.gpu(), "card", &release);
        wait_for("card to run", || {
            status(&jobs, "card") == JobStatus::Running
        });
        // Now the big one waits for the card as well as the core.
        jobs.cancel(jobs.find("busy").unwrap().id);
        wait_for("busy to stop", || {
            status(&jobs, "busy") == JobStatus::Cancelled
        });
        assert_eq!(jobs.find("big").unwrap().waiting_for, [WaitingFor::Gpu]);
        // A later task that wants the card too stays behind it.
        held(&jobs, Resources::NONE.gpu(), "card2", &release);
        jobs.cancel(jobs.find("card").unwrap().id);
        wait_for("big to run", || status(&jobs, "big") == JobStatus::Running);
        assert_eq!(status(&jobs, "card2"), JobStatus::Queued);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(WaitingFor::Ram(1536).to_string(), "1.5 GB RAM");
        assert_eq!(WaitingFor::Cores(4).to_string(), "4 cores");
    }

    #[test]
    fn a_task_that_wants_more_than_there_is_runs_alone() {
        let release = Arc::new(AtomicBool::new(false));
        let jobs = busy_queue(&release);
        let log: Log = Default::default();
        logged(&jobs, Resources::cores(64).ram_gb(512), "huge", &[], &log);
        assert_eq!(status(&jobs, "huge"), JobStatus::Queued);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(*log.lock(), ["huge"]);
        // A task that uses nothing never waits.
        let machine = Resources::of_this_machine();
        assert!(machine.cores >= 1 && machine.ram_mb > 0);
    }

    #[test]
    fn limits_are_clamped_and_a_task_that_wants_more_runs_anyway() {
        let all = Resources {
            cores: 8,
            ram_mb: 16384,
            gpu: 1,
            io: 2,
        };
        assert_eq!(
            all.limited(50, 25),
            Resources {
                cores: 4,
                ram_mb: 4096,
                ..all
            }
        );
        assert_eq!(
            all.limited(0, 0),
            Resources {
                cores: 1,
                ram_mb: 1024,
                ..all
            }
        );
        assert_eq!(all.limited(500, 500), all);
        let small = Resources { ram_mb: 512, ..all };
        assert_eq!(small.limited(1, 1).ram_mb, 512);

        let jobs = Jobs::with_capacity(all.limited(0, 0));
        let release = Arc::new(AtomicBool::new(false));
        // Each wants four cores where there is one: they run all the same, one at a time.
        held(&jobs, Resources::cores(4), "a", &release);
        held(&jobs, Resources::cores(4), "b", &release);
        wait_for("a to run", || status(&jobs, "a") == JobStatus::Running);
        assert_eq!(jobs.find("b").unwrap().waiting_for, [WaitingFor::Cores(1)]);
        jobs.cancel(jobs.find("a").unwrap().id);
        wait_for("b to run", || status(&jobs, "b") == JobStatus::Running);
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
    }

    #[test]
    fn summary_of_a_batch() {
        let jobs = Jobs::new();
        let log: Log = Default::default();
        let release = Arc::new(AtomicBool::new(false));
        let old = jobs.new_batch();
        jobs.add(Task::new("song:1:x", "x").batch(old), |_| {
            anyhow::bail!("old failure")
        });
        wait_idle(&jobs);
        assert_eq!(jobs.summary("song:1:").unwrap().status, JobStatus::Failed);

        let batch = jobs.new_batch();
        let a = jobs.add(Task::new("song:1:a", "a").batch(batch), |_| Ok(()));
        let hold = release.clone();
        let b = jobs.add(
            Task::new("song:1:b", "b").batch(batch).after([a]),
            move |h| {
                h.set_fraction(0.5);
                while !hold.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
        );
        jobs.add(Task::new("song:1:c", "c").batch(batch).after([b]), |_| {
            Ok(())
        });
        logged(&jobs, IO, "song:2:a", &[], &log);
        wait_for("b to report", || {
            jobs.find("song:1:b").unwrap().fraction() == Some(0.5)
        });
        let s = jobs.summary("song:1:").unwrap();
        assert_eq!((s.batch, s.total, s.finished), (batch, 3, 1));
        assert_eq!(s.status, JobStatus::Running);
        assert_eq!(s.current.as_deref(), Some("b"));
        assert!((s.fraction - 0.5).abs() < 1e-6);
        assert!(s.error.is_none());
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        assert_eq!(jobs.summary("song:1:").unwrap().status, JobStatus::Done);
        assert!(jobs.summary("song:3:").is_none());

        // Only what was asked for is hidden, and it can still be found.
        let all = jobs.snapshot();
        jobs.hide(&[all[0].id]);
        let hidden: Vec<bool> = jobs.snapshot().iter().map(|j| j.hidden).collect();
        assert!(hidden[0] && hidden[1..].iter().all(|h| !h));
        jobs.hide(&all.iter().map(|j| j.id).collect::<Vec<_>>());
        assert!(jobs.snapshot().iter().all(|j| j.hidden));
        assert!(jobs.find("song:1:a").is_some());
    }

    #[test]
    fn old_done_tasks_are_hidden_but_failures_and_unfinished_ones_stay() {
        let jobs = Jobs::new();
        jobs.add(Task::new("ok", "ok"), |_| Ok(()));
        let bad = jobs.add(Task::new("bad", "bad"), |_| anyhow::bail!("no"));
        jobs.add(Task::new("not-run", "not run").after([bad]), |_| Ok(()));
        wait_idle(&jobs);
        let release = Arc::new(AtomicBool::new(false));
        let hold = release.clone();
        jobs.add(Task::new("busy", "busy"), move |_| {
            while !hold.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        });
        let hidden = |jobs: &Jobs| -> Vec<String> {
            let mut keys: Vec<String> = jobs
                .snapshot()
                .into_iter()
                .filter(|j| j.hidden)
                .map(|j| j.key)
                .collect();
            keys.sort();
            keys
        };

        // Nothing ended an hour ago.
        let generation = jobs.generation();
        jobs.hide_done_older_than(Duration::from_secs(3600));
        assert!(hidden(&jobs).is_empty());
        assert_eq!(jobs.generation(), generation);

        jobs.hide_done_older_than(Duration::ZERO);
        assert_eq!(hidden(&jobs), ["not-run", "ok"]);
        assert!(jobs.generation() > generation);

        // The task that was running then is hidden once it has ended, not before.
        release.store(true, Ordering::Relaxed);
        wait_idle(&jobs);
        jobs.hide_done_older_than(Duration::from_secs(3600));
        assert_eq!(hidden(&jobs), ["not-run", "ok"]);
        jobs.hide_done_older_than(Duration::ZERO);
        assert_eq!(hidden(&jobs), ["busy", "not-run", "ok"]);
    }

    #[test]
    fn dropping_the_queue_stops_what_runs() {
        let jobs = Jobs::new();
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        jobs.submit(IO, "a", "a", move |h| {
            while !h.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            flag.store(true, Ordering::Relaxed);
            Ok(())
        });
        wait_for("a to run", || status(&jobs, "a") == JobStatus::Running);
        drop(jobs);
        wait_for("a to stop", || stopped.load(Ordering::Relaxed));
    }

    #[test]
    fn forgotten_tasks_are_stopped_and_no_longer_known() {
        let jobs = Jobs::new();
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let running = jobs.submit(IO, "separate:7", "Separate", move |h| {
            while !h.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            flag.store(true, Ordering::Relaxed);
            Ok(())
        });
        // Waits for the one above, belongs to the same song; and one of another song.
        jobs.add(Task::new("analyze:7:key", "Key").after([running]), |_| {
            Ok(())
        });
        jobs.submit(CPU, "analyze:8:key", "Key", |_| Ok(()));
        wait_for("the other song's task", || {
            status(&jobs, "analyze:8:key") == JobStatus::Done
        });
        wait_for("the first to run", || {
            status(&jobs, "separate:7") == JobStatus::Running
        });
        let before = jobs.generation();

        jobs.forget(|key| key == "separate:7" || key.starts_with("analyze:7:"));
        assert_ne!(jobs.generation(), before);
        assert!(jobs.find("separate:7").is_none());
        assert!(jobs.find("analyze:7:key").is_none());
        assert!(jobs.summary("analyze:7:").is_none());
        let left: Vec<String> = jobs.snapshot().into_iter().map(|j| j.key).collect();
        assert_eq!(left, ["analyze:8:key"]);
        wait_for("the forgotten task to stop", || {
            stopped.load(Ordering::Relaxed)
        });
        wait_for("the queue to be idle", || !jobs.has_active());
        // The same work can be queued again as if it had never been there.
        jobs.submit(IO, "separate:7", "Separate", |_| Ok(()));
        wait_for("the new task", || {
            status(&jobs, "separate:7") == JobStatus::Done
        });
        // Forgetting what is not there changes nothing.
        let before = jobs.generation();
        jobs.forget(|key| key == "nothing");
        assert_eq!(jobs.generation(), before);
    }
}
