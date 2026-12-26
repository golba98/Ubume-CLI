//! Replays `parity/core/session_catalog_ids.ts`: the event and turn counters, the provider
//! migration notice, the startup static events and the initial auth status.

use serde::Serialize;
use serde_json::Value;
use ubume_core::ManualClock;
use ubume_core::provider_launcher::types::{
    ProviderWorkspaceConfig, ProviderWorkspaceMigrationNotice,
};
use ubume_core::session::event_ids::{
    EventIds, create_initial_auth_status, create_provider_migration_notice_event,
    create_startup_static_events,
};
use ubume_core::session::types::TimelineEvent;
use ubume_testkit::{Report, load_golden};

/// A value as the reference's JSON prints it, so numbers and key order compare the same way.
fn canon<T: Serialize>(value: &T) -> Value {
    let value = ubume_json::to_value(value).expect("serializes");
    serde_json::from_str(&ubume_json::stringify(&value)).expect("reads back")
}

fn canon_value(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).expect("reads back")
}

fn events(value: &Value) -> Vec<TimelineEvent> {
    serde_json::from_value(value.clone()).expect("events")
}

#[test]
fn the_counters_start_where_the_reference_did_and_advance_past_restored_events() {
    let golden: Value = load_golden("core", "session_catalog_ids.json");
    let mut report = Report::default();
    for (index, case) in golden["counters"].as_array().unwrap().iter().enumerate() {
        let ids = EventIds::starting_at(
            case["nextEvent"].as_i64().unwrap(),
            case["nextTurn"].as_i64().unwrap(),
        );
        for (step_index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let what = || format!("counters {index} step {step_index}");
            match step["op"].as_str().unwrap() {
                "event" => report.check(what, ids.create_event_id(), step["out"].as_i64().unwrap()),
                "turn" => report.check(what, ids.create_turn_id(), step["out"].as_i64().unwrap()),
                _ => ids.advance_ids_past(&events(&step["events"])),
            }
        }
        let after = case["after"].as_array().unwrap();
        report.check(
            || format!("counters {index} next event"),
            ids.create_event_id(),
            after[0].as_i64().unwrap(),
        );
        report.check(
            || format!("counters {index} next turn"),
            ids.create_turn_id(),
            after[1].as_i64().unwrap(),
        );
    }
    report.finish("event id counters");
}

#[test]
fn migration_notices_match_the_reference() {
    let golden: Value = load_golden("core", "session_catalog_ids.json");
    let mut report = Report::default();
    for (index, case) in golden["notices"].as_array().unwrap().iter().enumerate() {
        let ids = EventIds::starting_at(
            case["nextEvent"].as_i64().unwrap(),
            case["nextTurn"].as_i64().unwrap(),
        );
        let clock = ManualClock::new(case["now"].as_f64().unwrap());
        let notice: Option<ProviderWorkspaceMigrationNotice> = (!case["notice"].is_null())
            .then(|| serde_json::from_value(case["notice"].clone()).unwrap());
        let out = create_provider_migration_notice_event(
            notice.as_ref(),
            case["label"].as_str(),
            &ids,
            &clock,
        );
        report.check(
            || format!("notice {index}"),
            out.as_ref().map_or(Value::Null, canon),
            canon_value(&case["out"]),
        );
        report.check(
            || format!("notice {index} counter"),
            ids.create_event_id(),
            case["after"].as_i64().unwrap(),
        );
    }
    report.finish("migration notices");
}

#[test]
fn startup_events_match_the_reference() {
    let golden: Value = load_golden("core", "session_catalog_ids.json");
    let mut report = Report::default();
    for (index, case) in golden["startup"].as_array().unwrap().iter().enumerate() {
        let ids = EventIds::starting_at(
            case["nextEvent"].as_i64().unwrap(),
            case["nextTurn"].as_i64().unwrap(),
        );
        let clock = ManualClock::new(case["now"].as_f64().unwrap());
        let config: ProviderWorkspaceConfig =
            serde_json::from_value(case["config"].clone()).unwrap();
        let out = create_startup_static_events(&config, &ids, &clock);
        report.check(
            || format!("startup {index}"),
            canon(&out),
            canon_value(&case["out"]),
        );
        report.check(
            || format!("startup {index} counter"),
            ids.create_event_id(),
            case["after"].as_i64().unwrap(),
        );
    }
    report.finish("startup events");
}

#[test]
fn the_initial_auth_status_matches_the_reference() {
    let golden: Value = load_golden("core", "session_catalog_ids.json");
    assert_eq!(
        canon(&create_initial_auth_status()),
        canon_value(&golden["auth"])
    );
}
