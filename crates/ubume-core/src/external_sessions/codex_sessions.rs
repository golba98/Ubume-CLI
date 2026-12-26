//! Codex sessions: listed from Codex's own thread index (`state_<n>.sqlite`), or by scanning
//! the rollout files when the index is missing or unfamiliar, and read back from rollout
//! JSON lines as transcript entries.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::types::Value as SqlValue;
use ubume_json::Value;
use ubume_text::{clamp_text, js, title_from_text};

use crate::host::Host;
use crate::time::to_iso_string;
use crate::workspace::workspace_root::same_folder;

use super::store_io::{
    ExternalSessionContext, JsonRecord, SqlRow, env_value, file_stat, for_each_json_line,
    js_join_value, js_string_to_number, map_with_concurrency, open_readonly_database,
    parse_json_lines, query_rows, read_folder, read_head_json_lines, read_text_file, resolve_home,
    sql_text, sql_value_to_number, string_field, table_columns,
};
use super::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary, ExternalTranscript,
    ExternalTranscriptEntry, ExternalTranscriptEntryKind, ExternalTranscriptEntryStatus,
};

/// The first rollout line carries Codex's full base instructions (about 20 KiB).
const HEAD_BYTES: u64 = 512 * 1024;
const TOOL_TEXT_LIMIT: usize = 16 * 1024;
const REQUIRED_THREAD_COLUMNS: [&str; 7] = [
    "id",
    "rollout_path",
    "cwd",
    "title",
    "updated_at",
    "source",
    "archived",
];

pub(crate) fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

/// JavaScript's `\s`.
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

static STATE_DATABASE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^state_([0-9]+)\.sqlite$"));
static CMD_ARGUMENT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?-u:\b)cmd{JS_SPACE}*:{JS_SPACE}*"((?:[^"\\]|\\[^\n\r\x{{2028}}\x{{2029}}])*)""#
    ))
});

fn codex_home_dir(context: &ExternalSessionContext<'_>) -> String {
    env_value(context, "CODEX_HOME")
        .unwrap_or_else(|| context.join(&[&resolve_home(context), ".codex"]))
}

fn newest_state_database(context: &ExternalSessionContext<'_>, home: &str) -> Option<String> {
    let entries = read_folder(context.host, home).ok()?;
    let mut versions: Vec<(String, f64)> = entries
        .into_iter()
        .filter_map(|entry| {
            let number =
                js_string_to_number(STATE_DATABASE.captures(&entry.name)?.get(1)?.as_str());
            Some((entry.name, number))
        })
        .collect();
    // `right - left`, where NaN (Infinity minus Infinity) counts as equal.
    versions.sort_by(|left, right| {
        (right.1 - left.1)
            .partial_cmp(&0.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    versions
        .first()
        .map(|(name, _)| context.join(&[home, name]))
}

fn row_number(row: &SqlRow, column: &str) -> Option<f64> {
    match row.get(column) {
        Some(SqlValue::Integer(integer)) => Some(*integer as f64),
        Some(SqlValue::Real(real)) => Some(*real),
        _ => None,
    }
}

/// Codex's own thread index. `None` when it is missing, has an unfamiliar schema, or holds a
/// time no date can hold.
fn list_from_thread_index(
    context: &ExternalSessionContext<'_>,
    path: &str,
    scope: &ExternalSessionScope,
) -> Option<Vec<ExternalSessionSummary>> {
    let database = open_readonly_database(context.host, path)?;
    let columns = table_columns(&database, "threads");
    if !REQUIRED_THREAD_COLUMNS
        .iter()
        .all(|column| columns.contains(*column))
    {
        return None;
    }
    let optional = ["name", "first_user_message", "model", "updated_at_ms"]
        .into_iter()
        .filter(|column| columns.contains(*column));
    let selected: Vec<&str> = REQUIRED_THREAD_COLUMNS
        .iter()
        .copied()
        .chain(optional)
        .collect();
    // `exec` threads are Ubume's own Codex route runs; they already exist as conversations.
    let sql = format!(
        "SELECT {} FROM threads WHERE archived = 0 AND {} != ''",
        selected.join(", "),
        if columns.contains("first_user_message") {
            "first_user_message"
        } else {
            "title"
        }
    );
    let rows = query_rows(&database, &sql).ok()?;
    let mut sessions = Vec::new();
    for row in &rows {
        let Some(id) = sql_text(row, "id") else {
            continue;
        };
        let cwd = sql_text(row, "cwd");
        if let ExternalSessionScope::Workspace { root } = scope
            && !cwd.is_some_and(|cwd| same_folder(cwd, root, context.host))
        {
            continue;
        }
        let updated_ms = row_number(row, "updated_at_ms").unwrap_or_else(|| {
            sql_value_to_number(row.get("updated_at").unwrap_or(&SqlValue::Null)) * 1000.0
        });
        let title = sql_text(row, "name")
            .or_else(|| sql_text(row, "title"))
            .or_else(|| sql_text(row, "first_user_message"))
            .unwrap_or("Untitled session");
        let updated_at = to_iso_string(if updated_ms.is_finite() {
            updated_ms
        } else {
            0.0
        })?;
        sessions.push(ExternalSessionSummary {
            source: ExternalSessionSource::Codex,
            id: id.to_string(),
            title: title_from_text(title, 72),
            cwd: cwd.map(str::to_string),
            updated_at,
            model: sql_text(row, "model").map(str::to_string),
            message_count: None,
            file_path: sql_text(row, "rollout_path").map(str::to_string),
        });
    }
    Some(sessions)
}

fn rollout_files(context: &ExternalSessionContext<'_>, dir: &str) -> Vec<String> {
    let Ok(entries) = read_folder(context.host, dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = context.join(&[dir, &entry.name]);
        if entry.is_dir {
            files.extend(rollout_files(context, &path));
        } else if entry.is_file
            && entry.name.starts_with("rollout-")
            && entry.name.ends_with(".jsonl")
        {
            files.push(path);
        }
    }
    files
}

fn thread_names(context: &ExternalSessionContext<'_>, home: &str) -> HashMap<String, String> {
    let mut names = HashMap::new();
    // The index is optional; titles fall back to the first prompt.
    if let Ok(text) = read_text_file(context.host, &context.join(&[home, "session_index.jsonl"])) {
        for record in parse_json_lines(&text, false, false) {
            if let (Some(id), Some(name)) = (
                string_field(&record, "id"),
                string_field(&record, "thread_name"),
            ) {
                names.insert(id.to_string(), name.to_string());
            }
        }
    }
    names
}

fn payload_of(record: &JsonRecord) -> Option<&JsonRecord> {
    record.get("payload").and_then(Value::as_object)
}

/// Whether `record[key]` is the string `expected`.
pub(crate) fn is_type(record: &JsonRecord, key: &str, expected: &str) -> bool {
    matches!(record.get(key), Some(Value::String(value)) if value == expected)
}

fn content_text<'a>(content: Option<&'a Value>, types: &[&str]) -> Vec<&'a str> {
    match content {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                let block = block.as_object()?;
                let kind = block.get("type")?.as_str()?;
                if !types.contains(&kind) {
                    return None;
                }
                block.get("text")?.as_str()
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn is_injected_context(block: &str) -> bool {
    let trimmed = js::trim_start(block);
    trimmed.starts_with('<') || trimmed.starts_with("# AGENTS.md instructions for ")
}

/// Prompt text without Codex's injected `<environment_context>`, AGENTS.md, image and
/// instruction blocks.
fn user_text(payload: &JsonRecord) -> Option<String> {
    let blocks: Vec<&str> = content_text(payload.get("content"), &["input_text"])
        .into_iter()
        .filter(|block| !js::trim(block).is_empty() && !is_injected_context(block))
        .collect();
    let joined = blocks.join("\n\n");
    let text = js::trim(&joined);
    (!text.is_empty()).then(|| text.to_string())
}

fn summarize_rollout(
    context: &ExternalSessionContext<'_>,
    path: &str,
    names: &HashMap<String, String>,
) -> Option<ExternalSessionSummary> {
    let (size, mtime) = file_stat(context.host, path).ok()?;
    let records = read_head_json_lines(context.host, path, size, HEAD_BYTES).ok()?;
    let payload = records
        .iter()
        .find(|record| is_type(record, "type", "session_meta"))
        .and_then(payload_of)?;
    let id = string_field(payload, "id")?;
    let mut prompt = None;
    for record in &records {
        if is_type(record, "type", "response_item")
            && let Some(item) = payload_of(record)
            && is_type(item, "type", "message")
            && is_type(item, "role", "user")
        {
            prompt = user_text(item);
        }
        if prompt.is_some() {
            break;
        }
    }
    let prompt = prompt?;
    Some(ExternalSessionSummary {
        source: ExternalSessionSource::Codex,
        id: id.to_string(),
        title: title_from_text(names.get(id).map_or(prompt.as_str(), String::as_str), 72),
        cwd: string_field(payload, "cwd").map(str::to_string),
        updated_at: to_iso_string(mtime)?,
        model: None,
        message_count: None,
        file_path: Some(path.to_string()),
    })
}

/// Sorts newest first by last activity, keeping the order of equal times.
pub(crate) fn sort_newest_first(sessions: &mut [ExternalSessionSummary]) {
    sessions.sort_by(|left, right| js::locale_compare(&right.updated_at, &left.updated_at));
}

/// Lists Codex sessions, newest first: from the thread index, or by scanning rollout files
/// when the index is unavailable. A missing store gives no sessions.
pub fn list_codex_sessions(
    scope: &ExternalSessionScope,
    context: &ExternalSessionContext<'_>,
) -> Vec<ExternalSessionSummary> {
    let home = codex_home_dir(context);
    let mut sessions = newest_state_database(context, &home)
        .and_then(|path| list_from_thread_index(context, &path, scope))
        .unwrap_or_else(|| {
            let names = thread_names(context, &home);
            let files = rollout_files(context, &context.join(&[&home, "sessions"]));
            map_with_concurrency(&files, 16, |file| summarize_rollout(context, file, &names))
                .into_iter()
                .flatten()
                .filter(|summary| match scope {
                    ExternalSessionScope::All => true,
                    ExternalSessionScope::Workspace { root } => summary
                        .cwd
                        .as_deref()
                        .is_some_and(|cwd| same_folder(cwd, root, context.host)),
                })
                .collect()
        });
    sort_newest_first(&mut sessions);
    sessions
}

fn tool_body(payload: &JsonRecord) -> String {
    if let Some(Value::String(input)) = payload.get("input") {
        return input.clone();
    }
    let raw = match payload.get("arguments") {
        Some(Value::String(arguments)) => arguments.as_str(),
        _ => "",
    };
    if let Ok(Value::Object(parsed)) = ubume_json::parse(raw) {
        let command = match parsed.get("cmd") {
            None | Some(Value::Null) => parsed.get("command"),
            other => other,
        };
        match command {
            Some(Value::String(command)) => return command.clone(),
            Some(Value::Array(parts)) => {
                return parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            _ => {}
        }
    }
    if let Some(Value::Object(action)) = payload.get("action")
        && let Some(Value::Array(command)) = action.get("command")
    {
        return command
            .iter()
            .map(js_join_value)
            .collect::<Vec<_>>()
            .join(" ");
    }
    raw.to_string()
}

fn tool_output(output: Option<&Value>) -> String {
    match output {
        Some(Value::String(text)) => match ubume_json::parse(text) {
            Ok(Value::Object(parsed)) => match parsed.get("output") {
                Some(Value::String(inner)) => inner.clone(),
                _ => text.clone(),
            },
            _ => text.clone(),
        },
        Some(Value::Object(record)) if record.get("content").is_some_and(Value::is_string) => {
            record
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        }
        other => content_text(other, &["input_text", "output_text"]).join("\n"),
    }
}

/// Codex's `exec` tool wraps shell commands in JavaScript; show the command it runs.
fn tool_detail(body: &str) -> String {
    let command = CMD_ARGUMENT
        .captures(body)
        .and_then(|captures| captures.get(1))
        .map(|group| group.as_str())
        .filter(|command| !command.is_empty());
    if let Some(command) = command {
        return match ubume_json::parse(&format!("\"{command}\"")) {
            Ok(Value::String(decoded)) => decoded,
            _ => command.to_string(),
        };
    }
    body.split('\n').next().unwrap_or_default().to_string()
}

fn number_of(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

/// Builds transcript entries, numbering them `<prefix>-<n>`.
pub(crate) struct EntryList {
    prefix: &'static str,
    pub(crate) entries: Vec<ExternalTranscriptEntry>,
}

impl EntryList {
    pub(crate) fn new(prefix: &'static str) -> Self {
        Self {
            prefix,
            entries: Vec::new(),
        }
    }

    /// Adds an entry and returns its position.
    pub(crate) fn push(
        &mut self,
        kind: ExternalTranscriptEntryKind,
        title: impl Into<String>,
        text: impl Into<String>,
        timestamp: Option<&str>,
    ) -> usize {
        self.entries.push(ExternalTranscriptEntry {
            status: None,
            id: format!("{}-{}", self.prefix, self.entries.len()),
            kind,
            title: title.into(),
            text: text.into(),
            timestamp: timestamp.map(str::to_string),
        });
        self.entries.len() - 1
    }

    /// Appends `text` to the last entry when it is a reply; otherwise adds a reply entry.
    pub(crate) fn push_reply(&mut self, title: &str, text: &str, timestamp: Option<&str>) {
        match self.entries.last_mut() {
            Some(last) if last.kind == ExternalTranscriptEntryKind::Assistant => {
                last.text = format!("{}\n\n{text}", last.text);
            }
            _ => {
                self.push(
                    ExternalTranscriptEntryKind::Assistant,
                    title,
                    text,
                    timestamp,
                );
            }
        }
    }
}

/// Reads a Codex rollout file into user, assistant, tool and note entries. A session without
/// a rollout file gives an empty transcript with a notice; an unreadable file is an error.
pub fn read_codex_transcript(
    summary: &ExternalSessionSummary,
    host: &Host,
) -> Result<ExternalTranscript, String> {
    let Some(file_path) = &summary.file_path else {
        return Ok(ExternalTranscript {
            summary: summary.clone(),
            entries: Vec::new(),
            notice: Some("This Codex session has no rollout file.".to_string()),
        });
    };
    let mut list = EntryList::new("codex");
    let mut tools: HashMap<String, usize> = HashMap::new();

    for_each_json_line(host, file_path, &mut |record| {
        let Some(payload) = payload_of(&record) else {
            return;
        };
        let timestamp = string_field(&record, "timestamp");
        if is_type(&record, "type", "compacted")
            && let Some(Value::String(message)) = payload.get("message")
        {
            list.push(
                ExternalTranscriptEntryKind::Note,
                "Compacted history",
                message.as_str(),
                timestamp,
            );
            return;
        }
        if !is_type(&record, "type", "response_item") {
            return;
        }
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if payload_type == "message" {
            if is_type(payload, "role", "user") {
                if let Some(text) = user_text(payload) {
                    list.push(ExternalTranscriptEntryKind::User, "You", text, timestamp);
                }
            } else if is_type(payload, "role", "assistant") {
                let joined = content_text(payload.get("content"), &["output_text"]).join("\n\n");
                let text = js::trim(&joined);
                if !text.is_empty() {
                    list.push_reply("Codex", text, timestamp);
                }
            }
            return;
        }
        if matches!(
            payload_type,
            "function_call" | "custom_tool_call" | "local_shell_call"
        ) {
            let name = string_field(payload, "name").unwrap_or("shell");
            let body = tool_body(payload);
            let index = list.push(
                ExternalTranscriptEntryKind::Tool,
                format!("{name} · {}", title_from_text(&tool_detail(&body), 60)),
                clamp_text(&body, TOOL_TEXT_LIMIT),
                timestamp,
            );
            if let Some(call_id) = string_field(payload, "call_id") {
                tools.insert(call_id.to_string(), index);
            }
            return;
        }
        if matches!(
            payload_type,
            "function_call_output" | "custom_tool_call_output" | "local_shell_call_output"
        ) {
            let tool = string_field(payload, "call_id").and_then(|call_id| tools.get(call_id));
            let output_text = tool_output(payload.get("output"));
            let output = js::trim(&output_text);
            if let Some(&index) = tool {
                let code = number_of(payload.get("exit_code")).or_else(|| {
                    payload
                        .get("output")
                        .and_then(Value::as_object)
                        .and_then(|output| number_of(output.get("exit_code")))
                });
                let entry = &mut list.entries[index];
                entry.status = Some(match code {
                    None => ExternalTranscriptEntryStatus::Unknown,
                    Some(code) => {
                        if code == 0.0 {
                            ExternalTranscriptEntryStatus::Completed
                        } else {
                            ExternalTranscriptEntryStatus::Failed
                        }
                    }
                });
                if !output.is_empty() {
                    entry.text =
                        clamp_text(&format!("{}\n\n{output}", entry.text), TOOL_TEXT_LIMIT);
                }
            }
        }
    })?;
    Ok(ExternalTranscript {
        summary: summary.clone(),
        entries: list.entries,
        notice: None,
    })
}
