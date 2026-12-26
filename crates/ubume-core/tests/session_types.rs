//! Checks the session data model against values the reference builds
//! (`parity/core/session_types.ts`): each one must be read, and written back with the same
//! keys and values.

use serde::Deserialize;
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct StateCase {
    state: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    events: Vec<Value>,
    ui_states: Vec<StateCase>,
    runtimes: Vec<Value>,
}

/// The value as text with keys sorted and numbers written as JavaScript writes them, so that
/// `1` and `1.0` compare equal and key order does not matter.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(value))
}

/// Reads `value` as `T` and writes it back; the two must be equal as JSON values. Key order
/// is not compared: it depends on how the reference happened to build each object.
fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(
    report: &mut Report,
    what: &str,
    value: &Value,
) {
    match serde_json::from_value::<T>(value.clone()) {
        Ok(typed) => {
            let written = ubume_json::to_value(&typed).expect("the model serializes");
            report.check(
                || format!("{what}: {value}"),
                canonical(&written),
                canonical(value),
            );
        }
        Err(error) => report.check(
            || format!("{what} is readable ({error}): {value}"),
            false,
            true,
        ),
    }
}

#[test]
fn session_values_keep_their_shape() {
    let golden: Golden = load_golden("core", "session_types.json");
    let mut report = Report::default();
    for event in &golden.events {
        round_trip::<TimelineEvent>(&mut report, "event", event);
    }
    let mut kinds = std::collections::BTreeSet::new();
    for case in &golden.ui_states {
        round_trip::<UiState>(&mut report, "state", &case.state);
        kinds.insert(case.state["kind"].as_str().unwrap_or_default().to_string());
    }
    assert_eq!(
        kinds.len(),
        7,
        "every kind of state is in the corpus: {kinds:?}"
    );
    for runtime in &golden.runtimes {
        round_trip::<ResolvedRuntimeConfig>(&mut report, "runtime", runtime);
        // A resolved configuration is written in the reference's key order.
        let typed: ResolvedRuntimeConfig =
            serde_json::from_value(runtime.clone()).expect("readable");
        report.check(
            || "runtime key order".into(),
            ubume_json::to_string(&typed).unwrap(),
            ubume_json::stringify(runtime),
        );
    }
    assert!(golden.events.len() >= 20);
    report.finish("session types");
}
