//! Finding the native Vibe session a headless run created, so the next turn can resume it.
//! Vibe saves every programmatic run as a session folder; nothing here changes the store.

use ubume_json::Value;

use super::models::read_text;
use crate::clock::Millis;
use crate::external_sessions::store_io::ExternalSessionContext;
use crate::external_sessions::types::ExternalSessionOptions;
use crate::external_sessions::vibe_sessions::vibe_session_dir;
use crate::host::Host;
use crate::time::{Zone, parse_iso};

/// The text of a Vibe message's content: a string, or the strings and `text` fields of a
/// list joined by line breaks.
pub fn extract_vibe_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.as_str()),
                Value::Object(record) => record.get("text").and_then(Value::as_str),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Which session to look for.
#[derive(Debug, Clone, PartialEq)]
pub struct FindVibeSessionOptions {
    /// The workspace the session must have run in.
    pub workspace_root: String,
    /// When the run started; sessions that started more than five seconds earlier are old.
    pub since_ms: Millis,
    /// When given, the session's last user message must be exactly this prompt...
    pub prompt: Option<String>,
    /// ...and its assistant replies after it, joined by blank lines, exactly this response.
    pub response: Option<String>,
    /// The zone a start time without an offset is read in.
    pub zone: Zone,
}

/// A role field of a message record; `Err` where the reference would fail reading the role
/// of a `null` record.
fn role(message: &Value) -> Result<Option<&str>, ()> {
    match message {
        Value::Null => Err(()),
        Value::Object(record) => Ok(record.get("role").and_then(Value::as_str)),
        _ => Ok(None),
    }
}

/// Whether a session's transcript ends with `prompt` answered by exactly `response`.
fn transcript_matches(folder: &str, prompt: &str, response: Option<&str>, host: &Host) -> bool {
    let Some(text) = read_text(&host.join(&[folder, "messages.jsonl"])) else {
        return false;
    };
    let mut records = Vec::new();
    for line in text.split('\n').filter(|line| !line.is_empty()) {
        match ubume_json::parse(line) {
            Ok(record) => records.push(record),
            Err(_) => return false,
        }
    }
    let mut last_user = None;
    for (index, record) in records.iter().enumerate().rev() {
        match role(record) {
            Err(()) => return false,
            Ok(Some("user")) => {
                last_user = Some(index);
                break;
            }
            Ok(_) => {}
        }
    }
    let Some(last_user) = last_user else {
        return false;
    };
    let content = records[last_user]
        .get("content")
        .cloned()
        .unwrap_or(Value::Null);
    if extract_vibe_text(&content) != prompt {
        return false;
    }
    let mut answers = Vec::new();
    for record in &records[last_user + 1..] {
        match role(record) {
            Err(()) => return false,
            Ok(Some("assistant")) => {
                let text = extract_vibe_text(record.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    answers.push(text);
                }
            }
            Ok(_) => {}
        }
    }
    Some(answers.join("\n\n").as_str()) == response
}

/// Finds the session a run just created: the one session in Vibe's session folder that ran
/// in this workspace, started no more than five seconds before the run, and (when a prompt
/// is given) holds exactly that exchange. Two or more matches are ambiguous and give `None`.
pub fn find_latest_vibe_session(options: &FindVibeSessionOptions, host: &Host) -> Option<String> {
    let session_options = ExternalSessionOptions {
        home: Some(host.home.clone()),
        env: None,
    };
    let context = ExternalSessionContext {
        host,
        options: &session_options,
        zone: options.zone,
    };
    let session_root = vibe_session_dir(&context).ok()?;
    let flavor = host.flavor();
    let workspace_root = flavor.resolve(&host.cwd, &[&options.workspace_root]);
    let entries = std::fs::read_dir(&session_root).ok()?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let folder = flavor.join(&[&session_root, &name]);
        let Some(meta) = read_text(&flavor.join(&[&folder, "meta.json"]))
            .and_then(|text| ubume_json::parse(&text).ok())
        else {
            continue;
        };
        let Some(meta) = meta.as_object() else {
            continue;
        };
        let (Some(session_id), Some(start_time)) = (
            meta.get("session_id").and_then(Value::as_str),
            meta.get("start_time").and_then(Value::as_str),
        ) else {
            continue;
        };
        let directory = meta
            .get("environment")
            .and_then(Value::as_object)
            .and_then(|environment| environment.get("working_directory"))
            .and_then(Value::as_str);
        if directory != Some(workspace_root.as_str()) {
            continue;
        }
        // Five seconds absorb clock skew between the spawn time and Vibe's own start time.
        match parse_iso(start_time, options.zone) {
            Some(start) if start.is_finite() && start >= options.since_ms - 5_000.0 => {}
            _ => continue,
        }
        if let Some(prompt) = &options.prompt
            && !transcript_matches(&folder, prompt, options.response.as_deref(), host)
        {
            continue;
        }
        candidates.push(session_id.to_string());
    }
    (candidates.len() == 1).then(|| candidates.remove(0))
}
