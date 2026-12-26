//! Helpers shared by the `session_reducers_*` replay tests (each includes this file as a
//! module): reading goldens, the canonical JSON and digest the parity scripts record
//! (`parity/core/session_reducers_corpus.ts`), a clock that moves on every read like the
//! scripts' clock, and readers for the actions and events the goldens describe.
//!
//! The self-test at the end exercises every helper, so the file also builds on its own.

#![allow(dead_code)]

use std::sync::Mutex;
use std::time::Instant;

use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use ubume_core::Clock;
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::session::chat_lifecycle::{RunEventParams, UiStateAction};
use ubume_core::session::types::{ResponsePresentation, RunEvent};
use ubume_json::Value;
use ubume_testkit::golden_dir;

/// `golden/core/<name>`, read with the reference's JSON rules.
pub fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

/// The value as text with keys sorted at every depth, numbers as JavaScript writes them.
pub fn canonical(value: &Value) -> String {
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

/// The first 20 hex digits of the SHA-256 of [`canonical`], as the scripts record it.
pub fn digest(value: &Value) -> String {
    let hash = Sha256::digest(canonical(value).as_bytes());
    hash.iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..20]
        .to_string()
}

/// A value of the model as JSON.
pub fn json<T: serde::Serialize>(value: &T) -> Value {
    ubume_json::to_value(value).expect("the model serializes")
}

/// A value of the model read from JSON.
pub fn typed<T: DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone())
        .unwrap_or_else(|error| panic!("{error}: {}", ubume_json::stringify(value)))
}

/// A run as JSON without its resolved runtime, with the `type` key a transcript event has.
pub fn without_runtime(run: &RunEvent) -> Value {
    let mut value = json(run);
    if let Value::Object(map) = &mut value {
        map.shift_remove("runtime");
        map.insert("type".into(), Value::from("run"));
    }
    value
}

/// A run recorded without its runtime, with `runtime` put back.
pub fn run_with_runtime(value: &Value, runtime: &Value) -> RunEvent {
    let mut value = value.clone();
    if let Value::Object(map) = &mut value {
        map.insert("runtime".into(), runtime.clone());
    }
    typed(&value)
}

/// A wall clock that moves `tick` milliseconds before every read, like the scripts' clock.
pub struct TickingClock {
    now: Mutex<f64>,
    tick: f64,
    start: Instant,
}

impl TickingClock {
    pub fn new(tick: f64) -> TickingClock {
        TickingClock {
            now: Mutex::new(0.0),
            tick,
            start: Instant::now(),
        }
    }

    /// Sets the time the next read moves on from.
    pub fn set(&self, now: f64) {
        *self.now.lock().unwrap() = now;
    }

    /// The time without moving it.
    pub fn peek(&self) -> f64 {
        *self.now.lock().unwrap()
    }
}

impl Clock for TickingClock {
    fn now_ms(&self) -> f64 {
        let mut now = self.now.lock().unwrap();
        *now += self.tick;
        *now
    }

    fn instant(&self) -> Instant {
        self.start
    }
}

pub fn opt_str(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn opt_f64(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

pub fn int(value: &Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("{key} in {value}")) as i64
}

pub fn string(value: &Value, key: &str) -> String {
    opt_str(value, key).unwrap_or_else(|| panic!("{key} in {value}"))
}

/// A `reduceUIState` action as the reference writes it.
pub fn ui_action(value: &Value) -> UiStateAction {
    let turn_id = || int(value, "turnId");
    match value["type"].as_str().unwrap_or_default() {
        "PROMPT_RUN_STARTED" => UiStateAction::PromptRunStarted { turn_id: turn_id() },
        "FIRST_ASSISTANT_DELTA" => UiStateAction::FirstAssistantDelta { turn_id: turn_id() },
        "FINAL_ANSWER_VISIBLE" => UiStateAction::FinalAnswerVisible { turn_id: turn_id() },
        "RUN_COMPLETED" => UiStateAction::RunCompleted { turn_id: turn_id() },
        "RUN_FAILED" => UiStateAction::RunFailed {
            turn_id: turn_id(),
            message: string(value, "message"),
        },
        "RUN_CANCELED" => UiStateAction::RunCanceled { turn_id: turn_id() },
        "AWAITING_USER_ACTION" => UiStateAction::AwaitingUserAction {
            turn_id: turn_id(),
            question: string(value, "question"),
        },
        "DISMISS_TRANSIENT" => UiStateAction::DismissTransient {
            only_error: value
                .get("onlyError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "SHELL_STARTED" => UiStateAction::ShellStarted {
            shell_id: int(value, "shellId"),
        },
        "SHELL_FINISHED" => UiStateAction::ShellFinished {
            shell_id: int(value, "shellId"),
        },
        other => panic!("unknown UI action {other}"),
    }
}

/// `createRunEvent` parameters as the scripts record them.
pub fn run_params(value: &Value, runtime: &ResolvedRuntimeConfig) -> RunEventParams {
    RunEventParams {
        id: int(value, "id"),
        backend_id: string(value, "backendId"),
        backend_label: string(value, "backendLabel"),
        runtime: runtime.clone(),
        prompt: string(value, "prompt"),
        turn_id: int(value, "turnId"),
        started_at_ms: opt_f64(value, "startedAtMs"),
        approved_plan: opt_str(value, "approvedPlan"),
        response_presentation: opt_str(value, "responsePresentation")
            .map(|id| ResponsePresentation::from_id(&id).expect("a presentation")),
    }
}

#[test]
fn support_helpers_work() {
    let value = ubume_json::json!({"b": 1, "a": [true, {"d": 2.0, "c": "x"}]});
    assert_eq!(canonical(&value), r#"{"a":[true,{"c":"x","d":2}],"b":1}"#);
    assert_eq!(digest(&value).len(), 20);
    let clock = TickingClock::new(7.0);
    clock.set(100.0);
    assert_eq!(clock.now_ms(), 107.0);
    assert_eq!(clock.peek(), 107.0);
    assert_eq!(
        ui_action(&ubume_json::json!({"type": "DISMISS_TRANSIENT"})),
        UiStateAction::DismissTransient { only_error: false }
    );
}
