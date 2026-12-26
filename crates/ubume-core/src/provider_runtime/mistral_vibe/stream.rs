//! Parsing `vibe -p --output streaming`: one JSON message per line, followed by the final
//! assistant text repeated as plain text, which must not be shown twice.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::super::json_lines::{DEFAULT_MAX_RECORD_CHARS, JsonLines};
use super::super::vibe_acp::{VibePlanStep, format_vibe_plan_steps, present, vibe_plan_steps};
use super::sessions::extract_vibe_text;
use crate::clock::{Clock, Millis};
use crate::external_sessions::store_io::js_string_of;
use crate::providers::types::{BackendProgressUpdate, ProviderEvent, SharedRunHandlers};
use crate::session::tool_details::{ToolDetails, ToolKind, search_target, target_text};
use crate::session::types::{RunProgressSource, RunToolActivity, ToolStatus};

/// How much plain output is kept for a run that streams no JSON.
const PLAIN_OUTPUT_CHARS: usize = 65_536;

/// Collapses runs of whitespace to one space, trims, and cuts to `max` UTF-16 units with an
/// ellipsis.
pub(crate) fn truncate_for_activity(value: &str, max: usize) -> String {
    let mut collapsed = String::with_capacity(value.len());
    let mut in_space = false;
    for c in value.chars() {
        if js::is_whitespace(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(c);
            in_space = false;
        }
    }
    let collapsed = js::trim(&collapsed);
    if js::utf16_len(collapsed) > max {
        format!("{}…", js::slice(collapsed, 0, max as i64 - 1))
    } else {
        collapsed.to_string()
    }
}

/// `record[camel] ?? record[snake]`: Vibe 3 streams camelCase fields, older releases
/// snake_case.
fn vibe_field<'a>(record: &'a Object, camel: &str, snake: &str) -> Option<&'a Value> {
    present(record, camel).or_else(|| record.get(snake))
}

/// A field that holds a record, not a list.
fn record_field<'a>(record: &'a Object, key: &str) -> Option<&'a Object> {
    record.get(key).and_then(Value::as_object)
}

type Framing = JsonLines<Box<dyn FnMut(Object) + Send>, Box<dyn FnMut(&str) + Send>>;

enum Line {
    Record(Object),
    Plain(String),
}

struct RunningTool {
    command: String,
    started_at: Millis,
    details: ToolDetails,
}

/// What the row of a call shows, taken from the tool's name and arguments.
fn tool_details(name: &str, args: &Object, command: &str) -> ToolDetails {
    // The first of `keys` that holds text.
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(*key)?.as_str().filter(|text| !text.is_empty()))
    };
    let file = || text(&["path", "file_path"]);
    let (kind, target) = match name.strip_prefix("vibe.").unwrap_or(name) {
        "bash" => match text(&["command"]) {
            Some(line) => return ToolDetails::running(line, command),
            None => (ToolKind::Command, None),
        },
        "read_file" | "read" => (ToolKind::Read, file()),
        "write_file" | "write" => (ToolKind::Write, file()),
        "search_replace" | "edit" => (ToolKind::Edit, file()),
        "list_dir" | "ls" => (ToolKind::List, text(&["path"])),
        "grep" | "glob" => {
            let target = search_target(text(&["pattern", "query"]), text(&["path"]));
            return ToolDetails::acting_on(ToolKind::Search, target.as_deref(), name);
        }
        "web_fetch" => (ToolKind::Fetch, text(&["url"])),
        "web_search" => (ToolKind::WebSearch, text(&["query"])),
        "task" => (ToolKind::Agent, text(&["task", "description"])),
        "ask_user_question" => (
            ToolKind::Question,
            args.get("questions")
                .and_then(Value::as_array)
                .and_then(|questions| questions.first())
                .and_then(|question| question.get("question")?.as_str()),
        ),
        _ => return ToolDetails::new(ToolKind::Tool, target_text(name)),
    };
    ToolDetails::acting_on(kind, target, name)
}

/// What the row of a history entry shows: its `detail` names the kind of effect.
fn effect_details(detail: &Object, command: &str) -> ToolDetails {
    let kind = detail.get("kind").and_then(Value::as_str).unwrap_or("");
    if let Some(Value::String(line)) = detail.get("command") {
        return ToolDetails::running(line, command);
    }
    let empty = Object::new();
    let input = record_field(detail, "input").unwrap_or(&empty);
    let details = tool_details(kind, input, command);
    // A kind that is not a tool's name says less than the entry's title.
    if details.kind == Some(ToolKind::Tool) {
        ToolDetails::new(ToolKind::Tool, target_text(command))
    } else {
        details
    }
}

/// What to do with the messages of a resumed session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VibeStreamOptions {
    /// When resuming, older streams replay the session first; output counts only after the
    /// user message with this text.
    pub start_after_user_prompt: Option<String>,
}

/// The state of one headless run's output: the assistant text, tool activity, todo steps and
/// session id it reported.
pub struct VibeStreamParser {
    handlers: SharedRunHandlers,
    clock: Arc<dyn Clock>,
    lines: Arc<Mutex<Vec<Line>>>,
    framing: Framing,
    session_id: Option<String>,
    productive: bool,
    accumulated: String,
    plain_lines: Vec<String>,
    plain_chars: usize,
    seen_entries: HashSet<String>,
    sequence: u64,
    running_tools: HashMap<String, RunningTool>,
    resume_prompt: Option<String>,
    accepting_current_turn: bool,
    plan_steps: Vec<VibePlanStep>,
}

impl VibeStreamParser {
    /// A parser reporting through `handlers`, stamping tool activity with `clock`.
    pub fn new(
        handlers: SharedRunHandlers,
        options: VibeStreamOptions,
        clock: Arc<dyn Clock>,
    ) -> VibeStreamParser {
        let lines: Arc<Mutex<Vec<Line>>> = Arc::new(Mutex::new(Vec::new()));
        let records = Arc::clone(&lines);
        let plain = Arc::clone(&lines);
        let framing = JsonLines::with_diagnostics(
            Box::new(move |record: Object| {
                lock(&records).push(Line::Record(record));
            }) as Box<dyn FnMut(Object) + Send>,
            Box::new(move |line: &str| {
                lock(&plain).push(Line::Plain(line.to_string()));
            }) as Box<dyn FnMut(&str) + Send>,
            DEFAULT_MAX_RECORD_CHARS,
        );
        let resume_prompt = options
            .start_after_user_prompt
            .map(|prompt| js::trim(&prompt).to_string())
            .filter(|prompt| !prompt.is_empty());
        VibeStreamParser {
            handlers,
            clock,
            lines,
            framing,
            session_id: None,
            productive: false,
            accumulated: String::new(),
            plain_lines: Vec::new(),
            plain_chars: 0,
            seen_entries: HashSet::new(),
            sequence: 0,
            running_tools: HashMap::new(),
            accepting_current_turn: resume_prompt.is_none(),
            resume_prompt,
            plan_steps: Vec::new(),
        }
    }

    /// Takes a chunk of standard output.
    pub fn push(&mut self, chunk: &str) {
        self.framing.push(chunk);
        self.drain();
    }

    /// Takes whatever output is left after the last line break.
    pub fn flush(&mut self) {
        self.framing.flush();
        self.drain();
    }

    /// The framing error that stopped parsing, if any.
    pub fn error(&self) -> Option<&'static str> {
        self.framing.error()
    }

    /// The session id the stream reported.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The reply: the streamed assistant text, or, for a run that streamed no JSON at all,
    /// its plain output.
    pub fn final_text(&self) -> String {
        if !self.accumulated.is_empty() {
            return self.accumulated.clone();
        }
        if self.framing.records() > 0 {
            return String::new();
        }
        js::trim(&self.plain_lines.join("\n")).to_string()
    }

    /// The assistant text streamed so far.
    pub fn assistant_text(&self) -> &str {
        &self.accumulated
    }

    /// The latest todo list Vibe wrote this turn: its native plan steps.
    pub fn plan_steps(&self) -> &[VibePlanStep] {
        &self.plan_steps
    }

    /// Whether Vibe did anything: wrote text, called a tool or changed something.
    pub fn productive(&self) -> bool {
        self.productive || !self.accumulated.is_empty()
    }

    fn drain(&mut self) {
        let lines = std::mem::take(&mut *lock(&self.lines));
        for line in lines {
            match line {
                Line::Record(record) => self.handle_message(&record),
                Line::Plain(line) => {
                    if self.plain_chars < PLAIN_OUTPUT_CHARS {
                        let room = PLAIN_OUTPUT_CHARS - self.plain_chars;
                        self.plain_lines
                            .push(js::slice(&line, 0, room as i64).to_string());
                        self.plain_chars += js::utf16_len(&line);
                    }
                }
            }
        }
    }

    fn progress(&self, id: String, source: RunProgressSource, text: String) {
        self.handlers
            .event(ProviderEvent::Progress(BackendProgressUpdate {
                id,
                source,
                text,
            }));
    }

    fn tool(&self, activity: RunToolActivity) {
        self.handlers.event(ProviderEvent::ToolActivity(activity));
    }

    fn record_todos(&mut self, todos: Option<&Value>) {
        let steps = vibe_plan_steps(todos.unwrap_or(&Value::Null));
        if steps.is_empty() {
            return;
        }
        self.progress(
            "vibe-acp-plan".to_string(),
            RunProgressSource::Todo,
            format_vibe_plan_steps(&steps),
        );
        self.plan_steps = steps;
    }

    fn running(
        id: String,
        command: String,
        started_at: Millis,
        details: ToolDetails,
    ) -> RunToolActivity {
        RunToolActivity {
            authorization: None,
            id,
            command,
            status: ToolStatus::Running,
            started_at,
            completed_at: Tri::Absent,
            summary: Tri::Absent,
            output: None,
            output_truncated: None,
            stream_seq: None,
            details: details.into(),
        }
    }

    /// Handles a public history entry (`type` and `id`); true when it was consumed.
    fn handle_entry(&mut self, message: &Object, kind: &str, id: &str) -> bool {
        self.accepting_current_turn = true;
        let generation = vibe_field(message, "generationStatus", "generation_status");
        if generation.is_some_and(|status| {
            super::super::vibe_acp::js_truthy(status) && status.as_str() != Some("completed")
        }) {
            return true;
        }
        if !self.seen_entries.insert(id.to_string()) {
            return true;
        }
        if kind == "reasoning"
            && let Some(text) = message.get("text").and_then(Value::as_str)
        {
            self.progress(
                id.to_string(),
                RunProgressSource::Reasoning,
                text.to_string(),
            );
            return true;
        }
        if kind == "effect"
            && let Some(state) = record_field(message, "state")
        {
            self.productive = true;
            let empty = Object::new();
            let detail = record_field(message, "detail").unwrap_or(&empty);
            if detail.get("kind").and_then(Value::as_str) == Some("todo")
                && let Some(input) = record_field(detail, "input")
            {
                self.record_todos(input.get("todos"));
            }
            let command = match detail.get("command") {
                Some(Value::String(command)) => command.clone(),
                _ => {
                    present(message, "title").map_or_else(|| "Vibe tool".to_string(), js_string_of)
                }
            };
            let details = effect_details(detail, &command);
            let completed_at = self.clock.now_ms();
            let duration = vibe_field(state, "durationMs", "duration_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let started_at = completed_at - duration;
            self.tool(VibeStreamParser::running(
                id.to_string(),
                command.clone(),
                started_at,
                details.clone(),
            ));
            let output = vibe_field(state, "outputText", "output_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let summary = match js::slice(&output, 0, 200) {
                "" => match present(state, "reason") {
                    Some(reason) => js_string_of(reason),
                    None => state
                        .get("status")
                        .map_or_else(|| "undefined".to_string(), js_string_of),
                },
                head => head.to_string(),
            };
            self.tool(RunToolActivity {
                authorization: None,
                id: id.to_string(),
                command,
                status: if state.get("status").and_then(Value::as_str) == Some("completed") {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                },
                started_at,
                completed_at: Tri::Value(completed_at),
                summary: Tri::Value(summary),
                output: Some(output),
                output_truncated: None,
                stream_seq: None,
                details: details.into(),
            });
            return true;
        }
        if kind == "callback" {
            self.progress(
                id.to_string(),
                RunProgressSource::Stderr,
                "Vibe asked for approval or input. Its headless CLI cannot deliver that request to Ubume, so Vibe's native agent policy denied it."
                    .to_string(),
            );
            return true;
        }
        false
    }

    fn handle_message(&mut self, message: &Object) {
        if let Some(Value::String(session)) = vibe_field(message, "sessionId", "session_id")
            && !session.is_empty()
        {
            self.session_id = Some(session.clone());
        }
        // New public history streams hold only this turn, also when resuming.
        if let (Some(Value::String(kind)), Some(Value::String(id))) =
            (message.get("type"), message.get("id"))
            && self.handle_entry(message, kind, id)
        {
            return;
        }
        let role = message.get("role").and_then(Value::as_str);
        if !self.accepting_current_turn {
            let content = message.get("content").unwrap_or(&Value::Null);
            if role == Some("user")
                && Some(js::trim(&extract_vibe_text(content))) == self.resume_prompt.as_deref()
            {
                self.accepting_current_turn = true;
            }
            return;
        }
        match role {
            Some("tool") => self.handle_tool_result(message),
            Some("assistant") => self.handle_assistant(message),
            _ => {}
        }
    }

    fn handle_tool_result(&mut self, message: &Object) {
        self.productive = true;
        let Some(tool_call_id) = message
            .get("tool_call_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let Some(running) = self.running_tools.remove(tool_call_id) else {
            return;
        };
        let content = extract_vibe_text(message.get("content").unwrap_or(&Value::Null));
        let summary = truncate_for_activity(&content, 120);
        self.tool(RunToolActivity {
            authorization: None,
            id: tool_call_id.to_string(),
            command: running.command,
            status: ToolStatus::Completed,
            started_at: running.started_at,
            completed_at: Tri::Value(self.clock.now_ms()),
            summary: if summary.is_empty() {
                Tri::Null
            } else {
                Tri::Value(summary)
            },
            output: Some(content),
            output_truncated: None,
            stream_seq: None,
            details: running.details.into(),
        });
    }

    fn handle_assistant(&mut self, message: &Object) {
        let reasoning = extract_vibe_text(message.get("reasoning_content").unwrap_or(&Value::Null));
        if !js::trim(&reasoning).is_empty() {
            self.sequence += 1;
            self.progress(
                format!("vibe-reasoning-{}", self.sequence),
                RunProgressSource::Reasoning,
                reasoning,
            );
        }
        let content = extract_vibe_text(message.get("content").unwrap_or(&Value::Null));
        if !js::trim(&content).is_empty() {
            let chunk = if self.accumulated.is_empty() {
                content
            } else {
                format!("\n\n{content}")
            };
            self.accumulated.push_str(&chunk);
            self.handlers.event(ProviderEvent::AssistantDelta(chunk));
        }
        let Some(Value::Array(calls)) = message.get("tool_calls") else {
            return;
        };
        if !calls.is_empty() {
            self.productive = true;
        }
        for call in calls {
            // Lists pass the reference's object test but carry no fields.
            let empty = Object::new();
            let record = match call {
                Value::Object(record) => record,
                Value::Array(_) => &empty,
                _ => continue,
            };
            let function = record.get("function").and_then(Value::as_object);
            let name = function
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let args = function
                .and_then(|function| function.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let id = match record.get("id") {
                Some(Value::String(id)) => id.clone(),
                _ => {
                    self.sequence += 1;
                    format!("vibe-tool-{}", self.sequence)
                }
            };
            // Partial or non-JSON arguments carry nothing.
            let parsed = match ubume_json::parse(&args) {
                Ok(Value::Object(parsed)) => parsed,
                _ => Object::new(),
            };
            if name == "todo" || name.ends_with(".todo") {
                self.record_todos(parsed.get("todos"));
            }
            let command = truncate_for_activity(
                &if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name}({args})")
                },
                120,
            );
            let details = tool_details(&name, &parsed, &command);
            let started_at = self.clock.now_ms();
            self.running_tools.insert(
                id.clone(),
                RunningTool {
                    command: command.clone(),
                    started_at,
                    details: details.clone(),
                },
            );
            self.tool(VibeStreamParser::running(id, command, started_at, details));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
