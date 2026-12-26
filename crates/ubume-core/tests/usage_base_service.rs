//! The usage service: replays the request scripts dumped from the reference by
//! `parity/core/usage_base_service.ts`, and ports `usageService.test.ts` with a manual clock
//! and fake adapters, threads standing in for concurrent promises.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::usage::types::{
    ProviderUsageSnapshot, UsageBillingMode, UsageFreshness, UsageLimit, UsageRequestContext,
    UsageStatus, UsageUnit,
};
use ubume_core::usage::usage_service::{
    DEFAULT_USAGE_COOLDOWN_MS, UsageAdapter, UsageOrigin, UsageService, UsageViewState,
    resolve_usage_cooldown_ms,
};
use ubume_core::{CancelToken, Clock, Env, ManualClock, Millis, Platform};
use ubume_json::{Number, Value, to_value};
use ubume_testkit::{Report, load_golden};

// ── Fakes ────────────────────────────────────────────────────────────────────────────────────

/// The ends a held fetch reports its start on and waits for its release on.
type Gate = (Mutex<Sender<()>>, Mutex<Receiver<()>>);

/// An adapter that answers from a script, and optionally holds each answer until released.
struct Scripted {
    id: String,
    passive: bool,
    results: Mutex<Vec<Result<ProviderUsageSnapshot, String>>>,
    calls: AtomicUsize,
    /// When set, each fetch reports that it started and waits for a release.
    gate: Option<Gate>,
}

impl Scripted {
    fn new(results: Vec<Result<ProviderUsageSnapshot, String>>) -> Scripted {
        Scripted {
            id: "scripted".into(),
            passive: false,
            results: Mutex::new(results.into_iter().rev().collect()),
            calls: AtomicUsize::new(0),
            gate: None,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl UsageAdapter for Scripted {
    fn id(&self) -> &str {
        &self.id
    }

    fn passive(&self) -> bool {
        self.passive
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        _cancel: &CancelToken,
        _clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self
            .results
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Ok(snapshot(&context.scope_key)));
        if let Some((started, release)) = &self.gate {
            started.lock().unwrap().send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
        }
        next
    }
}

/// A gated adapter plus the ends that observe and release it.
fn gated(
    results: Vec<Result<ProviderUsageSnapshot, String>>,
) -> (Arc<Scripted>, Receiver<()>, Sender<()>) {
    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel();
    let mut adapter = Scripted::new(results);
    adapter.gate = Some((Mutex::new(started_tx), Mutex::new(release_rx)));
    (Arc::new(adapter), started_rx, release_tx)
}

fn snapshot(scope_key: &str) -> ProviderUsageSnapshot {
    ProviderUsageSnapshot {
        provider_id: "openai".into(),
        provider_label: "OpenAI / Codex".into(),
        scope_key: scope_key.into(),
        account: None,
        billing_mode: UsageBillingMode::Subscription,
        status: UsageStatus::Available,
        retrieved_at: Some(0.0),
        freshness: UsageFreshness::Live,
        source: "test".into(),
        limits: vec![UsageLimit {
            id: "a".into(),
            label: "5-hour limit".into(),
            group: None,
            window_minutes: None,
            unit: UsageUnit::Percent,
            used: None,
            remaining: None,
            total: None,
            used_percent: Some(40.0),
            remaining_percent: Some(60.0),
            resets_at: None,
            state: None,
            note: None,
        }],
        facts: Vec::new(),
        message: None,
        description: None,
        links: None,
    }
}

fn route(provider_id: ProviderId) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: "m".into(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    }
}

fn context(scope_key: &str) -> UsageRequestContext {
    UsageRequestContext {
        route: route(ProviderId::Openai),
        provider_config: None,
        workspace_root: "/tmp".into(),
        scope_key: scope_key.into(),
        local_facts: None,
        google_migration_required: None,
    }
}

fn service(clock: &ManualClock, cooldown_ms: Millis) -> UsageService {
    UsageService::new(Arc::new(clock.clone()), cooldown_ms)
}

// ── Golden replay ────────────────────────────────────────────────────────────────────────────

/// `value` with every number as a double, so integers and doubles compare by value.
fn canon(value: Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.into_iter().map(canon).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, canon(value)))
                .collect(),
        ),
        other => other,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoldenView {
    scope_key: String,
    snapshot: Value,
    origin: Option<UsageOrigin>,
    in_flight: bool,
    last_error: Option<String>,
    next_refresh_at: Value,
}

fn view_value(view: &UsageViewState) -> Value {
    let next = if view.next_refresh_at.is_finite() {
        Value::Number(Number::from_f64(view.next_refresh_at).unwrap())
    } else {
        Value::String(
            if view.next_refresh_at > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            }
            .into(),
        )
    };
    canon(ubume_json::json!({
        "scopeKey": view.scope_key,
        "snapshot": view.snapshot.as_ref().map(|snapshot| to_value(snapshot).unwrap()),
        "origin": view.origin.map(|origin| origin.id()),
        "inFlight": view.in_flight,
        "lastError": view.last_error,
        "nextRefreshAt": next,
    }))
}

fn golden_view_value(view: &GoldenView) -> Value {
    canon(ubume_json::json!({
        "scopeKey": view.scope_key,
        "snapshot": view.snapshot,
        "origin": view.origin.map(|origin| origin.id()),
        "inFlight": view.in_flight,
        "lastError": view.last_error,
        "nextRefreshAt": view.next_refresh_at,
    }))
}

#[derive(Deserialize)]
struct GoldenResult {
    snapshot: Option<ProviderUsageSnapshot>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    Advance {
        by: f64,
    },
    #[serde(rename_all = "camelCase")]
    Peek {
        scope_key: String,
        view: GoldenView,
    },
    Reset,
    #[serde(rename_all = "camelCase")]
    Request {
        scope_key: String,
        provider_id: ProviderId,
        adapter_id: String,
        passive: bool,
        result: Box<GoldenResult>,
        calls: usize,
        view: GoldenView,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    cooldown_ms: Millis,
    start_now: Millis,
    ops: Vec<Op>,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

#[test]
fn usage_service_scripts_match_the_reference() {
    let golden: Golden = load_golden("core", "usage_base_service.json");
    let mut report = Report::default();
    for (number, scenario) in golden.scenarios.iter().enumerate() {
        let clock = ManualClock::new(scenario.start_now);
        let service = service(&clock, scenario.cooldown_ms);
        for (step, op) in scenario.ops.iter().enumerate() {
            match op {
                Op::Advance { by } => clock.advance(Duration::from_millis(*by as u64)),
                Op::Reset => service.reset(),
                Op::Peek { scope_key, view } => report.check(
                    || format!("scenario {number} step {step}: peek {scope_key:?}"),
                    view_value(&service.peek(scope_key)),
                    golden_view_value(view),
                ),
                Op::Request {
                    scope_key,
                    provider_id,
                    adapter_id,
                    passive,
                    result,
                    calls,
                    view,
                } => {
                    let answer = match (&result.snapshot, &result.error) {
                        (Some(snapshot), _) => Ok(snapshot.clone()),
                        (None, Some(error)) => Err(error.clone()),
                        (None, None) => panic!("a scripted answer"),
                    };
                    let mut adapter = Scripted::new(vec![answer]);
                    adapter.id = adapter_id.clone();
                    adapter.passive = *passive;
                    let mut context = context(scope_key);
                    context.route = route(*provider_id);
                    let got = service.request(&adapter, &context, None);
                    report.check(
                        || format!("scenario {number} step {step}: provider asked"),
                        adapter.calls(),
                        *calls,
                    );
                    report.check(
                        || format!("scenario {number} step {step}: request {scope_key:?}"),
                        view_value(&got),
                        golden_view_value(view),
                    );
                }
            }
        }
    }
    report.finish("usage service scripts");
}

// ── usageService.test.ts ─────────────────────────────────────────────────────────────────────

#[test]
fn cooldown_defaults_to_30_seconds_and_honours_a_bounded_environment_override() {
    let env = |value: Option<&str>| {
        let mut env = Env::new(Platform::Linux);
        if let Some(value) = value {
            env.set("UBUME_USAGE_COOLDOWN_SECONDS", value);
        }
        resolve_usage_cooldown_ms(&env)
    };
    assert_eq!(env(None), DEFAULT_USAGE_COOLDOWN_MS);
    assert_eq!(env(Some("5")), 5000.0);
    assert_eq!(env(Some("0")), 0.0);
    assert_eq!(env(Some("9999")), 600_000.0);
    assert_eq!(env(Some("-3")), DEFAULT_USAGE_COOLDOWN_MS);
    assert_eq!(env(Some("abc")), DEFAULT_USAGE_COOLDOWN_MS);
    let mut process_like = Env::new(Platform::Linux);
    process_like.set("UBUME_USAGE_COOLDOWN_SECONDS", "5");
    let service = UsageService::from_env(Arc::new(ManualClock::new(0.0)), &process_like);
    assert_eq!(service.cooldown_ms(), 5000.0);
}

#[test]
fn a_fresh_request_is_live_a_repeat_within_the_cooldown_is_cached_and_not_refetched() {
    let clock = ManualClock::new(1_000.0);
    let service = service(&clock, 30_000.0);
    let adapter = Scripted::new(Vec::new());
    let first = service.request(&adapter, &context("codex"), None);
    assert_eq!(first.origin, Some(UsageOrigin::Live));
    assert_eq!(adapter.calls(), 1);

    clock.advance(Duration::from_millis(10_000));
    let second = service.request(&adapter, &context("codex"), None);
    assert_eq!(second.origin, Some(UsageOrigin::Cached));
    assert_eq!(adapter.calls(), 1);
    assert_eq!(second.next_refresh_at, 31_000.0);

    clock.advance(Duration::from_millis(21_000));
    let third = service.request(&adapter, &context("codex"), None);
    assert_eq!(third.origin, Some(UsageOrigin::Live));
    assert_eq!(adapter.calls(), 2);
}

#[test]
fn concurrent_refreshes_share_one_in_flight_provider_request() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let (adapter, started, release) = gated(Vec::new());
    let a = service.start(adapter.clone(), context("codex"), None);
    assert!(a.fetches());
    let worker = thread::spawn(move || a.wait());
    started.recv().unwrap();
    let b = service.start(adapter.clone(), context("codex"), None);
    assert!(!b.fetches() && b.ready().is_none(), "b joins a's request");
    let joiner = thread::spawn(move || b.wait());
    assert!(service.peek("codex").in_flight);
    release.send(()).unwrap();
    let view_a = worker.join().unwrap();
    let view_b = joiner.join().unwrap();
    assert_eq!(adapter.calls(), 1);
    assert_eq!(view_a, view_b);
    assert!(!service.peek("codex").in_flight);
}

#[test]
fn concurrent_blocking_callers_on_threads_trigger_one_fetch() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let (adapter, started, release) = gated(Vec::new());
    let first = {
        let (service, adapter) = (service.clone(), adapter.clone());
        thread::spawn(move || service.request(adapter.as_ref(), &context("codex"), None))
    };
    started.recv().unwrap();
    let others: Vec<_> = (0..4)
        .map(|_| {
            let pending = service.start(adapter.clone(), context("codex"), None);
            assert!(!pending.fetches());
            thread::spawn(move || pending.wait())
        })
        .collect();
    release.send(()).unwrap();
    let first = first.join().unwrap();
    for other in others {
        assert_eq!(other.join().unwrap(), first);
    }
    assert_eq!(adapter.calls(), 1);
}

#[test]
fn a_failed_refresh_keeps_the_last_good_snapshot_and_labels_it_stale() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let good = snapshot("codex");
    let mut failed = snapshot("codex");
    failed.status = UsageStatus::TemporarilyUnavailable;
    failed.limits.clear();
    failed.message = Some("HTTP 429 rate limited".into());
    let adapter = Scripted::new(vec![Ok(good.clone()), Ok(failed)]);
    service.request(&adapter, &context("codex"), None);
    clock.set_now_ms(5_000.0);
    let view = service.request(&adapter, &context("codex"), None);
    assert_eq!(view.origin, Some(UsageOrigin::Stale));
    assert_eq!(view.snapshot, Some(good));
    assert_eq!(view.last_error.as_deref(), Some("HTTP 429 rate limited"));
}

#[test]
fn a_failure_with_no_earlier_data_is_shown_as_the_failure_itself() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let adapter = Scripted::new(vec![Err("spawn ENOENT".into())]);
    let view = service.request(&adapter, &context("codex"), None);
    assert_eq!(view.origin, Some(UsageOrigin::Live));
    let snapshot = view.snapshot.unwrap();
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert_eq!(snapshot.message.as_deref(), Some("spawn ENOENT"));
    assert!(snapshot.limits.is_empty());
    assert_eq!(snapshot.source, "scripted");
    assert_eq!(snapshot.provider_id, "openai");
}

#[test]
fn unsupported_and_authentication_results_replace_earlier_data_instead_of_going_stale() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let mut signed_out = snapshot("claude");
    signed_out.status = UsageStatus::AuthenticationRequired;
    signed_out.limits.clear();
    signed_out.message = Some("Signed out".into());
    let adapter = Scripted::new(vec![Ok(snapshot("claude")), Ok(signed_out)]);
    service.request(&adapter, &context("claude"), None);
    let view = service.request(&adapter, &context("claude"), None);
    assert_eq!(view.origin, Some(UsageOrigin::Live));
    assert_eq!(
        view.snapshot.map(|snapshot| snapshot.status),
        Some(UsageStatus::AuthenticationRequired)
    );
}

#[test]
fn scopes_never_share_cached_snapshots() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 60_000.0);
    let adapter = Scripted::new(Vec::new());
    service.request(&adapter, &context("codex"), None);
    assert_eq!(service.peek("claude").snapshot, None);
    assert_eq!(service.peek("claude").origin, None);
    let claude = service.request(&adapter, &context("claude"), None);
    assert_eq!(
        claude
            .snapshot
            .map(|snapshot| snapshot.scope_key)
            .as_deref(),
        Some("claude")
    );
    assert_eq!(adapter.calls(), 2);
}

#[test]
fn passive_adapters_bypass_the_cooldown_because_they_make_no_provider_request() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 60_000.0);
    let mut adapter = Scripted::new(Vec::new());
    adapter.passive = true;
    service.request(&adapter, &context("local"), None);
    let again = service.request(&adapter, &context("local"), None);
    assert_eq!(again.origin, Some(UsageOrigin::Live));
    assert_eq!(adapter.calls(), 2);
}

#[test]
fn peek_reports_cached_data_without_contacting_the_provider() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let adapter = Scripted::new(Vec::new());
    assert_eq!(service.peek("codex").snapshot, None);
    service.request(&adapter, &context("codex"), None);
    assert_eq!(service.peek("codex").origin, Some(UsageOrigin::Cached));
    assert_eq!(adapter.calls(), 1);
}

// ── Thread-specific rules ────────────────────────────────────────────────────────────────────

#[test]
fn a_request_started_before_a_reset_is_not_kept() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 30_000.0);
    let (adapter, started, release) = gated(Vec::new());
    let pending = service.start(adapter.clone(), context("codex"), None);
    let worker = thread::spawn(move || pending.wait());
    started.recv().unwrap();
    service.reset();
    release.send(()).unwrap();
    let view = worker.join().unwrap();
    assert_eq!(view.snapshot, None);
    assert_eq!(view.origin, None);
    assert!(!view.in_flight);
    assert_eq!(view.next_refresh_at, f64::NEG_INFINITY);
    assert_eq!(service.peek("codex").snapshot, None);
}

#[test]
fn the_cancel_token_of_the_starting_caller_reaches_the_adapter() {
    struct SeesCancel(AtomicUsize);
    impl UsageAdapter for SeesCancel {
        fn id(&self) -> &str {
            "sees-cancel"
        }
        fn fetch(
            &self,
            context: &UsageRequestContext,
            cancel: &CancelToken,
            clock: &dyn Clock,
        ) -> Result<ProviderUsageSnapshot, String> {
            if cancel.is_cancelled() {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            let mut snapshot = snapshot(&context.scope_key);
            snapshot.retrieved_at = Some(clock.now_ms());
            Ok(snapshot)
        }
    }
    let clock = ManualClock::new(42.0);
    let service = service(&clock, 0.0);
    let adapter = SeesCancel(AtomicUsize::new(0));
    let cancel = CancelToken::new();
    cancel.cancel();
    let view = service.request(&adapter, &context("codex"), Some(&cancel));
    assert_eq!(adapter.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        view.snapshot.and_then(|snapshot| snapshot.retrieved_at),
        Some(42.0)
    );
}

#[test]
fn an_abandoned_or_panicking_request_leaves_no_waiter_hanging() {
    let clock = ManualClock::new(0.0);
    let service = service(&clock, 0.0);
    let pending = service.start(Arc::new(Scripted::new(Vec::new())), context("codex"), None);
    assert!(service.peek("codex").in_flight);
    drop(pending);
    let view = service.peek("codex");
    assert!(!view.in_flight);
    assert_eq!(view.last_error.as_deref(), Some("Usage check failed."));

    struct Panics;
    impl UsageAdapter for Panics {
        fn id(&self) -> &str {
            "panics"
        }
        fn fetch(
            &self,
            _context: &UsageRequestContext,
            _cancel: &CancelToken,
            _clock: &dyn Clock,
        ) -> Result<ProviderUsageSnapshot, String> {
            panic!("adapter bug")
        }
    }
    let crashed = {
        let service = service.clone();
        thread::spawn(move || service.request(&Panics, &context("claude"), None))
    };
    assert!(crashed.join().is_err());
    let view = service.peek("claude");
    assert!(!view.in_flight);
    assert_eq!(
        view.snapshot.map(|snapshot| snapshot.status),
        Some(UsageStatus::TemporarilyUnavailable)
    );
}
