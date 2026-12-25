//! Replays the sequence goldens dumped by `parity/ui/stream_rows_sequences.ts`: the
//! reference's session reducer was driven through generated runs and the transcript measured
//! after every step, for the committed history and for the live turn, with extra builds that
//! change one option at a time. Each sequence is replayed twice: once with a single warm set
//! of caches carried through every build (as the app runs) and once with empty caches for every
//! build. Both must equal the reference.

mod stream_rows_support;

use serde_json::Value;
use stream_rows_support::{Config, build_both, decode_event, encode_parts, expand_parts};
use ubume_core::session::types::UiState;
use ubume_testkit::{Report, load_golden};
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;

const FILES: usize = 6;

fn replay_file(file: usize, report: &mut Report) {
    let golden: Value = load_golden("ui", &format!("stream_rows_sequences_{file}.json"));
    let runtime = &golden["runRuntime"];
    let rows: Vec<Value> = golden["rows"].as_array().expect("rows").clone();
    let events: Vec<Value> = golden["events"].as_array().expect("events").clone();
    let decode = |indexes: &Value| -> Vec<_> {
        indexes
            .as_array()
            .expect("event indexes")
            .iter()
            .map(|index| decode_event(&events[index.as_u64().expect("index") as usize], runtime))
            .collect()
    };

    for sequence in golden["sequences"].as_array().expect("sequences") {
        let index = sequence["index"].as_u64().unwrap_or(0);
        let mut warm = TimelineMeasureCaches::new();
        for (step_number, step) in sequence["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .enumerate()
        {
            let static_events = decode(&step["static"]);
            let active_events = decode(&step["active"]);
            let ui: UiState = serde_json::from_value(step["ui"].clone()).expect("ui state");
            for build in step["builds"].as_array().expect("builds") {
                let config = Config::from_build(build);
                let want_static = expand_parts(&build["s"], &rows);
                let want_active = expand_parts(&build["a"], &rows);
                let note = step["note"].as_str().unwrap_or("");

                let (got_static, got_active) =
                    build_both(&mut warm, &static_events, &active_events, &ui, &config);
                report.check(
                    || format!("warm: sequence {index} step {step_number} ({note}) static at {config:?}"),
                    encode_parts(&got_static),
                    want_static.clone(),
                );
                report.check(
                    || {
                        format!(
                            "warm: sequence {index} step {step_number} ({note}) live at {config:?}"
                        )
                    },
                    encode_parts(&got_active),
                    want_active.clone(),
                );

                let mut cold = TimelineMeasureCaches::new();
                let (got_static, got_active) =
                    build_both(&mut cold, &static_events, &active_events, &ui, &config);
                report.check(
                    || format!("cold: sequence {index} step {step_number} ({note}) static at {config:?}"),
                    encode_parts(&got_static),
                    want_static,
                );
                report.check(
                    || {
                        format!(
                            "cold: sequence {index} step {step_number} ({note}) live at {config:?}"
                        )
                    },
                    encode_parts(&got_active),
                    want_active,
                );
            }
        }
    }
}

#[test]
fn sequences_match_the_reference() {
    let mut report = Report::default();
    for file in 0..FILES {
        replay_file(file, &mut report);
    }
    report.finish("stream row sequences");
}
