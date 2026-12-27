//! Replays `golden/core/antigravity_stream.json` (`parity/core/antigravity_stream.ts`):
//! generated `agy` streams cut into chunks at arbitrary positions, with every handler call
//! and the parser's state after each chunk compared with the reference parser's.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use ubume_core::clock::{Clock, Millis};
use ubume_core::provider_runtime::antigravity_stream::AntigravityStreamParser;
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    clock_start: Millis,
    step: Millis,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    chunks: Vec<String>,
    flush: bool,
    events: Vec<Value>,
    after: Option<Vec<Value>>,
    end: Value,
    clock: Millis,
}

/// `Date.now()` as the parity script replaces it: a step further on every reading.
struct SteppingClock {
    now: Mutex<Millis>,
    step: Millis,
}

impl Clock for SteppingClock {
    fn now_ms(&self) -> Millis {
        let mut now = self.now.lock().unwrap();
        *now += self.step;
        *now
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

fn snapshot(parser: &AntigravityStreamParser) -> Value {
    json!({
        "error": parser.error(),
        "failure": parser.failure(),
        "sessionId": parser.session_id(),
        "productive": parser.productive(),
        "finalText": parser.final_text(),
    })
}

/// The activity as the reference reports it: no golden knows the row details.
fn plain(
    activity: &ubume_core::session::types::RunToolActivity,
) -> ubume_core::session::types::RunToolActivity {
    ubume_core::session::types::RunToolActivity {
        details: Default::default(),
        ..activity.clone()
    }
}

/// A value as the reference holds it: numbers as JavaScript numbers.
fn js_value<T: serde::Serialize>(value: &T) -> Value {
    let mut value = ubume_json::to_value(value).unwrap();
    ubume_json::normalize(&mut value);
    value
}

fn recorded(event: ProviderEvent) -> Value {
    match event {
        ProviderEvent::AssistantDelta(delta) => json!(["delta", delta]),
        ProviderEvent::ToolActivity(tool) => json!(["tool", js_value(&plain(&tool))]),
        ProviderEvent::ContextUsage(usage) => json!(["usage", js_value(&usage)]),
        other => json!(["unexpected", format!("{other:?}")]),
    }
}

#[test]
fn agy_streams_parse_as_the_reference_parses_them() {
    let golden: Golden = load_golden("core", "antigravity_stream.json");
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let handlers = RecordingHandlers::new();
        let clock = Arc::new(SteppingClock {
            now: Mutex::new(golden.clock_start),
            step: golden.step,
        });
        let mut parser = AntigravityStreamParser::new(handlers.clone(), clock.clone());
        let mut after = Vec::new();
        for chunk in &case.chunks {
            parser.push(chunk);
            after.push(snapshot(&parser));
        }
        if case.flush {
            parser.flush();
        }
        let events: Vec<Value> = handlers.events().into_iter().map(recorded).collect();
        report.check(
            || format!("events of case {index}"),
            events,
            case.events.clone(),
        );
        if let Some(want) = &case.after {
            report.check(
                || format!("state after each chunk of case {index}"),
                after,
                want.clone(),
            );
        }
        report.check(
            || format!("final state of case {index}"),
            snapshot(&parser),
            case.end.clone(),
        );
        report.check(
            || format!("clock readings of case {index}"),
            *clock.now.lock().unwrap(),
            case.clock,
        );
    }
    report.finish("antigravity_stream");
}
