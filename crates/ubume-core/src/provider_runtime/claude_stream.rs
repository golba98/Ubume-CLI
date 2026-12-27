//! Reads Claude Code's `--output-format stream-json` output: assistant text, partial-message
//! snapshots, reasoning, tool activity, retries, permission notices and the terminal result.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use ubume_json::{Object, Value};
use ubume_text::js;

use super::claude_permissions::{classify_claude_tool_denial, js_string};
use super::json_lines::{DEFAULT_MAX_RECORD_CHARS, JsonLines};
use crate::clock::{Clock, Millis};
use crate::providers::types::{BackendProgressUpdate, ProviderEvent, SharedRunHandlers};
use crate::session::tool_details::{
    Changes, ToolChange, ToolDetails, ToolKind, search_target, target_text,
};
use crate::session::types::{RunProgressSource, RunToolActivity, ToolAuthorization, ToolStatus};
use ubume_json::Tri;

/// What one stream-json line holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamJsonDelta {
    /// Assistant text to show.
    Text(String),
    /// Valid JSON with no text to show: a tool event, a system event and so on.
    Nothing,
    /// Not JSON; the caller falls back to plain text.
    Invalid,
}

fn assistant_text(record: &Object) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let content = record
        .get("message")?
        .as_object()?
        .get("content")?
        .as_array()?;
    let text: String = content
        .iter()
        .filter_map(|part| {
            let part = part.as_object()?;
            (part.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| part.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect();
    (!text.is_empty()).then_some(text)
}

/// Parses one standard-output line of `claude -p --output-format stream-json`.
pub fn try_parse_stream_json_delta(line: &str) -> StreamJsonDelta {
    let trimmed = js::trim(line);
    if trimmed.is_empty() {
        return StreamJsonDelta::Nothing;
    }
    match ubume_json::parse(trimmed) {
        Err(_) => StreamJsonDelta::Invalid,
        Ok(Value::Object(record)) => {
            assistant_text(&record).map_or(StreamJsonDelta::Nothing, StreamJsonDelta::Text)
        }
        Ok(_) => StreamJsonDelta::Nothing,
    }
}

/// JavaScript truthiness of an optional JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// How `Array.prototype.join` prints one element.
fn join_element(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        other => js_string(other),
    }
}

/// A tool call whose result is still to come.
#[derive(Clone)]
struct ClaudeTool {
    command: String,
    started_at: Millis,
    name: String,
    /// The row's details, with the changes the call makes if it succeeds.
    details: ToolDetails,
}

/// What the row of a call shows, taken from the tool's name and input.
fn tool_details(name: &str, input: Option<&Object>, command: &str) -> ToolDetails {
    let text = |key: &str| input?.get(key)?.as_str();
    let (kind, target) = match name {
        "Bash" | "PowerShell" => match text("command") {
            Some(line) => return ToolDetails::running(line, command),
            None => (ToolKind::Command, None),
        },
        "Read" => (ToolKind::Read, text("file_path").map(str::to_string)),
        "NotebookRead" => (ToolKind::Read, text("notebook_path").map(str::to_string)),
        "Write" => (ToolKind::Write, text("file_path").map(str::to_string)),
        "Edit" | "MultiEdit" => (ToolKind::Edit, text("file_path").map(str::to_string)),
        "NotebookEdit" => (ToolKind::Edit, text("notebook_path").map(str::to_string)),
        "LS" => (ToolKind::List, text("path").map(str::to_string)),
        "Glob" | "Grep" => (
            ToolKind::Search,
            search_target(text("pattern"), text("path")),
        ),
        "WebFetch" => (ToolKind::Fetch, text("url").map(str::to_string)),
        "WebSearch" => (ToolKind::WebSearch, text("query").map(str::to_string)),
        "Task" | "Agent" => (ToolKind::Agent, text("description").map(str::to_string)),
        "AskUserQuestion" => (
            ToolKind::Question,
            input
                .and_then(|input| input.get("questions")?.as_array()?.first())
                .and_then(|question| question.get("question")?.as_str())
                .map(str::to_string),
        ),
        _ => {
            let mcp = name
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split_once("__"))
                .map(|(server, tool)| format!("{server}: {tool}"));
            return ToolDetails::new(ToolKind::Tool, target_text(mcp.as_deref().unwrap_or(name)));
        }
    };
    let mut details = ToolDetails::acting_on(kind, target.as_deref(), name);
    if let Some(input) = input {
        details.changes = changes_of(name, input);
    }
    details
}

/// What a call changes if it succeeds, as far as its input says.
fn changes_of(name: &str, input: &Object) -> Vec<ToolChange> {
    fn text<'a>(record: &'a Object, key: &str) -> Option<&'a str> {
        record.get(key).and_then(Value::as_str)
    }
    let path_key = if name == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    let Some(path) = text(input, path_key) else {
        return Vec::new();
    };
    let mut changes = Changes::default();
    let edit = |changes: &mut Changes, edit: &Object| {
        let (Some(old), Some(new)) = (text(edit, "old_string"), text(edit, "new_string")) else {
            return;
        };
        // How often it is replaced is not said, so neither is how many lines change.
        let change = if truthy(edit.get("replace_all")) {
            ToolChange::unknown(path, ToolKind::Edit)
        } else {
            changes.compare(path, Some(old), new)
        };
        changes.add(change);
    };
    match name {
        "Edit" => edit(&mut changes, input),
        "MultiEdit" => {
            let edits = input.get("edits").and_then(Value::as_array);
            for entry in edits.into_iter().flatten().filter_map(Value::as_object) {
                edit(&mut changes, entry);
            }
        }
        "Write" => {
            if let Some(content) = text(input, "content") {
                let mut change = changes.compare(path, None, content);
                change.kind = ToolKind::Write;
                // The file may have been there, with lines nobody reports.
                change.removed = None;
                changes.add(change);
            }
        }
        "NotebookEdit" => {
            // Only an inserted cell says which lines are new: a replaced or deleted cell's
            // old lines are not in the input.
            let change = match text(input, "new_source") {
                Some(source) if text(input, "edit_mode") == Some("insert") => {
                    let mut change = changes.compare(path, None, source).without_numbers();
                    change.kind = ToolKind::Edit;
                    change
                }
                _ => ToolChange::unknown(path, ToolKind::Edit),
            };
            changes.add(change);
        }
        _ => {}
    }
    changes.into_list()
}

/// The number a failed command's result starts with: `Exit code N`.
fn exit_code(output: &str) -> Option<i64> {
    let first = output.strip_prefix("Exit code ")?.split('\n').next()?;
    first.trim_end().parse().ok()
}

/// Tracks Claude's tool calls in one stream and reports their start and end as tool
/// activity.
pub struct ClaudeToolParser {
    handlers: SharedRunHandlers,
    clock: Arc<dyn Clock>,
    tools: HashMap<String, ClaudeTool>,
}

impl ClaudeToolParser {
    /// A parser with no tool calls seen.
    pub fn new(handlers: SharedRunHandlers, clock: Arc<dyn Clock>) -> ClaudeToolParser {
        ClaudeToolParser {
            handlers,
            clock,
            tools: HashMap::new(),
        }
    }

    /// Reads one line; lines that are not JSON are ignored.
    pub fn parse_line(&mut self, line: &str) {
        if let Ok(event) = ubume_json::parse(line) {
            self.handle(&event);
        }
    }

    /// Reads one parsed line; only records carry tool calls.
    pub fn handle(&mut self, event: &Value) {
        if let Some(record) = event.as_object() {
            self.handle_record(record);
        }
    }

    /// Reads one parsed record.
    pub fn handle_record(&mut self, event: &Object) {
        let Some(blocks) = event
            .get("message")
            .and_then(Value::as_object)
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
        else {
            return;
        };
        for block in blocks {
            let Some(block) = block.as_object() else {
                continue;
            };
            let kind = block.get("type").and_then(Value::as_str);
            if kind == Some("tool_use")
                && let Some(Value::String(id)) = block.get("id")
            {
                let input = block.get("input");
                let name = match block.get("name") {
                    None | Some(Value::Null) => "tool".to_string(),
                    Some(name) => js_string(name),
                };
                let record = input.and_then(Value::as_object);
                let command = match record.and_then(|input| input.get("command")) {
                    Some(Value::String(command)) => command.clone(),
                    _ => {
                        let input = match input {
                            None | Some(Value::Null) => "{}".to_string(),
                            Some(input) => ubume_json::stringify(input),
                        };
                        format!("{name} {input}")
                    }
                };
                let started_at = self
                    .tools
                    .get(id)
                    .map_or_else(|| self.clock.now_ms(), |tool| tool.started_at);
                let details = tool_details(&name, record, &command);
                // The changes are shown once the call is known to have made them.
                let requested = ToolDetails {
                    changes: Vec::new(),
                    ..details.clone()
                };
                self.tools.insert(
                    id.clone(),
                    ClaudeTool {
                        command: command.clone(),
                        started_at,
                        name,
                        details,
                    },
                );
                self.handlers
                    .event(ProviderEvent::ToolActivity(RunToolActivity {
                        authorization: Some(ToolAuthorization::Requested),
                        id: id.clone(),
                        command,
                        status: ToolStatus::Running,
                        started_at,
                        completed_at: Tri::Absent,
                        summary: Tri::Absent,
                        output: None,
                        output_truncated: None,
                        stream_seq: None,
                        details: requested.into(),
                    }));
            } else if kind == Some("tool_result")
                && let Some(Value::String(id)) = block.get("tool_use_id")
            {
                let ClaudeTool {
                    command,
                    started_at,
                    name,
                    mut details,
                } = self.tools.get(id).cloned().unwrap_or_else(|| ClaudeTool {
                    command: "Claude tool".to_string(),
                    started_at: self.clock.now_ms(),
                    name: String::new(),
                    details: ToolDetails::default(),
                });
                let output = match block.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(entries)) => entries
                        .iter()
                        .map(
                            |entry| match entry.as_object().and_then(|entry| entry.get("text")) {
                                Some(text) if !text.is_null() => join_element(text),
                                _ => ubume_json::stringify(entry),
                            },
                        )
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                let failed = truthy(block.get("is_error"));
                if failed {
                    details.changes.clear();
                    if name == "Bash" {
                        details.exit_code = exit_code(&output);
                    }
                }
                let denial = if failed {
                    classify_claude_tool_denial(&output)
                } else {
                    None
                };
                let summary = denial.map_or_else(
                    || js::slice(output.split('\n').next().unwrap_or(""), 0, 200).to_string(),
                    str::to_string,
                );
                self.handlers
                    .event(ProviderEvent::ToolActivity(RunToolActivity {
                        authorization: None,
                        id: id.clone(),
                        command,
                        status: if failed {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Completed
                        },
                        started_at,
                        completed_at: Tri::Value(self.clock.now_ms()),
                        summary: Tri::Value(summary),
                        output: Some(output),
                        output_truncated: None,
                        stream_seq: None,
                        details: details.into(),
                    }));
                self.tools.remove(id);
            }
        }
    }
}

crate::string_enum! {
    /// Whether a person can answer Claude's permission prompts in a run.
    pub enum ClaudeApprovals {
        Interactive = "interactive",
        None = "none",
    }
}

/// Receives stream-json control-protocol records (permission requests and cancels); true
/// when the record was handled.
pub type OnControl = Box<dyn FnMut(&Object) -> bool + Send>;

/// What a [`ClaudeStreamParser`] is told about its run.
#[derive(Default)]
pub struct ClaudeStreamParserOptions {
    /// Whether a person can answer Claude's permission prompts; `None` counts as no.
    pub approvals: Option<ClaudeApprovals>,
    pub on_control: Option<OnControl>,
    /// Called once Claude reports its terminal result for the turn.
    pub on_result: Option<Box<dyn FnMut() + Send>>,
    /// Tools whose denials the app answered itself (a plan run's `ExitPlanMode`); not
    /// reported.
    pub host_handled_tools: Vec<String>,
}

/// UTF-16 units of streamed tool input between "preparing" progress updates.
const TOOL_INPUT_PROGRESS_STEP: usize = 8 * 1024;
/// UTF-16 units of non-JSON output kept for a plain-text answer.
const PLAIN_LIMIT: usize = 65_536;

struct ToolInput {
    name: String,
    chars: usize,
    head: String,
    step: usize,
}

enum Framed {
    Record(Object),
    Diagnostic(String),
}

type Queue = Arc<Mutex<VecDeque<Framed>>>;
type Framer = JsonLines<Box<dyn FnMut(Object) + Send>, Box<dyn FnMut(&str) + Send>>;

/// Reads Claude's stream-json output for one run. Snapshots are reconciled against partial
/// messages, and the terminal result owns the final answer.
pub struct ClaudeStreamParser {
    handlers: SharedRunHandlers,
    options: ClaudeStreamParserOptions,
    framing: Framer,
    queue: Queue,
    tools: ClaudeToolParser,
    accumulated: String,
    final_text: Option<String>,
    failure: Option<String>,
    session_id: Option<String>,
    productive: bool,
    protocol_started: bool,
    terminal: bool,
    message_id: String,
    anonymous_message: u64,
    messages: HashMap<String, String>,
    thinking: HashMap<String, String>,
    tool_inputs: HashMap<String, ToolInput>,
    plain: Vec<String>,
    plain_chars: usize,
}

fn lock(queue: &Queue) -> std::sync::MutexGuard<'_, VecDeque<Framed>> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

fn progress(id: String, source: RunProgressSource, text: String) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate { id, source, text })
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// The first `"file_path"`, `"notebook_path"` or `"path"` string value in streamed tool
/// input: `/"(?:file_path|notebook_path|path)"\s*:\s*"([^"]+)"/`.
fn target_path(head: &str) -> Option<&str> {
    for (start, _) in head.match_indices('"') {
        let rest = &head[start + 1..];
        let Some(rest) = ["file_path", "notebook_path", "path"]
            .iter()
            .find_map(|key| rest.strip_prefix(key))
        else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        let rest = rest.trim_start_matches(js::is_whitespace);
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start_matches(js::is_whitespace);
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        if let Some(end) = rest.find('"')
            && end > 0
        {
            return Some(&rest[..end]);
        }
    }
    None
}

impl ClaudeStreamParser {
    /// A parser reporting through `handlers`; tool activity is stamped with `clock`.
    pub fn new(
        handlers: SharedRunHandlers,
        clock: Arc<dyn Clock>,
        options: ClaudeStreamParserOptions,
    ) -> ClaudeStreamParser {
        let queue: Queue = Arc::new(Mutex::new(VecDeque::new()));
        let records = Arc::clone(&queue);
        let diagnostics = Arc::clone(&queue);
        let framing: Framer = JsonLines::with_diagnostics(
            Box::new(move |record| lock(&records).push_back(Framed::Record(record))),
            Box::new(move |line: &str| {
                lock(&diagnostics).push_back(Framed::Diagnostic(line.to_string()));
            }),
            DEFAULT_MAX_RECORD_CHARS,
        );
        ClaudeStreamParser {
            tools: ClaudeToolParser::new(Arc::clone(&handlers), clock),
            handlers,
            options,
            framing,
            queue,
            accumulated: String::new(),
            final_text: None,
            failure: None,
            session_id: None,
            productive: false,
            protocol_started: false,
            terminal: false,
            message_id: String::new(),
            anonymous_message: 0,
            messages: HashMap::new(),
            thinking: HashMap::new(),
            tool_inputs: HashMap::new(),
            plain: Vec::new(),
            plain_chars: 0,
        }
    }

    /// Feeds one chunk of standard output.
    pub fn push(&mut self, chunk: &str) {
        self.framing.push(chunk);
        self.drain();
    }

    /// Reads whatever is left after the last line break.
    pub fn flush(&mut self) {
        self.framing.flush();
        self.drain();
    }

    /// How many JSON records were read.
    pub fn records(&self) -> u64 {
        self.framing.records()
    }

    /// Why reading stopped: malformed or oversized output.
    pub fn error(&self) -> Option<&'static str> {
        self.framing.error()
    }

    /// The failure Claude reported, or the protocol ending without a result.
    pub fn failure(&self) -> Option<String> {
        self.failure.clone().or_else(|| {
            (self.protocol_started && !self.terminal)
                .then(|| "Claude closed before a final result was received.".to_string())
        })
    }

    /// Claude's session id, from the last record that carried one.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Whether the run used a tool or produced text.
    pub fn productive(&self) -> bool {
        self.productive || !self.accumulated.is_empty()
    }

    /// The answer: Claude's terminal result, else the streamed text, else the plain output.
    pub fn final_text(&self) -> String {
        if let Some(text) = &self.final_text {
            return text.clone();
        }
        if self.framing.records() > 0 {
            self.accumulated.clone()
        } else {
            self.plain.join("\n")
        }
    }

    fn drain(&mut self) {
        loop {
            let next = lock(&self.queue).pop_front();
            match next {
                Some(Framed::Record(record)) => self.record(&record),
                Some(Framed::Diagnostic(line)) => self.diagnostic(&line),
                None => return,
            }
        }
    }

    fn diagnostic(&mut self, line: &str) {
        if self.plain_chars < PLAIN_LIMIT {
            let room = (PLAIN_LIMIT - self.plain_chars) as i64;
            self.plain.push(js::slice(line, 0, room).to_string());
            self.plain_chars += js::utf16_len(line);
        }
    }

    fn emit(&mut self, text: &str) {
        if !text.is_empty() {
            self.accumulated.push_str(text);
            self.handlers
                .event(ProviderEvent::AssistantDelta(text.to_string()));
        }
    }

    fn interactive(&self) -> bool {
        self.options.approvals == Some(ClaudeApprovals::Interactive)
    }

    fn record(&mut self, record: &Object) {
        let kind = record.get("type").and_then(Value::as_str);
        let subtype = record.get("subtype").and_then(Value::as_str);
        if matches!(kind, Some("control_request" | "control_cancel_request"))
            && let Some(on_control) = self.options.on_control.as_mut()
            && on_control(record)
        {
            return;
        }
        if kind == Some("control_response") {
            return;
        }
        if kind == Some("stream_event") || (kind == Some("system") && subtype == Some("init")) {
            self.protocol_started = true;
        }
        if let Some(Value::String(session_id)) = record.get("session_id") {
            self.session_id = Some(session_id.clone());
        }
        self.tools.handle_record(record);
        if kind == Some("assistant")
            && let Some(Value::Object(message)) = record.get("message")
            && let Some(Value::Array(content)) = message.get("content")
            && content.iter().any(|block| {
                block.as_object().is_some_and(|block| {
                    block.get("type").and_then(Value::as_str) == Some("tool_use")
                })
            })
        {
            self.productive = true;
        }
        if kind == Some("system") && subtype == Some("api_retry") {
            self.api_retry(record);
            return;
        }
        if kind == Some("system") && subtype == Some("permission_denied") {
            let text = if self.interactive() {
                "Claude's permission policy blocked a tool without asking."
            } else {
                "Claude denied a tool that needed approval; no approval prompt is available in this run."
            };
            self.handlers.event(progress(
                "claude-permission".into(),
                RunProgressSource::Stderr,
                text.into(),
            ));
        }
        if kind == Some("result") {
            self.result(record);
            return;
        }
        if truthy(record.get("parent_tool_use_id")) {
            return;
        }
        if kind == Some("stream_event")
            && let Some(Value::Object(event)) = record.get("event")
        {
            self.stream_event(event);
        } else if kind == Some("assistant") && record.get("message").is_some_and(Value::is_object) {
            self.snapshot(record);
        }
    }

    fn api_retry(&mut self, record: &Object) {
        // Without this the user sees a silent run while Claude Code backs off and retries.
        let attempt = number(record.get("attempt"))
            .map(|attempt| format!(" (attempt {}", js::number_to_string(attempt)))
            .unwrap_or_default();
        let max = match number(record.get("max_retries")) {
            Some(max) if !attempt.is_empty() => format!(" of {})", js::number_to_string(max)),
            _ if !attempt.is_empty() => ")".to_string(),
            _ => String::new(),
        };
        let delay = number(record.get("retry_delay_ms"))
            .map(|ms| {
                format!(
                    " in {}s",
                    js::number_to_string(js::round(ms / 1000.0).max(1.0))
                )
            })
            .unwrap_or_default();
        let status = number(record.get("error_status"))
            .map(|status| format!(" (HTTP {})", js::number_to_string(status)))
            .unwrap_or_default();
        let reason = match record.get("error") {
            Some(Value::String(error)) if !error.is_empty() => format!(": {error}"),
            _ => String::new(),
        };
        self.handlers.event(progress(
            "claude-api-retry".into(),
            RunProgressSource::Stderr,
            format!(
                "Claude API request failed{status}{reason}. Claude Code is retrying{attempt}{max}{delay}."
            ),
        ));
    }

    fn result(&mut self, record: &Object) {
        self.terminal = true;
        let failed = record.get("is_error") == Some(&Value::Bool(true))
            || record
                .get("subtype")
                .and_then(Value::as_str)
                .is_some_and(|subtype| subtype.starts_with("error"));
        if failed {
            let mut parts: Vec<&str> = Vec::new();
            if let Some(Value::String(result)) = record.get("result") {
                parts.push(result);
            }
            if let Some(Value::Array(errors)) = record.get("errors") {
                parts.extend(errors.iter().filter_map(Value::as_str));
            }
            let joined = parts.join("\n");
            self.failure = Some(if joined.is_empty() {
                "Claude reported an execution error.".to_string()
            } else {
                joined
            });
        } else if let Some(Value::String(result)) = record.get("result") {
            self.final_text = Some(result.clone());
        }
        let count = match record.get("permission_denials") {
            Some(Value::Array(denials)) => denials
                .iter()
                .filter(|denial| {
                    !denial
                        .as_object()
                        .and_then(|denial| denial.get("tool_name"))
                        .and_then(Value::as_str)
                        .is_some_and(|tool| {
                            self.options
                                .host_handled_tools
                                .iter()
                                .any(|handled| handled == tool)
                        })
                })
                .count(),
            _ => 0,
        };
        if count > 0 {
            let requests = format!(
                "{count} tool request{} denied",
                if count == 1 { " was" } else { "s were" }
            );
            let text = if self.interactive() {
                format!(
                    "{requests} (by you or by Claude's permission policy). Review its response before continuing."
                )
            } else {
                format!(
                    "{requests} because no approval prompt is available in this run. Review its response before continuing."
                )
            };
            self.handlers.event(progress(
                "claude-permission".into(),
                RunProgressSource::Stderr,
                text,
            ));
        }
        if let Some(on_result) = self.options.on_result.as_mut() {
            on_result();
        }
    }

    fn stream_event(&mut self, event: &Object) {
        let kind = event.get("type").and_then(Value::as_str);
        if kind == Some("message_start")
            && let Some(Value::Object(message)) = event.get("message")
        {
            self.message_id = match message.get("id") {
                None | Some(Value::Null) => "partial".to_string(),
                Some(id) => js_string(id),
            };
        }
        let index = match event.get("index") {
            None | Some(Value::Null) => "0".to_string(),
            Some(index) => js_string(index),
        };
        let block_key = format!("{}-{index}", self.message_id);
        if kind == Some("content_block_start")
            && let Some(Value::Object(block)) = event.get("content_block")
        {
            let block_type = block.get("type").and_then(Value::as_str);
            // Reasoning may be withheld from the stream; say Claude is thinking instead of
            // showing nothing. Real thinking deltas replace this entry (same id).
            if matches!(block_type, Some("thinking" | "redacted_thinking")) {
                self.handlers.event(progress(
                    format!("claude-thinking-{block_key}"),
                    RunProgressSource::Reasoning,
                    "Thinking… (Claude has not shared its reasoning)".into(),
                ));
            } else if block_type == Some("tool_use")
                && let Some(Value::String(name)) = block.get("name")
            {
                self.tool_inputs.insert(
                    block_key.clone(),
                    ToolInput {
                        name: name.clone(),
                        chars: 0,
                        head: String::new(),
                        step: 0,
                    },
                );
            }
        }
        let delta = event.get("delta").and_then(Value::as_object);
        if kind == Some("content_block_delta")
            && let Some(delta) = delta
            && delta.get("type").and_then(Value::as_str) == Some("input_json_delta")
            && let Some(Value::String(partial)) = delta.get("partial_json")
            && let Some(input) = self.tool_inputs.get_mut(&block_key)
        {
            input.chars += js::utf16_len(partial);
            if js::utf16_len(&input.head) < 1024 {
                input.head.push_str(js::slice(partial, 0, 1024));
            }
            let step = input.chars / TOOL_INPUT_PROGRESS_STEP;
            if step > input.step {
                input.step = step;
                let target = target_path(&input.head)
                    .map(|path| format!(" {}", path.rsplit('/').next().unwrap_or("")))
                    .unwrap_or_default();
                let text = format!(
                    "Claude is preparing {}{target} ({} KB of input so far)…",
                    input.name,
                    js::number_to_string(js::round(input.chars as f64 / 1024.0))
                );
                self.handlers.event(progress(
                    format!("claude-tool-input-{block_key}"),
                    RunProgressSource::Stdout,
                    text,
                ));
            }
        }
        // Some models think silently for minutes; say why a long wait ended in a continuation.
        if kind == Some("message_delta")
            && let Some(delta) = delta
            && delta.get("stop_reason").and_then(Value::as_str) == Some("max_tokens")
        {
            let tokens = event
                .get("usage")
                .and_then(Value::as_object)
                .and_then(|usage| number(usage.get("output_tokens")))
                .map(|tokens| format!(" ({} tokens)", js::to_locale_string_en_us(tokens)))
                .unwrap_or_default();
            let id = if self.message_id.is_empty() {
                "partial"
            } else {
                &self.message_id
            };
            self.handlers.event(progress(
                format!("claude-max-tokens-{id}"),
                RunProgressSource::Stderr,
                format!(
                    "Claude reached its output limit{tokens} before finishing this step; Claude Code continues automatically."
                ),
            ));
        }
        if kind == Some("content_block_delta")
            && let Some(delta) = delta
        {
            let delta_type = delta.get("type").and_then(Value::as_str);
            if delta_type == Some("text_delta")
                && let Some(Value::String(text)) = delta.get("text")
            {
                if self.message_id.is_empty() {
                    self.message_id = "partial".to_string();
                }
                self.messages
                    .entry(self.message_id.clone())
                    .or_default()
                    .push_str(text);
                self.emit(text);
            } else if delta_type == Some("thinking_delta")
                && let Some(Value::String(thinking)) = delta.get("thinking")
            {
                let id = format!("claude-thinking-{}-{index}", self.message_id);
                let text = self.thinking.entry(id.clone()).or_default();
                text.push_str(thinking);
                // Empty deltas would blank the "thinking" placeholder for this block.
                if !text.is_empty() {
                    let text = text.clone();
                    self.handlers
                        .event(progress(id, RunProgressSource::Reasoning, text));
                }
            }
        }
    }

    fn snapshot(&mut self, record: &Object) {
        let Some(text) = assistant_text(record) else {
            return;
        };
        let id = match record
            .get("message")
            .and_then(Value::as_object)
            .and_then(|message| message.get("id"))
        {
            Some(Value::String(id)) => id.clone(),
            _ if !self.message_id.is_empty() => self.message_id.clone(),
            _ => {
                self.anonymous_message += 1;
                format!("snapshot-{}", self.anonymous_message)
            }
        };
        let prior = self.messages.get(&id).cloned().unwrap_or_default();
        if let Some(rest) = text.strip_prefix(prior.as_str()) {
            let rest = rest.to_string();
            self.emit(&rest);
        }
        self.messages.insert(id, text);
        self.message_id.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_path_is_the_first_quoted_path_value() {
        assert_eq!(
            target_path(r#"{"file_path": "/a/b.txt","content":"x"#),
            Some("/a/b.txt")
        );
        assert_eq!(
            target_path(r#"{"path":"","notebook_path" :"n.ipynb"}"#),
            Some("n.ipynb")
        );
        assert_eq!(target_path(r#"{"path":"unterminated"#), None);
    }

    #[test]
    fn lines_are_classified_without_throwing() {
        assert_eq!(try_parse_stream_json_delta("   "), StreamJsonDelta::Nothing);
        assert_eq!(
            try_parse_stream_json_delta("{bad"),
            StreamJsonDelta::Invalid
        );
        assert_eq!(try_parse_stream_json_delta("[1]"), StreamJsonDelta::Nothing);
    }
}
