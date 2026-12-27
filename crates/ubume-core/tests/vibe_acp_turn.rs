//! Replays one `vibe-acp` prompt turn against the reference (`parity/core/vibe_acp_turn.ts`):
//! the same agent output is fed chunk by chunk, approvals are answered as the reference's
//! handler answered them, and every step's writes, events, approval prompts and outcome are
//! compared.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, Millis};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::vibe_acp::{VibeAcpMode, VibeAcpTurn, VibeAcpTurnOptions};
use ubume_core::providers::types::{
    ProviderEvent, RecordingHandlers, RunHandlers, SharedRunHandlers, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult, ToolApprovalSelection,
};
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
        2_000_000.0 + *tick as f64 * 10.0
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// Answers approval prompts with the reference handler's choices, in order.
struct Approver {
    choices: Mutex<VecDeque<Value>>,
    requests: Mutex<Vec<ToolApprovalRequest>>,
}

impl RunHandlers for Approver {
    fn event(&self, _event: ProviderEvent) {}

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.requests.lock().unwrap().push(request.clone());
        let choice = self
            .choices
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Value::Null);
        match choice.as_str() {
            Some("allow-once") => ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce),
            Some("allow-for-run") => {
                ToolApprovalResult::Decision(ToolApprovalDecision::AllowForRun)
            }
            Some("hang") => {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !withdrawn.is_cancelled() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
            }
            Some(_) => ToolApprovalResult::Decision(ToolApprovalDecision::Deny),
            None => ToolApprovalResult::Selection(ToolApprovalSelection {
                request_id: request.request_id.clone().unwrap_or_default(),
                action_id: choice["select"].as_str().map(str::to_string),
            }),
        }
    }
}

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

fn recorded(events: &[ProviderEvent]) -> Vec<Value> {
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
        .collect()
}

#[derive(Deserialize)]
struct Step {
    action: String,
    chunks: Vec<String>,
    writes: Vec<String>,
    events: Vec<Value>,
    outcomes: Vec<Value>,
    approvals: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    with_approvals: bool,
    mode: VibeAcpMode,
    resume_session_id: Option<String>,
    initial_line: String,
    choices: Vec<Value>,
    steps: Vec<Step>,
    #[serde(rename = "final")]
    end: Value,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// Waits until `ready` holds, for answers given on approval threads.
fn settle(ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn acp_turns_match_the_reference() {
    let golden: Golden = load_golden("core", "vibe_acp_turn.json");
    let mut report = Report::default();
    let host = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/user",
        "/",
    );
    for (index, case) in golden.cases.iter().enumerate() {
        let recording = RecordingHandlers::new();
        let approver = Arc::new(Approver {
            choices: Mutex::new(case.choices.iter().cloned().collect()),
            requests: Mutex::new(Vec::new()),
        });
        let writes = Arc::new(Mutex::new(Vec::<String>::new()));
        let outcomes = Arc::new(Mutex::new(Vec::<Value>::new()));
        let written = Arc::clone(&writes);
        let ended = Arc::clone(&outcomes);
        let failed = Arc::clone(&outcomes);
        let turn = VibeAcpTurn::new(VibeAcpTurnOptions {
            workspace_root: "/ws".to_string(),
            mode: case.mode,
            fresh_prompt: "Previous conversation:\nhi\n\nCurrent request:\nDo it".to_string(),
            resume_prompt: "Do it".to_string(),
            resume_session_id: case.resume_session_id.clone(),
            handlers: recording.clone() as SharedRunHandlers,
            approvals: case
                .with_approvals
                .then(|| Arc::clone(&approver) as SharedRunHandlers),
            on_awaiting_user: None,
            write: Arc::new(move |line: &str| {
                written.lock().unwrap().push(line.to_string());
                true
            }),
            on_turn_end: Box::new(move |result| {
                ended.lock().unwrap().push(json!(["end", {
                    "stopReason": result.stop_reason,
                    "sessionId": result.session_id,
                    "text": result.text,
                }]));
            }),
            on_failure: Box::new(move |failure| {
                failed.lock().unwrap().push(json!(["failure", {
                    "message": failure.message,
                    "promptSent": failure.prompt_sent,
                }]));
            }),
            clock: Arc::new(Ticks::default()),
            host: host.clone(),
        });
        report.check(
            || format!("case {index} initialize"),
            turn.initial_line().to_string(),
            case.initial_line.clone(),
        );
        for (step_index, step) in case.steps.iter().enumerate() {
            let before = (
                writes.lock().unwrap().len(),
                recorded(&recording.events()).len(),
                outcomes.lock().unwrap().len(),
                approver.requests.lock().unwrap().len(),
            );
            match step.action.as_str() {
                "cancel" => turn.cancel(),
                "dispose" => {
                    turn.dispose();
                    turn.run_microtasks();
                }
                "flush" => {
                    turn.flush();
                    turn.run_microtasks();
                }
                _ => {
                    for chunk in &step.chunks {
                        turn.push(chunk);
                    }
                }
            }
            settle(|| {
                writes.lock().unwrap().len() >= before.0 + step.writes.len()
                    && approver.requests.lock().unwrap().len() >= before.3 + step.approvals.len()
            });
            let what = |part: &str| {
                format!(
                    "case {index} step {step_index} {} {part} {:?}",
                    step.action,
                    step.chunks.concat()
                )
            };
            report.check(
                || what("writes"),
                writes.lock().unwrap()[before.0..].to_vec(),
                step.writes.clone(),
            );
            report.check(
                || what("events"),
                numbers_as_doubles(&Value::Array(
                    recorded(&recording.events())[before.1..].to_vec(),
                )),
                numbers_as_doubles(&Value::Array(step.events.clone())),
            );
            report.check(
                || what("outcomes"),
                outcomes.lock().unwrap()[before.2..].to_vec(),
                step.outcomes.clone(),
            );
            let approvals: Vec<Value> = approver.requests.lock().unwrap()[before.3..]
                .iter()
                .map(|request| {
                    let mut value = serde_json::to_value(request).unwrap();
                    value.as_object_mut().unwrap().remove("requestId");
                    value
                })
                .collect();
            report.check(|| what("approvals"), approvals, step.approvals.clone());
        }
        turn.dispose();
        turn.run_microtasks();
        report.check(
            || format!("case {index} final"),
            numbers_as_doubles(&json!({
                "promptSent": turn.prompt_sent(),
                "sessionId": turn.session_id(),
                "text": turn.text(),
                "events": recorded(&recording.events()),
                "writes": writes.lock().unwrap().len(),
            })),
            numbers_as_doubles(&case.end),
        );
    }
    report.finish("vibe_acp_turn");
}
