//! What a stored session must be to be opened: the shapes of earlier harness versions that are
//! brought up to date, the entries that are refused, and the ends of an interrupted turn.
//! References: `dsh-session-persistence` (coordinator), `dsh-session` (`index`, `repair`).
//!
//! Errors are the reference's messages.

use std::collections::HashMap;

use ubume_json::{Object, Value};

use super::codec::{safe_count, safe_integer};
use super::surface::is_eligible;
use crate::event::{Event, SurfaceOp};

/// `KNOWN_SESSION_EVENT_TYPES`: the kinds of entry this version understands.
const KNOWN: &[&str] = &[
    "agent-preset/selected",
    "agent/inbox/spliced",
    "approval/asked",
    "approval/decided",
    "approval/policy",
    "assistant/chunk",
    "assistant/message",
    "command/done",
    "command/run",
    "compaction/end",
    "compaction/prune",
    "compaction/start",
    "compaction/summary",
    "feedback/record",
    "goal/change",
    "hook/invoked",
    "hook/result",
    "llm/retry",
    "llm/retry-started",
    "model/selection",
    "permission/preset",
    "plan/mode",
    "request/context",
    "request/header",
    "sandbox/mode",
    "schedule/change",
    "session-log-deepseek/delivery-accepted",
    "session/end-seed",
    "session/title",
    "session/title-llm-request",
    "step/end",
    "step/start",
    "subagent/descriptor",
    "subagent/model-selection-policy",
    "team/member",
    "team/message/delivered",
    "team/message/queued",
    "team/task",
    "todo/write",
    "tool-workflow/agent-end",
    "tool-workflow/agent-start",
    "tool-workflow/run-end",
    "tool-workflow/run-start",
    "tool/call",
    "tool/code-dispatch",
    "tool/code-dispatch-start",
    "tool/result",
    "turn/end",
    "turn/start",
    "user/message",
    "web/deepseek-search-llm-request",
];

pub(super) fn is_known(kind: &str) -> bool {
    KNOWN.contains(&kind)
}

fn kind_of(event: &Value) -> &str {
    event.get("type").and_then(Value::as_str).unwrap_or("")
}

fn object<'a>(value: &'a Value, key: &str) -> Option<&'a Object> {
    value.get(key)?.as_object()
}

fn filled(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|text| !text.is_empty())
}

fn has_only(record: &Object, required: &[&str], optional: &[&str]) -> bool {
    record
        .keys()
        .all(|key| required.contains(&key.as_str()) || optional.contains(&key.as_str()))
        && required.iter().all(|key| record.contains_key(*key))
}

/// Entries of an abandoned format this version cannot replay.
pub(super) fn check_supported(events: &[Value], id: &str) -> Result<(), String> {
    let seq = |event: &Value| event.get("seq").map_or_else(String::new, Value::to_string);
    for kind in ["request/header-delta", "mode/set"] {
        if let Some(event) = events.iter().find(|event| kind_of(event) == kind) {
            return Err(format!(
                "session \"{id}\" contains unsupported legacy {kind} event at seq {}",
                seq(event)
            ));
        }
    }
    let fallback = events.iter().find(|event| {
        kind_of(event) == "request/header"
            && event.pointer("/data/reason").and_then(Value::as_str) == Some("fallback")
    });
    match fallback {
        Some(event) => Err(format!(
            "session \"{id}\" contains unsupported legacy request/header reason \"fallback\" at seq {}",
            seq(event)
        )),
        None => Ok(()),
    }
}

/// Brings entries of earlier harness versions up to date and checks their messages.
pub(super) fn upgrade(events: Vec<Value>, id: &str) -> Result<Vec<Value>, String> {
    check_supported(&events, id)?;
    let mut message_ids = HashMap::new();
    events
        .into_iter()
        .map(|mut event| {
            upgrade_turn_start(&mut event, id)?;
            upgrade_turn_end(&mut event, id)?;
            upgrade_steering(&mut event, id)?;
            upgrade_message(&mut event, id, &message_ids);
            let seq = safe_count(event.get("seq")).unwrap_or(0);
            check_message(&event, &format!("session event at seq {seq}"))?;
            let message = match kind_of(&event) {
                "user/message" => event.get("data"),
                _ => event.pointer("/data/message"),
            };
            if let Some(message_id) = message.and_then(|m| m.get("id")?.as_str()) {
                message_ids.insert(seq, message_id.to_string());
            }
            Ok(event)
        })
        .collect()
}

fn legacy_error(id: &str, event: &Value) -> String {
    format!(
        "session \"{id}\" contains malformed pre-react-loop {} at seq {}",
        kind_of(event),
        event.get("seq").map_or_else(String::new, Value::to_string)
    )
}

fn legacy_id(id: &str, event: &Value) -> Value {
    let seq = event.get("seq").map_or_else(String::new, Value::to_string);
    format!("legacy-message:{id}:{seq}").into()
}

fn upgrade_turn_start(event: &mut Value, id: &str) -> Result<(), String> {
    if kind_of(event) != "turn/start" {
        return Ok(());
    }
    let Some(data) = object(event, "data").filter(|data| data.contains_key("trigger")) else {
        return Ok(());
    };
    let trigger = data.get("trigger").and_then(Value::as_object);
    let turn = data.get("turn").cloned();
    if safe_integer(turn.as_ref()).is_none_or(|turn| turn < 1)
        || !has_only(data, &["turn", "trigger"], &[])
        || trigger.is_none_or(|trigger| filled(trigger.get("kind")).is_none())
    {
        return Err(legacy_error(id, event));
    }
    let mut upgraded = Object::new();
    upgraded.extend(turn.map(|turn| ("turn".to_string(), turn)));
    event["data"] = Value::Object(upgraded);
    Ok(())
}

fn upgrade_turn_end(event: &mut Value, id: &str) -> Result<(), String> {
    if kind_of(event) != "turn/end" {
        return Ok(());
    }
    let Some(data) = object(event, "data") else {
        return Ok(());
    };
    let malformed = || legacy_error(id, event);
    let reason = data.get("reason").and_then(Value::as_object);
    let (Some(turn), Some(reason)) = (safe_integer(data.get("turn")), reason) else {
        return Err(malformed());
    };
    let Some(kind) = reason.get("kind").and_then(Value::as_str) else {
        return Err(malformed());
    };
    if turn < 1 || !has_only(data, &["turn", "reason"], &[]) {
        return Err(malformed());
    }
    let bare = has_only(reason, &["kind"], &[]);
    let current = match kind {
        "completed" | "blocked" | "max-tokens" | "interrupted" if bare => return Ok(()),
        "completed" | "blocked" | "max-tokens" | "interrupted" => return Err(malformed()),
        "aborted" if reason.contains_key("reason") => return Ok(()),
        "aborted" if bare => ubume_json::json!({"kind": "aborted", "reason": {"kind": "legacy"}}),
        "disposed" if bare => {
            ubume_json::json!({"kind": "aborted", "reason": {"kind": "disposed"}})
        }
        "aborted" | "disposed" => return Err(malformed()),
        "error" if reason.contains_key("error") => return Ok(()),
        "error" => upgrade_failure(reason).ok_or_else(malformed)?,
        _ => return Ok(()),
    };
    event["data"]["reason"] = current;
    Ok(())
}

/// The reason of a turn that failed, from either of its two earlier forms.
fn upgrade_failure(reason: &Object) -> Option<Value> {
    safe_count(reason.get("step"))?;
    let failure = reason.get("failure").and_then(Value::as_object);
    if let Some(failure) = failure {
        let optional_number = |key: &str| failure.get(key).is_none_or(Value::is_number);
        if has_only(reason, &["kind", "step", "failure"], &[])
            && has_only(
                failure,
                &["message", "code"],
                &["status", "providerRetryAfterMs", "requestId"],
            )
            && failure["message"].is_string()
            && failure["code"].is_string()
            && optional_number("status")
            && optional_number("providerRetryAfterMs")
            && failure.get("requestId").is_none_or(Value::is_string)
        {
            return Some(ubume_json::json!({"kind": "error", "error": failure}));
        }
    }
    let code = reason.get("code");
    let keys: &[&str] = match code {
        None => &["kind", "step", "message"],
        Some(_) => &["kind", "step", "message", "code"],
    };
    if !has_only(reason, keys, &[]) || code.is_some_and(|code| !code.is_string()) {
        return None;
    }
    let message = reason.get("message")?.as_str()?;
    let code = code.and_then(Value::as_str).unwrap_or("UNKNOWN");
    Some(ubume_json::json!({"kind": "error", "error": {"message": message, "code": code}}))
}

fn upgrade_steering(event: &mut Value, id: &str) -> Result<(), String> {
    if kind_of(event) != "steering/message" {
        return Ok(());
    }
    let Some(data) = object(event, "data") else {
        return Err(legacy_error(id, event));
    };
    let whole_turn = safe_integer(data.get("turn")).is_some();
    let upgraded = match data.get("message").filter(|message| message.is_object()) {
        Some(message) if whole_turn && has_only(data, &["turn", "message"], &[]) => message.clone(),
        _ => {
            if !whole_turn || !has_only(data, &["turn", "content", "source"], &[]) {
                return Err(legacy_error(id, event));
            }
            let mut message = data.clone();
            message.shift_remove("turn");
            message.insert("id".into(), legacy_id(id, event));
            message.insert("role".into(), "user".into());
            Value::Object(message)
        }
    };
    event["type"] = "user/message".into();
    event["data"] = upgraded;
    Ok(())
}

/// Entries from before messages had identities.
fn upgrade_message(event: &mut Value, id: &str, message_ids: &HashMap<u64, String>) {
    let Some(data) = object(event, "data") else {
        return;
    };
    let has = |key: &str| data.contains_key(key);
    let mut upgraded = data.clone();
    match kind_of(event) {
        "user/message" => {
            if has("id") || has("role") || has("message") || !has("content") || !has("source") {
                return;
            }
            upgraded.insert("id".into(), legacy_id(id, event));
            upgraded.insert("role".into(), "user".into());
        }
        "assistant/message" => {
            if has("message") || !has("content") || !has("provenance") {
                return;
            }
            let content = upgraded.shift_remove("content").unwrap_or_default();
            let provenance = upgraded.shift_remove("provenance").unwrap_or_default();
            let mut source = provenance.as_object().cloned().unwrap_or_default();
            source.insert("kind".into(), "model".into());
            upgraded.insert(
                "message".into(),
                ubume_json::json!({
                    "id": legacy_id(id, event),
                    "role": "assistant",
                    "content": content,
                    "source": source,
                }),
            );
        }
        "tool/result" => {
            if has("message") || !has("callId") || !has("content") || !has("isError") {
                return;
            }
            let call_id = upgraded.shift_remove("callId").unwrap_or_default();
            let content = upgraded.shift_remove("content").unwrap_or_default();
            let is_error = upgraded.shift_remove("isError").unwrap_or_default();
            // A replacement keeps the identity of what it replaces.
            let replaced = event
                .get("surfaceOp")
                .filter(|op| op.get("op").and_then(Value::as_str) == Some("replace"))
                .and_then(|op| safe_count(op.get("start")));
            let message_id = match replaced {
                Some(start) => message_ids.get(&start).map(|id| Value::from(id.as_str())),
                None => Some(legacy_id(id, event)),
            };
            let mut message = Object::new();
            message.extend(message_id.map(|id| ("id".to_string(), id)));
            message.insert("role".into(), "user".into());
            message.insert(
                "content".into(),
                ubume_json::json!([{
                    "type": "tool-result",
                    "toolCallId": call_id,
                    "content": content,
                    "isError": is_error,
                }]),
            );
            message.insert(
                "source".into(),
                ubume_json::json!({"kind": "tool", "callId": call_id}),
            );
            upgraded.insert("message".into(), Value::Object(message));
        }
        _ => return,
    }
    event["data"] = Value::Object(upgraded);
}

/// The invariants a stored message needs to be replayed.
pub(super) fn check_message(event: &Value, subject: &str) -> Result<(), String> {
    let kind = kind_of(event);
    if !is_eligible(kind) {
        return Ok(());
    }
    let message = match kind {
        "user/message" => event.get("data"),
        _ => event.pointer("/data/message"),
    };
    let Some(message) = message.filter(|message| filled(message.get("id")).is_some()) else {
        return Err(format!("{subject} lacks an identified message"));
    };
    let role = match kind {
        "assistant/message" => "assistant",
        _ => "user",
    };
    if message.get("role").and_then(Value::as_str) != Some(role) {
        return Err(format!("{subject} message must have role \"{role}\""));
    }
    let Some(source) = message
        .get("source")
        .filter(|source| filled(source.get("kind")).is_some())
    else {
        return Err(format!("{subject} message has invalid source"));
    };
    let Some(content) = message.get("content").and_then(Value::as_array) else {
        return Err(format!("{subject} message has invalid content"));
    };
    let source_kind = source.get("kind").and_then(Value::as_str);
    if kind == "assistant/message" {
        if source_kind != Some("model") || !has_provider_model(Some(source)) {
            return Err(format!("{subject} message must have model source"));
        }
        return Ok(());
    }
    if kind != "tool/result" {
        return Ok(());
    }
    let call_id = filled(source.get("callId")).filter(|_| source_kind == Some("tool"));
    let Some(call_id) = call_id else {
        return Err(format!("{subject} message must have tool source"));
    };
    let [block] = content.as_slice() else {
        return Err(format!(
            "{subject} message must contain one tool-result block"
        ));
    };
    if block.get("type").and_then(Value::as_str) != Some("tool-result")
        || !block.get("content").is_some_and(Value::is_array)
    {
        return Err(format!(
            "{subject} message must contain one tool-result block"
        ));
    }
    if block.get("toolCallId").and_then(Value::as_str) != Some(call_id) {
        return Err(format!("{subject} message has mismatched tool call ids"));
    }
    Ok(())
}

fn has_provider_model(value: Option<&Value>) -> bool {
    value.is_some_and(|value| {
        filled(value.get("provider")).is_some() && filled(value.get("model")).is_some()
    })
}

/// A request header must say which model it was for, and its markers must match it.
pub(super) fn check_request_header(data: &Value, index: usize) -> Result<(), String> {
    let config = data.pointer("/header/config");
    if !has_provider_model(config) {
        return Err(format!(
            "seed request/header at index {index} lacks provider/model"
        ));
    }
    let effort = config.and_then(|config| config.get("reasoningEffort"));
    if effort.is_some() && filled(effort).is_none() {
        return Err(format!(
            "seed request/header at index {index} has an invalid reasoningEffort"
        ));
    }
    let Some(defaults) = data.pointer("/header/adapterDefaults") else {
        return Ok(());
    };
    let valid = defaults.as_object().is_some_and(|defaults| {
        defaults.iter().all(|(key, marker)| {
            matches!(key.as_str(), "reasoningEffort" | "maxTokens")
                && *marker == Value::Bool(true)
                && config.is_some_and(|config| config.get(key).is_some())
        })
    });
    if !valid {
        return Err(format!(
            "seed request/header at index {index} has invalid adapterDefaults"
        ));
    }
    Ok(())
}

/// The entry a stored line's value is, at position `index` of the log.
pub(super) fn to_event(value: &Value, index: usize) -> Result<Event, String> {
    let envelope = || format!("seed event at index {index} has an invalid event envelope");
    let record = value.as_object().ok_or_else(envelope)?;
    const KEYS: &[&str] = &[
        "type",
        "seq",
        "time",
        "data",
        "surfaceOp",
        "sourceEventSeqs",
        "ignorable",
    ];
    let known_keys = record.keys().all(|key| KEYS.contains(&key.as_str()));
    let kind = record.get("type").and_then(Value::as_str);
    let seq = safe_count(record.get("seq"));
    let time = safe_integer(record.get("time"));
    let ignorable = record.get("ignorable");
    let (true, Some(kind), Some(seq), Some(time), Some(data)) =
        (known_keys, kind, seq, time, record.get("data"))
    else {
        return Err(envelope());
    };
    if ignorable.is_some_and(|value| *value != Value::Bool(true)) {
        return Err(envelope());
    }
    if kind == "request/header" {
        check_request_header(data, index)?;
    }
    check_message(value, &format!("seed {kind} at index {index}"))?;
    if seq != index as u64 {
        return Err(format!(
            "seed event at index {index} has seq {seq} (expected {index}); seed must be contiguous from 0"
        ));
    }
    let surface = |message: String| format!("invalid seed event at index {index}: {message}");
    let op = record.get("surfaceOp");
    let sources = record.get("sourceEventSeqs");
    let surface_op = if !is_eligible(kind) {
        for (field, name) in [(op, "surfaceOp"), (sources, "sourceEventSeqs")] {
            if field.is_some() {
                return Err(surface(format!(
                    "session event \"{kind}\" is not surface-eligible and cannot carry {name}"
                )));
            }
        }
        None
    } else {
        Some(parse_surface_op(kind, op).map_err(surface)?)
    };
    let source_event_seqs = match sources {
        None => None,
        Some(list) => Some(
            list.as_array()
                .and_then(|list| list.iter().map(|seq| safe_count(Some(seq))).collect())
                .ok_or_else(|| {
                    surface(format!(
                        "session event \"{kind}\" sourceEventSeqs must densely contain non-negative safe integers"
                    ))
                })?,
        ),
    };
    Ok(Event {
        kind: kind.to_string(),
        seq,
        time: time as f64,
        data: data.clone(),
        source_event_seqs,
        surface_op,
        ignorable: ignorable.is_some(),
    })
}

fn parse_surface_op(kind: &str, op: Option<&Value>) -> Result<SurfaceOp, String> {
    let Some(op) = op else {
        return Err(format!(
            "session event \"{kind}\" is surface-eligible and requires a surfaceOp marker"
        ));
    };
    if op.as_str() == Some("append") {
        return Ok(SurfaceOp::Append);
    }
    let Some(record) = op.as_object() else {
        return Err(format!(
            "session event \"{kind}\" carries an invalid surfaceOp"
        ));
    };
    let start = safe_count(record.get("start"));
    let end = safe_count(record.get("end"));
    match (start, end) {
        (Some(start), Some(end))
            if record.len() == 3 && record.get("op").and_then(Value::as_str) == Some("replace") =>
        {
            Ok(SurfaceOp::Replace { start, end })
        }
        _ => Err(format!(
            "session event \"{kind}\" carries an invalid replace surfaceOp"
        )),
    }
}

/// The entries that end a turn the log leaves open: a result for every call without one, the
/// end of the step and the end of the turn. Each is the value of its line.
pub(super) fn closers(events: &[Value]) -> Result<Vec<Value>, String> {
    struct Call {
        id: Value,
        step: Option<Value>,
        started: Option<Value>,
    }
    let mut turn: Option<Option<Value>> = None;
    let mut step: Option<Option<Value>> = None;
    let mut pending: Vec<Call> = Vec::new();
    for event in events {
        let data = |path: &str| event.pointer(path).cloned();
        // These are read without looking first, so a log without them is refused here.
        let read = match kind_of(event) {
            "turn/start" => Some("turn"),
            "step/start" => Some("step"),
            "tool/call" => Some("callId"),
            _ => None,
        };
        if let Some(property) = read.filter(|_| event.get("data").is_none()) {
            return Err(format!(
                "TypeError: Cannot read properties of undefined (reading '{property}')"
            ));
        }
        match kind_of(event) {
            "turn/start" => {
                turn = Some(data("/data/turn"));
                step = None;
                pending.clear();
            }
            "turn/end" => {
                turn = None;
                step = None;
                pending.clear();
            }
            "step/start" => step = Some(data("/data/step")),
            "step/end" => {
                step = None;
                pending.clear();
            }
            "assistant/message" => {
                let content = event.pointer("/data/message/content");
                for block in content.and_then(Value::as_array).into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) != Some("tool-call") {
                        continue;
                    }
                    let call = Call {
                        id: block.get("id").cloned().unwrap_or_default(),
                        step: data("/data/step"),
                        started: None,
                    };
                    match pending.iter_mut().find(|other| other.id == call.id) {
                        Some(other) => *other = call,
                        None => pending.push(call),
                    }
                }
            }
            "tool/call" => {
                let id = data("/data/callId").unwrap_or_default();
                if let Some(call) = pending.iter_mut().find(|call| call.id == id) {
                    call.started = event.get("seq").cloned();
                }
            }
            "tool/result" => {
                let id = data("/data/message/source/callId").unwrap_or_default();
                pending.retain(|call| call.id != id);
            }
            _ => {}
        }
    }
    let (Some(turn), Some(last)) = (turn, events.last()) else {
        return Ok(Vec::new());
    };
    let next = safe_count(last.get("seq")).map_or(0, |seq| seq + 1);
    let time = last.get("time").cloned().unwrap_or_default();
    let mut closers: Vec<Value> = Vec::new();
    let close = |closers: &mut Vec<Value>, kind: &str, data: Object, rest: Vec<(&str, Value)>| {
        let mut event = Object::new();
        event.insert("type".into(), kind.into());
        event.insert("seq".into(), (next + closers.len() as u64).into());
        event.insert("time".into(), time.clone());
        event.insert("data".into(), Value::Object(data));
        event.extend(
            rest.into_iter()
                .map(|(key, value)| (key.to_string(), value)),
        );
        closers.push(Value::Object(event));
    };
    for call in pending {
        let id = super::codec::display(&call.id);
        let (text, name, code) = if call.started.is_some() {
            (
                "The tool call was interrupted after it was recorded, but no result was durably recorded. Its outcome is unknown. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.",
                "ToolOutcomeUnknownError",
                "TOOL_OUTCOME_UNKNOWN",
            )
        } else {
            (
                "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.",
                "ToolNotStartedError",
                "TOOL_NOT_STARTED",
            )
        };
        let seq = next + closers.len() as u64;
        let message = ubume_json::json!({
            "id": format!("interrupted-tool-result-{id}-{seq}"),
            "role": "user",
            "source": {"kind": "tool", "callId": call.id},
            "content": [{
                "type": "tool-result",
                "toolCallId": call.id,
                "isError": true,
                "content": [{"type": "text", "text": text}],
            }],
        });
        let mut data = Object::new();
        data.extend(turn.clone().map(|turn| ("turn".to_string(), turn)));
        data.extend(call.step.map(|step| ("step".to_string(), step)));
        data.insert("message".into(), message);
        data.insert(
            "error".into(),
            ubume_json::json!({"name": name, "code": code}),
        );
        let mut rest = vec![("surfaceOp", Value::from("append"))];
        if let Some(started) = call.started {
            rest.push(("sourceEventSeqs", Value::Array(vec![started])));
        }
        close(&mut closers, "tool/result", data, rest);
    }
    let mut boundary = Object::new();
    boundary.extend(turn.map(|turn| ("turn".to_string(), turn)));
    if let Some(step) = step {
        let mut data = boundary.clone();
        data.extend(step.map(|step| ("step".to_string(), step)));
        close(&mut closers, "step/end", data, Vec::new());
    }
    boundary.insert("reason".into(), ubume_json::json!({"kind": "interrupted"}));
    close(&mut closers, "turn/end", boundary, Vec::new());
    Ok(closers)
}
