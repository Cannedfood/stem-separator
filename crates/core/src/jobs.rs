//! Background jobs with progress and ETA.
//!
//! A job runs on its own thread and reports through a [`JobHandle`]; the UI polls
//! [`Jobs::snapshot`]. Jobs in the same [`Lane`] run one at a time, in submission order.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Scans, downloads and other I/O.
    Io,
    /// Separation: heavy, strictly one at a time.
    Separation,
}

#[derive(Clone, Debug)]
pub struct JobSnapshot {
    pub id: u64,
    pub title: String,
    /// Free-form key the UI uses to find a job (e.g. `separate:42`).
    pub key: String,
    pub status: JobStatus,
    pub message: String,
    pub done: u64,
    /// 0 when the total is unknown.
    pub total: u64,
    pub eta: Option<Duration>,
    pub error: Option<String>,
}

impl JobSnapshot {
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f32 / self.total as f32).clamp(0.0, 1.0))
    }

    pub fn is_active(&self) -> bool {
        matches!(self.status, JobStatus::Queued | JobStatus::Running)
    }
}

struct JobState {
    id: u64,
    title: String,
    key: String,
    lane: Lane,
    status: Mutex<JobStatus>,
    message: Mutex<String>,
    error: Mutex<Option<String>>,
    done: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    eta: Mutex<EtaEstimator>,
}

/// Passed to the job body for reporting progress.
#[derive(Clone)]
pub struct JobHandle(Arc<JobState>);

impl JobHandle {
    /// A handle that is not attached to any queue (for CLI use and tests).
    pub fn detached() -> Self {
        Self(Arc::new(JobState {
            id: 0,
            title: String::new(),
            key: String::new(),
            lane: Lane::Io,
            status: Mutex::new(JobStatus::Running),
            message: Mutex::new(String::new()),
            error: Mutex::new(None),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            eta: Mutex::new(EtaEstimator::default()),
        }))
    }

    pub fn set_message(&self, message: impl Into<String>) {
        *self.0.message.lock() = message.into();
    }

    pub fn set_total(&self, total: u64) {
        self.0.total.store(total, Ordering::Relaxed);
    }

    pub fn set_done(&self, done: u64) {
        self.0.done.store(done, Ordering::Relaxed);
        self.0.eta.lock().observe(done, Instant::now());
    }

    pub fn inc(&self, n: u64) {
        let done = self.0.done.fetch_add(n, Ordering::Relaxed) + n;
        self.0.eta.lock().observe(done, Instant::now());
    }

    /// Progress as a fraction, for work without natural units.
    pub fn set_fraction(&self, f: f32) {
        self.set_total(1000);
        self.set_done((f.clamp(0.0, 1.0) * 1000.0) as u64);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    pub fn message(&self) -> String {
        self.0.message.lock().clone()
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> JobSnapshot {
        let done = self.0.done.load(Ordering::Relaxed);
        let total = self.0.total.load(Ordering::Relaxed);
        let status = *self.0.status.lock();
        JobSnapshot {
            id: self.0.id,
            title: self.0.title.clone(),
            key: self.0.key.clone(),
            status,
            message: self.0.message.lock().clone(),
            done,
            total,
            eta: if status == JobStatus::Running {
                self.0.eta.lock().eta(done, total, Instant::now())
            } else {
                None
            },
            error: self.0.error.lock().clone(),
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

type JobFn = Box<dyn FnOnce(&JobHandle) -> anyhow::Result<()> + Send + 'static>;

struct LaneQueue {
    queue: Mutex<VecDeque<(JobHandle, JobFn)>>,
    wake: Condvar,
}

struct Inner {
    next_id: AtomicU64,
    jobs: Mutex<Vec<JobHandle>>,
    io: Arc<LaneQueue>,
    separation: Arc<LaneQueue>,
    /// Bumped whenever a job finishes; lets the UI notice completions cheaply.
    generation: AtomicU64,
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
        let inner = Arc::new(Inner {
            next_id: AtomicU64::new(1),
            jobs: Mutex::new(Vec::new()),
            io: Arc::new(LaneQueue {
                queue: Mutex::new(VecDeque::new()),
                wake: Condvar::new(),
            }),
            separation: Arc::new(LaneQueue {
                queue: Mutex::new(VecDeque::new()),
                wake: Condvar::new(),
            }),
            generation: AtomicU64::new(0),
        });
        for lane in [inner.io.clone(), inner.separation.clone()] {
            let weak = Arc::downgrade(&inner);
            std::thread::Builder::new()
                .name("stemsep-job".into())
                .spawn(move || {
                    loop {
                        let (handle, body) = {
                            let mut q = lane.queue.lock();
                            loop {
                                if let Some(item) = q.pop_front() {
                                    break item;
                                }
                                if weak.strong_count() == 0 {
                                    return;
                                }
                                lane.wake.wait_for(&mut q, Duration::from_millis(500));
                            }
                        };
                        if handle.is_cancelled() {
                            *handle.0.status.lock() = JobStatus::Cancelled;
                        } else {
                            *handle.0.status.lock() = JobStatus::Running;
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    body(&handle)
                                }));
                            let status = match result {
                                _ if handle.is_cancelled() => JobStatus::Cancelled,
                                Ok(Ok(())) => JobStatus::Done,
                                Ok(Err(e)) => {
                                    *handle.0.error.lock() = Some(format!("{e:#}"));
                                    JobStatus::Failed
                                }
                                Err(_) => {
                                    *handle.0.error.lock() = Some("internal error (panic)".into());
                                    JobStatus::Failed
                                }
                            };
                            *handle.0.status.lock() = status;
                        }
                        if let Some(inner) = weak.upgrade() {
                            inner.generation.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
                .expect("spawning job thread");
        }
        Self(inner)
    }

    pub fn submit(
        &self,
        lane: Lane,
        key: impl Into<String>,
        title: impl Into<String>,
        body: impl FnOnce(&JobHandle) -> anyhow::Result<()> + Send + 'static,
    ) -> u64 {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = JobHandle(Arc::new(JobState {
            id,
            title: title.into(),
            key: key.into(),
            lane,
            status: Mutex::new(JobStatus::Queued),
            message: Mutex::new(String::new()),
            error: Mutex::new(None),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            eta: Mutex::new(EtaEstimator::default()),
        }));
        self.0.jobs.lock().push(handle.clone());
        let q = match lane {
            Lane::Io => &self.0.io,
            Lane::Separation => &self.0.separation,
        };
        q.queue.lock().push_back((handle, Box::new(body)));
        q.wake.notify_one();
        id
    }

    pub fn cancel(&self, id: u64) {
        if let Some(j) = self.0.jobs.lock().iter().find(|j| j.0.id == id) {
            j.0.cancelled.store(true, Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> Vec<JobSnapshot> {
        self.0.jobs.lock().iter().map(|j| j.snapshot()).collect()
    }

    /// The most recent job with this key, if any.
    pub fn find(&self, key: &str) -> Option<JobSnapshot> {
        self.0
            .jobs
            .lock()
            .iter()
            .rev()
            .find(|j| j.0.key == key)
            .map(|j| j.snapshot())
    }

    pub fn has_active(&self) -> bool {
        self.0
            .jobs
            .lock()
            .iter()
            .any(|j| matches!(*j.0.status.lock(), JobStatus::Queued | JobStatus::Running))
    }

    pub fn generation(&self) -> u64 {
        self.0.generation.load(Ordering::Relaxed)
    }

    /// Drops finished jobs from the list (failed ones are kept so the UI can show the error).
    pub fn prune_finished(&self) {
        self.0
            .jobs
            .lock()
            .retain(|j| !matches!(*j.0.status.lock(), JobStatus::Done | JobStatus::Cancelled));
    }

    pub fn dismiss(&self, id: u64) {
        self.0.jobs.lock().retain(|j| {
            j.0.id != id || matches!(*j.0.status.lock(), JobStatus::Queued | JobStatus::Running)
        });
    }
}

impl JobState {
    #[allow(dead_code)]
    fn lane(&self) -> Lane {
        self.lane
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
    fn jobs_run_in_order_and_report_failures() {
        let jobs = Jobs::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        for i in 0..3 {
            let order = order.clone();
            jobs.submit(Lane::Io, format!("k{i}"), "job", move |h| {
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
        let deadline = Instant::now() + Duration::from_secs(5);
        while jobs.has_active() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*order.lock(), vec![0, 1, 2]);
        assert_eq!(jobs.find("k0").unwrap().status, JobStatus::Done);
        let failed = jobs.find("k1").unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("boom"));
        assert_eq!(jobs.generation(), 3);
    }
}
