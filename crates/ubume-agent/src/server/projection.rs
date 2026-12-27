//! What of an agent's events and tool calls Ubume gets to see: short texts for the screen, and
//! for its decisions the arguments that matter. Reference: `ubume-local-harness-bridge.js`.

use sha2::{Digest, Sha256};
use ubume_core::computer_use::browser::tools::{browser_description, is_browser_tool};
use ubume_json::{Object, Value, json, stringify};
use ubume_text::js;

/// The longest tool argument and the longest tool result shown, in UTF-16 units.
pub(crate) const MAX_TOOL_TEXT: usize = 2_000;

/// The longest error shown.
const MAX_ERROR_TEXT: usize = 4_000;

/// The longest arguments that are looked into for the screen.
const MAX_ARGUMENTS: usize = 1024 * 1024;

/// The tools a model with a small context window is offered.
const ESSENTIAL_TOOLS: [&str; 11] = [
    "bash",
    "read",
    "write",
    "edit",
    "glob",
    "grep",
    "todo_write",
    "exit_plan_mode",
    "job_list",
    "job_output",
    "job_kill",
];

/// The largest context window that gets only the essential tools.
pub const COMPACT_CONTEXT_WINDOW: u64 = 32_768;

/// Whether a model with a small context window is offered `tool`.
pub fn is_essential(tool: &str, vision: bool) -> bool {
    ESSENTIAL_TOOLS.contains(&tool) || (vision && tool == "read_image")
}

/// The first `limit` UTF-16 units of `text`. Half a character at the end is dropped, as
/// everywhere in this port.
fn cut(text: &str, limit: usize) -> &str {
    js::slice(text, 0, i64::try_from(limit).unwrap_or(i64::MAX))
}

/// `String(value ?? "")`, for the texts of errors.
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(_)) => "[object Object]".to_string(),
        Some(other) => stringify(other),
    }
}

/// Adds the text in `blocks`, the nested ones included, to `result` until `left` UTF-16 units
/// are used up.
fn preview(blocks: Option<&Value>, left: &mut usize, result: &mut String) {
    for block in blocks.and_then(Value::as_array).into_iter().flatten() {
        if *left == 0 {
            break;
        }
        if let Some(text) = block.get("text").and_then(Value::as_str) {
            result.push_str(cut(text, *left));
            *left = left.saturating_sub(js::utf16_len(text));
        } else {
            preview(block.get("content"), left, result);
        }
    }
}

/// The text parts of a message, the nested ones included.
fn output_content(blocks: Option<&Value>) -> Vec<Value> {
    let mut found = Vec::new();
    for block in blocks.and_then(Value::as_array).into_iter().flatten() {
        let kind = block.get("type").and_then(Value::as_str);
        if matches!(kind, Some("text" | "output_text"))
            && block.get("text").is_some_and(Value::is_string)
        {
            found.push(block.clone());
        } else {
            found.extend(output_content(block.get("content")));
        }
    }
    found
}

/// The arguments of a call as the screen shows them, as JSON text. For a browser tool that is
/// a description, because what is typed may be secret. Anything unusual shows nothing.
pub fn display_arguments(raw: Option<&Value>, tool: &str) -> String {
    let parsed;
    let arguments = match raw {
        Some(Value::String(text)) => {
            if js::utf16_len(text) > MAX_ARGUMENTS {
                return "{}".into();
            }
            let Ok(value) = ubume_json::parse(text) else {
                return "{}".into();
            };
            parsed = value;
            &parsed
        }
        Some(value) => value,
        None => return "{}".into(),
    };
    let empty = Object::new();
    let arguments = match arguments {
        Value::Object(record) => record,
        Value::Array(_) => &empty,
        _ => return "{}".into(),
    };
    if is_browser_tool(tool) {
        return stringify(&json!({ "description": browser_description(tool, arguments) }));
    }
    let shown: Object = ["command", "path", "file_path"]
        .into_iter()
        .filter_map(|key| Some((key, arguments.get(key)?.as_str()?)))
        .map(|(key, text)| (key.to_string(), cut(text, MAX_TOOL_TEXT).into()))
        .collect();
    stringify(&Value::Object(shown))
}

/// The arguments Ubume may decide by.
const POLICY_KEYS: [&str; 13] = [
    "command",
    "path",
    "file_path",
    "old_path",
    "new_path",
    "cwd",
    "workdir",
    "directory",
    "target",
    "dest",
    "destination",
    "src",
    "source",
];

/// JSON with the keys of every record in the order of their UTF-16 units.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(entries) => {
            let entries: Vec<String> = entries.iter().map(canonical_json).collect();
            format!("[{}]", entries.join(","))
        }
        Value::Object(record) => {
            let mut keys: Vec<&String> = record.keys().collect();
            keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
            let entries: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    let name = stringify(&Value::from(key.as_str()));
                    format!("{name}:{}", canonical_json(&record[key]))
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => stringify(other),
    }
}

/// The arguments sent along when Ubume is asked whether a call may run: the paths and the
/// command, and a digest of everything, so that an answer for "this call again" fits no other.
/// Browser tools are decided by all their arguments.
pub fn policy_arguments(arguments: &Value, tool: &str) -> Value {
    let empty = Object::new();
    let record = match arguments {
        Value::Object(record) => record,
        Value::Array(_) => &empty,
        _ => return Value::Object(empty),
    };
    if is_browser_tool(tool) {
        return arguments.clone();
    }
    let mut forwarded: Object = POLICY_KEYS
        .iter()
        .filter_map(|key| Some((*key, record.get(*key)?)))
        .filter(|(_, value)| value.is_string())
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect();
    let digest = Sha256::digest(canonical_json(arguments).as_bytes());
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    forwarded.insert("_argsDigest".into(), digest.into());
    Value::Object(forwarded)
}

/// Copies the fields `keys` of `from` that are there.
fn pick(from: &Value, keys: &[&str]) -> Object {
    keys.iter()
        .filter_map(|key| Some(((*key).to_string(), from.get(*key)?.clone())))
        .collect()
}

/// Passes on what the call or result was logged with for its row, which is only there when
/// Ubume asked for it.
fn with_details(mut shown: Object, data: &Value) -> Object {
    if let Some(details) = data.get("details") {
        shown.insert("details".into(), details.clone());
    }
    shown
}

/// Whether the result in `data` is that of a call that failed. A failure without a code says so
/// only inside the message, of which [`project`] keeps the text alone.
pub(super) fn call_failed(data: &Value) -> bool {
    let content = data["message"]["content"].as_array();
    content.is_some_and(|blocks| blocks.iter().any(|block| block["isError"] == true))
}

/// An event as Ubume gets it, or `None` for one it has no use for. `seq` is the event's place
/// in the log.
pub fn project(kind: &str, seq: u64, data: &Value) -> Option<Value> {
    if kind.starts_with("compaction/") {
        return Some(match data.get("error") {
            None => json!({ "type": kind }),
            Some(error) => {
                let error = if error.is_null() {
                    "null".to_string()
                } else {
                    text_of(Some(error))
                };
                json!({ "type": kind, "data": { "error": cut(&error, MAX_ERROR_TEXT) } })
            }
        });
    }
    let null = Value::Null;
    let field = |key: &str| data.get(key).unwrap_or(&null);
    let error_text =
        |failure: &Value| cut(&text_of(failure.get("message")), MAX_ERROR_TEXT).to_string();
    match kind {
        "turn/end" => {
            let reason = field("reason");
            let mut shown = pick(reason, &["kind"]);
            if let Some(error) = reason.get("error").filter(|error| !error.is_null()) {
                let mut failure = Object::new();
                failure.insert("message".into(), error_text(error).into());
                if let Some(code) = error.get("code").filter(|code| code.is_string()) {
                    failure.insert("code".into(), code.clone());
                }
                shown.insert("error".into(), Value::Object(failure));
            }
            Some(json!({ "type": kind, "data": { "reason": shown } }))
        }
        "llm/retry" => {
            let mut shown = pick(data, &["retry", "maxRetries", "delayMs"]);
            let mut failure = Object::new();
            failure.insert("message".into(), error_text(field("failure")).into());
            failure.extend(pick(field("failure"), &["code"]));
            shown.insert("failure".into(), Value::Object(failure));
            Some(json!({ "type": kind, "data": shown }))
        }
        "assistant/chunk" => {
            let chunk = field("chunk");
            match chunk.get("type").and_then(Value::as_str)? {
                "finish" => {
                    let mut shown = pick(chunk, &["type", "reason"]);
                    let response = chunk
                        .get("replayState")
                        .and_then(|state| state.get("response"))
                        .unwrap_or(&null);
                    shown.insert(
                        "replayState".into(),
                        json!({ "response": pick(response, &["stopReason"]) }),
                    );
                    Some(json!({ "type": kind, "data": { "chunk": shown } }))
                }
                "text-delta" | "reasoning-delta" | "usage" => {
                    Some(json!({ "type": kind, "data": pick(data, &["step", "chunk"]) }))
                }
                _ => None,
            }
        }
        "assistant/message" => {
            let mut shown = pick(data, &["usage"]);
            let content = output_content(field("message").get("content"));
            shown.insert("message".into(), json!({ "content": content }));
            Some(json!({ "type": kind, "data": shown }))
        }
        "tool/call" => {
            let mut shown = pick(data, &["callId", "name"]);
            let name = field("name").as_str().unwrap_or("");
            let arguments = display_arguments(data.get("arguments"), name);
            shown.insert("arguments".into(), arguments.into());
            let shown = with_details(shown, data);
            Some(json!({ "type": kind, "seq": seq, "data": shown }))
        }
        "tool/result" => {
            let message = field("message");
            let summary = field("meta").get("browserSummary").and_then(Value::as_str);
            let text = match summary {
                Some(summary) => cut(summary, 500).to_string(),
                None => {
                    let mut text = String::new();
                    let mut left = MAX_TOOL_TEXT;
                    preview(message.get("content"), &mut left, &mut text);
                    text
                }
            };
            let source = pick(message.get("source").unwrap_or(&null), &["callId"]);
            let mut shown = Object::new();
            shown.insert(
                "message".into(),
                json!({ "source": source, "content": [{ "type": "text", "text": text }] }),
            );
            if !field("error").is_null() {
                shown.insert("error".into(), json!({ "message": "Tool failed" }));
            }
            let shown = with_details(shown, data);
            Some(json!({ "type": kind, "seq": seq, "data": shown }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference's `bridge.test.ts` case.
    #[test]
    fn paths_and_command_are_forwarded_with_a_digest_of_the_full_arguments() {
        let sent = |arguments: Value| policy_arguments(&arguments, "write");
        assert_eq!(
            sent(json!({
                "command": "git status",
                "path": "src/app.tsx",
                "content": "x".repeat(100_000),
            })),
            json!({
                "command": "git status",
                "path": "src/app.tsx",
                "_argsDigest": "0779d527a0704efc96b3086a86c4aa1e8619f20791de396580a46bc4a3b07f7e",
            })
        );
        assert_ne!(
            sent(json!({ "path": "src/app.tsx", "content": "a" })),
            sent(json!({ "path": "src/app.tsx", "content": "b" }))
        );
        let wide = sent(json!({
            "cwd": "/a", "workdir": "/b", "directory": "/c", "target": "/d", "dest": "/e",
            "destination": "/f", "src": "/g", "source": "/h", "other": "x",
        }));
        let mut names: Vec<&String> = wide.as_object().unwrap().keys().collect();
        names.sort();
        assert_eq!(
            names,
            [
                "_argsDigest",
                "cwd",
                "dest",
                "destination",
                "directory",
                "source",
                "src",
                "target",
                "workdir",
            ]
        );
    }
}
