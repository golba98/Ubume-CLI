//! Opt-in input, Local stream, model-state and update-check diagnostics sharing a best-effort
//! writer. Each channel keeps its flags, destination and record format; Local content fields
//! need a separate opt-in to escape redaction.
//!
//! | Channel | On when | File |
//! |---|---|---|
//! | input | `UBUME_DEBUG_INPUT=1` | `UBUME_DEBUG_INPUT_LOG`, else `~/.ubume-input-debug.log` |
//! | Local stream | `UBUME_DEBUG_LOCAL_STREAM=1` | `UBUME_DEBUG_LOCAL_STREAM_FILE`, else `<data>/debug/local-stream.jsonl` |
//! | update check | `UBUME_DEBUG_UPDATE_CHECK=1` | `UBUME_DEBUG_UPDATE_CHECK_FILE`, else `<data>/debug/update-check.jsonl` |
//! | model state | `UBUME_RENDER_DEBUG=1` or `UBUME_DEBUG_MODEL_STATE=1` | `UBUME_RENDER_DEBUG_FILE`, else `UBUME_DEBUG_MODEL_STATE_LOG`, else the render log |

use std::sync::{Arc, Mutex};

use ubume_json::{Object, Value};
use ubume_text::js;

use super::record::{Timebase, append_debug_text, json_line, spread};
use crate::host::Host;
use crate::path::Flavor;
use crate::workspace::app_data::{resolve_ubume_data_dir, resolve_ubume_debug_log_path};

/// Where one channel writes, when it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Destination {
    path: String,
    create_parent: bool,
}

/// The input, Local stream, update-check and model-state diagnostic channels of one process.
pub struct DebugLog {
    timebase: Arc<Timebase>,
    flavor: Flavor,
    input: Option<Destination>,
    local_stream: Option<Destination>,
    local_stream_content: bool,
    update_check: Option<Destination>,
    model_state: Option<Destination>,
    input_sequence: Mutex<u64>,
    model_state_sequence: Mutex<u64>,
}

fn data_debug_file(host: &Host, name: &str) -> String {
    host.join(&[&resolve_ubume_data_dir(host), "debug", name])
}

impl DebugLog {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> DebugLog {
        let env = &host.env;
        let on = |name: &str| env.get(name) == Some("1");
        let input = on("UBUME_DEBUG_INPUT").then(|| Destination {
            path: match env.get("UBUME_DEBUG_INPUT_LOG") {
                Some(path) if !path.is_empty() => path.to_string(),
                _ => host.join(&[&host.home, ".ubume-input-debug.log"]),
            },
            create_parent: false,
        });
        let local_stream = on("UBUME_DEBUG_LOCAL_STREAM").then(|| Destination {
            path: env
                .get_trimmed("UBUME_DEBUG_LOCAL_STREAM_FILE")
                .map_or_else(
                    || data_debug_file(host, "local-stream.jsonl"),
                    str::to_string,
                ),
            create_parent: true,
        });
        let update_check = on("UBUME_DEBUG_UPDATE_CHECK").then(|| Destination {
            path: env
                .get_trimmed("UBUME_DEBUG_UPDATE_CHECK_FILE")
                .map_or_else(
                    || data_debug_file(host, "update-check.jsonl"),
                    str::to_string,
                ),
            create_parent: true,
        });
        let model_state =
            (on("UBUME_RENDER_DEBUG") || on("UBUME_DEBUG_MODEL_STATE")).then(|| Destination {
                path: env
                    .get_trimmed("UBUME_RENDER_DEBUG_FILE")
                    .or_else(|| env.get_trimmed("UBUME_DEBUG_MODEL_STATE_LOG"))
                    .map_or_else(|| resolve_ubume_debug_log_path(host), str::to_string),
                create_parent: true,
            });
        DebugLog {
            timebase,
            flavor: host.flavor(),
            input,
            local_stream,
            local_stream_content: on("UBUME_DEBUG_LOCAL_STREAM_CONTENT"),
            update_check,
            model_state,
            input_sequence: Mutex::new(0),
            model_state_sequence: Mutex::new(0),
        }
    }

    /// Whether input diagnostics are written.
    pub fn input_enabled(&self) -> bool {
        self.input.is_some()
    }

    /// Whether Local stream diagnostics are written.
    pub fn local_stream_enabled(&self) -> bool {
        self.local_stream.is_some()
    }

    /// Whether update-check diagnostics are written.
    pub fn update_check_enabled(&self) -> bool {
        self.update_check.is_some()
    }

    /// Whether model-state diagnostics are written.
    pub fn model_state_enabled(&self) -> bool {
        self.model_state.is_some()
    }

    fn write(&self, destination: &Destination, record: Object) {
        append_debug_text(
            &destination.path,
            &json_line(record),
            destination.create_parent,
            self.flavor,
        );
    }

    /// Writes `{ts, seq, event, ...details}` to `destination`, numbering records per channel.
    fn write_sequenced(
        &self,
        destination: &Destination,
        sequence: &Mutex<u64>,
        event: &str,
        details: Object,
    ) {
        let Some(ts) = self.timebase.iso_now() else {
            return;
        };
        let mut sequence = sequence
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *sequence += 1;
        let mut record = Object::new();
        record.insert("ts".into(), Value::from(ts));
        record.insert("seq".into(), Value::from(*sequence));
        record.insert("event".into(), Value::from(event));
        spread(&mut record, details);
        self.write(destination, record);
    }

    /// Writes an input diagnostic record, numbered on the input channel's own sequence.
    pub fn trace_input_debug(&self, event: &str, details: Object) {
        if let Some(destination) = &self.input {
            self.write_sequenced(destination, &self.input_sequence, event, details);
        }
    }

    /// Writes a Local stream record. Content-shaped fields are redacted unless
    /// `UBUME_DEBUG_LOCAL_STREAM_CONTENT=1`.
    pub fn trace_local_stream(&self, event: &str, details: Object) {
        let Some(destination) = &self.local_stream else {
            return;
        };
        let Some(ts) = self.timebase.iso_now() else {
            return;
        };
        let details = if self.local_stream_content {
            details
        } else {
            redact_details(details)
        };
        let mut record = Object::new();
        record.insert("ts".into(), Value::from(ts));
        record.insert("event".into(), Value::from(event));
        spread(&mut record, details);
        self.write(destination, record);
    }

    /// Writes an update-check record. Failures are never shown in the app.
    pub fn trace_update_check(&self, event: &str, details: Object) {
        let Some(destination) = &self.update_check else {
            return;
        };
        let Some(ts) = self.timebase.iso_now() else {
            return;
        };
        let mut record = Object::new();
        record.insert("ts".into(), Value::from(ts));
        record.insert("event".into(), Value::from(event));
        spread(&mut record, details);
        self.write(destination, record);
    }

    /// Writes a provider and model snapshot; callers supply only fields safe to log.
    pub fn trace_model_state_debug(&self, event: &str, details: Object) {
        if let Some(destination) = &self.model_state {
            self.write_sequenced(destination, &self.model_state_sequence, event, details);
        }
    }
}

/// Whether a field named `key` may hold response or prompt text: it names raw text, content,
/// reasoning, analysis, tool arguments or a prompt, in any letter case.
fn is_sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "raw",
        "content",
        "reasoning",
        "analysis",
        "arguments",
        "prompt",
    ]
    .iter()
    .any(|word| key.contains(word))
}

fn redact_value(value: Value, key: &str) -> Value {
    match value {
        Value::String(text) if is_sensitive_key(key) => {
            Value::from(format!("[redacted:{} chars]", js::utf16_len(&text)))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_value(item, key))
                .collect(),
        ),
        Value::Object(map) => Value::Object(redact_details(map)),
        other => other,
    }
}

/// Replaces every string under a content-shaped key, at any depth, with its length:
/// `[redacted:16 chars]`. Items of an array count as being under the array's key.
pub fn redact_details(details: Object) -> Object {
    details
        .into_iter()
        .map(|(key, value)| {
            let value = redact_value(value, &key);
            (key, value)
        })
        .collect()
}

/// What can be said about the terminal's input stream, read without changing it. `None` is an
/// unknown value, written as `null`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StdinDebugState {
    /// Whether the stream is a terminal.
    pub is_tty: Option<bool>,
    /// Whether the terminal is in raw mode.
    pub is_raw: Option<bool>,
    /// Whether the stream can still be read.
    pub readable: Option<bool>,
    /// Whether the stream has been closed.
    pub destroyed: Option<bool>,
    /// Whether reading is paused.
    pub paused: Option<bool>,
}

impl StdinDebugState {
    /// The state as the diagnostic fields `isTTY`, `isRaw`, `readable`, `destroyed` and
    /// `paused`.
    pub fn fields(&self) -> Object {
        let mut fields = Object::new();
        for (name, value) in [
            ("isTTY", self.is_tty),
            ("isRaw", self.is_raw),
            ("readable", self.readable),
            ("destroyed", self.destroyed),
            ("paused", self.paused),
        ] {
            fields.insert(name.into(), value.map_or(Value::Null, Value::from));
        }
        fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    #[test]
    fn sensitive_keys_match_in_any_ascii_case_only() {
        for key in [
            "raw",
            "RAW",
            "rawText",
            "MyContent",
            "reasoning_text",
            "ARGUMENTS",
            "myPrompt",
        ] {
            assert!(is_sensitive_key(key), "{key}");
        }
        // A non-ASCII letter never matches its ASCII look-alike: `ſ` is not `s`.
        for key in ["", "model", "finish_reason", "ANALY\u{17f}IS", "r a w"] {
            assert!(!is_sensitive_key(key), "{key}");
        }
    }

    #[test]
    fn redaction_reaches_nested_objects_and_array_items() {
        let details = json!({
            "raw": "private response",
            "choices": [{"content": "secret text", "finish_reason": "stop"}],
            "prompt": ["😀", 3, {"x": "y"}],
            "content": {"inner": "kept"},
        });
        let Value::Object(details) = details else {
            unreachable!()
        };
        assert_eq!(
            Value::Object(redact_details(details)),
            json!({
                "raw": "[redacted:16 chars]",
                "choices": [{"content": "[redacted:11 chars]", "finish_reason": "stop"}],
                "prompt": ["[redacted:2 chars]", 3, {"x": "y"}],
                "content": {"inner": "kept"},
            })
        );
    }

    #[test]
    fn stdin_state_writes_unknowns_as_null() {
        let state = StdinDebugState {
            is_tty: Some(true),
            paused: Some(false),
            ..StdinDebugState::default()
        };
        assert_eq!(
            Value::Object(state.fields()),
            json!({"isTTY": true, "isRaw": null, "readable": null, "destroyed": null, "paused": false})
        );
    }
}
