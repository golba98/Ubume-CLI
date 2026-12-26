//! One provider task from start to finish: its deadline, its retries and its diagnostics.

use serde::{Deserialize, Serialize};

use crate::clock::Millis;

/// One timing point of a provider task, recorded for diagnosis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionDiagnostic {
    pub run_id: String,
    pub provider_id: String,
    /// The step the task had reached.
    pub phase: String,
    /// Time since the task started.
    pub elapsed_ms: Millis,
    /// The process id of the app, not of the provider it started.
    pub pid: u64,
    /// The storage key of the workspace the task ran in.
    pub workspace_key: String,
}

mod sys;

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use ubume_text::js;

use super::failures::{ProviderFailure, ProviderFailureKind, TimeoutPhase};
use super::types::ProviderChatRequest;
use crate::cancel::CancelToken;
use crate::host::Host;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, ProcessLifecycle,
    RunningCommand, TextHandler,
};
use crate::process::output_capture::OutputCapture;
use crate::providers::types::{
    BackendProgressUpdate, ProcessLifecycleEvent, ProviderEvent, ProviderEventKind, RunHandlers,
    SharedRunHandlers, ToolApprovalRequest, ToolApprovalResult,
};
use crate::session::types::RunProgressSource;
use crate::workspace::app_data::{resolve_ubume_data_dir, workspace_storage_key};

/// How long a provider may stay silent before the user is told it is still running.
pub const QUIET_NOTICE_MS: f64 = 120_000.0;
/// The notice shown when a provider has been silent for [`QUIET_NOTICE_MS`].
pub const QUIET_NOTICE: &str =
    "Provider has been quiet for 120 seconds. The task is still running; interrupt it to cancel.";
/// The largest deadline a timer accepts: 2^31 - 1 milliseconds.
const MAX_TIMER_MS: f64 = 2_147_483_647.0;
/// What a provider attempt's output capture defaults to.
const DEFAULT_CAPTURE_CHARS: f64 = 65_536.0;

// ─── Timers ──────────────────────────────────────────────────────────────────────────────

/// A callback run when a timer fires.
pub type TimerCallback = Box<dyn FnOnce() + Send>;
/// Identifies a timer so it can be cleared.
pub type TimerId = u64;

/// Monotonic time and one-shot timers for a provider execution, so tests can drive time.
pub trait ExecutionClock: Send + Sync {
    /// Monotonic milliseconds, like `performance.now()`.
    fn now(&self) -> f64;
    /// Runs `callback` once after `ms` milliseconds, on a thread of the clock's choosing.
    fn set_timer(&self, callback: TimerCallback, ms: f64) -> TimerId;
    /// Cancels a timer; clearing one that fired or was cleared does nothing.
    fn clear_timer(&self, id: TimerId);
}

#[derive(Default)]
struct SystemTimerState {
    due: BTreeMap<(Instant, TimerId), TimerCallback>,
    deadlines: HashMap<TimerId, Instant>,
    next_id: TimerId,
    running: bool,
}

/// Real time. Timers fire on one worker thread, started when a timer is set and ended when
/// none is left.
pub struct SystemTimers {
    start: Instant,
    shared: Arc<(Mutex<SystemTimerState>, Condvar)>,
}

impl Default for SystemTimers {
    fn default() -> Self {
        SystemTimers {
            start: Instant::now(),
            shared: Arc::new((Mutex::new(SystemTimerState::default()), Condvar::new())),
        }
    }
}

impl SystemTimers {
    /// A clock reading zero now.
    pub fn new() -> SystemTimers {
        SystemTimers::default()
    }

    fn lock(state: &Mutex<SystemTimerState>) -> MutexGuard<'_, SystemTimerState> {
        state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn work(shared: &(Mutex<SystemTimerState>, Condvar)) {
        let (state, changed) = shared;
        let mut guard = SystemTimers::lock(state);
        loop {
            let Some(&(deadline, id)) = guard.due.keys().next() else {
                guard.running = false;
                return;
            };
            let now = Instant::now();
            if deadline <= now {
                let callback = guard.due.remove(&(deadline, id));
                guard.deadlines.remove(&id);
                drop(guard);
                if let Some(callback) = callback {
                    callback();
                }
                guard = SystemTimers::lock(state);
            } else {
                guard = changed
                    .wait_timeout(guard, deadline - now)
                    .map(|(guard, _)| guard)
                    .unwrap_or_else(|poisoned| poisoned.into_inner().0);
            }
        }
    }
}

impl ExecutionClock for SystemTimers {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    fn set_timer(&self, callback: TimerCallback, ms: f64) -> TimerId {
        let delay = Duration::from_secs_f64((ms.max(0.0)) / 1000.0);
        let deadline = Instant::now() + delay;
        let (state, changed) = &*self.shared;
        let mut guard = SystemTimers::lock(state);
        guard.next_id += 1;
        let id = guard.next_id;
        guard.due.insert((deadline, id), callback);
        guard.deadlines.insert(id, deadline);
        if !guard.running {
            guard.running = true;
            let shared = Arc::clone(&self.shared);
            thread::spawn(move || SystemTimers::work(&shared));
        }
        changed.notify_all();
        id
    }

    fn clear_timer(&self, id: TimerId) {
        let (state, changed) = &*self.shared;
        let mut guard = SystemTimers::lock(state);
        if let Some(deadline) = guard.deadlines.remove(&id) {
            guard.due.remove(&(deadline, id));
            changed.notify_all();
        }
    }
}

/// A timer waiting on a [`ManualTimers`] clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingTimer {
    pub id: TimerId,
    /// When it fires, in the clock's milliseconds.
    pub at: f64,
    /// The delay it was set with.
    pub ms: f64,
}

#[derive(Default)]
struct ManualState {
    now: f64,
    seq: TimerId,
    timers: BTreeMap<TimerId, (f64, f64, Option<TimerCallback>)>,
}

/// A clock that moves only when told to, for tests. Due timers fire in deadline order, equal
/// deadlines in the order they were set, on the thread that advances the clock.
#[derive(Clone, Default)]
pub struct ManualTimers {
    state: Arc<Mutex<ManualState>>,
}

impl ManualTimers {
    /// A clock reading zero.
    pub fn new() -> ManualTimers {
        ManualTimers::default()
    }

    fn lock(&self) -> MutexGuard<'_, ManualState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The timers still waiting, in the order they were set.
    pub fn pending(&self) -> Vec<PendingTimer> {
        self.lock()
            .timers
            .iter()
            .map(|(id, (at, ms, _))| PendingTimer {
                id: *id,
                at: *at,
                ms: *ms,
            })
            .collect()
    }

    /// Moves time forward by `ms`, firing every timer that falls due on the way, including
    /// timers set by the ones that fire.
    pub fn advance(&self, ms: f64) {
        let target = self.lock().now + ms;
        loop {
            let callback = {
                let mut state = self.lock();
                let next = state
                    .timers
                    .iter()
                    .filter(|(_, (at, _, _))| *at <= target)
                    .min_by(|(left_id, (left, _, _)), (right_id, (right, _, _))| {
                        left.total_cmp(right).then(left_id.cmp(right_id))
                    })
                    .map(|(id, (at, _, _))| (*id, *at));
                let Some((id, at)) = next else {
                    state.now = target;
                    return;
                };
                state.now = at;
                state
                    .timers
                    .remove(&id)
                    .and_then(|(_, _, callback)| callback)
            };
            if let Some(callback) = callback {
                callback();
            }
        }
    }
}

impl ExecutionClock for ManualTimers {
    fn now(&self) -> f64 {
        self.lock().now
    }

    fn set_timer(&self, callback: TimerCallback, ms: f64) -> TimerId {
        let mut state = self.lock();
        state.seq += 1;
        let id = state.seq;
        let at = state.now + ms;
        state.timers.insert(id, (at, ms, Some(callback)));
        id
    }

    fn clear_timer(&self, id: TimerId) {
        self.lock().timers.remove(&id);
    }
}

// ─── Runners ─────────────────────────────────────────────────────────────────────────────

/// One started attempt of a provider command, as [`ProviderExecution::run`] watches it.
pub trait ExecutionRunner: Send + Sync + 'static {
    /// Blocks until the attempt's result is reported; false when it failed without one.
    fn wait_result(&self) -> bool;
    /// Blocks until the attempt has released everything it holds. By default that is when
    /// its result is reported.
    fn wait_stopped(&self) {}
}

impl ExecutionRunner for RunningCommand {
    fn wait_result(&self) -> bool {
        self.wait();
        true
    }

    fn wait_stopped(&self) {
        self.stopped().wait();
    }
}

// ─── Execution ───────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct ExecutionState {
    started_at: Option<f64>,
    quiet_timer: Option<TimerId>,
    finished: bool,
    awaiting_user: bool,
}

/// The size at which the trace file is emptied before the next line is written.
const TRACE_FILE_LIMIT: u64 = 5 * 1024 * 1024;

/// Empties the trace file when it has reached [`TRACE_FILE_LIMIT`].
fn truncate_when_full(file: &std::path::Path) -> std::io::Result<()> {
    if std::fs::metadata(file)?.len() >= TRACE_FILE_LIMIT {
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)?
            .set_len(0)?;
    }
    Ok(())
}

struct ExecutionInner {
    run_id: String,
    provider_id: String,
    workspace_key: String,
    /// The trace file, when `UBUME_PROVIDER_TRACE` is `1`.
    trace_dir: Option<String>,
    trace_file: Option<String>,
    timeout_ms: f64,
    handlers: SharedRunHandlers,
    clock: Arc<dyn ExecutionClock>,
    state: Mutex<ExecutionState>,
}

impl ExecutionInner {
    fn state(&self) -> MutexGuard<'_, ExecutionState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn elapsed(&self) -> f64 {
        let now = self.clock.now();
        let started = self.state().started_at.unwrap_or(now);
        js::round(now - started)
    }

    fn observe(&self, phase: &str) {
        let event = ExecutionDiagnostic {
            run_id: self.run_id.clone(),
            provider_id: self.provider_id.clone(),
            phase: phase.to_string(),
            elapsed_ms: self.elapsed(),
            pid: u64::from(std::process::id()),
            workspace_key: self.workspace_key.clone(),
        };
        if let (Some(dir), Some(file)) = (&self.trace_dir, &self.trace_file) {
            // Diagnostics must never fail a provider run.
            let _ = crate::config::atomic_file::create_private_dir_all(std::path::Path::new(dir))
                .and_then(|()| {
                    // A log that has grown to 5 MiB starts over; failing to measure or
                    // empty it must not stop the line being written.
                    let _ = truncate_when_full(std::path::Path::new(file));
                    let line = ubume_json::to_string(&event).map_err(std::io::Error::other)?;
                    sys::open_private_append(std::path::Path::new(file))?
                        .write_all(format!("{line}\n").as_bytes())
                });
        }
        self.handlers
            .event(ProviderEvent::ExecutionDiagnostic(event));
    }

    fn clear_quiet_timer(&self) {
        let timer = self.state().quiet_timer.take();
        if let Some(timer) = timer {
            self.clock.clear_timer(timer);
        }
    }

    /// Restarts the quiet-provider timer, unless the run finished or waits on the user.
    fn activity(inner: &Arc<ExecutionInner>) {
        inner.clear_quiet_timer();
        let mut state = inner.state();
        if state.finished || state.awaiting_user {
            return;
        }
        let quiet = Arc::clone(inner);
        state.quiet_timer = Some(inner.clock.set_timer(
            Box::new(move || {
                quiet.observe("quiet");
                quiet
                    .handlers
                    .event(ProviderEvent::Progress(BackendProgressUpdate {
                        id: format!("{}-quiet", quiet.run_id),
                        source: RunProgressSource::Stderr,
                        text: QUIET_NOTICE.to_string(),
                    }));
            }),
            QUIET_NOTICE_MS,
        ));
    }

    fn finished(&self) -> bool {
        self.state().finished
    }
}

/// One logical provider task: its optional deadline, shared by compatibility retries, the
/// quiet-provider notice and its diagnostics. Clones share one task.
#[derive(Clone)]
pub struct ProviderExecution {
    inner: Arc<ExecutionInner>,
}

/// The configured task deadline when it is a whole number of milliseconds a timer accepts;
/// zero, meaning none, otherwise.
fn task_timeout_ms(request: &ProviderChatRequest) -> f64 {
    let configured = request
        .provider_config
        .as_ref()
        .and_then(|config| config.execution_timeout_ms)
        .unwrap_or(0.0);
    let safe_integer = configured.is_finite()
        && configured.fract() == 0.0
        && configured.abs() <= 9_007_199_254_740_991.0;
    if safe_integer && configured > 0.0 && configured <= MAX_TIMER_MS {
        configured
    } else {
        0.0
    }
}

impl ProviderExecution {
    /// Starts a task for `request` on real time.
    pub fn new(
        request: &ProviderChatRequest,
        handlers: SharedRunHandlers,
        host: &Host,
    ) -> ProviderExecution {
        ProviderExecution::with_clock(request, handlers, host, Arc::new(SystemTimers::new()))
    }

    /// Starts a task for `request` on the given clock.
    pub fn with_clock(
        request: &ProviderChatRequest,
        handlers: SharedRunHandlers,
        host: &Host,
        clock: Arc<dyn ExecutionClock>,
    ) -> ProviderExecution {
        let (trace_dir, trace_file) = if host.env.get("UBUME_PROVIDER_TRACE") == Some("1") {
            let dir = host.join(&[&resolve_ubume_data_dir(host), "debug"]);
            let file = host.join(&[&dir, "provider-execution.jsonl"]);
            (Some(dir), Some(file))
        } else {
            (None, None)
        };
        ProviderExecution {
            inner: Arc::new(ExecutionInner {
                run_id: uuid::Uuid::new_v4().to_string(),
                provider_id: request.route.provider_id.id().to_string(),
                workspace_key: workspace_storage_key(&request.workspace_root),
                trace_dir,
                trace_file,
                timeout_ms: task_timeout_ms(request),
                handlers,
                clock,
                state: Mutex::new(ExecutionState::default()),
            }),
        }
    }

    /// The id every diagnostic of this task carries.
    pub fn run_id(&self) -> &str {
        &self.inner.run_id
    }

    /// Reports a diagnostic for `phase`, with the time since the first attempt started.
    pub fn observe(&self, phase: &str) {
        self.inner.observe(phase);
    }

    /// The failure to report for an attempt's result: a timeout of the task deadline, or
    /// `None` for any other result.
    pub fn failure(&self, result: &CommandResult) -> Option<ProviderFailure> {
        let elapsed = result.duration_ms.max(self.inner.elapsed());
        command_failure(result, elapsed)
    }

    /// The handlers to give the provider: the caller's, with tool activity also counted as
    /// activity of the task.
    pub fn handlers(&self) -> SharedRunHandlers {
        Arc::new(ExecutionHandlers {
            inner: Arc::clone(&self.inner),
        })
    }

    /// Pauses the quiet-provider notice while a tool approval waits on the user, and resumes
    /// it after.
    pub fn awaiting_user(&self, active: bool) {
        self.inner.state().awaiting_user = active;
        self.inner.observe(if active {
            "approval-wait"
        } else {
            "approval-done"
        });
        ExecutionInner::activity(&self.inner);
    }

    /// Marks the task finished: no more notices, and output after this is ignored.
    pub fn finish(&self) {
        self.inner.state().finished = true;
        self.inner.clear_quiet_timer();
    }

    /// Starts one attempt through `launch`, with the remaining task budget as its timeout and
    /// a bounded output capture unless the spec asks for something else. Output and process
    /// events count as activity and are reported as diagnostics. A launch that fails at once
    /// returns its error and leaves no timer behind.
    pub fn run<R: ExecutionRunner>(
        &self,
        mut spec: CommandSpec,
        streams: CommandStreamHandlers,
        launch: impl FnOnce(CommandSpec, CommandStreamHandlers) -> Result<R, String>,
    ) -> Result<Arc<R>, String> {
        let inner = &self.inner;
        let now = inner.clock.now();
        let started_at = *inner.state().started_at.get_or_insert(now);
        let remaining = if inner.timeout_ms > 0.0 {
            (inner.timeout_ms - js::round(inner.clock.now() - started_at)).max(1.0)
        } else {
            0.0
        };
        inner.observe("attempt");
        ExecutionInner::activity(inner);
        spec.timeout_ms = Some(remaining);
        if spec.capture == OutputCapture::Full {
            spec.capture = OutputCapture::Bounded {
                max_chars: DEFAULT_CAPTURE_CHARS,
            };
        }
        let CommandStreamHandlers {
            on_stdout,
            on_stderr,
            on_process_lifecycle,
        } = streams;
        let output = |phase: &'static str, mut forward: Option<TextHandler>| {
            let inner = Arc::clone(inner);
            Some(Box::new(move |chunk: &str| {
                if !inner.finished() {
                    inner.observe(phase);
                    ExecutionInner::activity(&inner);
                    if let Some(forward) = forward.as_mut() {
                        forward(chunk);
                    }
                }
            }) as TextHandler)
        };
        let lifecycle_inner = Arc::clone(inner);
        let mut forward_lifecycle = on_process_lifecycle;
        let wrapped = CommandStreamHandlers {
            on_stdout: output("stdout", on_stdout),
            on_stderr: output("stderr", on_stderr),
            on_process_lifecycle: Some(Box::new(move |event: ProcessLifecycle| {
                lifecycle_inner.observe(event.id());
                if let Some(forward) = forward_lifecycle.as_mut() {
                    forward(event);
                }
                lifecycle_inner
                    .handlers
                    .event(ProviderEvent::ProcessLifecycle(match event {
                        ProcessLifecycle::BeforeSpawn => ProcessLifecycleEvent::BeforeSpawn,
                        ProcessLifecycle::Spawned => ProcessLifecycleEvent::Spawned,
                        ProcessLifecycle::Exit => ProcessLifecycleEvent::Exit,
                        ProcessLifecycle::Error => ProcessLifecycleEvent::Error,
                        ProcessLifecycle::Cancel => ProcessLifecycleEvent::Cleanup,
                    }));
            })),
        };
        let runner = match launch(spec, wrapped) {
            Ok(runner) => Arc::new(runner),
            Err(error) => {
                inner.clear_quiet_timer();
                return Err(error);
            }
        };
        let watched = Arc::clone(&runner);
        let watcher = Arc::clone(inner);
        thread::spawn(move || {
            let resolved = watched.wait_result();
            watcher.clear_quiet_timer();
            if resolved {
                watcher.observe("result");
            }
            watched.wait_stopped();
            watcher.observe("stopped");
        });
        Ok(runner)
    }
}

/// The caller's handlers with tool activity counted as activity of the task.
struct ExecutionHandlers {
    inner: Arc<ExecutionInner>,
}

impl RunHandlers for ExecutionHandlers {
    fn event(&self, event: ProviderEvent) {
        if let ProviderEvent::ToolActivity(tool) = &event {
            self.inner.observe(&format!("tool-{}", tool.status.id()));
            ExecutionInner::activity(&self.inner);
        }
        self.inner.handlers.event(event);
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        kind == ProviderEventKind::ToolActivity || self.inner.handlers.handles(kind)
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.inner.handlers.tool_approval(request, withdrawn)
    }
}

fn command_failure(result: &CommandResult, elapsed_ms: f64) -> Option<ProviderFailure> {
    if result.status != CommandStatus::Timeout {
        return None;
    }
    Some(ProviderFailure {
        kind: ProviderFailureKind::Timeout,
        message: format!(
            "Provider task exceeded its configured deadline after {} ms.",
            js::number_to_string(elapsed_ms)
        ),
        retryable: false,
        retry_after_ms: None,
        elapsed_ms: Some(elapsed_ms),
        timeout_phase: Some(TimeoutPhase::Task),
    })
}
