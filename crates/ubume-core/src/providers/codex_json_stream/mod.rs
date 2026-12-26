//! Reads the JSON events `codex exec --experimental-json` writes, one line at a time, and
//! turns them into assistant text, progress, tool activity and the run's outcome.
//!
//! Codex sends the whole text of an item each time it changes; the parser keeps what it has
//! reported per item and reports only what was appended.
//!
//! Field values of the wrong JSON type are shown as JavaScript's `String(value)` would show
//! them: the reference hands such values on unchanged, which the typed reports here cannot
//! carry. Where the reference reads a property of `null` or `undefined` (an item event
//! without an item, a to-do list without items), [`CodexJsonStreamParser::feed_line`] returns
//! the reference's error message.

mod js_value;

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use ubume_json::Tri;
use ubume_text::{js, normalize_line_breaks};

use self::js_value::{JsValue, get_optional, is_nullish, or_else, to_js_string, truthy};
use crate::clock::Clock;
use crate::providers::types::{BackendProgressUpdate, ProviderEvent};
use crate::session::types::{RunProgressSource, RunToolActivity, ToolStatus};

/// One report from the parser, in the order the reference calls its handlers.
#[derive(Debug, Clone, PartialEq)]
pub enum CodexJsonEvent {
    /// The Codex thread id, to resume the conversation later.
    ThreadStarted(String),
    /// Newly appended assistant text.
    AssistantDelta(String),
    /// The final answer, reported once when the turn completes.
    FinalAnswerObserved(String),
    Progress(BackendProgressUpdate),
    ToolActivity(RunToolActivity),
}

impl CodexJsonEvent {
    /// The same report as a provider event; `None` for the thread id, which the run keeps
    /// for itself.
    pub fn into_provider_event(self) -> Option<ProviderEvent> {
        match self {
            CodexJsonEvent::ThreadStarted(_) => None,
            CodexJsonEvent::AssistantDelta(text) => Some(ProviderEvent::AssistantDelta(text)),
            CodexJsonEvent::FinalAnswerObserved(text) => {
                Some(ProviderEvent::FinalAnswerObserved(text))
            }
            CodexJsonEvent::Progress(update) => Some(ProviderEvent::Progress(update)),
            CodexJsonEvent::ToolActivity(activity) => Some(ProviderEvent::ToolActivity(activity)),
        }
    }
}

/// An item id as a JavaScript `Map` tells keys apart: by type and value, and every object a
/// key of its own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ItemKey {
    Undefined,
    Null,
    Bool(bool),
    /// The bits of the number, with -0 read as 0.
    Number(u64),
    String(String),
    Unique(u64),
}

/// Per-run state of the Codex JSON event stream.
#[derive(Debug, Default)]
pub struct CodexJsonStreamParser {
    assistant_text_by_id: HashMap<ItemKey, String>,
    progress_text_by_id: HashMap<ItemKey, String>,
    tool_activity_by_id: HashMap<ItemKey, RunToolActivity>,
    saw_event: bool,
    final_response: String,
    final_answer_observed: bool,
    failure_message: Option<String>,
    next_unique: u64,
}

static SPACE_BEFORE_NEWLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t]+\n").expect("a valid pattern"));

/// Line breaks normalized, spaces before them dropped, trimmed; `None` when nothing is left.
fn normalize_progress_text(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let normalized = normalize_line_breaks(text);
    let normalized = SPACE_BEFORE_NEWLINE.replace_all(&normalized, "\n");
    let trimmed = js::trim(&normalized);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// A text field as a string: missing or `null` reads as empty.
fn text_of(value: Option<&JsValue>) -> String {
    match or_else(value) {
        None => String::new(),
        Some(JsValue::String(text)) => text.clone(),
        Some(other) => to_js_string(Some(other)),
    }
}

/// A progress summary taken from a field: nothing when the field is falsy.
fn summary_of(value: Option<&JsValue>) -> Option<String> {
    truthy(value).then(|| text_of(value))
}

fn first_meaningful_line(text: Option<&JsValue>) -> Option<String> {
    let text = summary_of(text)?;
    normalize_line_breaks(&text)
        .split('\n')
        .map(js::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// The reference's error for reading a property of `null` or `undefined`.
fn not_an_object(value: Option<&JsValue>, expression: &str) -> String {
    let what = if value.is_none() { "undefined" } else { "null" };
    format!("{what} is not an object (evaluating '{expression}')")
}

/// What `value.length` reads for a list the reference expects to be an array.
fn list_length(value: &JsValue) -> Option<JsValue> {
    match value {
        JsValue::Array(items) => Some(JsValue::Number(items.len() as f64)),
        JsValue::String(text) => Some(JsValue::Number(js::utf16_len(text) as f64)),
        JsValue::Object(map) => map.get("length").cloned(),
        _ => None,
    }
}

fn command_summary(item: &JsValue) -> String {
    if let Some(line) = first_meaningful_line(item.get("aggregated_output")) {
        return line;
    }
    let exit_code = item.get("exit_code");
    if !is_nullish(exit_code) {
        return format!("Exit code {}", to_js_string(exit_code));
    }
    if status_is(item, "failed") {
        "Failed".to_string()
    } else if status_is(item, "completed") {
        "Completed".to_string()
    } else {
        "Running".to_string()
    }
}

fn todo_summary(item: &JsValue) -> Result<Option<String>, String> {
    let items = item.get("items");
    let Some(list) = or_else(items) else {
        return Err(not_an_object(items, "item.items.length"));
    };
    if !truthy(list_length(list).as_ref()) {
        return Ok(None);
    }
    let JsValue::Array(entries) = list else {
        return Err("item.items.filter is not a function".to_string());
    };
    let mut completed = 0;
    for entry in entries {
        if is_nullish(Some(entry)) {
            return Err(not_an_object(Some(entry), "entry.completed"));
        }
        if truthy(entry.get("completed")) {
            completed += 1;
        }
    }
    let total = entries.len();
    Ok(Some(
        match entries.iter().find(|entry| !truthy(entry.get("completed"))) {
            Some(next) => format!(
                "Todo {completed}/{total}: {}",
                to_js_string(next.get("text"))
            ),
            None => format!("Todo {completed}/{total}: all tasks complete"),
        },
    ))
}

fn file_change_summary(item: &JsValue) -> Result<Option<String>, String> {
    let changes = item.get("changes");
    let Some(list) = or_else(changes) else {
        return Err(not_an_object(changes, "item.changes.length"));
    };
    let length = list_length(list);
    if !truthy(length.as_ref()) {
        return Ok(None);
    }
    let first = match list {
        JsValue::Array(entries) => entries.first().cloned(),
        JsValue::String(text) => text
            .chars()
            .next()
            .map(|scalar| JsValue::String(scalar.to_string())),
        _ => return Err("item.changes is not iterable".to_string()),
    };
    if length == Some(JsValue::Number(1.0)) && truthy(first.as_ref()) {
        let first = first.as_ref();
        let verb = match get_optional(first, "kind") {
            Some(JsValue::String(kind)) if kind == "add" => "Created",
            Some(JsValue::String(kind)) if kind == "delete" => "Deleted",
            _ => "Updated",
        };
        return Ok(Some(format!(
            "{verb} {}",
            to_js_string(get_optional(first, "path"))
        )));
    }
    Ok(Some(format!(
        "Applied {} file changes",
        to_js_string(length.as_ref())
    )))
}

/// The tool status for an item status; one the reference does not know reads as done.
fn tool_status(status: Option<&JsValue>) -> ToolStatus {
    match status {
        Some(JsValue::String(status)) => match status.as_str() {
            "in_progress" | "running" => ToolStatus::Running,
            "failed" => ToolStatus::Failed,
            "declined" => ToolStatus::Declined,
            _ => ToolStatus::Completed,
        },
        _ => ToolStatus::Completed,
    }
}

fn status_is(item: &JsValue, wanted: &str) -> bool {
    matches!(item.get("status"), Some(JsValue::String(status)) if status == wanted)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Started,
    Updated,
    Completed,
}

impl CodexJsonStreamParser {
    /// A parser for one run.
    pub fn new() -> CodexJsonStreamParser {
        CodexJsonStreamParser::default()
    }

    fn key(&mut self, value: Option<&JsValue>) -> ItemKey {
        match value {
            None => ItemKey::Undefined,
            Some(JsValue::Null) => ItemKey::Null,
            Some(JsValue::Bool(value)) => ItemKey::Bool(*value),
            Some(JsValue::Number(value)) => {
                ItemKey::Number(if *value == 0.0 { 0 } else { value.to_bits() })
            }
            Some(JsValue::String(text)) => ItemKey::String(text.clone()),
            Some(JsValue::Array(_) | JsValue::Object(_)) => {
                self.next_unique += 1;
                ItemKey::Unique(self.next_unique)
            }
        }
    }

    fn emit_progress(
        &mut self,
        key: &ItemKey,
        id: &str,
        source: RunProgressSource,
        summary: Option<String>,
        emit: &mut dyn FnMut(CodexJsonEvent),
    ) {
        let Some(next) = normalize_progress_text(summary.as_deref().unwrap_or("")) else {
            return;
        };
        if self.progress_text_by_id.get(key) == Some(&next) {
            return;
        }
        self.progress_text_by_id.insert(key.clone(), next.clone());
        emit(CodexJsonEvent::Progress(BackendProgressUpdate {
            id: id.to_string(),
            source,
            text: next,
        }));
    }

    fn emit_assistant_text(
        &mut self,
        key: ItemKey,
        next: String,
        emit: &mut dyn FnMut(CodexJsonEvent),
    ) {
        let previous = self
            .assistant_text_by_id
            .insert(key, next.clone())
            .unwrap_or_default();
        self.final_response = next.clone();
        if next.is_empty() {
            return;
        }
        if previous.is_empty() {
            emit(CodexJsonEvent::AssistantDelta(next));
            return;
        }
        if let Some(delta) = next.strip_prefix(previous.as_str())
            && !delta.is_empty()
        {
            emit(CodexJsonEvent::AssistantDelta(delta.to_string()));
        }
    }

    fn tool_activity(
        item: &JsValue,
        kind: &str,
        phase: Phase,
        started_at: f64,
        clock: &dyn Clock,
    ) -> RunToolActivity {
        let id = to_js_string(item.get("id"));
        let mut activity = RunToolActivity {
            authorization: None,
            id,
            command: String::new(),
            status: ToolStatus::Running,
            started_at,
            completed_at: Tri::Null,
            summary: Tri::Absent,
            output: None,
            output_truncated: None,
            stream_seq: None,
            details: Default::default(),
        };
        match kind {
            "command_execution" => {
                activity.command = to_js_string(item.get("command"));
                activity.status = tool_status(item.get("status"));
                if activity.status != ToolStatus::Running {
                    activity.completed_at = Tri::Value(clock.now_ms());
                    activity.summary = Tri::Value(command_summary(item));
                }
                activity.output =
                    or_else(item.get("aggregated_output")).map(|output| text_of(Some(output)));
            }
            "mcp_tool_call" => {
                activity.command = format!(
                    "{}:{}",
                    to_js_string(item.get("server")),
                    to_js_string(item.get("tool"))
                );
                activity.status = tool_status(item.get("status"));
                if !status_is(item, "in_progress") {
                    activity.completed_at = Tri::Value(clock.now_ms());
                }
                activity.output = item.get("result").map(|result| match result {
                    JsValue::String(text) => text.clone(),
                    other => js_value::stringify(other),
                });
                if status_is(item, "failed") {
                    let message = get_optional(item.get("error"), "message");
                    activity.summary = Tri::Value(match or_else(message) {
                        Some(message) => text_of(Some(message)),
                        None => "Failed".to_string(),
                    });
                } else if status_is(item, "completed") {
                    activity.summary = Tri::Value("Completed".to_string());
                }
            }
            _ => {
                activity.command = format!("web search: {}", to_js_string(item.get("query")));
                if phase == Phase::Completed {
                    activity.status = ToolStatus::Completed;
                    activity.completed_at = Tri::Value(clock.now_ms());
                    activity.summary = Tri::Value("Completed".to_string());
                }
            }
        }
        activity
    }

    fn upsert_tool(
        &mut self,
        key: &ItemKey,
        item: &JsValue,
        kind: &str,
        phase: Phase,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(CodexJsonEvent),
    ) {
        let started_at = match self.tool_activity_by_id.get(key) {
            Some(existing) => existing.started_at,
            None => clock.now_ms(),
        };
        let activity = Self::tool_activity(item, kind, phase, started_at, clock);
        self.tool_activity_by_id
            .insert(key.clone(), activity.clone());
        emit(CodexJsonEvent::ToolActivity(activity));
    }

    fn handle_item(
        &mut self,
        phase: Phase,
        item: Option<&JsValue>,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(CodexJsonEvent),
    ) -> Result<(), String> {
        let Some(item) = or_else(item) else {
            return Err(not_an_object(item, "item.type"));
        };
        let Some(JsValue::String(kind)) = item.get("type") else {
            return Ok(());
        };
        let id_value = item.get("id");
        match kind.as_str() {
            "agent_message" => {
                let key = self.key(id_value);
                self.emit_assistant_text(key, text_of(item.get("text")), emit);
            }
            "reasoning" => {
                let key = self.key(id_value);
                let summary = summary_of(item.get("text"));
                let summary = summary.as_deref().and_then(normalize_progress_text);
                let id = to_js_string(id_value);
                self.emit_progress(&key, &id, RunProgressSource::Reasoning, summary, emit);
            }
            "todo_list" => {
                let key = self.key(id_value);
                let summary = todo_summary(item)?;
                let id = to_js_string(id_value);
                self.emit_progress(&key, &id, RunProgressSource::Todo, summary, emit);
            }
            "command_execution" | "mcp_tool_call" | "web_search" => {
                let key = self.key(id_value);
                self.upsert_tool(&key, item, kind, phase, clock, emit);
                let in_progress = status_is(item, "in_progress");
                let summary = match kind.as_str() {
                    "command_execution" if in_progress => {
                        Some(format!("Running {}", to_js_string(item.get("command"))))
                    }
                    "command_execution" => Some(command_summary(item)),
                    "mcp_tool_call" => {
                        let name = format!(
                            "{}:{}",
                            to_js_string(item.get("server")),
                            to_js_string(item.get("tool"))
                        );
                        if in_progress {
                            Some(format!("Calling {name}"))
                        } else {
                            match or_else(get_optional(item.get("error"), "message")) {
                                Some(message) => summary_of(Some(message)),
                                None => Some(format!("Completed {name}")),
                            }
                        }
                    }
                    _ => Some(format!(
                        "Searching web: {}",
                        to_js_string(item.get("query"))
                    )),
                };
                let id = to_js_string(id_value);
                self.emit_progress(&key, &id, RunProgressSource::Tool, summary, emit);
            }
            "file_change" => {
                let key = self.key(id_value);
                let summary = file_change_summary(item)?;
                let id = to_js_string(id_value);
                self.emit_progress(&key, &id, RunProgressSource::Activity, summary, emit);
            }
            // Error items are diagnostics only: a run fails on `turn.failed` or a top-level
            // `error` event.
            "error" => {
                let key = self.key(id_value);
                let summary = summary_of(item.get("message"));
                let id = to_js_string(id_value);
                self.emit_progress(&key, &id, RunProgressSource::Stderr, summary, emit);
            }
            _ => {}
        }
        Ok(())
    }

    /// Reads one complete line. Returns `Ok(false)` for a blank line or one that is not a
    /// JSON object with a string `type`, so the caller can fall back to the plain transcript;
    /// `Ok(true)` once the line was taken as an event. The caller splits the output into
    /// lines and handles a last line without a line break.
    ///
    /// `Err` carries the error the reference throws for an item event without an item, or a
    /// to-do list or file change without its list; reports made before it stand.
    pub fn feed_line(
        &mut self,
        line: &str,
        clock: &dyn Clock,
        emit: &mut dyn FnMut(CodexJsonEvent),
    ) -> Result<bool, String> {
        let trimmed = js::trim(line);
        if trimmed.is_empty() {
            return Ok(false);
        }
        let Some(JsValue::Object(event)) = js_value::parse(trimmed) else {
            return Ok(false);
        };
        let Some(JsValue::String(kind)) = event.get("type") else {
            return Ok(false);
        };

        self.saw_event = true;
        match kind.as_str() {
            "thread.started" => {
                if let Some(JsValue::String(id)) = event.get("thread_id") {
                    emit(CodexJsonEvent::ThreadStarted(id.clone()));
                }
            }
            "item.started" => self.handle_item(Phase::Started, event.get("item"), clock, emit)?,
            "item.updated" => self.handle_item(Phase::Updated, event.get("item"), clock, emit)?,
            "item.completed" => {
                self.handle_item(Phase::Completed, event.get("item"), clock, emit)?;
            }
            "turn.completed" => {
                if !self.final_answer_observed && !self.final_response.is_empty() {
                    self.final_answer_observed = true;
                    emit(CodexJsonEvent::FinalAnswerObserved(
                        self.final_response.clone(),
                    ));
                }
            }
            "turn.failed" => {
                let message = get_optional(event.get("error"), "message");
                self.failure_message = Some(match or_else(message) {
                    Some(message) => text_of(Some(message)),
                    None => "Turn failed".to_string(),
                });
            }
            "error" => {
                self.failure_message = Some(match or_else(event.get("message")) {
                    Some(message) => text_of(Some(message)),
                    None => "Stream error".to_string(),
                });
            }
            _ => {}
        }
        Ok(true)
    }

    /// The latest full text of the most recently updated assistant item.
    pub fn final_response(&self) -> &str {
        &self.final_response
    }

    /// The failure a `turn.failed` or `error` event reported, if any.
    pub fn failure_message(&self) -> Option<&str> {
        self.failure_message.as_deref()
    }

    /// Whether any line has been taken as an event.
    pub fn has_structured_events(&self) -> bool {
        self.saw_event
    }
}
