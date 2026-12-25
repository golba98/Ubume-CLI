//! Claude Code sessions: listed from `<config>/projects/<encoded folder>/<id>.jsonl` with
//! bounded reads of each file's head and tail, and streamed back as transcript entries.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Value};
use ubume_text::{clamp_text, js, title_from_text};

use crate::host::Host;
use crate::time::to_iso_string;
use crate::workspace::workspace_root::same_folder;

use super::codex_sessions::{EntryList, is_type, pattern, sort_newest_first};
use super::store_io::{
    ExternalSessionContext, JsonRecord, env_value, file_stat, for_each_json_line,
    map_with_concurrency, read_folder, read_head_json_lines, read_tail_json_lines, resolve_home,
    string_field,
};
use super::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary, ExternalTranscript,
    ExternalTranscriptEntryKind, ExternalTranscriptEntryStatus,
};

const HEAD_BYTES: u64 = 64 * 1024;
const TAIL_BYTES: u64 = 64 * 1024;
const TOOL_TEXT_LIMIT: usize = 16 * 1024;

static COMMAND_NAME: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"<command-name>([^<]*)</command-name>"));
static COMMAND_ARGS: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"<command-args>([^<]*)</command-args>"));

fn claude_projects_dir(context: &ExternalSessionContext<'_>) -> String {
    let config = env_value(context, "CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| context.join(&[&resolve_home(context), ".claude"]));
    context.join(&[&config, "projects"])
}

/// The folder name Claude Code gives a project: its working folder with every character
/// other than an ASCII letter or digit replaced by `-` (one per UTF-16 unit).
pub fn encode_claude_project_dir(cwd: &str) -> String {
    let mut encoded = String::with_capacity(cwd.len());
    for character in cwd.chars() {
        if character.is_ascii_alphanumeric() {
            encoded.push(character);
        } else {
            for _ in 0..character.len_utf16() {
                encoded.push('-');
            }
        }
    }
    encoded
}

fn text_blocks(content: Option<&Value>) -> Vec<&str> {
    match content {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                let block = block.as_object()?;
                if !is_type(block, "type", "text") {
                    return None;
                }
                block.get("text")?.as_str()
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The visible prompt text; injected context (`<system-reminder>`, command wrappers,
/// caveats) is dropped.
fn user_prompt_text(record: &JsonRecord) -> Option<String> {
    let message = record.get("message")?.as_object()?;
    let blocks: Vec<&str> = text_blocks(message.get("content"))
        .into_iter()
        .filter(|block| !js::trim(block).is_empty() && !js::trim_start(block).starts_with('<'))
        .collect();
    let joined = blocks.join("\n\n");
    let text = js::trim(&joined);
    (!text.is_empty()).then(|| text.to_string())
}

fn is_transcript_record(record: &JsonRecord) -> bool {
    !matches!(record.get("isMeta"), Some(Value::Bool(true)))
        && !matches!(record.get("isSidechain"), Some(Value::Bool(true)))
}

fn summarize_session_file(
    context: &ExternalSessionContext<'_>,
    path: &str,
) -> Option<ExternalSessionSummary> {
    let host = context.host;
    let (size, mtime) = file_stat(host, path).ok()?;
    let head = read_head_json_lines(host, path, size, HEAD_BYTES).ok()?;
    let mut cwd: Option<&str> = None;
    let mut prompt: Option<String> = None;
    for record in &head {
        if cwd.is_none() {
            cwd = string_field(record, "cwd");
        }
        if prompt.is_none() && is_type(record, "type", "user") && is_transcript_record(record) {
            prompt = user_prompt_text(record);
        }
    }
    if prompt.is_none() && size <= HEAD_BYTES {
        return None;
    }

    let tail;
    let title_records: Vec<&JsonRecord> = if size > HEAD_BYTES {
        tail = read_tail_json_lines(host, path, size, TAIL_BYTES).ok()?;
        head.iter().chain(tail.iter()).collect()
    } else {
        head.iter().collect()
    };
    let mut model: Option<&str> = None;
    let mut custom_title: Option<&str> = None;
    let mut ai_title: Option<&str> = None;
    let mut summary_title: Option<&str> = None;
    for record in title_records {
        // The latest model wins: sessions can switch models with /model.
        if is_type(record, "type", "assistant")
            && let Some(message) = record.get("message").and_then(Value::as_object)
        {
            if let Some(candidate) = string_field(message, "model")
                && !candidate.starts_with('<')
            {
                model = Some(candidate);
            }
        } else if is_type(record, "type", "custom-title") {
            custom_title = string_field(record, "customTitle").or(custom_title);
        } else if is_type(record, "type", "ai-title") {
            ai_title = string_field(record, "aiTitle").or(ai_title);
        } else if is_type(record, "type", "summary") {
            summary_title = string_field(record, "summary").or(summary_title);
        }
    }

    let title = custom_title
        .or(ai_title)
        .or(summary_title)
        .or(prompt.as_deref())
        .unwrap_or("Untitled session");
    Some(ExternalSessionSummary {
        source: ExternalSessionSource::Claude,
        id: context
            .host
            .flavor()
            .basename(path, Some(".jsonl"))
            .to_string(),
        title: title_from_text(title, 72),
        cwd: cwd.map(str::to_string),
        updated_at: to_iso_string(mtime)?,
        model: model.map(str::to_string),
        message_count: None,
        file_path: Some(path.to_string()),
    })
}

fn session_files(context: &ExternalSessionContext<'_>, dir: &str) -> Vec<String> {
    read_folder(context.host, dir)
        .map(|entries| {
            entries
                .into_iter()
                .filter(|entry| entry.is_file && entry.name.ends_with(".jsonl"))
                .map(|entry| context.join(&[dir, &entry.name]))
                .collect()
        })
        .unwrap_or_default()
}

/// Lists Claude Code sessions, newest first, from bounded reads of each session file. In a
/// workspace scope only that folder's project is read, and a session recording another
/// folder is left out (encoded names can collide). A missing store gives no sessions.
pub fn list_claude_sessions(
    scope: &ExternalSessionScope,
    context: &ExternalSessionContext<'_>,
) -> Vec<ExternalSessionSummary> {
    let root = claude_projects_dir(context);
    let dirs: Vec<String> = match scope {
        ExternalSessionScope::Workspace { root: workspace } => {
            vec![context.join(&[&root, &encode_claude_project_dir(workspace)])]
        }
        ExternalSessionScope::All => match read_folder(context.host, &root) {
            Ok(entries) => entries
                .into_iter()
                .filter(|entry| entry.is_dir)
                .map(|entry| context.join(&[&root, &entry.name]))
                .collect(),
            Err(_) => return Vec::new(),
        },
    };
    let files: Vec<String> = dirs
        .iter()
        .flat_map(|dir| session_files(context, dir))
        .collect();
    let mut sessions: Vec<ExternalSessionSummary> =
        map_with_concurrency(&files, 16, |file| summarize_session_file(context, file))
            .into_iter()
            .flatten()
            .filter(|summary| match scope {
                ExternalSessionScope::All => true,
                ExternalSessionScope::Workspace { root } => summary
                    .cwd
                    .as_deref()
                    .is_none_or(|cwd| same_folder(cwd, root, context.host)),
            })
            .collect();
    sort_newest_first(&mut sessions);
    sessions
}

/// A tool call's title and body: the command, path, pattern, address, query or prompt it was
/// given, else its input as indented JSON labelled by its first text value.
fn tool_label(name: &str, input: &Object) -> (String, String) {
    let body = [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "prompt",
    ]
    .into_iter()
    .find_map(|key| string_field(input, key))
    .map_or_else(
        || ubume_json::stringify_pretty(&Value::Object(input.clone())),
        str::to_string,
    );
    let first_value = input.values().find_map(|value| match value {
        Value::String(text) if !js::trim(text).is_empty() => Some(text.as_str()),
        _ => None,
    });
    let detail = match string_field(input, "description") {
        Some(description) => description.to_string(),
        None => {
            let source = if body.starts_with('{') {
                first_value.unwrap_or("")
            } else {
                body.split('\n').next().unwrap_or("")
            };
            title_from_text(source, 60)
        }
    };
    let title = if detail.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {detail}")
    };
    (title, body)
}

fn tool_result_text(block: &Object) -> String {
    let joined = text_blocks(block.get("content")).join("\n");
    let text = js::trim(&joined);
    if matches!(block.get("is_error"), Some(Value::Bool(true))) {
        format!("Error: {text}")
    } else {
        text.to_string()
    }
}

/// Streams a Claude Code session file into transcript entries, pairing tool calls with their
/// results and leaving out injected context and side work. A session without a file gives an
/// empty transcript with a notice; an unreadable file is an error.
pub fn read_claude_transcript(
    summary: &ExternalSessionSummary,
    host: &Host,
) -> Result<ExternalTranscript, String> {
    let Some(file_path) = &summary.file_path else {
        return Ok(ExternalTranscript {
            summary: summary.clone(),
            entries: Vec::new(),
            notice: Some("This Claude Code session has no transcript file.".to_string()),
        });
    };
    let mut list = EntryList::new("claude");
    let mut tool_entries: HashMap<String, usize> = HashMap::new();

    for_each_json_line(host, file_path, &mut |record| {
        if !is_transcript_record(&record) {
            return;
        }
        let Some(message) = record.get("message").and_then(Value::as_object) else {
            return;
        };
        let timestamp = string_field(&record, "timestamp");
        let content = message.get("content");
        if is_type(&record, "type", "user") {
            if matches!(record.get("isCompactSummary"), Some(Value::Bool(true))) {
                list.push(
                    ExternalTranscriptEntryKind::Note,
                    "Compacted history",
                    text_blocks(content).join("\n\n"),
                    timestamp,
                );
                return;
            }
            if let Some(Value::String(text)) = content
                && let Some(command) = COMMAND_NAME.captures(text)
            {
                let name = js::trim(command.get(1).map_or("", |group| group.as_str()));
                let args = COMMAND_ARGS
                    .captures(text)
                    .and_then(|captures| captures.get(1))
                    .map(|group| js::trim(group.as_str()))
                    .filter(|args| !args.is_empty());
                let note = match args {
                    Some(args) => format!("{name} {args}"),
                    None => name.to_string(),
                };
                list.push(
                    ExternalTranscriptEntryKind::Note,
                    "Command",
                    note,
                    timestamp,
                );
                return;
            }
            if let Some(Value::Array(blocks)) = content {
                for block in blocks {
                    let Some(block) = block.as_object() else {
                        continue;
                    };
                    if !is_type(block, "type", "tool_result") {
                        continue;
                    }
                    let Some(Value::String(tool_use_id)) = block.get("tool_use_id") else {
                        continue;
                    };
                    let tool = tool_entries.get(tool_use_id).copied();
                    let result = tool_result_text(block);
                    if let Some(index) = tool {
                        let entry = &mut list.entries[index];
                        entry.status = Some(
                            if matches!(block.get("is_error"), Some(Value::Bool(true))) {
                                ExternalTranscriptEntryStatus::Failed
                            } else {
                                ExternalTranscriptEntryStatus::Completed
                            },
                        );
                        if !result.is_empty() {
                            entry.text =
                                clamp_text(&format!("{}\n\n{result}", entry.text), TOOL_TEXT_LIMIT);
                        }
                    }
                }
            }
            if let Some(prompt) = user_prompt_text(&record) {
                list.push(ExternalTranscriptEntryKind::User, "You", prompt, timestamp);
            }
            return;
        }
        if !is_type(&record, "type", "assistant") {
            return;
        }
        let Some(Value::Array(blocks)) = content else {
            return;
        };
        for block in blocks {
            let Some(block) = block.as_object() else {
                continue;
            };
            if is_type(block, "type", "text")
                && let Some(Value::String(text)) = block.get("text")
                && !js::trim(text).is_empty()
            {
                list.push_reply("Claude", js::trim(text), timestamp);
            } else if is_type(block, "type", "tool_use")
                && let Some(Value::String(id)) = block.get("id")
            {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("Tool");
                let empty = Object::new();
                let input = block
                    .get("input")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty);
                let (title, body) = tool_label(name, input);
                let index = list.push(
                    ExternalTranscriptEntryKind::Tool,
                    title,
                    clamp_text(&body, TOOL_TEXT_LIMIT),
                    timestamp,
                );
                tool_entries.insert(id.clone(), index);
            }
        }
    })?;
    Ok(ExternalTranscript {
        summary: summary.clone(),
        entries: list.entries,
        notice: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_folders_are_named_like_claude_code_names_them() {
        assert_eq!(
            encode_claude_project_dir("/home/k9-vortex/Development/2-TypeScript/8-Ubume CLI"),
            "-home-k9-vortex-Development-2-TypeScript-8-Ubume-CLI"
        );
        assert_eq!(encode_claude_project_dir("/é😀"), "----");
    }
}
