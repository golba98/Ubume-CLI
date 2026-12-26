//! Replays the cache goldens dumped from the reference by `parity/ui/cards_caches.ts`: random
//! lookups in the streaming block, frozen row group and static row caches, with nested builds
//! and resets. Each build returns one row named after the build, so every lookup's result
//! shows which build it was served from; both sides must agree on every result and size.
//!
//! Also checks that caching a builder's rows under a content key never changes them: the
//! card and event builders give the reference's rows through warm, evicting caches too.

use std::cell::Cell;
use std::sync::Arc;

use serde_json::{Value, json};
use ubume_testkit::{Report, load_golden};
use ubume_ui::rows::Row;
use ubume_ui::timeline::measure::caches::{
    StaticRowDetails, TimelineMeasureCaches, row_cache_key, text_cache_token,
};
use ubume_ui::timeline::measure::cards::{TurnRenderItem, build_impact_summary_rows};
use ubume_ui::timeline::measure::event_rows::{
    EventRenderTimelineItem, build_action_required_rows, build_file_scan_rows,
    build_standalone_event_rows,
};

fn marker_row(key: &str, builds: &Cell<usize>) -> Vec<Row> {
    let index = builds.get();
    builds.set(index + 1);
    vec![Row {
        key: format!("{key}#{index}"),
        spans: Vec::new(),
        frame: None,
    }]
}

fn lookup(
    caches: &mut TimelineMeasureCaches,
    cache: &str,
    key: &str,
    nested: Option<&str>,
    builds: &Cell<usize>,
) -> Arc<[Row]> {
    let build = |caches: &mut TimelineMeasureCaches| {
        if let Some(nested) = nested {
            caches.get_cached_streaming_block_rows(nested, |_| marker_row(nested, builds));
        }
        marker_row(key, builds)
    };
    match cache {
        "stream" => caches.get_cached_streaming_block_rows(key, build),
        "frozen" => caches.get_cached_frozen_rows(key, build),
        _ => caches.get_static_rows(
            key,
            build,
            &StaticRowDetails {
                item_key: key.to_string(),
                item_type: "turn".into(),
                inner_width: 80,
                run_phase: None,
                opacity: None,
            },
        ),
    }
}

#[test]
fn cache_lookups_match_the_reference() {
    let golden: Value = load_golden("ui", "cards_caches.json");
    let mut report = Report::default();
    let mut largest_frozen = 0;
    let builds = Cell::new(0);
    for session in golden["sessions"].as_array().expect("sessions") {
        let mut caches = TimelineMeasureCaches::new();
        for op in session["ops"].as_array().expect("ops") {
            let cache = op["cache"].as_str().unwrap_or("");
            if cache == "reset" {
                caches.reset();
            } else {
                let key = op["key"].as_str().unwrap_or("");
                let rows = lookup(&mut caches, cache, key, op["nested"].as_str(), &builds);
                report.check(
                    || format!("{cache} lookup of {key}"),
                    json!(rows[0].key),
                    op["result"].clone(),
                );
            }
            report.check(
                || format!("sizes after {op}"),
                (
                    caches.streaming_block_row_cache_size() as u64,
                    caches.static_row_cache_size() as u64,
                ),
                (
                    op["streaming"].as_u64().unwrap_or(0),
                    op["static"].as_u64().unwrap_or(0),
                ),
            );
            largest_frozen = largest_frozen.max(caches.frozen_row_group_cache_size());
        }
    }
    report.finish("timeline caches");
    assert_eq!(
        largest_frozen, 1200,
        "the frozen cache never reached its limit"
    );
}

#[test]
fn streaming_row_cache_size_is_bounded() {
    let mut caches = TimelineMeasureCaches::new();
    for index in 0..225 {
        caches.get_cached_streaming_block_rows(&format!("tool-{index}"), |_| Vec::new());
    }
    assert_eq!(caches.streaming_block_row_cache_size(), 200);
    // The oldest went first; a lookup that hits does not grow the cache.
    assert!(!caches.has_streaming_block_rows("tool-24"));
    assert!(caches.has_streaming_block_rows("tool-25"));
    caches.get_cached_streaming_block_rows("tool-25", |_| panic!("should hit"));
    assert_eq!(caches.streaming_block_keys().last(), Some(&"tool-25"));
}

#[test]
fn reset_empties_every_cache() {
    let mut caches = TimelineMeasureCaches::new();
    caches.get_cached_streaming_block_rows("a", |_| Vec::new());
    caches.get_cached_frozen_rows("b", |_| Vec::new());
    let details = StaticRowDetails {
        item_key: "turn-1".into(),
        item_type: "turn".into(),
        inner_width: 98,
        run_phase: Some("final".into()),
        opacity: Some("active".into()),
    };
    caches.get_static_rows("c", |_| Vec::new(), &details);
    caches.set_completed_action_token("k:t", "token");
    assert!(caches.streaming_block_row_cache_size() > 0);
    assert!(caches.static_row_cache_size() > 0);

    caches.reset();

    assert_eq!(caches.streaming_block_row_cache_size(), 0);
    assert_eq!(caches.static_row_cache_size(), 0);
    assert_eq!(caches.frozen_row_group_cache_size(), 0);
    assert_eq!(caches.completed_action_token("k:t"), None);
    assert_eq!(caches.markdown.block_count(), 0);
}

#[test]
fn a_failed_build_stores_nothing() {
    let mut caches = TimelineMeasureCaches::new();
    let details = StaticRowDetails {
        item_key: "intro".into(),
        item_type: "intro".into(),
        inner_width: 80,
        run_phase: None,
        opacity: None,
    };
    let failed: Result<_, String> = caches.try_get_static_rows(
        "intro",
        |_| Err("Invalid wordmark height 3".into()),
        &details,
    );
    assert_eq!(failed.err().as_deref(), Some("Invalid wordmark height 3"));
    assert_eq!(caches.static_row_cache_size(), 0);
    let failed: Result<_, String> = caches.try_get_cached_frozen_rows("x", |_| Err("no".into()));
    assert!(failed.is_err());
    assert_eq!(caches.frozen_row_group_cache_size(), 0);
}

fn turn_item(value: &Value, runtime: &Value) -> TurnRenderItem {
    let mut value = value.clone();
    if let Some(run) = value
        .pointer_mut("/item/run")
        .and_then(Value::as_object_mut)
    {
        run.insert("runtime".into(), runtime.clone());
    }
    serde_json::from_value(value).expect("turn item")
}

/// The content key a cached builder would use: the builder, width and a token of the input.
fn content_key(builder: &str, width: u64, input: &Value) -> String {
    row_cache_key(&[
        json!(builder),
        json!(width),
        json!(text_cache_token(&input.to_string())),
    ])
}

#[test]
fn builders_give_the_same_rows_through_warm_evicting_caches() {
    let cards: Value = load_golden("ui", "cards_cards.json");
    let events: Value = load_golden("ui", "cards_events.json");
    let runtime = &cards["runRuntime"];
    let mut caches = TimelineMeasureCaches::new();
    let mut checked = 0;
    // Two passes: the first fills (and evicts), the second is served from what survived.
    for _ in 0..2 {
        for case in cards["impact"].as_array().expect("impact") {
            let width = case["item"]["width"].as_u64().unwrap_or(0);
            let item = turn_item(&case["item"], runtime);
            let fresh = build_impact_summary_rows(&item, width as usize);
            let key = content_key("impact", width, &case["item"]);
            let cached = caches.get_cached_streaming_block_rows(&key, |_| fresh.clone());
            assert_eq!(&*cached, fresh.as_slice());
            let want: Vec<Row> = serde_json::from_value(case["rows"].clone()).expect("rows");
            assert_eq!(&*cached, want.as_slice());
            checked += 1;
        }
        for case in events["fileScan"].as_array().expect("file scan") {
            let width = case["width"].as_u64().unwrap_or(0);
            let item = turn_item(&case["item"], runtime);
            let key = content_key("files", width, &case["item"]);
            let cached = caches
                .get_cached_frozen_rows(&key, |_| build_file_scan_rows(&item, width as usize));
            assert_eq!(
                &*cached,
                build_file_scan_rows(&item, width as usize).as_slice()
            );
            checked += 1;
        }
        for case in events["actionRequired"]
            .as_array()
            .expect("action required")
        {
            let width = case["width"].as_u64().unwrap_or(0);
            let item = turn_item(&case["item"], runtime);
            let key = content_key("question", width, &case["item"]);
            let cached = caches.get_cached_streaming_block_rows(&key, |_| {
                build_action_required_rows(&item, width as usize)
            });
            assert_eq!(
                &*cached,
                build_action_required_rows(&item, width as usize).as_slice()
            );
            checked += 1;
        }
        for case in events["standalone"].as_array().expect("standalone") {
            let width = case["width"].as_u64().unwrap_or(0);
            let item: EventRenderTimelineItem =
                serde_json::from_value(case["item"].clone()).expect("event item");
            let key = content_key("event", width, &case["item"]);
            let details = StaticRowDetails {
                item_key: item.key.clone(),
                item_type: "event".into(),
                inner_width: width as usize,
                run_phase: None,
                opacity: None,
            };
            let cached = caches.get_static_rows(
                &key,
                |_| build_standalone_event_rows(&item, width as usize),
                &details,
            );
            assert_eq!(
                &*cached,
                build_standalone_event_rows(&item, width as usize).as_slice()
            );
            checked += 1;
        }
    }
    assert!(checked > 3000);
}
