//! Replays `parity/core/session_catalog_hydrate.ts`: the events of a resumed conversation after
//! hydration, for snapshots of every damaged shape, and the counters afterwards.

use serde::Serialize;
use serde_json::Value;
use ubume_core::ManualClock;
use ubume_core::session::event_ids::EventIds;
use ubume_core::session::restore_conversation::hydrate_conversation_events;
use ubume_core::session::session_catalog::idle_snapshot;
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMetadata, ConversationRecord,
};
use ubume_testkit::{Report, load_golden};

fn canon<T: Serialize>(value: &T) -> Value {
    let value = ubume_json::to_value(value).expect("serializes");
    serde_json::from_str(&ubume_json::stringify(&value)).expect("reads back")
}

fn canon_value(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).expect("reads back")
}

/// The path of the first place two values differ, to make a mismatch readable.
fn difference(got: &Value, want: &Value, path: &str) -> String {
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                match right.get(key) {
                    Some(other) if other == value => {}
                    Some(other) => return difference(value, other, &format!("{path}.{key}")),
                    None => return format!("{path}.{key} (unexpected)"),
                }
            }
            for key in right.keys() {
                if !left.contains_key(key) {
                    return format!("{path}.{key} (missing)");
                }
            }
            path.to_string()
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (a, b)) in left.iter().zip(right).enumerate() {
                if a != b {
                    return difference(a, b, &format!("{path}[{index}]"));
                }
            }
            format!("{path} (length {} vs {})", left.len(), right.len())
        }
        _ => format!("{path}: {got} vs {want}"),
    }
}

fn metadata() -> ConversationMetadata {
    ConversationMetadata {
        version: 1,
        id: "chat_hydrate".into(),
        title: "t".into(),
        created_at: String::new(),
        updated_at: String::new(),
        provider_id: None,
        model_id: "m".into(),
        backend_kind: None,
        reasoning: None,
        local_backend: None,
        local_context_checkpoint: None,
        local_harness_session: None,
        message_count: 0,
        parent_conversation_id: None,
        parent_checkpoint_id: None,
        imported_from: None,
        workspace_root: None,
        original_workspace_root: None,
        relocated_from: None,
        last_activity_at: None,
        native_sessions: None,
    }
}

fn record_of(value: &Value) -> ConversationRecord {
    let messages: Vec<ConversationMessage> =
        serde_json::from_value(value["messages"].clone()).expect("messages");
    let session = value.get("session").map(|session| {
        let events: Vec<TimelineEvent> =
            serde_json::from_value(session["events"].clone()).expect("events");
        idle_snapshot(events, Vec::new())
    });
    ConversationRecord {
        metadata: metadata(),
        messages,
        session,
    }
}

#[test]
fn hydration_matches_the_reference_for_every_damaged_snapshot() {
    let golden: Value = load_golden("core", "session_catalog_hydrate.json");
    let mut report = Report::default();
    for (index, case) in golden["cases"].as_array().unwrap().iter().enumerate() {
        let shape = case["shape"].as_str().unwrap();
        let ids = EventIds::starting_at(
            case["nextEvent"].as_i64().unwrap(),
            case["nextTurn"].as_i64().unwrap(),
        );
        let clock = ManualClock::new(case["now"].as_f64().unwrap());
        let out = hydrate_conversation_events(&record_of(&case["record"]), &ids, &clock);
        let (got, want) = (canon(&out), canon_value(&case["out"]));
        report.check(
            || {
                format!(
                    "case {index} ({shape}) events at {}",
                    difference(&got, &want, "")
                )
            },
            got.clone(),
            want.clone(),
        );
        let after = case["after"].as_array().unwrap();
        report.check(
            || format!("case {index} ({shape}) next event id"),
            ids.create_event_id(),
            after[0].as_i64().unwrap(),
        );
        report.check(
            || format!("case {index} ({shape}) next turn id"),
            ids.create_turn_id(),
            after[1].as_i64().unwrap(),
        );
    }
    report.finish("hydration");
}
