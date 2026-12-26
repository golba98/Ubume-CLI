//! Mistral Vibe sessions: one folder per session (`meta.json` and `messages.jsonl`) in the
//! session folder Vibe's `config.toml` names, listed and read back as transcripts.

use std::io;

use ubume_json::{Object, Value};
use ubume_text::{clamp_text, js, title_from_text};

use crate::host::Host;
use crate::time::to_iso_string;
use crate::workspace::workspace_root::same_folder;

use super::codex_sessions::is_type;
use super::store_io::{
    ExternalSessionContext, JsonRecord, env_value, file_stat, for_each_json_line, js_string_of,
    map_with_concurrency, read_folder, read_head_json_lines, read_text_file, resolve_home,
    string_field,
};
use super::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary, ExternalTranscript,
    ExternalTranscriptEntry, ExternalTranscriptEntryKind,
};

const HEAD_BYTES: u64 = 64 * 1024;

/// `text.replace(/^~(?=[/\\]|$)/, home)`, where `$` sequences in `home` are replacement
/// patterns as in JavaScript.
fn expand_home(configured: &str, home: &str) -> String {
    let Some(rest) = configured.strip_prefix('~') else {
        return configured.to_string();
    };
    if !(rest.is_empty() || rest.starts_with(['/', '\\'])) {
        return configured.to_string();
    }
    let mut replacement = String::new();
    let mut characters = home.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '$' {
            replacement.push(character);
            continue;
        }
        match characters.peek() {
            Some('$') => {
                characters.next();
                replacement.push('$');
            }
            Some('&') => {
                characters.next();
                replacement.push('~');
            }
            Some('`') => {
                characters.next();
            }
            Some('\'') => {
                characters.next();
                replacement.push_str(rest);
            }
            _ => replacement.push('$'),
        }
    }
    format!("{replacement}{rest}")
}

/// The folder Vibe saves sessions in: `session_logging.save_dir` from `config.toml` (with
/// `~` expanded, relative to the Vibe home), else `<vibe home>/logs/session`. A config file
/// that exists but cannot be read or parsed is an error. Nothing is created.
pub fn vibe_session_dir(context: &ExternalSessionContext<'_>) -> Result<String, String> {
    let flavor = context.host.flavor();
    let home = env_value(context, "VIBE_HOME")
        .unwrap_or_else(|| context.join(&[&resolve_home(context), ".vibe"]));
    match read_text_file(context.host, &context.join(&[&home, "config.toml"])) {
        Ok(text) => {
            let config = crate::config::layered_config::parse_toml_document(&text)?;
            let configured = config
                .get("session_logging")
                .and_then(Value::as_object)
                .and_then(|logging| string_field(logging, "save_dir"));
            if let Some(configured) = configured {
                let expanded = expand_home(configured, &resolve_home(context));
                return Ok(if flavor.is_absolute(&expanded) {
                    expanded
                } else {
                    flavor.resolve(&context.host.cwd, &[&home, &expanded])
                });
            }
        }
        Err((io::ErrorKind::NotFound, _)) => {}
        Err((_, message)) => return Err(message),
    }
    Ok(context.join(&[&home, "logs", "session"]))
}

fn text_content(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.as_object()?.get("text")?.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn summarize(context: &ExternalSessionContext<'_>, path: &str) -> Option<ExternalSessionSummary> {
    let host = context.host;
    let text = read_text_file(host, &context.join(&[path, "meta.json"])).ok()?;
    let Ok(Value::Object(metadata)) = ubume_json::parse(&text) else {
        return None;
    };
    let id = string_field(&metadata, "session_id")?;
    let file_path = context.join(&[path, "messages.jsonl"]);
    let (size, mtime) = file_stat(host, &file_path).ok()?;
    let head = read_head_json_lines(host, &file_path, size, HEAD_BYTES).ok()?;
    let prompt = head.iter().find(|message| is_type(message, "role", "user"));
    if prompt.is_none() && size == 0 {
        return None;
    }
    let empty = Object::new();
    let environment = metadata
        .get("environment")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let config = metadata
        .get("config")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let model = string_field(&metadata, "model").or_else(|| string_field(config, "active_model"));
    let title = match string_field(&metadata, "title") {
        Some(title) => title.to_string(),
        None => {
            let content = text_content(prompt.and_then(|prompt| prompt.get("content")));
            if content.is_empty() {
                "Untitled session".to_string()
            } else {
                content
            }
        }
    };
    let message_count = match metadata.get("total_messages") {
        Some(Value::Number(number)) => number.as_u64().or_else(|| {
            number
                .as_f64()
                .filter(|count| count.fract() == 0.0 && *count >= 0.0 && *count < 1.8e19)
                .map(|count| count as u64)
        }),
        _ => None,
    };
    Some(ExternalSessionSummary {
        source: ExternalSessionSource::Vibe,
        id: id.to_string(),
        title: title_from_text(&title, 72),
        cwd: string_field(environment, "working_directory").map(str::to_string),
        updated_at: to_iso_string(mtime)?,
        model: model.map(str::to_string),
        message_count,
        file_path: Some(file_path),
    })
}

/// Lists Mistral Vibe sessions, newest first (then by id). One damaged or half-written
/// session never hides the others; a missing session folder gives no sessions, and an
/// unreadable configuration or session folder is an error.
pub fn list_vibe_sessions(
    scope: &ExternalSessionScope,
    context: &ExternalSessionContext<'_>,
) -> Result<Vec<ExternalSessionSummary>, String> {
    let root = vibe_session_dir(context)?;
    let entries = match read_folder(context.host, &root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(crate::node_error::path_error_message(
                &error, "scandir", &root,
            ));
        }
    };
    let folders: Vec<String> = entries
        .into_iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| context.join(&[&root, &entry.name]))
        .collect();
    let mut sessions: Vec<ExternalSessionSummary> =
        map_with_concurrency(&folders, 8, |folder| summarize(context, folder))
            .into_iter()
            .flatten()
            .filter(|summary| match scope {
                ExternalSessionScope::All => true,
                ExternalSessionScope::Workspace { root } => summary
                    .cwd
                    .as_deref()
                    .is_some_and(|cwd| same_folder(cwd, root, context.host)),
            })
            .collect();
    sessions.sort_by(|left, right| {
        js::locale_compare(&right.updated_at, &left.updated_at)
            .then_with(|| js::locale_compare(&left.id, &right.id))
    });
    Ok(sessions)
}

fn role_kind(role: Option<&Value>) -> ExternalTranscriptEntryKind {
    match role.and_then(Value::as_str) {
        Some("user") => ExternalTranscriptEntryKind::User,
        Some("assistant") => ExternalTranscriptEntryKind::Assistant,
        Some("tool") => ExternalTranscriptEntryKind::Tool,
        _ => ExternalTranscriptEntryKind::Note,
    }
}

fn role_title(message: &JsonRecord) -> String {
    match message.get("role") {
        Some(Value::String(role)) if role == "tool" => {
            string_field(message, "name").unwrap_or("Tool").to_string()
        }
        None | Some(Value::Null) => "Note".to_string(),
        Some(role) => js_string_of(role),
    }
}

/// Reads a Mistral Vibe session's messages and tool calls into transcript entries. A session
/// without a transcript location or an unreadable file is an error.
pub fn read_vibe_transcript(
    summary: &ExternalSessionSummary,
    host: &Host,
) -> Result<ExternalTranscript, String> {
    let Some(file_path) = &summary.file_path else {
        return Err("Mistral Vibe session has no transcript location.".to_string());
    };
    let mut entries: Vec<ExternalTranscriptEntry> = Vec::new();
    for_each_json_line(host, file_path, &mut |message| {
        let text = text_content(message.get("content"));
        if !text.is_empty() {
            entries.push(ExternalTranscriptEntry {
                status: None,
                id: format!("vibe-{}", entries.len()),
                kind: role_kind(message.get("role")),
                title: role_title(&message),
                text: clamp_text(&text, 64 * 1024),
                timestamp: None,
            });
        }
        if let Some(Value::Array(calls)) = message.get("tool_calls") {
            for call in calls {
                let Some(function) = call
                    .as_object()
                    .and_then(|call| call.get("function"))
                    .and_then(Value::as_object)
                else {
                    continue;
                };
                entries.push(ExternalTranscriptEntry {
                    status: None,
                    id: format!("vibe-{}", entries.len()),
                    kind: ExternalTranscriptEntryKind::Tool,
                    title: string_field(function, "name").unwrap_or("Tool").to_string(),
                    text: clamp_text(string_field(function, "arguments").unwrap_or(""), 16 * 1024),
                    timestamp: None,
                });
            }
        }
    })?;
    Ok(ExternalTranscript {
        summary: summary.clone(),
        entries,
        notice: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_tilde_becomes_the_home_folder() {
        assert_eq!(expand_home("~/x", "/h"), "/h/x");
        assert_eq!(expand_home("~", "/h"), "/h");
        assert_eq!(expand_home("~\\x", "/h"), "/h\\x");
        assert_eq!(expand_home("~user/x", "/h"), "~user/x");
        assert_eq!(expand_home("a/~", "/h"), "a/~");
        assert_eq!(expand_home("~/x", "/h$&$$$`$'$1"), "/h~$/x$1/x");
    }
}
