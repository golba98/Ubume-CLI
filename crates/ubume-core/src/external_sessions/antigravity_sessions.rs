//! Antigravity CLI sessions: listed from `~/.gemini/antigravity-cli/conversation_summaries.db`
//! and read back from each conversation's step database (protobuf payloads), falling back to
//! the prompt history when no steps can be read.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::types::Value as SqlValue;
use ubume_json::Value;
use ubume_text::{clamp_text, js, title_from_text};

use crate::time::{parse_iso, to_iso_string};
use crate::workspace::workspace_root::same_folder;

use super::codex_sessions::{is_type, pattern, sort_newest_first};
use super::store_io::{
    DEFAULT_PROTOBUF_DEPTH, ExternalSessionContext, extract_protobuf_strings, file_url_to_path,
    open_readonly_database, parse_json_lines, path_exists, query_rows, read_text_file,
    resolve_home, sql_text, sql_value_to_number, string_field, table_columns,
};
use super::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary, ExternalTranscript,
    ExternalTranscriptEntry, ExternalTranscriptEntryKind,
};

const TOOL_TEXT_LIMIT: usize = 16 * 1024;
const REQUIRED_SUMMARY_COLUMNS: [&str; 5] = [
    "conversation_id",
    "title",
    "step_count",
    "last_modified_time",
    "workspace_uris",
];

// Step kinds observed in the Antigravity CLI's step database.
const USER_INPUT_STEP: f64 = 14.0;
const PLANNER_RESPONSE_STEP: f64 = 15.0;
const TOOL_CALL_STEP: f64 = 132.0;

/// Shown above a transcript read from step payloads.
pub const STEP_NOTICE: &str = "Text is a best-effort extraction from Antigravity's binary format; o opens the exact view in agy.";
/// Shown above a transcript read from the prompt history.
pub const HISTORY_NOTICE: &str =
    "Older Antigravity conversation: prompts only; o opens the replies in agy.";

static FRACTION_DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern(r"(\.[0-9]{3})[0-9]+"));
static SAFE_CONVERSATION_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").expect("a valid pattern"));
static UUID: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
});

fn antigravity_cli_dir(context: &ExternalSessionContext<'_>) -> String {
    context.join(&[&resolve_home(context), ".gemini", "antigravity-cli"])
}

fn workspace_folders(
    context: &ExternalSessionContext<'_>,
    value: Option<&SqlValue>,
) -> Vec<String> {
    let Some(SqlValue::Text(text)) = value else {
        return Vec::new();
    };
    let Ok(Value::Array(uris)) = ubume_json::parse(text) else {
        return Vec::new();
    };
    uris.iter()
        .filter_map(|uri| match uri {
            Value::String(uri) if uri.starts_with("file:") => {
                file_url_to_path(uri, context.host.platform)
            }
            _ => None,
        })
        .collect()
}

/// `2026-09-30 02:59:07.896083311+00:00` as an ISO timestamp (nanoseconds cut to
/// milliseconds); the epoch when it cannot be read.
fn parse_antigravity_time(
    context: &ExternalSessionContext<'_>,
    value: Option<&SqlValue>,
) -> String {
    let time = match value {
        Some(SqlValue::Text(text)) => {
            let normalized = js::trim(text).replacen(' ', "T", 1);
            let normalized = FRACTION_DIGITS.replacen(&normalized, 1, "${1}");
            parse_iso(&normalized, context.zone).unwrap_or(0.0)
        }
        _ => 0.0,
    };
    to_iso_string(time).unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

/// Lists Antigravity conversations, newest first. Subagent and killed conversations are left
/// out; a missing or unfamiliar store gives no sessions.
pub fn list_antigravity_sessions(
    scope: &ExternalSessionScope,
    context: &ExternalSessionContext<'_>,
) -> Vec<ExternalSessionSummary> {
    let path = context.join(&[&antigravity_cli_dir(context), "conversation_summaries.db"]);
    if !path_exists(context.host, &path) {
        return Vec::new();
    }
    let Some(database) = open_readonly_database(context.host, &path) else {
        return Vec::new();
    };
    let columns = table_columns(&database, "conversation_summaries");
    if !REQUIRED_SUMMARY_COLUMNS
        .iter()
        .all(|column| columns.contains(*column))
    {
        return Vec::new();
    }
    let mut filters = vec!["step_count > 0"];
    // Subagent conversations are children of a resumable top-level conversation.
    if columns.contains("nesting_depth") {
        filters.push("nesting_depth = 0");
    }
    if columns.contains("killed") {
        filters.push("killed = 0");
    }
    let sql = format!(
        "SELECT conversation_id, title, {}, last_modified_time, workspace_uris FROM conversation_summaries WHERE {}",
        if columns.contains("preview") {
            "preview"
        } else {
            "'' AS preview"
        },
        filters.join(" AND ")
    );
    let Ok(rows) = query_rows(&database, &sql) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for row in &rows {
        let Some(id) = sql_text(row, "conversation_id") else {
            continue;
        };
        let folders = workspace_folders(context, row.get("workspace_uris"));
        let cwd = match scope {
            ExternalSessionScope::Workspace { root } => {
                if !folders
                    .iter()
                    .any(|folder| same_folder(folder, root, context.host))
                {
                    continue;
                }
                Some(root.clone())
            }
            ExternalSessionScope::All => folders.into_iter().next(),
        };
        let title = sql_text(row, "title")
            .or_else(|| sql_text(row, "preview"))
            .unwrap_or("Untitled session");
        sessions.push(ExternalSessionSummary {
            source: ExternalSessionSource::Antigravity,
            id: id.to_string(),
            title: title_from_text(title, 72),
            cwd,
            updated_at: parse_antigravity_time(context, row.get("last_modified_time")),
            model: None,
            message_count: None,
            file_path: None,
        });
    }
    sort_newest_first(&mut sessions);
    sessions
}

/// Ids, counters and routing keys that surround the text fields in a step payload.
fn is_noise(value: &str) -> bool {
    let trimmed = js::trim(value);
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    trimmed.is_empty()
        || (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        || trimmed.starts_with("bot-")
        || trimmed.starts_with("call_")
        || trimmed == "sessionID"
        || (!trimmed.chars().any(js::is_whitespace) && UUID.is_match(trimmed))
}

/// A user step leads with the prompt as typed, ahead of the model's expanded copy and the
/// tool policy.
fn prompt_text(strings: &[String]) -> Option<String> {
    strings
        .iter()
        .find(|value| !is_noise(value))
        .map(|value| js::trim(value).to_string())
}

/// Replies are stored twice in their step (display copy and model copy) while hidden
/// reasoning is stored once, so the first repeated text field is the visible reply.
fn reply_text(strings: &[String]) -> Option<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for value in strings {
        *counts.entry(value).or_default() += 1;
    }
    strings
        .iter()
        .find(|value| !is_noise(value) && counts.get(value.as_str()).copied().unwrap_or(0) >= 2)
        .map(|value| js::trim(value).to_string())
}

fn is_tool_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
}

fn tool_from_strings(strings: &[String]) -> Option<(String, String)> {
    let call_index = strings.iter().position(|value| value.starts_with("call_"));
    let name = call_index.and_then(|index| strings.get(index + 1))?;
    if !is_tool_name(name) {
        return None;
    }
    let args = strings
        .iter()
        .find(|value| js::trim_start(value).starts_with('{'))
        .map_or("", String::as_str);
    let mut body = args.to_string();
    if let Ok(Value::Object(parsed)) = ubume_json::parse(args) {
        body = ["CommandLine", "AbsolutePath", "TargetFile", "Url", "Query"]
            .into_iter()
            .find_map(|key| string_field(&parsed, key))
            .unwrap_or(args)
            .to_string();
    }
    let summary = strings
        .iter()
        .position(|value| value == "toolSummary")
        .and_then(|index| strings.get(index + 1));
    let skipped = |value: &str| {
        value == name.as_str()
            || value == args
            || summary.is_some_and(|summary| summary == value)
            || value == "toolSummary"
            || value == "toolAction"
    };
    let mut output = "";
    for value in strings {
        if !skipped(value)
            && !is_noise(value)
            && !js::trim_start(value).starts_with('{')
            && !value.starts_with("file:")
            && !value.starts_with("type.googleapis.com")
            && js::utf16_len(value) > js::utf16_len(output)
        {
            output = value;
        }
    }
    let detail = match summary {
        Some(summary) => summary.clone(),
        None => title_from_text(body.split('\n').next().unwrap_or(""), 60),
    };
    let title = if detail.is_empty() {
        name.clone()
    } else {
        format!("{name} · {detail}")
    };
    let parts: Vec<&str> = [body.as_str(), js::trim(output)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    Some((title, clamp_text(&parts.join("\n\n"), TOOL_TEXT_LIMIT)))
}

fn entries_from_steps(
    context: &ExternalSessionContext<'_>,
    path: &str,
) -> Option<Vec<ExternalTranscriptEntry>> {
    let database = open_readonly_database(context.host, path)?;
    let rows = query_rows(
        &database,
        "SELECT step_type, step_payload FROM steps ORDER BY idx",
    )
    .ok()?;
    let mut entries: Vec<ExternalTranscriptEntry> = Vec::new();
    for row in &rows {
        let Some(SqlValue::Blob(payload)) = row.get("step_payload") else {
            continue;
        };
        let step = sql_value_to_number(row.get("step_type").unwrap_or(&SqlValue::Null));
        if step != USER_INPUT_STEP && step != PLANNER_RESPONSE_STEP && step != TOOL_CALL_STEP {
            continue;
        }
        let strings = extract_protobuf_strings(payload, DEFAULT_PROTOBUF_DEPTH);
        let id = format!("antigravity-{}", entries.len());
        let entry = |kind, title: &str, text: String| ExternalTranscriptEntry {
            status: None,
            id: id.clone(),
            kind,
            title: title.to_string(),
            text,
            timestamp: None,
        };
        if step == TOOL_CALL_STEP {
            if let Some((title, text)) = tool_from_strings(&strings) {
                entries.push(entry(ExternalTranscriptEntryKind::Tool, &title, text));
            }
            continue;
        }
        let text = if step == USER_INPUT_STEP {
            prompt_text(&strings)
        } else {
            reply_text(&strings)
        };
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            continue;
        };
        match entries.last_mut() {
            Some(last)
                if step == PLANNER_RESPONSE_STEP
                    && last.kind == ExternalTranscriptEntryKind::Assistant =>
            {
                last.text = format!("{}\n\n{text}", last.text);
            }
            _ if step == USER_INPUT_STEP => {
                entries.push(entry(ExternalTranscriptEntryKind::User, "You", text));
            }
            _ => entries.push(entry(
                ExternalTranscriptEntryKind::Assistant,
                "Antigravity",
                text,
            )),
        }
    }
    Some(entries)
}

fn entries_from_history(
    context: &ExternalSessionContext<'_>,
    root: &str,
    id: &str,
) -> Vec<ExternalTranscriptEntry> {
    let Ok(text) = read_text_file(context.host, &context.join(&[root, "history.jsonl"])) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for record in parse_json_lines(&text, false, false) {
        if !is_type(&record, "conversationId", id) || is_type(&record, "type", "slash_command") {
            continue;
        }
        let Some(display) = string_field(&record, "display") else {
            continue;
        };
        let timestamp = match record.get("timestamp") {
            Some(Value::Number(number)) => {
                // A time no date can hold fails the whole history read.
                match to_iso_string(number.as_f64().unwrap_or(f64::NAN)) {
                    Some(iso) => Some(iso),
                    None => return Vec::new(),
                }
            }
            _ => None,
        };
        entries.push(ExternalTranscriptEntry {
            status: None,
            id: format!("antigravity-history-{}", entries.len()),
            kind: ExternalTranscriptEntryKind::User,
            title: "You".to_string(),
            text: display.to_string(),
            timestamp,
        });
    }
    entries
}

/// A transcript with no entries: the conversation id is not one the reader may open.
fn history_notice_only(summary: &ExternalSessionSummary) -> ExternalTranscript {
    ExternalTranscript {
        summary: summary.clone(),
        entries: Vec::new(),
        notice: Some(HISTORY_NOTICE.to_string()),
    }
}

/// Reads an Antigravity conversation from its step database, or from the prompt history when
/// the steps hold nothing readable. Both carry a notice that the text is approximate.
pub fn read_antigravity_transcript(
    summary: &ExternalSessionSummary,
    context: &ExternalSessionContext<'_>,
) -> ExternalTranscript {
    if !SAFE_CONVERSATION_ID.is_match(&summary.id) {
        return history_notice_only(summary);
    }
    let root = antigravity_cli_dir(context);
    let flavor = context.host.flavor();
    let cwd = &context.host.cwd;
    let conversations_dir = flavor.resolve(cwd, &[&root, "conversations"]);
    let steps_path = flavor.resolve(cwd, &[&conversations_dir, &format!("{}.db", summary.id)]);
    let relative = flavor.relative(cwd, &conversations_dir, &steps_path);
    if relative.is_empty()
        || relative.starts_with(&format!("..{}", flavor.sep()))
        || relative == ".."
        || flavor.is_absolute(&relative)
    {
        return history_notice_only(summary);
    }
    let from_steps = if path_exists(context.host, &steps_path) {
        entries_from_steps(context, &steps_path)
    } else {
        None
    };
    match from_steps {
        Some(entries) if !entries.is_empty() => ExternalTranscript {
            summary: summary.clone(),
            entries,
            notice: Some(STEP_NOTICE.to_string()),
        },
        _ => ExternalTranscript {
            summary: summary.clone(),
            entries: entries_from_history(context, &root, &summary.id),
            notice: Some(HISTORY_NOTICE.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_ids_counters_and_routing_keys() {
        for noise in [
            "",
            "  ",
            "-42",
            "17",
            "bot-1",
            "call_9",
            "sessionID",
            "3bbf88f9-ca08-4a09-ae3f-178193e8c5e3",
            "x3BBF88F9-CA08-4A09-AE3F-178193E8C5E3y",
        ] {
            assert!(is_noise(noise), "{noise:?}");
        }
        for text in [
            "-",
            "1.5",
            "hello",
            "3bbf88f9-ca08-4a09-ae3f-178193e8c5e3 words",
        ] {
            assert!(!is_noise(text), "{text:?}");
        }
    }

    #[test]
    fn tool_names_are_identifiers() {
        assert!(is_tool_name("run_command"));
        assert!(is_tool_name("_x-1"));
        assert!(!is_tool_name("9bad"));
        assert!(!is_tool_name("bad name"));
        assert!(!is_tool_name(""));
    }
}
