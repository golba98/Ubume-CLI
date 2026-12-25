//! Decides when update checks run: one check at a time, a periodic check after each success,
//! jittered exponential backoff after failures, and disposal that cancels the check in
//! flight. Only a completed comparison counts as a verified result.
//!
//! The scheduler keeps its timer as state: [`UpdateCheckScheduler::next_check_at`] is the
//! deadline, and the caller calls [`UpdateCheckScheduler::tick`] when its clock reaches it.
//! Checks run through an executor, by default a thread of their own.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::config::settings::APP_VERSION;
use crate::perf::{self, Channel};
use crate::version::update_check::{
    UpdateCheckResult, UpdateSource, UpdateStatus, normalize_version,
};

/// How often checks run and how failures back off.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpdateCheckPolicy {
    /// The delay before the next check after a successful (verified) check.
    pub success_interval_ms: f64,
    /// The delay before the first retry after a failed check; it doubles with each further
    /// failure in a row.
    pub initial_retry_delay_ms: f64,
    /// The longest retry delay.
    pub max_retry_delay_ms: f64,
    /// The fraction of a delay that jitter may take off (jitter never lengthens a delay).
    pub jitter_ratio: f64,
}

/// Every fifteen minutes after a success; retries from thirty seconds up to fifteen minutes.
pub const DEFAULT_UPDATE_CHECK_POLICY: UpdateCheckPolicy = UpdateCheckPolicy {
    success_interval_ms: 15.0 * 60_000.0,
    initial_retry_delay_ms: 30_000.0,
    max_retry_delay_ms: 15.0 * 60_000.0,
    jitter_ratio: 0.1,
};

/// Whether `result` is a completed registry comparison. Errors and unknown results never
/// prove anything.
pub fn is_verified_update_result(result: Option<&UpdateCheckResult>) -> bool {
    result.is_some_and(|result| {
        matches!(
            result.status,
            UpdateStatus::UpToDate | UpdateStatus::UpdateAvailable
        )
    })
}

/// Whether two results show the user the same thing, whenever and from wherever they came.
pub fn is_equivalent_update_result(
    a: Option<&UpdateCheckResult>,
    b: Option<&UpdateCheckResult>,
) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.status == b.status
                && a.current_version == b.current_version
                && a.latest_version == b.latest_version
        }
        _ => false,
    }
}

/// JavaScript's `Math.min` of two numbers: `NaN` wins.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// JavaScript's `Math.max` of two numbers: `NaN` wins.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// JavaScript's `2 ** exponent` as the reference's engine computes it: half powers go through
/// the square root, which rounds differently from a general power.
fn js_pow2(exponent: f64) -> f64 {
    if exponent == 0.5 {
        std::f64::consts::SQRT_2
    } else if exponent == -0.5 {
        1.0 / std::f64::consts::SQRT_2
    } else {
        2f64.powf(exponent)
    }
}

/// The delay before the next check: the success interval after a success, else the retry
/// delay doubled per failure in a row and capped, less a jitter of up to `jitter_ratio`
/// times `random` (a number from zero to one). Never below one millisecond.
pub fn compute_next_check_delay(
    policy: &UpdateCheckPolicy,
    consecutive_failures: f64,
    random: f64,
) -> f64 {
    let base = if consecutive_failures <= 0.0 {
        policy.success_interval_ms
    } else {
        js_min(
            policy.max_retry_delay_ms,
            policy.initial_retry_delay_ms * js_pow2(js_min(consecutive_failures - 1.0, 30.0)),
        )
    };
    let jitter = js_min(js_max(random, 0.0), 1.0) * policy.jitter_ratio;
    js_max(1.0, js::round(base * (1.0 - jitter)))
}

crate::string_enum! {
    /// What started a check.
    pub enum CheckTrigger {
        Startup = "startup",
        Scheduled = "scheduled",
        Manual = "manual",
    }
}

/// Runs one check: given a token that is cancelled on disposal, it returns the result or an
/// error message.
pub type CheckFn = dyn Fn(&CancelToken) -> Result<UpdateCheckResult, String> + Send + Sync;
/// Receives every result of a check that finished before disposal.
pub type ResultFn = dyn Fn(&UpdateCheckResult) + Send + Sync;
/// Receives a diagnostic event and its fields.
pub type TraceFn = dyn Fn(&str, Object) + Send + Sync;
/// Returns a number from zero to one, for jitter.
pub type RandomFn = dyn Fn() -> f64 + Send + Sync;
/// A unit of work the scheduler hands to its executor.
pub type Job = Box<dyn FnOnce() + Send>;
/// Runs a job: on another thread, or at once in tests.
pub type ExecutorFn = dyn Fn(Job) + Send + Sync;

/// What the scheduler needs.
#[derive(Clone)]
pub struct UpdateCheckSchedulerDeps {
    pub check: Arc<CheckFn>,
    pub on_result: Arc<ResultFn>,
    pub clock: Arc<dyn Clock>,
    /// [`DEFAULT_UPDATE_CHECK_POLICY`] when absent.
    pub policy: Option<UpdateCheckPolicy>,
    /// System randomness when absent.
    pub random: Option<Arc<RandomFn>>,
    /// The update-check diagnostics channel when absent.
    pub trace: Option<Arc<TraceFn>>,
    /// A new thread per check when absent.
    pub executor: Option<Arc<ExecutorFn>>,
}

/// The scheduler's state, for display and tests.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateCheckSchedulerSnapshot {
    pub started: bool,
    pub disposed: bool,
    /// Whether a check is in flight.
    pub checking: bool,
    pub last_verified: Option<UpdateCheckResult>,
    pub last_failure: Option<UpdateCheckResult>,
    pub consecutive_failures: u32,
    /// When the next periodic check is due, in the clock's milliseconds.
    pub next_check_at: Option<Millis>,
}

/// The armed periodic check.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingTimer {
    /// The delay it was armed with.
    pub ms: f64,
    /// When it is due.
    pub at: Millis,
}

#[derive(Default)]
struct Slot {
    value: Mutex<Option<UpdateCheckResult>>,
    ready: Condvar,
}

/// A check that is running or finished: the reference's shared promise of a result. Every
/// caller that joined the same check holds the same handle.
#[derive(Clone)]
pub struct PendingCheck {
    slot: Arc<Slot>,
}

impl std::fmt::Debug for PendingCheck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingCheck")
            .field("result", &self.try_result())
            .finish()
    }
}

impl PendingCheck {
    fn new() -> PendingCheck {
        PendingCheck {
            slot: Arc::new(Slot::default()),
        }
    }

    fn finished(result: UpdateCheckResult) -> PendingCheck {
        let pending = PendingCheck::new();
        pending.resolve(result);
        pending
    }

    fn resolve(&self, result: UpdateCheckResult) {
        *lock(&self.slot.value) = Some(result);
        self.slot.ready.notify_all();
    }

    /// Blocks until the check has finished and returns its result.
    pub fn wait(&self) -> UpdateCheckResult {
        let mut value = lock(&self.slot.value);
        loop {
            if let Some(result) = value.as_ref() {
                return result.clone();
            }
            value = self
                .slot
                .ready
                .wait(value)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The result, once the check has finished.
    pub fn try_result(&self) -> Option<UpdateCheckResult> {
        lock(&self.slot.value).clone()
    }

    /// Whether two handles are the same check.
    pub fn same_check(&self, other: &PendingCheck) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    started: bool,
    disposed: bool,
    timer: Option<PendingTimer>,
    in_flight: Option<PendingCheck>,
    /// The cancel token of the check in flight and its number.
    abort: Option<(u64, CancelToken)>,
    next_id: u64,
    last_verified: Option<UpdateCheckResult>,
    last_failure: Option<UpdateCheckResult>,
    consecutive_failures: u32,
}

struct Inner {
    deps: UpdateCheckSchedulerDeps,
    policy: UpdateCheckPolicy,
    state: Mutex<State>,
}

/// Owns single-flight update checks and the periodic timer until disposed. Disposal cancels
/// the check in flight and keeps late results from being published or rescheduling. Clones
/// share the scheduler.
#[derive(Clone)]
pub struct UpdateCheckScheduler {
    inner: Arc<Inner>,
}

fn object(pairs: Vec<(&str, Value)>) -> Object {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn system_random() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.0;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

fn spawn_job(job: Job) {
    let shared = Arc::new(Mutex::new(Some(job)));
    let for_thread = Arc::clone(&shared);
    let spawned = std::thread::Builder::new()
        .name("ubume-update-check".to_string())
        .spawn(move || {
            if let Some(job) = lock(&for_thread).take() {
                job();
            }
        });
    if spawned.is_err() {
        // Without a thread the check still has to finish, or its waiters would hang.
        if let Some(job) = lock(&shared).take() {
            job();
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Update check failed.".to_string())
}

impl UpdateCheckScheduler {
    /// A scheduler that has not started.
    pub fn new(deps: UpdateCheckSchedulerDeps) -> UpdateCheckScheduler {
        let policy = deps.policy.unwrap_or(DEFAULT_UPDATE_CHECK_POLICY);
        UpdateCheckScheduler {
            inner: Arc::new(Inner {
                deps,
                policy,
                state: Mutex::new(State::default()),
            }),
        }
    }

    fn trace(&self, event: &str, fields: impl FnOnce() -> Object) {
        match &self.inner.deps.trace {
            Some(trace) => trace(event, fields()),
            None => perf::trace(Channel::UpdateCheck, event, fields),
        }
    }

    fn random(&self) -> f64 {
        match &self.inner.deps.random {
            Some(random) => random(),
            None => system_random(),
        }
    }

    fn now(&self) -> Millis {
        self.inner.deps.clock.now_ms()
    }

    fn failure_result(&self, message: &str) -> UpdateCheckResult {
        UpdateCheckResult {
            status: UpdateStatus::Error,
            current_version: normalize_version(APP_VERSION).to_string(),
            latest_version: None,
            error_message: Some(message.to_string()),
            checked_at: self.now(),
            source: Some(UpdateSource::Npm),
        }
    }

    /// Arms the periodic check and returns its delay and the failure count, for tracing once
    /// the state is unlocked.
    fn schedule_next(&self, state: &mut State) -> (f64, u32) {
        state.timer = None;
        let delay = compute_next_check_delay(
            &self.inner.policy,
            f64::from(state.consecutive_failures),
            self.random(),
        );
        state.timer = Some(PendingTimer {
            ms: delay,
            at: self.now() + delay,
        });
        (delay, state.consecutive_failures)
    }

    fn trace_schedule(&self, (delay, failures): (f64, u32)) {
        self.trace("schedule", || {
            object(vec![
                ("delayMs", Value::from(delay)),
                ("consecutiveFailures", Value::from(failures)),
            ])
        });
    }

    fn run_check(&self, trigger: CheckTrigger) -> PendingCheck {
        let (pending, token, id) = {
            let mut state = lock(&self.inner.state);
            if state.disposed {
                drop(state);
                return PendingCheck::finished(self.failure_result("Update checking has stopped."));
            }
            if let Some(in_flight) = &state.in_flight {
                return in_flight.clone();
            }
            state.timer = None;
            let token = CancelToken::new();
            state.next_id += 1;
            let id = state.next_id;
            state.abort = Some((id, token.clone()));
            let pending = PendingCheck::new();
            state.in_flight = Some(pending.clone());
            (pending, token, id)
        };
        self.trace("check:start", || {
            object(vec![("trigger", Value::from(trigger.id()))])
        });

        let scheduler = self.clone();
        let job_pending = pending.clone();
        let job: Job = Box::new(move || {
            let check = Arc::clone(&scheduler.inner.deps.check);
            let outcome = catch_unwind(AssertUnwindSafe(|| check(&token)));
            let result = match outcome {
                Ok(Ok(result)) => result,
                Ok(Err(message)) => scheduler.failure_result(&message),
                Err(payload) => scheduler.failure_result(&panic_message(payload.as_ref())),
            };
            scheduler.complete(trigger, id, &job_pending, result);
        });
        match &self.inner.deps.executor {
            Some(executor) => executor(job),
            None => spawn_job(job),
        }
        pending
    }

    fn complete(
        &self,
        trigger: CheckTrigger,
        id: u64,
        pending: &PendingCheck,
        result: UpdateCheckResult,
    ) {
        {
            let mut state = lock(&self.inner.state);
            if state
                .in_flight
                .as_ref()
                .is_some_and(|in_flight| in_flight.same_check(pending))
            {
                state.in_flight = None;
            }
            if state
                .abort
                .as_ref()
                .is_some_and(|(current, _)| *current == id)
            {
                state.abort = None;
            }
            if state.disposed {
                drop(state);
                self.trace("check:dropped", || {
                    object(vec![
                        ("trigger", Value::from(trigger.id())),
                        ("status", Value::from(result.status.id())),
                    ])
                });
                pending.resolve(result);
                return;
            }
            if is_verified_update_result(Some(&result)) {
                state.last_verified = Some(result.clone());
                state.last_failure = None;
                state.consecutive_failures = 0;
            } else {
                state.last_failure = Some(result.clone());
                state.consecutive_failures += 1;
            }
            let failures = state.consecutive_failures;
            drop(state);
            self.trace("check:done", || {
                let mut fields = vec![
                    ("trigger", Value::from(trigger.id())),
                    ("status", Value::from(result.status.id())),
                    (
                        "currentVersion",
                        Value::from(result.current_version.clone()),
                    ),
                    (
                        "latestVersion",
                        result
                            .latest_version
                            .clone()
                            .map_or(Value::Null, Value::from),
                    ),
                ];
                if let Some(error) = result.error_message.as_deref().filter(|e| !e.is_empty()) {
                    fields.push(("error", Value::from(error)));
                }
                fields.push(("consecutiveFailures", Value::from(failures)));
                object(fields)
            });
        }

        let on_result = Arc::clone(&self.inner.deps.on_result);
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| on_result(&result))) {
            let message = panic_message(payload.as_ref());
            self.trace("onResult:error", || {
                object(vec![("error", Value::from(message))])
            });
        }
        let scheduled = {
            let mut state = lock(&self.inner.state);
            state.started.then(|| self.schedule_next(&mut state))
        };
        if let Some(scheduled) = scheduled {
            self.trace_schedule(scheduled);
        }
        pending.resolve(result);
    }

    /// Runs the startup check now and keeps checking periodically until disposed. Later calls,
    /// and calls after disposal, do nothing.
    pub fn start(&self) {
        {
            let mut state = lock(&self.inner.state);
            if state.started || state.disposed {
                return;
            }
            state.started = true;
        }
        self.run_check(CheckTrigger::Startup);
    }

    /// Checks now, joining the check in flight when there is one. After disposal the result
    /// is an error saying checking has stopped.
    pub fn check_now(&self) -> PendingCheck {
        self.run_check(CheckTrigger::Manual)
    }

    /// Runs the periodic check if it is due by the scheduler's clock. Returns the check when
    /// one was started or joined.
    pub fn tick(&self) -> Option<PendingCheck> {
        {
            let mut state = lock(&self.inner.state);
            let due = state.timer.is_some_and(|timer| timer.at <= self.now());
            if !due {
                return None;
            }
            state.timer = None;
        }
        Some(self.run_check(CheckTrigger::Scheduled))
    }

    /// When the next periodic check is due, if one is armed.
    pub fn next_check_at(&self) -> Option<Millis> {
        lock(&self.inner.state).timer.map(|timer| timer.at)
    }

    /// The armed periodic check, if any.
    pub fn pending_timer(&self) -> Option<PendingTimer> {
        lock(&self.inner.state).timer
    }

    /// Stops polling, cancels the check in flight and ignores its late result.
    pub fn dispose(&self) {
        let abort = {
            let mut state = lock(&self.inner.state);
            if state.disposed {
                return;
            }
            state.disposed = true;
            state.timer = None;
            state.abort.take()
        };
        if let Some((_, token)) = abort {
            token.cancel();
        }
        self.trace("dispose", Object::new);
    }

    /// The scheduler's state now.
    pub fn snapshot(&self) -> UpdateCheckSchedulerSnapshot {
        let state = lock(&self.inner.state);
        UpdateCheckSchedulerSnapshot {
            started: state.started,
            disposed: state.disposed,
            checking: state.in_flight.is_some(),
            last_verified: state.last_verified.clone(),
            last_failure: state.last_failure.clone(),
            consecutive_failures: state.consecutive_failures,
            next_check_at: state.timer.map(|timer| timer.at),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_powers_match_the_reference_engine() {
        assert_eq!(js_pow2(-0.5), 0.7071067811865475);
        assert_eq!(js_pow2(0.5), std::f64::consts::SQRT_2);
        assert_eq!(js_pow2(3.0), 8.0);
    }

    #[test]
    fn javascript_min_and_max_let_nan_through() {
        assert!(js_min(f64::NAN, 1.0).is_nan());
        assert!(js_max(0.0, f64::NAN).is_nan());
        assert_eq!(js_min(2.0, 1.0), 1.0);
        assert_eq!(js_max(2.0, 1.0), 2.0);
    }

    #[test]
    fn system_randomness_stays_in_range() {
        for _ in 0..100 {
            let value = system_random();
            assert!((0.0..1.0).contains(&value));
        }
    }
}
