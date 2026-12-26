//! Replays the headless Vibe stream parser against the reference
//! (`parity/core/vibe_streams.ts`) over chopped hostile output, with the clock replaced by a
//! counter as the reference's `Date.now` was.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use ubume_core::clock::{Clock, Millis};
use ubume_core::provider_runtime::mistral_vibe::{VibeStreamOptions, VibeStreamParser};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers, SharedRunHandlers};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A clock that moves ten milliseconds each time it is read, as the reference's patched
/// `Date.now` did.
#[derive(Default)]
struct Ticks(Mutex<u64>);

impl Clock for Ticks {
    fn now_ms(&self) -> Millis {
        let mut tick = self.0.lock().unwrap();
        *tick += 1;
        1_000_000.0 + *tick as f64 * 10.0
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

/// The events the reference's handlers recorded, in its shape.
fn recorded(events: &[ProviderEvent]) -> Value {
    Value::Array(
        events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::Progress(update) => {
                    Some(json!(["progress", serde_json::to_value(update).unwrap()]))
                }
                ProviderEvent::ToolActivity(activity) => {
                    Some(json!(["tool", recorded_tool(activity.clone())]))
                }
                ProviderEvent::AssistantDelta(delta) => Some(json!(["delta", delta])),
                _ => None,
            })
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    chunks: Vec<String>,
    resume: Option<String>,
    flush: bool,
    events: Value,
    final_text: String,
    assistant_text: String,
    plan_steps: Value,
    error: Option<String>,
    session_id: Option<String>,
    productive: bool,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn stream_parsing_matches_the_reference() {
    let golden: Golden = load_golden("core", "vibe_streams.json");
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let recording = RecordingHandlers::new();
        let handlers: SharedRunHandlers = recording.clone();
        let mut parser = VibeStreamParser::new(
            handlers,
            VibeStreamOptions {
                start_after_user_prompt: case.resume.clone(),
            },
            Arc::new(Ticks::default()),
        );
        for chunk in &case.chunks {
            parser.push(chunk);
        }
        if case.flush {
            parser.flush();
        }
        let what = |part: &str| format!("case {index} {part} {:?}", case.chunks.concat());
        report.check(
            || what("events"),
            numbers_as_doubles(&recorded(&recording.events())),
            numbers_as_doubles(&case.events),
        );
        report.check(
            || what("finalText"),
            parser.final_text(),
            case.final_text.clone(),
        );
        report.check(
            || what("assistantText"),
            parser.assistant_text().to_string(),
            case.assistant_text.clone(),
        );
        report.check(
            || what("planSteps"),
            serde_json::to_value(parser.plan_steps()).unwrap(),
            case.plan_steps.clone(),
        );
        report.check(
            || what("error"),
            parser.error().map(str::to_string),
            case.error.clone(),
        );
        report.check(
            || what("sessionId"),
            parser.session_id().map(str::to_string),
            case.session_id.clone(),
        );
        report.check(|| what("productive"), parser.productive(), case.productive);
    }
    report.finish("vibe_streams");
}
