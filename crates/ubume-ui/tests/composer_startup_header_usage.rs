//! Replays `golden/ui/composer_startup_header_usage.json`, dumped by
//! `parity/ui/composer_startup_header_usage.ts`: the start-up header's usage label over
//! generated token counts, model specs and usage views.

use serde::Deserialize;
use serde_json::Value;
use ubume_core::provider_runtime::context_metadata::ModelSpec;
use ubume_core::usage::types::ProviderUsageSnapshot;
use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::startup_header_usage::startup_header_usage;

/// A number as the script wrote it: JSON, or the JavaScript spelling of one JSON cannot hold.
fn number(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => match text.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            "-0" => -0.0,
            other => panic!("not a number: {other}"),
        },
        other => panic!("not a number: {other}"),
    }
}

/// The snapshot, with the percentages read as JavaScript numbers.
fn snapshot(value: &Value) -> ProviderUsageSnapshot {
    let mut plain = value.clone();
    let mut percents = Vec::new();
    if let Some(limits) = plain.get_mut("limits").and_then(Value::as_array_mut) {
        for limit in limits {
            let Some(fields) = limit.as_object_mut() else {
                panic!("limit is not an object");
            };
            let used = fields.remove("usedPercent").map(|value| number(&value));
            let remaining = fields
                .remove("remainingPercent")
                .map(|value| number(&value));
            percents.push((used, remaining));
        }
    }
    let mut snapshot: ProviderUsageSnapshot =
        serde_json::from_value(plain).unwrap_or_else(|error| panic!("snapshot: {error}"));
    for (limit, (used, remaining)) in snapshot.limits.iter_mut().zip(percents) {
        limit.used_percent = used;
        limit.remaining_percent = remaining;
    }
    snapshot
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageJson {
    scope_key: String,
    snapshot: Option<Value>,
    origin: Option<String>,
    in_flight: bool,
    next_refresh_at: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    tokens: Value,
    spec: ModelSpec,
    usage: UsageJson,
    scope_key: String,
    provider_id: String,
    out: String,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn startup_header_usage_matches_reference() {
    let golden: Golden = load_golden("ui", "composer_startup_header_usage.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let usage = UsageViewState {
            scope_key: case.usage.scope_key.clone(),
            snapshot: case.usage.snapshot.as_ref().map(snapshot),
            origin: case
                .usage
                .origin
                .as_deref()
                .map(|origin| UsageOrigin::from_id(origin).expect("usage origin")),
            in_flight: case.usage.in_flight,
            last_error: None,
            next_refresh_at: case.usage.next_refresh_at,
        };
        let tokens = number(&case.tokens);
        report.check(
            || {
                format!(
                    "startupHeaderUsage({tokens}, {:?}, {usage:?}, {:?}, {:?})",
                    case.spec, case.scope_key, case.provider_id
                )
            },
            startup_header_usage(
                tokens,
                &case.spec,
                &usage,
                &case.scope_key,
                &case.provider_id,
            ),
            case.out.clone(),
        );
    }
    report.finish("composer_startup_header_usage");
}
