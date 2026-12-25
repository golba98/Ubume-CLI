//! Replays `parity/core/version_update_scheduler.ts` and ports the cases of
//! `src/core/version/updateScheduler.test.ts`. The reference's fake timers become a
//! [`ManualClock`] and the scheduler's `tick`; checks run inline unless a case needs one to
//! stay in flight, which then runs on a thread and waits for the test to answer it.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_core::config::settings::APP_VERSION;
use ubume_core::version::update_check::{UpdateCheckResult, UpdateSource, UpdateStatus};
use ubume_core::version::update_scheduler::*;
use ubume_core::{CancelToken, Clock, ManualClock};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden};

const MINUTE: f64 = 60_000.0;

fn text(value: &Value) -> String {
    ubume_json::stringify(value)
}

fn result_value(result: &UpdateCheckResult) -> Value {
    ubume_json::to_value(result).unwrap()
}

fn optional(result: Option<&UpdateCheckResult>) -> Value {
    result.map_or(Value::Null, result_value)
}

fn snapshot_value(snapshot: &UpdateCheckSchedulerSnapshot) -> Value {
    json!({
        "started": snapshot.started,
        "disposed": snapshot.disposed,
        "checking": snapshot.checking,
        "lastVerified": optional(snapshot.last_verified.as_ref()),
        "lastFailure": optional(snapshot.last_failure.as_ref()),
        "consecutiveFailures": snapshot.consecutive_failures,
        "nextCheckAt": snapshot.next_check_at,
    })
}

fn timers_value(scheduler: &UpdateCheckScheduler) -> Value {
    Value::Array(
        scheduler
            .pending_timer()
            .map(|timer| json!({ "ms": timer.ms, "at": timer.at }))
            .into_iter()
            .collect(),
    )
}

/// The reference fake clock's `advance`: fires every due timer at its own deadline, in
/// order, including timers armed while advancing, then lands on the target.
fn advance(clock: &ManualClock, scheduler: &UpdateCheckScheduler, ms: f64) {
    let target = clock.now_ms() + ms;
    while let Some(timer) = scheduler.pending_timer().filter(|timer| timer.at <= target) {
        clock.set_now_ms(timer.at);
        scheduler.tick();
    }
    clock.set_now_ms(target);
}

fn inline_executor() -> Arc<ExecutorFn> {
    Arc::new(|job: Job| job())
}

#[derive(Deserialize)]
struct DelayCase {
    policy: Policy,
    failures: f64,
    random: Value,
    delay: String,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct Policy {
    success_interval_ms: f64,
    initial_retry_delay_ms: f64,
    max_retry_delay_ms: f64,
    jitter_ratio: f64,
}

impl From<Policy> for UpdateCheckPolicy {
    fn from(policy: Policy) -> UpdateCheckPolicy {
        UpdateCheckPolicy {
            success_interval_ms: policy.success_interval_ms,
            initial_retry_delay_ms: policy.initial_retry_delay_ms,
            max_retry_delay_ms: policy.max_retry_delay_ms,
            jitter_ratio: policy.jitter_ratio,
        }
    }
}

#[derive(Deserialize)]
struct PredicateCase {
    a: Option<UpdateCheckResult>,
    b: Option<UpdateCheckResult>,
    verified: bool,
    equivalent: bool,
}

#[derive(Deserialize)]
struct Step {
    op: Value,
    returned: Value,
    now: f64,
    snapshot: Value,
    timers: Value,
    calls: usize,
    results: usize,
    trace: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Script {
    policy: Policy,
    outcomes: Vec<Value>,
    randoms: Vec<f64>,
    steps: Vec<Step>,
    results: Vec<Value>,
    trace: Vec<Value>,
    randoms_used: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    app_version: String,
    default_policy: Policy,
    delays: Vec<DelayCase>,
    predicates: Vec<PredicateCase>,
    scripts: Vec<Script>,
}

#[test]
fn scheduling_matches_the_reference() {
    let golden: Golden = load_golden("core", "version_update_scheduler.json");
    let mut report = Report::default();
    report.check(
        || "app version".into(),
        APP_VERSION,
        golden.app_version.as_str(),
    );
    report.check(
        || "default policy".into(),
        DEFAULT_UPDATE_CHECK_POLICY,
        golden.default_policy.into(),
    );

    for case in &golden.delays {
        let random = case.random.as_f64().unwrap_or(f64::NAN);
        report.check(
            || {
                format!(
                    "delay for {} failures, random {}",
                    case.failures, case.random
                )
            },
            ubume_text::js::number_to_string(compute_next_check_delay(
                &case.policy.into(),
                case.failures,
                random,
            )),
            case.delay.clone(),
        );
    }

    for case in &golden.predicates {
        let what = || format!("{:?} against {:?}", case.a, case.b);
        report.check(
            what,
            is_verified_update_result(case.a.as_ref()),
            case.verified,
        );
        report.check(
            what,
            is_equivalent_update_result(case.a.as_ref(), case.b.as_ref()),
            case.equivalent,
        );
    }

    for (index, script) in golden.scripts.iter().enumerate() {
        replay_script(index, script, &mut report);
    }
    report.finish("version_update_scheduler");
}

fn replay_script(index: usize, script: &Script, report: &mut Report) {
    let clock = ManualClock::new(0.0);
    let outcomes = Arc::new(Mutex::new(
        script.outcomes.iter().cloned().collect::<VecDeque<_>>(),
    ));
    let randoms = Arc::new(Mutex::new(
        script.randoms.iter().copied().collect::<VecDeque<_>>(),
    ));
    let used = Arc::new(Mutex::new(0usize));
    let results = Arc::new(Mutex::new(Vec::<Value>::new()));
    let trace = Arc::new(Mutex::new(Vec::<Value>::new()));
    let calls = Arc::new(Mutex::new(0usize));

    let check_outcomes = Arc::clone(&outcomes);
    let check_calls = Arc::clone(&calls);
    let check: Arc<CheckFn> = Arc::new(move |_: &CancelToken| {
        *check_calls.lock().unwrap() += 1;
        let Some(next) = check_outcomes.lock().unwrap().pop_front() else {
            return Err("no more outcomes".to_string());
        };
        if let Some(message) = next.get("throw") {
            return Err(message.as_str().unwrap().to_string());
        }
        Ok(serde_json::from_value(next["result"].clone()).unwrap())
    });
    let published = Arc::clone(&results);
    let on_result: Arc<ResultFn> = Arc::new(move |result: &UpdateCheckResult| {
        published.lock().unwrap().push(result_value(result));
        if index % 7 == 3 {
            panic!("listener blew up");
        }
    });
    let random_used = Arc::clone(&used);
    let random_values = Arc::clone(&randoms);
    let random: Arc<RandomFn> = Arc::new(move || {
        *random_used.lock().unwrap() += 1;
        random_values.lock().unwrap().pop_front().unwrap_or(0.0)
    });
    let traced = Arc::clone(&trace);
    let trace_fn: Arc<TraceFn> = Arc::new(move |event: &str, details: Object| {
        traced
            .lock()
            .unwrap()
            .push(json!({ "event": event, "details": Value::Object(details) }));
    });
    let scheduler = UpdateCheckScheduler::new(UpdateCheckSchedulerDeps {
        check,
        on_result,
        clock: Arc::new(clock.clone()),
        policy: Some(script.policy.into()),
        random: Some(random),
        trace: Some(trace_fn),
        executor: Some(inline_executor()),
    });

    for (step_index, step) in script.steps.iter().enumerate() {
        let what = |name: &str| format!("script {index} step {step_index} ({}) {name}", step.op);
        let mut returned = Value::Null;
        match step.op["op"].as_str().unwrap() {
            "start" => scheduler.start(),
            "checkNow" => returned = result_value(&scheduler.check_now().wait()),
            "dispose" => scheduler.dispose(),
            "advanceToTimer" => {
                let ms = scheduler.pending_timer().map_or(1000.0, |timer| timer.ms);
                advance(&clock, &scheduler, ms);
            }
            "advance" => advance(&clock, &scheduler, step.op["ms"].as_f64().unwrap()),
            other => panic!("unknown op {other}"),
        }
        report.check(|| what("returned"), text(&returned), text(&step.returned));
        report.check(|| what("now"), clock.now_ms(), step.now);
        report.check(
            || what("snapshot"),
            text(&snapshot_value(&scheduler.snapshot())),
            text(&step.snapshot),
        );
        report.check(
            || what("timers"),
            text(&timers_value(&scheduler)),
            text(&step.timers),
        );
        report.check(|| what("calls"), *calls.lock().unwrap(), step.calls);
        report.check(
            || what("results"),
            results.lock().unwrap().len(),
            step.results,
        );
        report.check(|| what("trace"), trace.lock().unwrap().len(), step.trace);
    }
    report.check(
        || format!("script {index} results"),
        text(&Value::Array(results.lock().unwrap().clone())),
        text(&Value::Array(script.results.clone())),
    );
    report.check(
        || format!("script {index} trace"),
        text(&Value::Array(trace.lock().unwrap().clone())),
        text(&Value::Array(script.trace.clone())),
    );
    report.check(
        || format!("script {index} randoms used"),
        *used.lock().unwrap(),
        script.randoms_used,
    );
}

// ─── Ports of updateScheduler.test.ts ─────────────────────────────────────────

fn available_with(latest: &str, current: &str) -> UpdateCheckResult {
    UpdateCheckResult {
        status: UpdateStatus::UpdateAvailable,
        current_version: current.into(),
        latest_version: Some(latest.into()),
        error_message: None,
        checked_at: 1.0,
        source: Some(UpdateSource::Npm),
    }
}

fn available() -> UpdateCheckResult {
    available_with("0.1.11", "0.1.9")
}

fn up_to_date() -> UpdateCheckResult {
    UpdateCheckResult {
        status: UpdateStatus::UpToDate,
        current_version: "0.1.9".into(),
        latest_version: Some("0.1.9".into()),
        error_message: None,
        checked_at: 1.0,
        source: Some(UpdateSource::Npm),
    }
}

fn failed(message: &str) -> UpdateCheckResult {
    UpdateCheckResult {
        status: UpdateStatus::Error,
        current_version: "0.1.9".into(),
        latest_version: None,
        error_message: Some(message.into()),
        checked_at: 1.0,
        source: Some(UpdateSource::Npm),
    }
}

type Outcome = Result<UpdateCheckResult, String>;

struct Harness {
    clock: ManualClock,
    scheduler: UpdateCheckScheduler,
    results: Arc<Mutex<Vec<UpdateCheckResult>>>,
    calls: Arc<Mutex<Vec<CancelToken>>>,
}

impl Harness {
    fn advance(&self, ms: f64) {
        advance(&self.clock, &self.scheduler, ms);
    }

    fn pending_ms(&self) -> Vec<f64> {
        self.scheduler
            .pending_timer()
            .map(|timer| timer.ms)
            .into_iter()
            .collect()
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn statuses(&self) -> Vec<UpdateStatus> {
        self.results
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.status)
            .collect()
    }
}

fn harness_with(
    check: Arc<CheckFn>,
    calls: Arc<Mutex<Vec<CancelToken>>>,
    executor: Option<Arc<ExecutorFn>>,
    on_result: Option<Arc<ResultFn>>,
) -> Harness {
    let clock = ManualClock::new(0.0);
    let results = Arc::new(Mutex::new(Vec::new()));
    let published = Arc::clone(&results);
    let scheduler = UpdateCheckScheduler::new(UpdateCheckSchedulerDeps {
        check,
        on_result: on_result.unwrap_or_else(|| {
            Arc::new(move |result: &UpdateCheckResult| {
                published.lock().unwrap().push(result.clone())
            })
        }),
        clock: Arc::new(clock.clone()),
        policy: None,
        random: Some(Arc::new(|| 0.0)),
        trace: Some(Arc::new(|_: &str, _: Object| {})),
        executor,
    });
    Harness {
        clock,
        scheduler,
        results,
        calls,
    }
}

/// Checks that answer at once from a queue, like the reference's `queuedCheck`.
fn queued(outcomes: Vec<Outcome>) -> Harness {
    queued_with(outcomes, None)
}

fn queued_with(outcomes: Vec<Outcome>, on_result: Option<Arc<ResultFn>>) -> Harness {
    let queue = Mutex::new(VecDeque::from(outcomes));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let check: Arc<CheckFn> = Arc::new(move |signal: &CancelToken| {
        seen.lock().unwrap().push(signal.clone());
        queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("unexpected extra check".into()))
    });
    harness_with(check, calls, Some(inline_executor()), on_result)
}

/// A check in flight until the test answers it, like the reference's `deferredCheck`.
struct Deferred {
    signal: CancelToken,
    answer: mpsc::Sender<UpdateCheckResult>,
}

fn deferred() -> (Harness, mpsc::Receiver<Deferred>) {
    let (sender, receiver) = mpsc::channel::<Deferred>();
    let sender = Mutex::new(sender);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let check: Arc<CheckFn> = Arc::new(move |signal: &CancelToken| {
        seen.lock().unwrap().push(signal.clone());
        let (answer, wait) = mpsc::channel();
        sender
            .lock()
            .unwrap()
            .send(Deferred {
                signal: signal.clone(),
                answer,
            })
            .unwrap();
        wait.recv()
            .map_err(|_| "the test dropped the check".to_string())
    });
    (harness_with(check, calls, None, None), receiver)
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("condition never held");
}

#[test]
fn compute_next_check_delay_uses_the_15_minute_interval_after_a_success() {
    assert_eq!(
        DEFAULT_UPDATE_CHECK_POLICY.success_interval_ms,
        15.0 * MINUTE
    );
    assert_eq!(
        compute_next_check_delay(&DEFAULT_UPDATE_CHECK_POLICY, 0.0, 0.0),
        15.0 * MINUTE
    );
}

#[test]
fn compute_next_check_delay_backs_off_exponentially_up_to_the_maximum_delay() {
    let delays: Vec<f64> = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 20.0]
        .iter()
        .map(|failures| compute_next_check_delay(&DEFAULT_UPDATE_CHECK_POLICY, *failures, 0.0))
        .collect();
    assert_eq!(
        delays,
        [
            30_000.0,
            60_000.0,
            120_000.0,
            240_000.0,
            480_000.0,
            15.0 * MINUTE,
            15.0 * MINUTE,
            15.0 * MINUTE
        ]
    );
}

#[test]
fn compute_next_check_delay_jitter_only_shortens_the_delay_never_exceeding_the_cap() {
    let policy = DEFAULT_UPDATE_CHECK_POLICY;
    for failures in [0.0, 1.0, 3.0, 10.0] {
        let base = compute_next_check_delay(&policy, failures, 0.0);
        let shortest = compute_next_check_delay(&policy, failures, 0.999_999);
        assert!(shortest <= base);
        assert!(shortest >= (base * (1.0 - policy.jitter_ratio)).floor());
    }
    assert!(compute_next_check_delay(&policy, 10.0, 0.5) <= policy.max_retry_delay_ms);
}

#[test]
fn is_verified_update_result_accepts_only_successful_checks() {
    assert!(is_verified_update_result(Some(&available())));
    assert!(is_verified_update_result(Some(&up_to_date())));
    assert!(!is_verified_update_result(Some(&failed("fetch failed"))));
    let unknown = UpdateCheckResult {
        status: UpdateStatus::Unknown,
        ..up_to_date()
    };
    assert!(!is_verified_update_result(Some(&unknown)));
    assert!(!is_verified_update_result(None));
}

#[test]
fn is_equivalent_update_result_ignores_timestamps_and_source_but_not_versions() {
    let later = UpdateCheckResult {
        checked_at: 99.0,
        source: Some(UpdateSource::Cache),
        ..available()
    };
    assert!(is_equivalent_update_result(
        Some(&available()),
        Some(&later)
    ));
    assert!(!is_equivalent_update_result(
        Some(&available_with("0.1.11", "0.1.9")),
        Some(&available_with("0.1.12", "0.1.9"))
    ));
    assert!(!is_equivalent_update_result(
        Some(&available()),
        Some(&up_to_date())
    ));
    assert!(!is_equivalent_update_result(None, Some(&available())));
}

#[test]
fn start_checks_immediately_and_re_arms_the_next_check_15_minutes_later() {
    let harness = queued(vec![Ok(up_to_date())]);
    harness.scheduler.start();
    assert_eq!(harness.calls(), 1);
    assert_eq!(harness.statuses(), [UpdateStatus::UpToDate]);
    assert_eq!(harness.pending_ms(), [15.0 * MINUTE]);
    assert_eq!(
        harness.scheduler.snapshot().next_check_at,
        Some(15.0 * MINUTE)
    );
    assert_eq!(harness.scheduler.next_check_at(), Some(15.0 * MINUTE));
    harness.scheduler.dispose();
}

#[test]
fn start_is_idempotent_and_never_creates_a_second_polling_loop() {
    let harness = queued(vec![Ok(up_to_date())]);
    harness.scheduler.start();
    harness.scheduler.start();
    harness.scheduler.start();
    assert_eq!(harness.calls(), 1);
    assert_eq!(harness.pending_ms().len(), 1);
    harness.scheduler.dispose();
}

#[test]
fn an_update_published_during_a_running_session_is_found_by_the_periodic_check() {
    let harness = queued(vec![
        Ok(up_to_date()),
        Ok(up_to_date()),
        Ok(available_with("0.1.10", "0.1.9")),
    ]);
    harness.scheduler.start();
    harness.advance(15.0 * MINUTE);
    harness.advance(15.0 * MINUTE);
    assert_eq!(harness.calls(), 3);
    assert_eq!(
        harness.statuses(),
        [
            UpdateStatus::UpToDate,
            UpdateStatus::UpToDate,
            UpdateStatus::UpdateAvailable
        ]
    );
    assert_eq!(
        harness
            .scheduler
            .snapshot()
            .last_verified
            .unwrap()
            .latest_version
            .as_deref(),
        Some("0.1.10")
    );
    harness.scheduler.dispose();
}

#[test]
fn a_timer_that_is_not_due_does_not_check() {
    let harness = queued(vec![Ok(up_to_date())]);
    harness.scheduler.start();
    harness.clock.set_now_ms(15.0 * MINUTE - 1.0);
    assert!(harness.scheduler.tick().is_none());
    assert_eq!(harness.calls(), 1);
    harness.scheduler.dispose();
}

#[test]
fn failed_checks_retry_with_bounded_exponential_backoff() {
    let harness = queued((0..8).map(|_| Ok(failed("fetch failed"))).collect());
    harness.scheduler.start();
    let mut delays = Vec::new();
    for _ in 0..7 {
        let timer = harness.scheduler.pending_timer().expect("a timer is armed");
        delays.push(timer.ms);
        harness.advance(timer.ms);
    }
    assert_eq!(
        delays,
        [
            30_000.0,
            60_000.0,
            120_000.0,
            240_000.0,
            480_000.0,
            15.0 * MINUTE,
            15.0 * MINUTE
        ]
    );
    assert_eq!(harness.scheduler.snapshot().consecutive_failures, 8);
    harness.scheduler.dispose();
}

#[test]
fn update_checking_recovers_after_the_registry_becomes_available_again() {
    let harness = queued(vec![
        Ok(failed("timeout")),
        Ok(failed("ENOTFOUND")),
        Ok(available()),
        Ok(failed("fetch failed")),
    ]);
    harness.scheduler.start();
    harness.advance(30_000.0);
    harness.advance(60_000.0);
    assert_eq!(
        harness.statuses().last(),
        Some(&UpdateStatus::UpdateAvailable)
    );
    let snapshot = harness.scheduler.snapshot();
    assert_eq!(snapshot.consecutive_failures, 0);
    assert_eq!(snapshot.last_failure, None);
    assert_eq!(harness.pending_ms(), [15.0 * MINUTE]);

    // A new failure after recovery starts the backoff from the beginning again.
    harness.advance(15.0 * MINUTE);
    assert_eq!(harness.pending_ms(), [30_000.0]);
    harness.scheduler.dispose();
}

#[test]
fn a_failure_after_a_detected_update_keeps_the_verified_update_in_the_snapshot() {
    let harness = queued(vec![Ok(available()), Ok(failed("ECONNRESET"))]);
    harness.scheduler.start();
    harness.advance(15.0 * MINUTE);
    let snapshot = harness.scheduler.snapshot();
    assert_eq!(
        snapshot.last_verified.unwrap().status,
        UpdateStatus::UpdateAvailable
    );
    assert_eq!(
        snapshot.last_failure.unwrap().error_message.as_deref(),
        Some("ECONNRESET")
    );
    assert_eq!(snapshot.consecutive_failures, 1);
    harness.scheduler.dispose();
}

#[test]
fn malformed_or_unknown_registry_results_are_failures_never_proof_of_being_current() {
    let unknown = UpdateCheckResult {
        status: UpdateStatus::Unknown,
        latest_version: Some("banana".into()),
        ..up_to_date()
    };
    let harness = queued(vec![Ok(unknown)]);
    harness.scheduler.start();
    let snapshot = harness.scheduler.snapshot();
    assert_eq!(snapshot.last_verified, None);
    assert_eq!(snapshot.last_failure.unwrap().status, UpdateStatus::Unknown);
    assert_eq!(snapshot.consecutive_failures, 1);
    assert_eq!(harness.pending_ms(), [30_000.0]);
    harness.scheduler.dispose();
}

#[test]
fn a_thrown_check_becomes_an_error_result_and_is_retried_instead_of_failing() {
    let harness = queued(vec![Err("socket hang up".into()), Ok(up_to_date())]);
    let result = harness.scheduler.check_now().wait();
    assert_eq!(result.status, UpdateStatus::Error);
    assert_eq!(result.error_message.as_deref(), Some("socket hang up"));
    assert_eq!(result.current_version, APP_VERSION);
    assert_eq!(harness.statuses(), [UpdateStatus::Error]);
    harness.scheduler.dispose();
}

#[test]
fn a_panicking_check_becomes_an_error_result() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let check: Arc<CheckFn> = Arc::new(|_: &CancelToken| panic!("socket hang up"));
    let harness = harness_with(check, calls, None, None);
    let result = harness.scheduler.check_now().wait();
    assert_eq!(result.status, UpdateStatus::Error);
    assert_eq!(result.error_message.as_deref(), Some("socket hang up"));
}

#[test]
fn concurrent_check_requests_share_a_single_in_flight_request() {
    let (harness, pending) = deferred();
    harness.scheduler.start();
    let first = harness.scheduler.check_now();
    let second = harness.scheduler.check_now();
    let check = pending.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(first.same_check(&second));
    assert!(pending.try_recv().is_err(), "only one check started");
    assert!(harness.scheduler.snapshot().checking);

    let result = available();
    check.answer.send(result.clone()).unwrap();
    assert_eq!(first.wait(), result);
    assert_eq!(second.wait(), result);
    assert_eq!(harness.results.lock().unwrap().len(), 1);
    assert!(!harness.scheduler.snapshot().checking);
    assert_eq!(harness.pending_ms().len(), 1);
    assert_eq!(harness.calls(), 1);
    harness.scheduler.dispose();
}

#[test]
fn a_manual_check_replaces_the_pending_timer_instead_of_adding_another() {
    let harness = queued(vec![Ok(up_to_date()), Ok(available())]);
    harness.scheduler.start();
    harness.advance(5.0 * MINUTE);
    harness.scheduler.check_now().wait();
    assert_eq!(harness.calls(), 2);
    let timer = harness.scheduler.pending_timer().unwrap();
    assert_eq!(timer.at, 5.0 * MINUTE + 15.0 * MINUTE);
    harness.scheduler.dispose();
}

#[test]
fn manual_checks_before_start_never_schedule_follow_up_polling() {
    let harness = queued(vec![Ok(available())]);
    let result = harness.scheduler.check_now().wait();
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(harness.results.lock().unwrap().len(), 1);
    assert!(harness.scheduler.pending_timer().is_none());
    harness.scheduler.dispose();
}

#[test]
fn dispose_clears_timers_aborts_the_in_flight_request_and_drops_late_results() {
    let (harness, pending) = deferred();
    harness.scheduler.start();
    let in_flight = pending.recv_timeout(Duration::from_secs(5)).unwrap();
    let joined = harness.scheduler.check_now();
    harness.scheduler.dispose();

    assert!(in_flight.signal.is_cancelled());
    in_flight.answer.send(available()).unwrap();
    assert_eq!(joined.wait().status, UpdateStatus::UpdateAvailable);
    wait_until(|| !harness.scheduler.snapshot().checking);

    assert_eq!(harness.results.lock().unwrap().len(), 0);
    assert!(harness.scheduler.pending_timer().is_none());
    assert!(harness.scheduler.snapshot().disposed);

    let after_dispose = harness.scheduler.check_now().wait();
    assert_eq!(after_dispose.status, UpdateStatus::Error);
    assert_eq!(
        after_dispose.error_message.as_deref(),
        Some("Update checking has stopped.")
    );
    assert_eq!(harness.calls(), 1);
    harness.scheduler.start();
    assert_eq!(harness.calls(), 1);
}

#[test]
fn dispose_cancels_a_scheduled_check() {
    let harness = queued(vec![Ok(up_to_date())]);
    harness.scheduler.start();
    assert_eq!(harness.pending_ms().len(), 1);
    harness.scheduler.dispose();
    assert!(harness.scheduler.pending_timer().is_none());
    harness.advance(60.0 * MINUTE);
    assert!(harness.scheduler.tick().is_none());
    assert_eq!(harness.calls(), 1);
}

#[test]
fn an_on_result_failure_does_not_stop_periodic_checking() {
    let on_result: Arc<ResultFn> = Arc::new(|_: &UpdateCheckResult| panic!("listener blew up"));
    let harness = queued_with(vec![Ok(up_to_date()), Ok(up_to_date())], Some(on_result));
    harness.scheduler.start();
    harness.advance(15.0 * MINUTE);
    assert_eq!(harness.calls(), 2);
    harness.scheduler.dispose();
}

#[test]
fn the_default_executor_runs_checks_off_the_calling_thread() {
    let caller = std::thread::current().id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let check: Arc<CheckFn> = Arc::new(move |_: &CancelToken| {
        assert_ne!(std::thread::current().id(), caller);
        Ok(up_to_date())
    });
    let harness = harness_with(check, calls, None, None);
    harness.scheduler.start();
    wait_until(|| harness.scheduler.snapshot().next_check_at.is_some());
    assert_eq!(harness.statuses(), [UpdateStatus::UpToDate]);
    harness.scheduler.dispose();
}
