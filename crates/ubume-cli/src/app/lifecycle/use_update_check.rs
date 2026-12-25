//! Port of `src/app/lifecycle/useUpdateCheck.ts`: update checks for the interactive session.
//!
//! The hook owns the update scheduler: a startup check that never blocks, periodic background
//! checks, and checks the user asks for, which share the scheduler's request in flight. A
//! failed check never clears an update that was already found. Results only change the
//! update notice (`update_check_result`); nothing here opens, closes or focuses a screen.
//!
//! The scheduler runs its checks on threads of its own and keeps its timer as a deadline. The
//! hook runs the checks it is given on threads that report back to the application's thread,
//! sets a timer of the loop for the deadline, and asks the scheduler to run the check when the
//! timer fires.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, Millis};
use ubume_core::config::settings::APP_VERSION;
use ubume_core::http::SystemHttp;
use ubume_core::perf::bench_trace;
use ubume_core::version::update_check::{
    UpdateCheckCache, UpdateCheckOptions, UpdateCheckOverrides, UpdateCheckResult, UpdateStatus,
    check_for_updates, save_update_check_cache,
};
use ubume_core::version::update_scheduler::{
    CheckFn, ExecutorFn, Job, PendingCheck, RandomFn, TraceFn, UpdateCheckPolicy,
    UpdateCheckScheduler, UpdateCheckSchedulerDeps, UpdateCheckSchedulerSnapshot,
    is_equivalent_update_result, is_verified_update_result,
};
use ubume_json::{Object, Value};

use crate::app::App;
use crate::app::state::app_state::cached_update_for;
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::later::Later;

/// What a test may replace in the scheduler: the check itself, the policy, the jitter and the
/// diagnostics. Set it before the first frame.
#[derive(Clone, Default)]
pub struct UpdateCheckSeam {
    pub check: Option<Arc<CheckFn>>,
    pub policy: Option<UpdateCheckPolicy>,
    pub random: Option<Arc<RandomFn>>,
    pub trace: Option<Arc<TraceFn>>,
}

/// The scheduler's clock: the application's, moved forward when the loop's timer for a
/// deadline fires a moment before the wall clock reaches it.
struct SchedulerClock {
    inner: Arc<dyn Clock>,
    skew: Mutex<f64>,
}

impl SchedulerClock {
    fn lock(&self) -> std::sync::MutexGuard<'_, f64> {
        self.skew.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clock for SchedulerClock {
    fn now_ms(&self) -> Millis {
        self.inner.now_ms() + *self.lock()
    }

    fn instant(&self) -> std::time::Instant {
        self.inner.instant()
    }
}

struct Running {
    scheduler: UpdateCheckScheduler,
    clock: Arc<SchedulerClock>,
    /// The checks the scheduler has handed over and nobody has started yet.
    held: Arc<Mutex<Vec<Job>>>,
}

/// What only this module remembers: what its effects last ran for, and the scheduler.
#[derive(Default)]
pub struct UpdateCheckHook {
    /// A test's replacements for the scheduler's parts.
    pub seam: Option<UpdateCheckSeam>,
    mounted: Effect<()>,
    running: Option<Running>,
    timer: Option<TimerId>,
}

impl UpdateCheckHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }

    /// The scheduler's state, once the application has started it.
    pub fn snapshot(&self) -> Option<UpdateCheckSchedulerSnapshot> {
        self.running
            .as_ref()
            .map(|running| running.scheduler.snapshot())
    }
}

fn object(pairs: Vec<(&str, Value)>) -> Object {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    if !app.hooks.update_check.mounted.due(()) {
        return;
    }
    // Check npm on every eligible interactive startup without taking composer focus. Checks
    // the user asks for share this scheduler, and results never navigate away from the
    // user's screen.
    let seam = app.hooks.update_check.seam.clone().unwrap_or_default();
    let poster = cx.poster();
    let clock = Arc::new(SchedulerClock {
        inner: Arc::clone(&app.services.clock),
        skew: Mutex::new(0.0),
    });
    let held: Arc<Mutex<Vec<Job>>> = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::clone(&held);
    let executor: Arc<ExecutorFn> = Arc::new(move |job: Job| {
        queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(job);
    });
    let check: Arc<CheckFn> = seam.check.unwrap_or_else(|| {
        let host = Arc::clone(&app.services.host);
        let wall = Arc::clone(&app.services.clock);
        Arc::new(move |signal: &CancelToken| {
            Ok(check_for_updates(
                UpdateCheckOptions {
                    enabled: Some(true),
                },
                &UpdateCheckOverrides {
                    signal: Some(signal),
                    ..UpdateCheckOverrides::default()
                },
                &host.env,
                &SystemHttp,
                &*wall,
            ))
        })
    });
    let scheduler = UpdateCheckScheduler::new(UpdateCheckSchedulerDeps {
        check,
        on_result: Arc::new(move |result: &UpdateCheckResult| {
            let result = result.clone();
            poster.post(move |app, cx| handle_result(app, cx, &result));
        }),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        policy: seam.policy,
        random: seam.random,
        trace: seam.trace,
        executor: Some(executor),
    });
    app.hooks.update_check.running = Some(Running {
        scheduler: scheduler.clone(),
        clock,
        held,
    });
    if app.services.startup_update_enabled {
        bench_trace::startup_mark_once("update-check-start", None);
        scheduler.start();
        // The check is held, so this joins it instead of starting another.
        let pending = scheduler.check_now();
        watch(app, cx, &pending);
    }
}

/// Stops polling and cancels the check in flight, when the application ends.
pub fn ended(app: &mut App, cx: &mut Cx<App>) {
    cx.clear_timer_in(&mut app.hooks.update_check.timer);
    if let Some(running) = app.hooks.update_check.running.take() {
        running.scheduler.dispose();
    }
}

/// What a finished check changes: a verified result replaces the notice (unless it shows the
/// same thing) and is cached; anything else changes nothing, except that an update found by an
/// earlier run of this version is shown when nothing is known yet.
fn handle_result(app: &mut App, _cx: &mut Cx<App>, result: &UpdateCheckResult) {
    bench_trace::startup_mark_once(
        "update-check-result",
        Some(object(vec![("status", Value::from(result.status.id()))])),
    );
    let known = app.state.update_check_result.latest().clone();
    if is_verified_update_result(Some(result)) {
        if !is_equivalent_update_result(known.as_ref(), Some(result)) {
            app.state.update_check_result.replace(Some(result.clone()));
        }
        save_update_check_cache(
            &UpdateCheckCache {
                last_checked: result.checked_at,
                current_version: result.current_version.clone(),
                latest_version: result.latest_version.clone(),
                update_available: result.status == UpdateStatus::UpdateAvailable,
            },
            &app.services.host,
        );
        return;
    }
    // A failed check is never proof of being current, and it must not hide an update that was
    // already found.
    if known
        .as_ref()
        .is_some_and(|known| known.status == UpdateStatus::UpdateAvailable)
    {
        return;
    }
    // An update confirmed earlier is still useful when npm is briefly unreachable, but it must
    // never suppress the next fresh check.
    if known.is_none()
        && let Some(cached) = cached_update_for(APP_VERSION, &app.services.host)
    {
        app.state.update_check_result.replace(Some(cached));
    }
}

/// Starts what the scheduler handed over, and follows `pending` until it is settled: then the
/// scheduler's next deadline is armed. Returns the outcome for those who wait for the result.
fn watch(app: &mut App, cx: &mut Cx<App>, pending: &PendingCheck) -> Later<App, UpdateCheckResult> {
    if let Some(running) = &app.hooks.update_check.running {
        let jobs =
            std::mem::take(&mut *running.held.lock().unwrap_or_else(PoisonError::into_inner));
        for job in jobs {
            cx.spawn("update-check", job, |_, _, ()| {});
        }
    }
    let outcome = Later::new();
    let settled = outcome.clone();
    let waiting = pending.clone();
    cx.spawn(
        "update-check-wait",
        move || waiting.wait(),
        move |app, cx, result| {
            settled.settle(cx, result);
            arm_timer(app, cx);
        },
    );
    outcome
}

/// Sets the loop's timer for the scheduler's next periodic check.
fn arm_timer(app: &mut App, cx: &mut Cx<App>) {
    cx.clear_timer_in(&mut app.hooks.update_check.timer);
    let Some(running) = &app.hooks.update_check.running else {
        return;
    };
    let Some(at) = running.scheduler.next_check_at() else {
        return;
    };
    let wait = (at - running.clock.now_ms()).max(0.0);
    let delay = Duration::try_from_secs_f64(wait / 1000.0).unwrap_or(Duration::ZERO);
    app.hooks.update_check.timer = Some(cx.set_timeout(delay, move |app, cx| {
        app.hooks.update_check.timer = None;
        run_due_check(app, cx, at);
    }));
}

/// The loop's timer for the deadline fired: the scheduler's clock reaches the deadline if the
/// wall clock is a moment behind, and the check runs.
fn run_due_check(app: &mut App, cx: &mut Cx<App>, at: Millis) {
    let Some(running) = &app.hooks.update_check.running else {
        return;
    };
    let behind = at - running.clock.now_ms();
    if behind > 0.0 {
        *running.clock.lock() += behind;
    }
    match running.scheduler.tick() {
        Some(pending) => {
            watch(app, cx, &pending);
        }
        None => arm_timer(app, cx),
    }
}

/// Looks for an update now. A check under way is joined: the manual and the background check
/// share one request. Without the scheduler the check is made on its own.
pub fn request_update_check(app: &mut App, cx: &mut Cx<App>) -> Later<App, UpdateCheckResult> {
    let pending = app
        .hooks
        .update_check
        .running
        .as_ref()
        .map(|running| running.scheduler.check_now());
    match pending {
        Some(pending) => watch(app, cx, &pending),
        None => {
            let host = Arc::clone(&app.services.host);
            let wall = Arc::clone(&app.services.clock);
            cx.later("update-check", move || {
                check_for_updates(
                    UpdateCheckOptions {
                        enabled: Some(true),
                    },
                    &UpdateCheckOverrides::default(),
                    &host.env,
                    &SystemHttp,
                    &*wall,
                )
            })
        }
    }
}
