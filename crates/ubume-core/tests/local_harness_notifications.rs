//! Replays harness notification streams against the reference
//! (`parity/core/local_harness_notifications.ts`): every report, every call back into the
//! process and the run state after each seeded stream, including malformed and out-of-order
//! notifications, plus the runtime's usage normalization.

use std::sync::{Arc, Mutex};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::Millis;
use ubume_core::provider_runtime::local_harness::messages::HarnessError;
use ubume_core::provider_runtime::local_harness::notifications::{
    HarnessRunState, NotificationProcess, route_notification,
};
use ubume_core::provider_runtime::local_harness::runtime::normalize_usage;
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{
    ProviderContextUsage, ProviderEvent, RunHandlers, ToolApprovalDecision, ToolApprovalRequest,
    ToolApprovalResult,
};
use ubume_core::workspace::conversation_store::LocalHarnessSessionMetadata;
use ubume_json::{Object, Value, json};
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

/// Replaces every UUID with `<uuid>`, as the golden does.
fn normalize_ids(text: &str) -> String {
    let pattern =
        regex::Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
    pattern.replace_all(text, "<uuid>").into_owned()
}

type Log = Arc<Mutex<Vec<Value>>>;

/// Handlers that write every report into the shared log in the golden's shape.
struct LogHandlers {
    log: Log,
}

fn usage_value(usage: &ProviderContextUsage) -> Value {
    let mut object = Object::new();
    object.insert("inputTokens".into(), json!(usage.input_tokens));
    object.insert("outputTokens".into(), json!(usage.output_tokens));
    object.insert("contextTokens".into(), json!(usage.context_tokens));
    object.insert(
        "contextWindow".into(),
        usage.context_window.map_or(Value::Null, Value::from),
    );
    object.insert("exact".into(), json!(usage.exact));
    if let Some(compacted) = usage.compacted {
        object.insert("compacted".into(), json!(compacted));
    }
    Value::Object(object)
}

impl RunHandlers for LogHandlers {
    fn event(&self, event: ProviderEvent) {
        let entry = match event {
            ProviderEvent::AssistantDelta(text) => json!(["delta", text]),
            ProviderEvent::Progress(update) => {
                json!(["progress", update.id, update.source.id(), update.text])
            }
            ProviderEvent::ToolActivity(activity) => {
                json!(["tool", serde_json::to_value(&activity).unwrap()])
            }
            ProviderEvent::ContextUsage(usage) => json!(["usage", usage_value(&usage)]),
            other => json!(["unexpected", format!("{other:?}")]),
        };
        self.log.lock().unwrap().push(entry);
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
    }
}

/// A process that records what routing asks of it, like the golden's recording process.
struct FakeProcess {
    has_child: bool,
    active: HarnessRunState,
    recoveries: Vec<bool>,
    log: Log,
    now: Millis,
}

impl NotificationProcess for FakeProcess {
    fn has_child(&self) -> bool {
        self.has_child
    }

    fn active(&mut self) -> Option<&mut HarnessRunState> {
        Some(&mut self.active)
    }

    fn emit(&mut self, event: ProviderEvent) {
        self.active.handlers.event(event);
    }

    fn now_ms(&self) -> Millis {
        self.now
    }

    fn check_memory(&mut self, rss_bytes: f64) {
        self.log
            .lock()
            .unwrap()
            .push(json!(["checkMemory", rss_bytes]));
    }

    fn fail_active(&mut self, error: HarnessError) {
        self.log
            .lock()
            .unwrap()
            .push(json!(["fail", error.message]));
        self.active.settled = true;
    }

    fn try_recover_exhausted_turn(&mut self) -> bool {
        let result = if self.recoveries.is_empty() {
            false
        } else {
            self.recoveries.remove(0)
        };
        self.log.lock().unwrap().push(json!(["recover", result]));
        result
    }

    fn complete_active(&mut self) {
        self.log.lock().unwrap().push(json!(["complete"]));
    }

    fn emit_usage(&mut self, usage: &Object) {
        if let Some(normalized) = normalize_usage(usage, &self.active.request) {
            self.active.last_usage = Some(normalized);
            self.active.handlers.event(ProviderEvent::ContextUsage(
                normalized.to_context_usage(None),
            ));
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stream {
    request: Value,
    has_child: bool,
    running_seen: bool,
    window_start_text_length: usize,
    recoveries: Vec<bool>,
    steps: Vec<(String, Value)>,
    effects: Vec<Value>,
    state: Value,
}

#[derive(Deserialize)]
struct UsageCase {
    request: Value,
    usage: Object,
    normalized: Value,
}

#[derive(Deserialize)]
struct Golden {
    now: f64,
    streams: Vec<Stream>,
    usages: Vec<UsageCase>,
}

fn metadata() -> LocalHarnessSessionMetadata {
    LocalHarnessSessionMetadata {
        version: 1,
        session_id: "session-1".into(),
        harness_version: "0.1.2-rc.1".into(),
        route_fingerprint: String::new(),
        through_message_count: 0,
        transcript_hash: String::new(),
        updated_at: String::new(),
    }
}

fn sorted_entries<T>(
    map: &std::collections::HashMap<String, T>,
    value: impl Fn(&T) -> Value,
) -> Value {
    // Random call ids are normalized before sorting, as the golden does.
    let mut entries: Vec<(String, Value)> = map
        .iter()
        .map(|(key, item)| (normalize_ids(key), value(item)))
        .collect();
    entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    Value::Array(
        entries
            .into_iter()
            .map(|(key, item)| json!([key, item]))
            .collect(),
    )
}

fn usage_json(
    usage: Option<&ubume_core::provider_runtime::local_harness::notifications::HarnessUsage>,
) -> Value {
    usage.map_or(Value::Null, |usage| {
        json!({
            "inputTokens": usage.input_tokens,
            "outputTokens": usage.output_tokens,
            "contextTokens": usage.context_tokens,
            "contextWindow": usage.context_window,
            "exact": usage.exact,
        })
    })
}

fn snapshot(state: &HarnessRunState) -> Value {
    // The reference knows calls by their id alone; a recorded run has no subagent calls.
    let calls = state.tool_arguments.iter();
    let calls = calls.map(|(key, call)| (key.call.clone(), call)).collect();
    json!({
        "text": state.text,
        "runningSeen": state.running_seen,
        "settled": state.settled,
        "stopReason": state.stop_reason,
        "turnFailure": state.turn_failure,
        "toolEventCount": state.tool_event_count,
        "reasoningEventCount": state.reasoning_event_count,
        "toolArguments": sorted_entries(&calls, |call| json!({
            "tool": call.tool,
            "arguments": Value::Object(call.arguments.clone()),
        })),
        "reasoningText": sorted_entries(&state.reasoning_text, |text| json!(text)),
        "lastUsage": usage_json(state.last_usage.as_ref()),
    })
}

#[test]
fn notification_streams_match_the_reference() {
    let golden: Golden = load_golden("core", "local_harness_notifications.json");
    let mut report = Report::default();
    for (index, stream) in golden.streams.iter().enumerate() {
        let request: ProviderChatRequest = serde_json::from_value(stream.request.clone()).unwrap();
        let log: Log = Arc::default();
        let handlers = Arc::new(LogHandlers {
            log: Arc::clone(&log),
        });
        let mut state = HarnessRunState::new(1, "session-1", handlers, request, metadata());
        state.running_seen = stream.running_seen;
        state.window_start_text_length = stream.window_start_text_length;
        let mut process = FakeProcess {
            has_child: stream.has_child,
            active: state,
            recoveries: stream.recoveries.clone(),
            log: Arc::clone(&log),
            now: golden.now,
        };
        for (method, params) in &stream.steps {
            let empty = Object::new();
            let params = params.as_object().unwrap_or(&empty);
            route_notification(method, params, &mut process);
        }
        let effects = Value::Array(log.lock().unwrap().clone());
        let effects: Value = serde_json::from_str(&normalize_ids(&effects.to_string())).unwrap();
        let state: Value =
            serde_json::from_str(&normalize_ids(&snapshot(&process.active).to_string())).unwrap();
        report.check(
            || format!("stream {index} effects: {:?}", stream.steps),
            numbers_as_doubles(&effects),
            numbers_as_doubles(&Value::Array(stream.effects.clone())),
        );
        report.check(
            || format!("stream {index} state: {:?}", stream.steps),
            numbers_as_doubles(&state),
            numbers_as_doubles(&stream.state),
        );
    }
    for (index, case) in golden.usages.iter().enumerate() {
        let request: ProviderChatRequest = serde_json::from_value(case.request.clone()).unwrap();
        let normalized = normalize_usage(&case.usage, &request);
        report.check(
            || format!("usage {index}: {:?}", case.usage),
            numbers_as_doubles(&usage_json(normalized.as_ref())),
            numbers_as_doubles(&case.normalized),
        );
    }
    report.finish("local harness notifications");
}
