//! Reads what `agy --output-format stream-json` prints: `result` and `step_update`
//! envelopes, which are neither Claude's nor Codex's message events.
//!
//! Assistant text, tool steps and token usage are reported to the run's handlers as they
//! arrive; the final answer, a failure and the native conversation id are kept for when the
//! process ends. Lines that are not JSON are kept (up to 64 Ki UTF-16 units) as the answer of
//! a run that printed no records at all.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::json_lines::{DEFAULT_MAX_RECORD_CHARS, JsonLines};
use crate::clock::{Clock, Millis};
use crate::external_sessions::store_io::js_string_of;
use crate::providers::types::{ProviderContextUsage, ProviderEvent, SharedRunHandlers};
use crate::session::tool_details::{ToolDetails, ToolKind, search_target, target_text};
use crate::session::types::{RunToolActivity, ToolStatus};

/// How much non-JSON output is kept, in UTF-16 units.
const PLAIN_LIMIT: usize = 65_536;
/// The failure of a stream that printed records but never its final result.
const NO_RESULT: &str = "AGY closed before a final result was received.";

/// One line the framer handed over, kept until the parser processes it.
enum Framed {
    Record(Object),
    Plain(String),
}

type Queue = Arc<Mutex<Vec<Framed>>>;
type Framer = JsonLines<Box<dyn FnMut(Object) + Send>, Box<dyn FnMut(&str) + Send>>;

/// A tool step seen before, with the start time and command line it was first reported with.
struct ToolStart {
    started_at: Millis,
    command: String,
    details: ToolDetails,
}

/// What the row of a call shows, taken from the tool's name and parameters.
fn tool_details(name: &str, params: &Object, command: &str) -> ToolDetails {
    // The first of `keys` that holds text.
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| params.get(*key)?.as_str().filter(|text| !text.is_empty()))
    };
    if let Some(line) = text(&["CommandLine"]) {
        return ToolDetails::running(line, command);
    }
    let file = || text(&["AbsolutePath", "TargetFile", "path"]);
    let (kind, target) = match name {
        "view_file" | "view_file_outline" | "view_code_item" => (ToolKind::Read, file()),
        "write_to_file" | "write" => (ToolKind::Write, file()),
        "replace_file_content" | "multi_replace_file_content" | "edit" => (ToolKind::Edit, file()),
        "list_dir" => (ToolKind::List, text(&["DirectoryPath", "path"])),
        "grep_search" | "find_by_name" | "codebase_search" => {
            let target = search_target(
                text(&["Query", "Pattern", "query", "pattern"]),
                text(&["SearchPath", "SearchDirectory", "path"]),
            );
            return ToolDetails::acting_on(ToolKind::Search, target.as_deref(), name);
        }
        "read_url_content" => (ToolKind::Fetch, text(&["Url", "url"])),
        "search_web" => (ToolKind::WebSearch, text(&["query", "Query"])),
        "browser_subagent" => (ToolKind::Agent, text(&["Task", "TaskName"])),
        "call_mcp_tool" => {
            let tool = text(&["ToolName"]).map(|tool| match text(&["ServerName"]) {
                Some(server) => format!("{server}: {tool}"),
                None => tool.to_string(),
            });
            return ToolDetails::acting_on(ToolKind::Tool, tool.as_deref(), name);
        }
        _ => return ToolDetails::new(ToolKind::Tool, target_text(name)),
    };
    ToolDetails::acting_on(kind, target, name)
}

/// The parser of one `agy` attempt's standard output.
pub struct AntigravityStreamParser {
    handlers: SharedRunHandlers,
    clock: Arc<dyn Clock>,
    framer: Framer,
    queue: Queue,
    text: String,
    response: Option<String>,
    failure: Option<String>,
    session_id: Option<String>,
    terminal: bool,
    plain: String,
    /// The length of `plain` as JavaScript counts it, half pairs included.
    plain_units: usize,
    tools: HashMap<String, ToolStart>,
}

/// JavaScript truthiness of a JSON value; an absent field is falsy.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `String(value ?? fallback)` for a field: `null` and absent take the fallback.
fn text_or(value: Option<&Value>, fallback: impl FnOnce() -> String) -> String {
    match value {
        None | Some(Value::Null) => fallback(),
        Some(value) => js_string_of(value),
    }
}

/// A token count as reported, as a whole number of at least zero.
fn whole_tokens(value: f64) -> u64 {
    if value.is_finite() && value > 0.0 {
        value as u64
    } else {
        0
    }
}

impl AntigravityStreamParser {
    /// A parser reporting to `handlers`, reading tool times from `clock`.
    pub fn new(handlers: SharedRunHandlers, clock: Arc<dyn Clock>) -> AntigravityStreamParser {
        let queue: Queue = Arc::new(Mutex::new(Vec::new()));
        let records = Arc::clone(&queue);
        let plain = Arc::clone(&queue);
        let framer: Framer = JsonLines::with_diagnostics(
            Box::new(move |record: Object| {
                records
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Framed::Record(record));
            }),
            Box::new(move |line: &str| {
                plain
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Framed::Plain(line.to_string()));
            }),
            DEFAULT_MAX_RECORD_CHARS,
        );
        AntigravityStreamParser {
            handlers,
            clock,
            framer,
            queue,
            text: String::new(),
            response: None,
            failure: None,
            session_id: None,
            terminal: false,
            plain: String::new(),
            plain_units: 0,
            tools: HashMap::new(),
        }
    }

    /// Feeds one chunk of standard output.
    pub fn push(&mut self, chunk: &str) {
        self.framer.push(chunk);
        self.drain();
    }

    /// Reads whatever is left after the last line break.
    pub fn flush(&mut self) {
        self.framer.flush();
        self.drain();
    }

    /// Why the output could not be read as a stream, if it could not.
    pub fn error(&self) -> Option<&'static str> {
        self.framer.error()
    }

    /// The failure the stream reported, or the one implied by a stream that printed records
    /// but no final result.
    pub fn failure(&self) -> Option<String> {
        self.failure.clone().or_else(|| {
            (self.framer.records() > 0 && !self.terminal).then(|| NO_RESULT.to_string())
        })
    }

    /// The native conversation id, which a later run can resume.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Whether the run produced text or used a tool.
    pub fn productive(&self) -> bool {
        !self.text.is_empty() || !self.tools.is_empty()
    }

    /// The answer: the final result's response, else the streamed text, else (when no
    /// record was printed) the plain output.
    pub fn final_text(&self) -> String {
        if let Some(response) = &self.response {
            return response.clone();
        }
        if self.framer.records() > 0 {
            self.text.clone()
        } else {
            self.plain.clone()
        }
    }

    fn drain(&mut self) {
        let framed =
            std::mem::take(&mut *self.queue.lock().unwrap_or_else(PoisonError::into_inner));
        for item in framed {
            match item {
                Framed::Record(record) => self.record(&record),
                Framed::Plain(line) => self.plain_line(&line),
            }
        }
    }

    fn plain_line(&mut self, line: &str) {
        if self.plain_units >= PLAIN_LIMIT {
            return;
        }
        let room = PLAIN_LIMIT - self.plain_units;
        if !self.plain.is_empty() {
            self.plain.push('\n');
            self.plain_units += 1;
        }
        self.plain.push_str(js::slice(line, 0, room as i64));
        self.plain_units += js::utf16_len(line).min(room);
    }

    fn record(&mut self, record: &Object) {
        if let Some(Value::String(id)) = record.get("conversation_id") {
            self.session_id = Some(id.clone());
        }
        let event = record.get("event").and_then(Value::as_str);
        match (event, record.get("result"), record.get("step_update")) {
            (Some("result"), Some(Value::Object(result)), _) => self.result(result),
            (Some("step_update"), _, Some(Value::Object(step))) => self.step(step),
            _ => {}
        }
    }

    fn result(&mut self, result: &Object) {
        self.terminal = true;
        if let Some(Value::String(id)) = result.get("conversation_id") {
            self.session_id = Some(id.clone());
        }
        let status = result.get("status");
        if status.and_then(Value::as_str) != Some("SUCCESS") {
            self.failure = Some(match result.get("error") {
                Some(Value::String(error)) => error.clone(),
                _ => format!(
                    "AGY ended with status {}.",
                    status.map_or_else(|| "undefined".to_string(), js_string_of)
                ),
            });
        } else if let Some(Value::String(response)) = result.get("response") {
            self.response = Some(response.clone());
        }
        if let Some(Value::Object(usage)) = result.get("usage")
            && let Some(Value::Number(input)) = usage.get("input_tokens")
            && let Some(Value::Number(output)) = usage.get("output_tokens")
        {
            let input = whole_tokens(input.as_f64().unwrap_or(0.0));
            self.handlers
                .event(ProviderEvent::ContextUsage(ProviderContextUsage {
                    input_tokens: input,
                    output_tokens: whole_tokens(output.as_f64().unwrap_or(0.0)),
                    context_tokens: input,
                    context_window: None,
                    exact: true,
                    compacted: None,
                }));
        }
    }

    fn step(&mut self, step: &Object) {
        let conversation = text_or(step.get("conversation_id"), || {
            self.session_id.clone().unwrap_or_else(|| "run".to_string())
        });
        let index = step
            .get("step_index")
            .map_or_else(|| "undefined".to_string(), js_string_of);
        let id = format!("agy-{conversation}-{index}");
        let step_type = step.get("step_type").and_then(Value::as_str);
        if step_type == Some("agent_response")
            && let Some(Value::String(delta)) = step.get("text_delta")
        {
            self.text.push_str(delta);
            self.handlers
                .event(ProviderEvent::AssistantDelta(delta.clone()));
        }
        if step_type == Some("tool") {
            self.tool(step, id);
        }
    }

    fn tool(&mut self, step: &Object, id: String) {
        let empty = Object::new();
        let info = match step.get("tool_info") {
            Some(Value::Object(info)) => info,
            _ => &empty,
        };
        let params = match info.get("parameters") {
            Some(Value::Object(params)) => params,
            _ => &empty,
        };
        let completed = step.get("state").and_then(Value::as_str) == Some("DONE");
        let duration = match step.get("duration_seconds") {
            Some(Value::Number(seconds)) => seconds.as_f64().unwrap_or(0.0) * 1000.0,
            _ => 0.0,
        };
        let name = text_or(step.get("tool_name"), || {
            text_or(info.get("name"), || "AGY tool".to_string())
        });
        if !self.tools.contains_key(&id) {
            let started_at = self.clock.now_ms() - if completed { duration } else { 0.0 };
            let command = match params.get("CommandLine") {
                Some(Value::String(command)) => command.clone(),
                _ => {
                    format!(
                        "{name} {}",
                        ubume_json::stringify(&Value::Object(params.clone()))
                    )
                }
            };
            let details = tool_details(&name, params, &command);
            self.handlers
                .event(ProviderEvent::ToolActivity(RunToolActivity {
                    authorization: None,
                    id: id.clone(),
                    command: command.clone(),
                    status: ToolStatus::Running,
                    started_at,
                    completed_at: Tri::Absent,
                    summary: Tri::Absent,
                    output: None,
                    output_truncated: None,
                    stream_seq: None,
                    details: details.clone().into(),
                }));
            self.tools.insert(
                id.clone(),
                ToolStart {
                    started_at,
                    command,
                    details,
                },
            );
        }
        if !completed {
            return;
        }
        let Some(tool) = self.tools.get(&id) else {
            return;
        };
        let output = match info.get("output") {
            Some(Value::String(output)) => output.clone(),
            _ => String::new(),
        };
        let first_line = output.split('\n').next().unwrap_or("");
        let summary = js::slice(first_line, 0, 200).to_string();
        // The first report of a step may come before its parameters.
        let details = if params.is_empty() {
            tool.details.clone()
        } else {
            tool_details(&name, params, &tool.command)
        };
        let activity = RunToolActivity {
            authorization: None,
            id,
            command: tool.command.clone(),
            status: if truthy(info.get("error")) {
                ToolStatus::Failed
            } else {
                ToolStatus::Completed
            },
            started_at: tool.started_at,
            completed_at: Tri::Value(self.clock.now_ms()),
            summary: Tri::Value(summary),
            output: Some(output),
            output_truncated: None,
            stream_seq: None,
            details: details.into(),
        };
        self.handlers.event(ProviderEvent::ToolActivity(activity));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::providers::types::RecordingHandlers;

    fn parser() -> (Arc<RecordingHandlers>, AntigravityStreamParser) {
        let handlers = RecordingHandlers::new();
        let parser =
            AntigravityStreamParser::new(handlers.clone(), Arc::new(ManualClock::new(0.0)));
        (handlers, parser)
    }

    #[test]
    fn a_fraction_or_a_negative_token_count_becomes_a_whole_number_of_at_least_zero() {
        let (handlers, mut parser) = parser();
        parser.push(
            "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"usage\":{\"input_tokens\":12.9,\"output_tokens\":-4}}}\n",
        );
        let usage: Vec<ProviderContextUsage> = handlers
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::ContextUsage(usage) => Some(usage),
                _ => None,
            })
            .collect();
        assert_eq!(usage.len(), 1);
        assert_eq!(
            (
                usage[0].input_tokens,
                usage[0].output_tokens,
                usage[0].context_tokens
            ),
            (12, 0, 12)
        );
    }

    #[test]
    fn plain_output_stops_growing_at_the_limit_counted_in_utf16_units() {
        let (_, mut parser) = parser();
        parser.push(&format!("{}\n", "q".repeat(PLAIN_LIMIT - 1)));
        parser.push("😀😀\nmore\n");
        // The second line has room for one unit: half of the emoji, which is dropped here.
        assert_eq!(parser.plain_units, PLAIN_LIMIT + 1);
        assert_eq!(
            parser.final_text(),
            format!("{}\n", "q".repeat(PLAIN_LIMIT - 1))
        );
    }
}
