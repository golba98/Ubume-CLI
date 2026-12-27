//! Turns harness notifications into run reports, honouring which process and which run own
//! them. The handlers here update a run's text, reasoning, tools and usage; only the owning
//! runtime completes or fails a run.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Deserialize;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::bridge_policy::{command_from, normalized_args};
use super::messages::{
    HarnessError, MAX_DISPLAY_REASONING_CHARS, REASONING_TRUNCATED_PREFIX,
    format_model_request_failure, text_from_content,
};
use crate::clock::Millis;
use crate::computer_use::browser::tools::{is_truthy, js_string};
use crate::latch::Latch;
use crate::perf::{Channel, trace};
use crate::provider_runtime::types::ProviderChatRequest;
use crate::providers::types::{
    BackendProgressUpdate, ProviderContextUsage, ProviderEvent, SharedRunHandlers,
};
use crate::session::tool_details::{CHANGE_LINES, ToolDetails, output_tail};
use crate::session::types::{RunProgressSource, RunToolActivity, ToolStatus};
use crate::workspace::conversation_store::LocalHarnessSessionMetadata;

/// The token counts of the last model turn, as the harness reported them. Counts are kept as
/// reported; they become whole tokens only when sent on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HarnessUsage {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub context_tokens: f64,
    pub context_window: Option<f64>,
    pub exact: bool,
}

/// A count as a whole, non-negative number of tokens.
fn whole_tokens(value: f64) -> u64 {
    if value.is_finite() && value > 0.0 {
        value as u64
    } else {
        0
    }
}

impl HarnessUsage {
    /// The usage report for these counts, optionally marked as following a compaction.
    pub fn to_context_usage(&self, compacted: Option<bool>) -> ProviderContextUsage {
        ProviderContextUsage {
            input_tokens: whole_tokens(self.input_tokens),
            output_tokens: whole_tokens(self.output_tokens),
            context_tokens: whole_tokens(self.context_tokens),
            context_window: self.context_window.map(whole_tokens),
            exact: self.exact,
            compacted,
        }
    }
}

/// Which call is meant. A call id is the model's own, so a subagent can use the same one as its
/// parent or as another subagent; the harness then names the subagent's session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallKey {
    /// The session of the subagent that makes the call; `None` for the run's own.
    pub child: Option<String>,
    pub call: String,
}

impl CallKey {
    /// The key of the call `call` that `params` of a request or notification are about.
    pub fn new(params: &Object, call: impl Into<String>) -> CallKey {
        CallKey {
            child: string(params, "childSessionId").map(str::to_string),
            call: call.into(),
        }
    }

    /// The id of the row of the first call with this key.
    pub fn row_id(&self) -> String {
        match &self.child {
            Some(child) => format!("local-tool-{child}/{}", self.call),
            None => format!("local-tool-{}", self.call),
        }
    }
}

/// A tool call the harness announced, kept until its result arrives.
#[derive(Debug, Clone, PartialEq)]
pub struct KnownToolCall {
    pub tool: String,
    pub arguments: Object,
    /// When the call began, or when the person allowed it.
    pub started_at: Millis,
    /// The id of its row in the conversation.
    pub row_id: String,
}

/// How a run ends, shared by the runtime and whoever waits for the run.
#[derive(Default)]
pub struct RunOutcome {
    result: Mutex<Option<Result<String, HarnessError>>>,
    done: Latch,
}

impl RunOutcome {
    /// An unsettled outcome.
    pub fn new() -> Arc<RunOutcome> {
        Arc::new(RunOutcome::default())
    }

    /// Records the run's result; only the first call counts.
    pub fn settle(&self, result: Result<String, HarnessError>) {
        let mut slot = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(result);
            self.done.set();
        }
    }

    /// The result, once there is one.
    pub fn result(&self) -> Option<Result<String, HarnessError>> {
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Blocks until the run has a result and returns it.
    pub fn wait(&self) -> Result<String, HarnessError> {
        self.done.wait();
        self.result().unwrap_or_else(|| {
            Err(HarnessError::new(
                "Local Harness run ended without a result.",
            ))
        })
    }
}

/// Everything the runtime tracks about the run in progress.
pub struct HarnessRunState {
    /// Tells this run from any later one, even in the same session.
    pub run_id: u64,
    pub session_id: String,
    pub handlers: SharedRunHandlers,
    pub request: ProviderChatRequest,
    /// The assistant text so far, across every output window.
    pub text: String,
    pub running_seen: bool,
    pub settled: bool,
    pub completing: bool,
    pub tool_arguments: HashMap<CallKey, KnownToolCall>,
    /// The rows of the calls that have their result. Some model servers number their calls
    /// anew in every answer, and a later call must not take over the row of an earlier one.
    pub ended_rows: HashSet<String>,
    /// The arguments the policy decided on, by call, kept apart from the arguments the
    /// session events display so an approval prompt names exactly what was decided.
    pub policy_arguments: HashMap<CallKey, KnownToolCall>,
    /// The reasoning shown per step and block, already bounded.
    pub reasoning_text: HashMap<String, String>,
    /// Exact actions allowed for the rest of the run.
    pub approvals: HashSet<String>,
    pub session_metadata: LocalHarnessSessionMetadata,
    pub outcome: Arc<RunOutcome>,
    /// Set when the model turn failed; the run fails with it once the session goes idle.
    pub turn_failure: Option<String>,
    pub last_usage: Option<HarnessUsage>,
    /// Why the last model turn stopped (`max-tokens`, `stop`, `aborted`, …), from the finish
    /// chunk or the turn end.
    pub stop_reason: Option<String>,
    /// Output-window continuations issued inside this run.
    pub continuation_count: u32,
    /// The text's length in UTF-16 units when the current model turn began.
    pub window_start_text_length: usize,
    pub window_start_tool_event_count: u64,
    /// Tool events across the run, to tell whether an output window made progress.
    pub tool_event_count: u64,
    /// Reasoning deltas across the run, to choose the continuation prompt.
    pub reasoning_event_count: u64,
    pub window_start_reasoning_event_count: u64,
    /// Consecutive output windows that ran out with neither text nor tool activity.
    pub consecutive_no_progress_windows: u32,
    /// Keeps a cancelled run from sending another continuation prompt.
    pub cancelled: bool,
}

impl HarnessRunState {
    /// A fresh run in `session_id`.
    pub fn new(
        run_id: u64,
        session_id: &str,
        handlers: SharedRunHandlers,
        request: ProviderChatRequest,
        session_metadata: LocalHarnessSessionMetadata,
    ) -> HarnessRunState {
        HarnessRunState {
            run_id,
            session_id: session_id.to_string(),
            handlers,
            request,
            text: String::new(),
            running_seen: false,
            settled: false,
            completing: false,
            tool_arguments: HashMap::new(),
            ended_rows: HashSet::new(),
            policy_arguments: HashMap::new(),
            reasoning_text: HashMap::new(),
            approvals: HashSet::new(),
            session_metadata,
            outcome: RunOutcome::new(),
            turn_failure: None,
            last_usage: None,
            stop_reason: None,
            continuation_count: 0,
            window_start_text_length: 0,
            window_start_tool_event_count: 0,
            tool_event_count: 0,
            reasoning_event_count: 0,
            window_start_reasoning_event_count: 0,
            consecutive_no_progress_windows: 0,
            cancelled: false,
        }
    }

    /// The row of the call `key` that has been announced, or the one it would get first.
    pub fn row_of(&self, key: &CallKey) -> String {
        let known = self.tool_arguments.get(key);
        known.map_or_else(|| key.row_id(), |known| known.row_id.clone())
    }

    /// The row of a call that is announced: its own if it has no result yet and is announced
    /// again, else one that no finished call has.
    fn row_for_start(&self, key: &CallKey) -> String {
        if let Some(known) = self.tool_arguments.get(key) {
            return known.row_id.clone();
        }
        let first = key.row_id();
        let mut row = first.clone();
        let mut number = 1;
        while self.ended_rows.contains(&row) {
            number += 1;
            row = format!("{first}#{number}");
        }
        row
    }

    /// The text's length in UTF-16 units, as the reference measures it.
    pub fn text_length(&self) -> usize {
        js::utf16_len(&self.text)
    }
}

/// What notification routing needs from the runtime that owns the run.
pub trait NotificationProcess {
    /// Whether a harness child is running.
    fn has_child(&self) -> bool;
    /// The run in progress, if any.
    fn active(&mut self) -> Option<&mut HarnessRunState>;
    /// Reports `event` to the active run's handlers.
    fn emit(&mut self, event: ProviderEvent);
    /// The current time, for tool activity stamps.
    fn now_ms(&self) -> Millis;
    /// Checks the child's resident memory against the limit.
    fn check_memory(&mut self, rss_bytes: f64);
    /// Fails the active run with `error`.
    fn fail_active(&mut self, error: HarnessError);
    /// Continues a turn that ran out of output budget; true when that took care of the idle
    /// status.
    fn try_recover_exhausted_turn(&mut self) -> bool;
    /// Starts completing the active run.
    fn complete_active(&mut self);
    /// Records the token usage the harness reported.
    fn emit_usage(&mut self, usage: &Object);
}

/// `value` as an object; anything else reads as having no properties.
fn object_of(value: Option<&Value>) -> Option<&Object> {
    value.and_then(Value::as_object)
}

fn record<'a>(object: &'a Object, key: &str) -> Option<&'a Object> {
    object_of(object.get(key))
}

fn string<'a>(object: &'a Object, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn number(object: &Object, key: &str) -> Option<f64> {
    object.get(key).and_then(Value::as_f64)
}

/// A property for `value ?? fallback`: missing and `null` both fall through.
fn defined<'a>(object: &'a Object, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| !value.is_null())
}

fn progress(id: String, source: RunProgressSource, text: String) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate { id, source, text })
}

fn tool_activity(
    id: String,
    command: String,
    status: ToolStatus,
    started_at: Millis,
) -> RunToolActivity {
    RunToolActivity {
        authorization: None,
        id,
        command,
        status,
        started_at,
        completed_at: Tri::Absent,
        summary: Tri::Absent,
        output: None,
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    }
}

/// The most changed files taken from one call.
const MAX_CHANGES: usize = 20;

/// What the runtime says a call's row shows besides its command. Only this field of its own is
/// read: nothing a tool printed or a model wrote can stand in for it.
fn details_of(data: &Object) -> Box<ToolDetails> {
    let sent = data.get("details");
    let Some(mut details) = sent.and_then(|sent| ToolDetails::deserialize(sent).ok()) else {
        return Default::default();
    };
    details.output_tail = details.output_tail.as_deref().map(output_tail);
    details.changes.truncate(MAX_CHANGES);
    for change in &mut details.changes {
        change.lines.truncate(CHANGE_LINES);
    }
    details.into()
}

/// Routes one notification to the active run when its session owns it. Stale or settled runs
/// take nothing; the caller has already dropped notifications from a replaced child.
pub fn route_notification(method: &str, params: &Object, process: &mut dyn NotificationProcess) {
    if method == "harness.memory" {
        if process.has_child()
            && let Some(rss) = number(params, "rssBytes")
        {
            process.check_memory(rss);
        }
        return;
    }
    let now = process.now_ms();
    let Some(state) = process.active() else {
        return;
    };
    let session = state.session_id.as_str();
    let owns = string(params, "sessionId") == Some(session)
        || string(params, "parentSessionId") == Some(session);
    if !owns || state.settled {
        return;
    }
    if method == "subagent.started" || method == "subagent.finished" {
        let child_id =
            defined(params, "childSessionId").map_or_else(|| "subagent".to_string(), js_string);
        let finished = method == "subagent.finished";
        let status = if !finished {
            ToolStatus::Running
        } else if string(params, "status") == Some("error") {
            ToolStatus::Failed
        } else {
            ToolStatus::Completed
        };
        state.tool_event_count += 1;
        let mut activity = tool_activity(
            format!("local-subagent-{child_id}"),
            format!("Subagent {child_id}"),
            status,
            now,
        );
        if finished {
            activity.completed_at = Tri::Value(now);
        }
        process.emit(ProviderEvent::ToolActivity(activity));
        return;
    }
    if method == "session.status" {
        let status = string(params, "status");
        if status == Some("running") {
            state.running_seen = true;
        }
        if status == Some("idle") && state.running_seen {
            if let Some(failure) = state.turn_failure.clone() {
                process.fail_active(HarnessError::new(failure));
            } else if !process.try_recover_exhausted_turn() {
                process.complete_active();
            }
        }
        return;
    }
    if method != "session.event" {
        return;
    }
    let Some(event) = params.get("event").filter(|event| is_truthy(Some(event))) else {
        return;
    };
    let empty = Object::new();
    let event = event.as_object().unwrap_or(&empty);
    let data = object_of(defined(event, "data")).unwrap_or(&empty);
    // A type that is not a string matches no handler.
    let kind = string(event, "type").unwrap_or("");
    if kind.starts_with("compaction/") {
        on_compaction(process, kind, data);
    } else if kind == "llm/retry" {
        on_model_retry(process, data);
    } else if kind == "turn/end" && record(data, "reason").is_some() {
        on_turn_end(process, data);
    } else if kind == "assistant/chunk" && record(data, "chunk").is_some() {
        on_assistant_chunk(process, data);
    } else if kind == "assistant/message" {
        on_assistant_message(process, data);
    } else if kind == "tool/call" {
        on_tool_start(process, params, event, data);
    } else if kind == "tool/result" && record(data, "message").is_some() {
        on_tool_result(process, params, event, data);
    }
}

fn on_compaction(process: &mut dyn NotificationProcess, kind: &str, data: &Object) {
    let ended = kind.ends_with("/end");
    let failure = if ended { string(data, "error") } else { None };
    let text = match failure {
        Some(failure) => format!(
            "Local Harness could not compact the conversation ({failure}); continuing with the full context."
        ),
        None if ended => "Local Harness compacted the conversation context.".to_string(),
        None => "Local Harness is compacting conversation context.".to_string(),
    };
    process.emit(progress(
        "local-harness-compaction".to_string(),
        RunProgressSource::Transcript,
        text,
    ));
    if ended
        && failure.is_none()
        && let Some(usage) = process.active().and_then(|state| state.last_usage)
    {
        process.emit(ProviderEvent::ContextUsage(
            usage.to_context_usage(Some(true)),
        ));
    }
}

fn on_model_retry(process: &mut dyn NotificationProcess, data: &Object) {
    let failure = record(data, "failure")
        .and_then(|failure| string(failure, "message"))
        .unwrap_or("model request failed");
    let attempt = number(data, "retry").unwrap_or(1.0);
    let limit = number(data, "maxRetries")
        .map(|limit| format!("/{}", js::number_to_string(limit)))
        .unwrap_or_default();
    process.emit(progress(
        "local-harness-retry".to_string(),
        RunProgressSource::Transcript,
        format!(
            "Local model request failed ({failure}); retrying {}{limit}…",
            js::number_to_string(attempt)
        ),
    ));
}

fn on_turn_end(process: &mut dyn NotificationProcess, data: &Object) {
    let Some(reason) = record(data, "reason") else {
        return;
    };
    let Some(state) = process.active() else {
        return;
    };
    match reason.get("kind") {
        Some(Value::String(kind)) if kind == "error" => {
            let empty = Object::new();
            let failure = record(reason, "error").unwrap_or(&empty);
            let message =
                string(failure, "message").unwrap_or("The Local Harness model request failed.");
            state.turn_failure = Some(format_model_request_failure(
                message,
                failure.get("code"),
                &state.request,
            ));
        }
        Some(Value::String(kind)) if kind == "blocked" => {
            state.turn_failure =
                Some("The Local Harness blocked this turn before completion.".to_string());
        }
        Some(Value::String(kind)) => state.stop_reason = Some(kind.clone()),
        _ => {}
    }
}

/// The reasoning to show once `text` is appended to what a block showed before: the latest
/// [`MAX_DISPLAY_REASONING_CHARS`] UTF-16 units, marked once when earlier text was dropped.
pub fn bounded_reasoning(previous_display: &str, text: &str) -> String {
    let previous = previous_display
        .strip_prefix(REASONING_TRUNCATED_PREFIX)
        .unwrap_or(previous_display);
    let combined = format!("{previous}{text}");
    if js::utf16_len(&combined) > MAX_DISPLAY_REASONING_CHARS {
        let limit = MAX_DISPLAY_REASONING_CHARS as i64;
        format!(
            "{REASONING_TRUNCATED_PREFIX}{}",
            js::slice(&combined, -limit, i64::MAX)
        )
    } else {
        combined
    }
}

fn on_assistant_chunk(process: &mut dyn NotificationProcess, data: &Object) {
    let Some(chunk) = record(data, "chunk") else {
        return;
    };
    let chunk_type = string(chunk, "type");
    if chunk_type == Some("text-delta")
        && let Some(text) = string(chunk, "text")
    {
        if let Some(state) = process.active() {
            state.text.push_str(text);
        }
        process.emit(ProviderEvent::AssistantDelta(text.to_string()));
    } else if chunk_type == Some("reasoning-delta")
        && let Some(text) = string(chunk, "text")
    {
        let step = js::number_to_string(number(data, "step").unwrap_or(0.0));
        let index = js::number_to_string(number(chunk, "index").unwrap_or(0.0));
        let Some(state) = process.active() else {
            return;
        };
        state.reasoning_event_count += 1;
        let key = format!("{step}:{index}");
        let previous = state.reasoning_text.get(&key).map_or("", String::as_str);
        let shown = bounded_reasoning(previous, text);
        state.reasoning_text.insert(key, shown.clone());
        let id = format!("local-reasoning-{}-{step}-{index}", state.session_id);
        process.emit(progress(id, RunProgressSource::Reasoning, shown));
    } else if chunk_type == Some("usage")
        && let Some(usage) = record(chunk, "usage")
    {
        process.emit_usage(usage);
    } else if chunk_type == Some("finish") {
        let kind = record(chunk, "reason").and_then(|reason| string(reason, "kind"));
        let replay = record(chunk, "replayState").and_then(|replay| record(replay, "response"));
        let replay_reason = replay.and_then(|replay| match string(replay, "stopReason") {
            Some("length") => Some("max-tokens"),
            other => other,
        });
        // An empty reason changes nothing.
        if let Some(stop_reason) = kind.or(replay_reason).filter(|reason| !reason.is_empty())
            && let Some(state) = process.active()
        {
            state.stop_reason = Some(stop_reason.to_string());
        }
    }
}

fn on_assistant_message(process: &mut dyn NotificationProcess, data: &Object) {
    if let Some(usage) = record(data, "usage") {
        process.emit_usage(usage);
    }
    // Some compatible servers send only a final message for a turn: take it when this window
    // streamed no text, without replaying a turn that did.
    let Some(state) = process.active() else {
        return;
    };
    if state.text_length() != state.window_start_text_length {
        return;
    }
    let Some(message) = record(data, "message") else {
        return;
    };
    let final_text = text_from_content(message.get("content").unwrap_or(&Value::Null));
    if !final_text.is_empty() {
        state.text.push_str(&final_text);
        process.emit(ProviderEvent::AssistantDelta(final_text));
    }
}

/// `String(primary ?? seq ?? fallback())` for a call id.
fn call_id_of(
    primary: Option<&Value>,
    seq: Option<&Value>,
    fallback: impl FnOnce() -> String,
) -> String {
    primary.or(seq).map_or_else(fallback, js_string)
}

fn on_tool_start(
    process: &mut dyn NotificationProcess,
    params: &Object,
    event: &Object,
    data: &Object,
) {
    let call_id = call_id_of(defined(data, "callId"), defined(event, "seq"), || {
        uuid::Uuid::new_v4().to_string()
    });
    let tool = defined(data, "name").map_or_else(|| "tool".to_string(), js_string);
    let raw = defined(data, "arguments").map_or_else(|| "{}".to_string(), js_string);
    // Malformed arguments stay empty.
    let args = ubume_json::parse(&raw)
        .map(|value| normalized_args(&value))
        .unwrap_or_default();
    let now = process.now_ms();
    let Some(state) = process.active() else {
        return;
    };
    let key = CallKey::new(params, call_id.as_str());
    // Only the harness that was asked for details sends them. A stream without them is read as
    // the reference reads it: one row for each call id.
    let row_id = if data.contains_key("details") {
        state.row_for_start(&key)
    } else {
        key.row_id()
    };
    state.tool_arguments.insert(
        key,
        KnownToolCall {
            tool: tool.clone(),
            arguments: args.clone(),
            started_at: now,
            row_id: row_id.clone(),
        },
    );
    state.tool_event_count += 1;
    let session_id = state.session_id.clone();
    trace(Channel::LocalStream, "harness.tool.call", || {
        let mut fields = Object::new();
        fields.insert("sessionId".into(), Value::from(session_id.as_str()));
        fields.insert("callId".into(), Value::from(call_id.as_str()));
        fields.insert("tool".into(), Value::from(tool.as_str()));
        fields.insert("arguments".into(), Value::Object(args.clone()));
        fields
    });
    let mut activity = tool_activity(row_id, command_from(&tool, &args), ToolStatus::Running, now);
    activity.details = details_of(data);
    process.emit(ProviderEvent::ToolActivity(activity));
}

fn on_tool_result(
    process: &mut dyn NotificationProcess,
    params: &Object,
    event: &Object,
    data: &Object,
) {
    let Some(message) = record(data, "message") else {
        return;
    };
    let empty = Object::new();
    let source = record(message, "source").unwrap_or(&empty);
    let call_id = call_id_of(defined(source, "callId"), defined(event, "seq"), || {
        "result".to_string()
    });
    let failed = record(data, "error").is_some();
    let content = text_from_content(message.get("content").unwrap_or(&Value::Null));
    let now = process.now_ms();
    let Some(state) = process.active() else {
        return;
    };
    let key = CallKey::new(params, call_id.as_str());
    let row_id = state.row_of(&key);
    let known = state.tool_arguments.remove(&key);
    state.ended_rows.insert(row_id.clone());
    state.tool_event_count += 1;
    let session_id = state.session_id.clone();
    trace(Channel::LocalStream, "harness.tool.result", || {
        let mut fields = Object::new();
        fields.insert("sessionId".into(), Value::from(session_id.as_str()));
        fields.insert("callId".into(), Value::from(call_id.as_str()));
        if let Some(known) = &known {
            fields.insert("tool".into(), Value::from(known.tool.as_str()));
        }
        fields.insert("failed".into(), Value::from(failed));
        fields.insert("content".into(), Value::from(content.as_str()));
        fields
    });
    let command = known.as_ref().map_or_else(
        || "Harness tool".to_string(),
        |known| command_from(&known.tool, &known.arguments),
    );
    let head = js::slice(&content, 0, 2_000);
    let summary = if !head.is_empty() {
        head.to_string()
    } else if failed {
        "Tool failed".to_string()
    } else {
        "Tool completed".to_string()
    };
    let mut activity = tool_activity(
        row_id,
        command,
        if failed {
            ToolStatus::Failed
        } else {
            ToolStatus::Completed
        },
        known.as_ref().map_or(now, |known| known.started_at),
    );
    activity.details = details_of(data);
    activity.completed_at = Tri::Value(now);
    activity.summary = Tri::Value(summary);
    activity.output = Some(content);
    process.emit(ProviderEvent::ToolActivity(activity));
}
