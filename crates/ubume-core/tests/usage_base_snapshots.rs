//! Replays the passive usage reader goldens dumped from the reference by
//! `parity/core/usage_base_snapshots.ts`, and ports `passiveAdapters.test.ts`.

use std::collections::HashMap;

use indexmap::IndexMap;
use serde::Deserialize;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId};
use ubume_core::provider_runtime::context_metadata::ContextConfidence;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::providers::types::ProviderContextUsage;
use ubume_core::time::{Zone, parse_iso};
use ubume_core::usage::anthropic_api_usage::{
    AnthropicApiUsageAdapter, build_anthropic_api_usage_snapshot,
};
use ubume_core::usage::local_usage::{LocalUsageAdapter, build_local_usage_snapshot};
use ubume_core::usage::local_usage_tracker::{LocalUsageRecord, LocalUsageTracker};
use ubume_core::usage::mistral_vibe_usage::MistralVibeUsageAdapter;
use ubume_core::usage::observed_rate_limits::{
    ObservedRateLimitStore, ObservedRateLimitWindow, ObservedRateLimits,
    parse_anthropic_rate_limit_headers,
};
use ubume_core::usage::types::{
    LocalUsageFacts, ProviderUsageSnapshot, UsageBillingMode, UsageFreshness, UsageLimitState,
    UsageRequestContext, UsageStatus,
};
use ubume_core::usage::usage_service::UsageAdapter;
use ubume_core::{CancelToken, ManualClock, Millis};
use ubume_json::{Number, Value, json, to_value};
use ubume_testkit::{Report, load_golden};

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

fn snapshot_value(snapshot: &ProviderUsageSnapshot) -> Value {
    canon(to_value(snapshot).expect("a snapshot serializes"))
}

fn observed_value(observed: &ObservedRateLimits) -> Value {
    let windows: ubume_json::Object = observed
        .windows
        .iter()
        .map(|(kind, window)| {
            let mut fields = ubume_json::Object::new();
            if let Some(limit) = window.limit {
                fields.insert("limit".into(), json!(limit));
            }
            if let Some(remaining) = window.remaining {
                fields.insert("remaining".into(), json!(remaining));
            }
            if let Some(reset) = &window.reset {
                fields.insert("reset".into(), json!(reset));
            }
            (kind.clone(), Value::Object(fields))
        })
        .collect();
    canon(json!({ "observedAt": observed.observed_at, "windows": windows }))
}

fn record_value(record: &LocalUsageRecord) -> Value {
    let mut value = json!({
        "totalInputTokens": record.total_input_tokens,
        "totalOutputTokens": record.total_output_tokens,
        "requestCount": record.request_count,
    });
    if let Some(last) = record.last {
        value["last"] = json!({
            "inputTokens": last.input_tokens,
            "outputTokens": last.output_tokens,
            "contextTokens": last.context_tokens,
            "at": last.at,
        });
    }
    canon(value)
}

fn context(
    route: ProviderRoute,
    scope_key: &str,
    facts: Option<LocalUsageFacts>,
) -> UsageRequestContext {
    UsageRequestContext {
        route,
        provider_config: None,
        workspace_root: "/tmp".into(),
        scope_key: scope_key.into(),
        local_facts: facts,
        google_migration_required: None,
    }
}

fn route(
    provider_id: ProviderId,
    model_id: &str,
    backend_kind: ProviderBackendKind,
) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: model_id.into(),
        backend_kind,
        reasoning: None,
        local_backend: None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeaderCase {
    headers: HashMap<String, String>,
    observed_at: Millis,
    parsed: Option<Value>,
    recorded: bool,
    scope_key: String,
    free_form_resets: Vec<String>,
    snapshot: Value,
}

#[derive(Deserialize)]
struct Usage {
    scope: String,
    usage: ProviderContextUsage,
    at: Millis,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalCase {
    route: ProviderRoute,
    local_facts: Option<LocalUsageFacts>,
    usages: Vec<Usage>,
    record: Option<Value>,
    snapshot: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MistralCase {
    now: Millis,
    scope_key: String,
    snapshot: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    offset_minutes: i32,
    header_cases: Vec<HeaderCase>,
    local_cases: Vec<LocalCase>,
    mistral_cases: Vec<MistralCase>,
}

const API_SCOPE: &str = "anthropic|anthropic-api-key||";

#[test]
fn passive_usage_readers_match_the_reference() {
    let golden: Golden = load_golden("core", "usage_base_snapshots.json");
    let zone = Zone::fixed_minutes(golden.offset_minutes);
    let mut report = Report::default();

    let mut free_form = 0;
    for (index, case) in golden.header_cases.iter().enumerate() {
        let headers = &case.headers;
        let parsed =
            parse_anthropic_rate_limit_headers(|name| headers.get(name).cloned(), case.observed_at);
        report.check(
            || format!("header case {index}: parsed {:?}", case.headers),
            parsed.as_ref().map(observed_value),
            case.parsed.clone().map(canon),
        );
        let store = ObservedRateLimitStore::new();
        if case.recorded {
            store.record(API_SCOPE, parsed);
        }
        let observed = store.get(&case.scope_key);
        let context = context(
            route(
                ProviderId::Anthropic,
                "m",
                ProviderBackendKind::AnthropicApiKey,
            ),
            &case.scope_key,
            None,
        );
        let got = build_anthropic_api_usage_snapshot(&context, observed.as_ref(), zone);
        let mut want = canon(case.snapshot.clone());
        // Reset text read by the engine's free-form date parser is no date here
        // (DIVERGENCES.md #9): those limits have no reset time.
        if observed.is_some() {
            for kind in &case.free_form_resets {
                let id = format!("anthropic-api.{kind}");
                let limit = got.limits.iter().find(|limit| limit.id == id);
                if let Some(limit) = limit {
                    free_form += 1;
                    report.check(
                        || format!("header case {index}: free-form reset of {kind} is not read"),
                        limit.resets_at,
                        None,
                    );
                }
                if let Some(limits) = want["limits"].as_array_mut() {
                    for limit in limits.iter_mut().filter(|limit| limit["id"] == json!(id)) {
                        if let Some(fields) = limit.as_object_mut() {
                            fields.shift_remove("resetsAt");
                        }
                    }
                }
            }
        }
        report.check(
            || format!("header case {index}: snapshot for {:?}", case.headers),
            snapshot_value(&got),
            want,
        );
    }

    for (index, case) in golden.local_cases.iter().enumerate() {
        let tracker = LocalUsageTracker::new();
        for usage in &case.usages {
            tracker.record_context_usage(&usage.scope, &usage.usage, usage.at);
        }
        let record = tracker.get("local|lm");
        report.check(
            || format!("local case {index}: record"),
            record.as_ref().map(record_value),
            case.record.clone().map(canon),
        );
        let context = context(case.route.clone(), "local|lm", case.local_facts.clone());
        report.check(
            || {
                format!(
                    "local case {index}: snapshot of {:?} {:?}",
                    case.route, case.local_facts
                )
            },
            snapshot_value(&build_local_usage_snapshot(&context, record.as_ref())),
            canon(case.snapshot.clone()),
        );
    }

    for case in &golden.mistral_cases {
        let clock = ManualClock::new(case.now);
        let context = context(
            route(
                ProviderId::Mistral,
                "devstral",
                ProviderBackendKind::MistralVibeCliAuth,
            ),
            &case.scope_key,
            None,
        );
        let snapshot = MistralVibeUsageAdapter
            .fetch(&context, &CancelToken::new(), &clock)
            .expect("the Vibe adapter always answers");
        report.check(
            || format!("mistral snapshot at {}", case.now),
            snapshot_value(&snapshot),
            canon(case.snapshot.clone()),
        );
    }

    assert!(free_form > 10, "the corpus holds free-form reset text");
    report.finish("passive usage readers");
}

// ── passiveAdapters.test.ts ──────────────────────────────────────────────────────────────────

fn now() -> Millis {
    parse_iso("2026-10-09T12:00:00Z", Zone::UTC).unwrap()
}

fn api_context() -> UsageRequestContext {
    context(
        route(
            ProviderId::Anthropic,
            "m",
            ProviderBackendKind::AnthropicApiKey,
        ),
        "scope",
        None,
    )
}

#[test]
fn anthropic_rate_limit_headers_parse_only_well_formed_counts() {
    let headers: HashMap<&str, &str> = [
        ("anthropic-ratelimit-requests-limit", "50"),
        ("anthropic-ratelimit-requests-remaining", "49"),
        ("anthropic-ratelimit-requests-reset", "2026-10-09T12:01:00Z"),
        ("anthropic-ratelimit-tokens-limit", "abc"),
        ("anthropic-ratelimit-tokens-remaining", ""),
        ("x-api-key", "sk-ant-never-read"),
    ]
    .into_iter()
    .collect();
    let parsed =
        parse_anthropic_rate_limit_headers(|name| headers.get(name).map(|v| v.to_string()), now());
    let mut windows = IndexMap::new();
    windows.insert(
        "requests".to_string(),
        ObservedRateLimitWindow {
            limit: Some(50.0),
            remaining: Some(49.0),
            reset: Some("2026-10-09T12:01:00Z".into()),
        },
    );
    assert_eq!(
        parsed,
        Some(ObservedRateLimits {
            observed_at: now(),
            windows
        })
    );
    assert_eq!(parse_anthropic_rate_limit_headers(|_| None, now()), None);
}

#[test]
fn api_key_usage_without_an_observation_explains_that_keys_cannot_query_usage() {
    let adapter = AnthropicApiUsageAdapter::new(ObservedRateLimitStore::new());
    assert!(adapter.passive());
    let snapshot = adapter
        .fetch(
            &api_context(),
            &CancelToken::new(),
            &ManualClock::new(now()),
        )
        .unwrap();
    assert_eq!(snapshot.status, UsageStatus::Unsupported);
    assert_eq!(snapshot.billing_mode, UsageBillingMode::Api);
    assert_eq!(snapshot.freshness, UsageFreshness::Observed);
    assert!(snapshot.limits.is_empty());
}

#[test]
fn observed_api_rate_limits_are_reported_as_observed_with_verified_denominators() {
    let store = ObservedRateLimitStore::new();
    let mut windows = IndexMap::new();
    windows.insert(
        "requests".to_string(),
        ObservedRateLimitWindow {
            limit: Some(50.0),
            remaining: Some(0.0),
            reset: Some("2026-10-09T12:00:30Z".into()),
        },
    );
    windows.insert(
        "output-tokens".to_string(),
        ObservedRateLimitWindow {
            limit: None,
            remaining: Some(900.0),
            reset: None,
        },
    );
    store.record(
        "scope",
        Some(ObservedRateLimits {
            observed_at: now() - 60_000.0,
            windows,
        }),
    );
    let adapter = AnthropicApiUsageAdapter {
        observed: store.clone(),
        zone: Zone::UTC,
    };
    let snapshot = adapter
        .fetch(
            &api_context(),
            &CancelToken::new(),
            &ManualClock::new(now()),
        )
        .unwrap();
    assert_eq!(snapshot.status, UsageStatus::Partial);
    assert_eq!(snapshot.retrieved_at, Some(now() - 60_000.0));
    assert!(
        snapshot
            .message
            .as_deref()
            .unwrap_or("")
            .contains("not a live query")
    );
    let requests = &snapshot.limits[0];
    let output = &snapshot.limits[1];
    assert_eq!(requests.used_percent, Some(100.0));
    assert_eq!(requests.state, Some(UsageLimitState::Exhausted));
    assert_eq!(requests.used, Some(50.0));
    // No limit header means no denominator, so no percentage.
    assert_eq!(output.remaining, Some(900.0));
    assert_eq!(output.used_percent, None);
    assert_eq!(store.get("other-scope"), None);
}

fn local_facts() -> LocalUsageFacts {
    LocalUsageFacts {
        model_id: "qwen".into(),
        local_backend: Some(LocalBackendId::LmStudio),
        is_local_inference: true,
        context_window: Some(32768),
        context_confidence: Some(ContextConfidence::Verified),
    }
}

fn local_context(facts: LocalUsageFacts) -> UsageRequestContext {
    let mut route = route(
        ProviderId::Local,
        "qwen",
        ProviderBackendKind::LocalOpenaiCompatible,
    );
    route.local_backend = Some(LocalBackendId::LmStudio);
    context(route, "local|lm", Some(facts))
}

fn usage(input: u64, output: u64, context: u64, window: Option<u64>) -> ProviderContextUsage {
    ProviderContextUsage {
        input_tokens: input,
        output_tokens: output,
        context_tokens: context,
        context_window: window,
        exact: true,
        compacted: None,
    }
}

fn fact_value<'a>(snapshot: &'a ProviderUsageSnapshot, id: &str) -> Option<&'a str> {
    snapshot
        .facts
        .iter()
        .find(|fact| fact.id == id)
        .map(|fact| fact.value.as_str())
}

#[test]
fn local_inference_marks_account_quota_na_and_shows_verified_context_usage() {
    let tracker = LocalUsageTracker::new();
    tracker.record_context_usage("local|lm", &usage(8000, 192, 8192, Some(32768)), now());
    tracker.record_context_usage(
        "local|lm",
        &usage(8192, 192, 8384, Some(32768)),
        now() + 1000.0,
    );
    // Compaction re-emits the last usage and must not be counted twice.
    let mut compacted = usage(8192, 192, 8384, Some(32768));
    compacted.compacted = Some(true);
    tracker.record_context_usage("local|lm", &compacted, now() + 2000.0);
    let adapter = LocalUsageAdapter::new(tracker);
    assert!(adapter.passive());
    let snapshot = adapter
        .fetch(
            &local_context(local_facts()),
            &CancelToken::new(),
            &ManualClock::new(now()),
        )
        .unwrap();
    assert_eq!(snapshot.billing_mode, UsageBillingMode::Local);
    assert_eq!(snapshot.status, UsageStatus::Available);
    assert_eq!(snapshot.freshness, UsageFreshness::Observed);
    assert_eq!(
        fact_value(&snapshot, "local.quota"),
        Some("N/A — local inference")
    );
    let context = &snapshot.limits[0];
    assert_eq!(context.used, Some(8384.0));
    assert_eq!(context.total, Some(32768.0));
    assert!((context.used_percent.unwrap_or(0.0) - 8384.0 / 32768.0 * 100.0).abs() < 1e-9);
    assert_eq!(
        fact_value(&snapshot, "local.totals"),
        Some("16,192 in · 384 out · 2 requests")
    );
}

#[test]
fn an_estimated_context_window_is_shown_without_a_percentage() {
    let tracker = LocalUsageTracker::new();
    tracker.record_context_usage("local|lm", &usage(100, 10, 110, None), now());
    let mut facts = local_facts();
    facts.context_confidence = Some(ContextConfidence::Estimated);
    let snapshot =
        build_local_usage_snapshot(&local_context(facts), tracker.get("local|lm").as_ref());
    assert_eq!(snapshot.limits[0].used_percent, None);
    assert_eq!(snapshot.limits[0].total, None);
    assert!(
        snapshot.limits[0]
            .note
            .as_deref()
            .unwrap_or("")
            .contains("estimate")
    );
}

#[test]
fn a_remote_openai_compatible_endpoint_is_never_treated_as_unlimited() {
    let mut facts = local_facts();
    facts.is_local_inference = false;
    let snapshot = build_local_usage_snapshot(&local_context(facts), None);
    assert_eq!(snapshot.billing_mode, UsageBillingMode::Unknown);
    assert_eq!(snapshot.status, UsageStatus::Partial);
    assert!(
        fact_value(&snapshot, "local.quota")
            .unwrap_or("")
            .starts_with("Unavailable")
    );
    assert!(!ubume_json::to_string(&snapshot).unwrap().contains("N/A"));
}

#[test]
fn local_usage_is_scoped_another_backends_tokens_never_appear() {
    let tracker = LocalUsageTracker::new();
    tracker.record_context_usage("local|unsloth", &usage(5, 5, 10, None), now());
    let snapshot = LocalUsageAdapter::new(tracker)
        .fetch(
            &local_context(local_facts()),
            &CancelToken::new(),
            &ManualClock::new(now()),
        )
        .unwrap();
    assert!(snapshot.limits.is_empty());
    assert_eq!(snapshot.retrieved_at, None);
}

#[test]
fn mistral_vibe_reports_the_missing_interface_without_claiming_unlimited_usage() {
    let context = context(
        route(
            ProviderId::Mistral,
            "devstral",
            ProviderBackendKind::MistralVibeCliAuth,
        ),
        "scope",
        None,
    );
    assert!(MistralVibeUsageAdapter.passive());
    let snapshot = MistralVibeUsageAdapter
        .fetch(&context, &CancelToken::new(), &ManualClock::new(now()))
        .unwrap();
    assert_eq!(snapshot.status, UsageStatus::Unsupported);
    assert!(snapshot.limits.is_empty());
    assert!(
        !ubume_json::to_string(&snapshot)
            .unwrap()
            .to_lowercase()
            .contains("unlimited")
    );
    let facts: Vec<(&str, &str)> = snapshot
        .facts
        .iter()
        .map(|fact| (fact.label.as_str(), fact.value.as_str()))
        .collect();
    assert_eq!(
        facts,
        [
            ("Vibe subscription budget", "Unavailable"),
            ("API rate limits", "Unavailable")
        ]
    );
}
