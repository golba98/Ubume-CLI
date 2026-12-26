//! Work that goes on after the call that started it. Reference: `dsh-jobs-local`, and the
//! wording of `dsh-tool-jobs` for a job that ended.
//!
//! A job belongs to one session and only that session can see it. The registry knows nothing of
//! what the work is: a shell command, a subagent or anything else that implements [`JobWork`].

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ubume_core::{CancelToken, Clock, Millis};
use ubume_text::js;

/// How many jobs of one session may be running or stopping at once.
const MAX_ACTIVE_PER_OWNER: usize = 10;

ubume_core::string_enum! {
    /// How far a job has got.
    pub enum JobStatus {
        Running = "running",
        /// It was asked to end and has not yet.
        Stopping = "stopping",
        Completed = "completed",
        Killed = "killed",
        Failed = "failed",
    }
}

impl JobStatus {
    /// Whether the job has ended.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobStatus::Completed | JobStatus::Killed | JobStatus::Failed
        )
    }
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobOutcome {
    pub status: JobStatus,
    pub detail: Option<String>,
    /// The result of work that has only a final one.
    pub output: Option<String>,
}

/// A job as it was at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct JobSnapshot {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub output_limit_bytes: Option<usize>,
    pub owner: String,
    pub status: JobStatus,
    pub detail: Option<String>,
    pub started_at: Millis,
    pub finished_at: Option<Millis>,
    /// Whether the owner already knows how it ended, or is about to.
    pub reported: bool,
}

/// Running work. `cancel` asks it to end and returns at once.
pub trait JobWork: Send + Sync {
    fn cancel(&self, reason: Option<&str>);

    /// What it wrote since the last read; None for work that only has a final output.
    fn read_output(&self) -> Option<String> {
        None
    }
}

/// A job to be started.
pub struct JobSpec<'a> {
    pub kind: &'a str,
    pub label: String,
    pub owner: String,
    /// The most bytes a model is shown of this job's results and notice.
    pub output_limit_bytes: Option<usize>,
}

/// Where an ending goes that arrives before the job has its record.
#[derive(Default)]
struct Slot {
    id: Option<String>,
    early: Option<JobOutcome>,
}

/// Given to the work so it can say that it has ended. The first call counts, later ones do
/// nothing.
#[derive(Clone)]
pub struct JobEnd {
    registry: Arc<Inner>,
    slot: Arc<Mutex<Slot>>,
}

impl JobEnd {
    pub fn settle(&self, outcome: JobOutcome) {
        let mut slot = lock(&self.slot);
        match slot.id.clone() {
            Some(id) => {
                drop(slot);
                self.registry.settle(&id, outcome);
            }
            None => {
                slot.early.get_or_insert(outcome);
            }
        }
    }
}

struct Record {
    snapshot: JobSnapshot,
    output: Option<String>,
    work: Arc<dyn JobWork>,
    waiters: usize,
    /// The job as it ended, for a waiter that looks after it was forgotten.
    ended: Arc<OnceLock<JobSnapshot>>,
}

#[derive(Default)]
struct State {
    /// In the order they were started.
    jobs: Vec<Record>,
    counters: HashMap<String, u64>,
    /// Jobs of each owner that are being started and have no record yet.
    starting: HashMap<String, usize>,
    closed: bool,
}

impl State {
    fn find(&mut self, id: &str) -> Option<&mut Record> {
        self.jobs.iter_mut().find(|job| job.snapshot.id == id)
    }

    /// The job `id`, if `caller` may see it.
    fn of(&mut self, id: &str, caller: &str) -> Result<&mut Record, String> {
        let job = self.find(id).ok_or_else(|| format!("unknown job {id}"))?;
        if job.snapshot.owner != caller {
            return Err(format!("job {id} belongs to another session"));
        }
        Ok(job)
    }

    fn active(&self, owner: &str) -> usize {
        let running = self
            .jobs
            .iter()
            .filter(|job| job.snapshot.owner == owner && !job.snapshot.status.is_terminal());
        running.count() + self.starting.get(owner).copied().unwrap_or(0)
    }
}

type Listener = Arc<dyn Fn(&JobSnapshot) + Send + Sync>;

struct Inner {
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    /// Rung when a job ends, and when a wait is given up.
    changed: Condvar,
    listeners: Mutex<Vec<Listener>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    fn settle(&self, id: &str, outcome: JobOutcome) {
        let mut state = lock(&self.state);
        let closed = state.closed;
        let now = self.clock.now_ms();
        let Some(job) = state.find(id) else {
            return;
        };
        if job.snapshot.status.is_terminal() {
            return;
        }
        job.snapshot.status = outcome.status;
        job.snapshot.detail = outcome.detail;
        job.snapshot.finished_at = Some(now);
        job.output = outcome.output;
        if job.waiters > 0 {
            job.snapshot.reported = true;
        }
        let snapshot = job.snapshot.clone();
        let _ = job.ended.set(snapshot.clone());
        drop(state);
        self.changed.notify_all();
        if closed {
            return;
        }
        let listeners = lock(&self.listeners).clone();
        for listener in listeners {
            listener(&snapshot);
        }
    }
}

/// Every job of the runtime, in memory.
pub struct JobRegistry {
    inner: Arc<Inner>,
}

impl JobRegistry {
    pub fn new(clock: Arc<dyn Clock>) -> JobRegistry {
        JobRegistry {
            inner: Arc::new(Inner {
                clock,
                state: Mutex::default(),
                changed: Condvar::new(),
                listeners: Mutex::default(),
            }),
        }
    }

    /// Starts work with `run` and gives it an id. Nothing is run when the job cannot be kept.
    pub fn start(
        &self,
        spec: JobSpec<'_>,
        run: impl FnOnce(JobEnd) -> Result<Arc<dyn JobWork>, String>,
    ) -> Result<String, String> {
        if spec.kind.is_empty() {
            return Err("invalid job kind: expected a non-empty string".to_string());
        }
        if spec.label.is_empty() {
            return Err("invalid job label: expected a non-empty string".to_string());
        }
        if spec.output_limit_bytes == Some(0) {
            return Err("invalid outputLimitBytes: expected a positive safe integer, got 0".into());
        }
        {
            let mut state = lock(&self.inner.state);
            if state.closed {
                return Err("background jobs are closed".to_string());
            }
            if state.active(&spec.owner) >= MAX_ACTIVE_PER_OWNER {
                return Err(format!(
                    "background job limit reached for this owner (limit: \
                     {MAX_ACTIVE_PER_OWNER}); use job_kill to stop an unneeded job, wait for it \
                     to finish, then retry"
                ));
            }
            *state.starting.entry(spec.owner.clone()).or_default() += 1;
        }
        let slot = Arc::new(Mutex::new(Slot::default()));
        let end = JobEnd {
            registry: Arc::clone(&self.inner),
            slot: Arc::clone(&slot),
        };
        let work = run(end);
        let mut state = lock(&self.inner.state);
        if let Some(starting) = state.starting.get_mut(&spec.owner) {
            *starting -= 1;
        }
        let work = work.inspect_err(|_| self.inner.changed.notify_all())?;
        let count = state.counters.entry(spec.kind.to_string()).or_default();
        *count += 1;
        let id = format!("{}-{count}", spec.kind);
        state.jobs.push(Record {
            snapshot: JobSnapshot {
                id: id.clone(),
                kind: spec.kind.to_string(),
                label: spec.label,
                output_limit_bytes: spec.output_limit_bytes,
                owner: spec.owner,
                status: JobStatus::Running,
                detail: None,
                started_at: self.inner.clock.now_ms(),
                finished_at: None,
                reported: false,
            },
            output: None,
            work: Arc::clone(&work),
            waiters: 0,
            ended: Arc::default(),
        });
        let closed = state.closed;
        drop(state);
        // A close may be waiting for this start to be over.
        self.inner.changed.notify_all();
        let early = {
            let mut slot = lock(&slot);
            slot.id = Some(id.clone());
            slot.early.take()
        };
        if let Some(outcome) = early {
            self.inner.settle(&id, outcome);
        } else if closed {
            // It was closed while the work was starting, so nobody else will end it.
            work.cancel(Some("jobs service disposed"));
        }
        Ok(id)
    }

    /// The jobs of `caller`, oldest first.
    pub fn list(&self, caller: &str) -> Vec<JobSnapshot> {
        let state = lock(&self.inner.state);
        let own = state.jobs.iter().filter(|job| job.snapshot.owner == caller);
        own.map(|job| job.snapshot.clone()).collect()
    }

    pub fn get(&self, id: &str, caller: &str) -> Result<JobSnapshot, String> {
        Ok(lock(&self.inner.state).of(id, caller)?.snapshot.clone())
    }

    /// What the job has to show: what is new of work that writes as it goes, else its final
    /// output once it has one.
    pub fn read(&self, id: &str, caller: &str) -> Result<(String, JobSnapshot), String> {
        // How far the job was before the read: an ending seen afterwards may have written more.
        let (work, ended, output) = {
            let mut state = lock(&self.inner.state);
            let job = state.of(id, caller)?;
            let ended = job.snapshot.status.is_terminal();
            (Arc::clone(&job.work), ended, job.output.clone())
        };
        let text = work.read_output().unwrap_or_else(|| {
            if ended {
                output.unwrap_or_default()
            } else {
                String::new()
            }
        });
        let mut state = lock(&self.inner.state);
        let job = state.of(id, caller)?;
        if ended {
            job.snapshot.reported = true;
        }
        Ok((text, job.snapshot.clone()))
    }

    /// Asks a job to end. True when it had already ended.
    pub fn kill(&self, id: &str, caller: &str, reason: Option<&str>) -> Result<bool, String> {
        let work = {
            let mut state = lock(&self.inner.state);
            let job = state.of(id, caller)?;
            job.snapshot.reported = true;
            if job.snapshot.status.is_terminal() {
                return Ok(true);
            }
            job.snapshot.status = JobStatus::Stopping;
            Arc::clone(&job.work)
        };
        work.cancel(reason);
        Ok(false)
    }

    /// Waits until the job ends or `timeout_ms` passes, and gives it as it then is.
    pub fn wait(
        &self,
        id: &str,
        timeout_ms: f64,
        caller: &str,
        cancel: &CancelToken,
    ) -> Result<JobSnapshot, String> {
        let mut state = lock(&self.inner.state);
        let job = state.of(id, caller)?;
        if !timeout_ms.is_finite() || timeout_ms <= 0.0 {
            let got = if timeout_ms.is_finite() {
                js::number_to_string(timeout_ms)
            } else {
                "null".to_string()
            };
            return Err(format!(
                "invalid wait timeout: expected a positive number of milliseconds, got {got}"
            ));
        }
        if job.snapshot.status.is_terminal() {
            job.snapshot.reported = true;
            return Ok(job.snapshot.clone());
        }
        if cancel.is_cancelled() {
            return Err("wait aborted".to_string());
        }
        job.waiters += 1;
        let ended = Arc::clone(&job.ended);
        drop(state);
        let registry = Arc::clone(&self.inner);
        let rung = cancel.on_cancel(move || {
            // Under the lock, so that the waiter cannot miss it.
            let _state = lock(&registry.state);
            registry.changed.notify_all();
        });
        // The longest a timer of the reference can be set to.
        let limit = Duration::from_secs_f64(timeout_ms.min(f64::from(i32::MAX)) / 1000.0);
        let deadline = Instant::now() + limit;
        let mut state = lock(&self.inner.state);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if ended.get().is_some() || cancel.is_cancelled() || left.is_zero() {
                break;
            }
            state = self
                .inner
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if let Some(job) = state.find(id) {
            job.waiters -= 1;
        }
        drop(state);
        cancel.remove(rung);
        if let Some(job) = ended.get() {
            return Ok(job.clone());
        }
        if cancel.is_cancelled() {
            return Err("wait aborted".to_string());
        }
        Ok(lock(&self.inner.state).of(id, caller)?.snapshot.clone())
    }

    /// Called after a job ended and everything that waited for it has been told. Never while
    /// the registry is locked.
    pub fn on_done(&self, listener: Arc<dyn Fn(&JobSnapshot) + Send + Sync>) {
        lock(&self.inner.listeners).push(listener);
    }

    /// Cancels the jobs of `owner`, waits for them to end and forgets them.
    pub fn close_owner(&self, owner: &str) {
        self.end(Some(owner), "owner disposed");
    }

    /// Cancels every job, waits for the end and forgets them all. No listener is told and no
    /// further job is taken.
    pub fn close(&self) {
        lock(&self.inner.state).closed = true;
        self.end(None, "jobs service disposed");
    }

    /// Ends the jobs of `owner`, or all of them.
    fn end(&self, owner: Option<&str>, reason: &str) {
        let matches = |job: &Record| owner.is_none_or(|owner| job.snapshot.owner == owner);
        let (mut ids, running): (Vec<String>, Vec<_>) = {
            let mut state = lock(&self.inner.state);
            let jobs = state.jobs.iter_mut().filter(|job| matches(job));
            jobs.map(|job| {
                let running = (!job.snapshot.status.is_terminal()).then(|| {
                    job.snapshot.reported = true;
                    job.snapshot.status = JobStatus::Stopping;
                    Arc::clone(&job.work)
                });
                (job.snapshot.id.clone(), running)
            })
            .unzip()
        };
        for work in running.into_iter().flatten() {
            work.cancel(Some(reason));
        }
        let mut state = lock(&self.inner.state);
        loop {
            // A close of everything also takes the jobs that were still being started.
            if owner.is_none() {
                ids = state
                    .jobs
                    .iter()
                    .map(|job| job.snapshot.id.clone())
                    .collect();
            }
            let starting = owner.is_none() && state.starting.values().any(|count| *count > 0);
            let running = state
                .jobs
                .iter()
                .any(|job| !job.snapshot.status.is_terminal() && ids.contains(&job.snapshot.id));
            if !starting && !running {
                break;
            }
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.jobs.retain(|job| !ids.contains(&job.snapshot.id));
    }
}

/// `[status: ...]`, as every text about a job ends.
pub(crate) fn status_line(job: &JobSnapshot) -> String {
    match &job.detail {
        Some(detail) => format!("[status: {}, {detail}]", job.status),
        None => format!("[status: {}]", job.status),
    }
}

/// The last `max` bytes of `text`, starting on a character.
pub(crate) fn tail_bytes(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The first `max` bytes of `text`, ending on a character.
fn head_bytes(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The message that tells a session one of its jobs ended, within the job's limit
/// (`fitCompletionNotice`).
pub fn completion_notice(job: &JobSnapshot) -> String {
    let prefix = format!("background job {}", job.id);
    let detail = format!(
        " ({}: {}) finished {}",
        job.kind,
        job.label,
        status_line(job)
    );
    let action = "\nDone; job_output.";
    let complete = format!("{prefix}{detail}. Read its output with job_output.");
    let Some(max) = job.output_limit_bytes.filter(|max| complete.len() > *max) else {
        return complete;
    };
    let omitted = "\n[notice truncated]";
    let fixed = format!("{prefix}{omitted}{action}");
    if fixed.len() <= max {
        if fixed.len() == max {
            return fixed;
        }
        let kept = head_bytes(&detail, max - fixed.len());
        return format!("{prefix}{kept}{omitted}{action}");
    }
    let compact = format!("{prefix}{action}");
    if compact.len() <= max {
        return compact;
    }
    if action.len() >= max {
        return tail_bytes(action, max).to_string();
    }
    format!("{}{action}", head_bytes(&prefix, max - action.len()))
}

/// The one line that stands for the notice where it is folded away (`completionSummary`).
pub fn completion_summary(job: &JobSnapshot) -> String {
    let summary = format!("{} {} {}", job.kind, job.label, status_line(job));
    if js::utf16_len(&summary) <= 120 {
        summary
    } else {
        format!("{}…", js::slice(&summary, 0, 119))
    }
}
