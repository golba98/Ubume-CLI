//! The assistant message saved for a finished run.
//!
//! A run saves a short, deterministic record of what it did (files changed, commands run)
//! beside its reply, so `/resume` shows useful context without replaying tool output.
//! Completed replies are kept byte for byte, because local harness session reuse hashes them;
//! interrupted replies keep whatever streamed, followed by a note saying how the run ended.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use ubume_text::js;

use crate::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use crate::workspace::types::RunFileOperation;

crate::string_enum! {
    /// How a run ended, for the message saved with it.
    pub enum PersistedRunStatus {
        Completed = "completed",
        Canceled = "canceled",
        Failed = "failed",
    }
}

/// A file a run touched, as the saved activity summary lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedFileActivity {
    /// The file's path within the workspace.
    pub path: String,
    /// What the run did to the file.
    pub operation: RunFileOperation,
}

/// What a finished run produced, for [`build_persisted_assistant_message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRunOutput<'a> {
    /// How the run ended.
    pub status: PersistedRunStatus,
    /// The reply as the screen rendered it, for providers that do not stream.
    pub rendered_response: Option<&'a str>,
    /// The whole reply as the provider streamed it.
    pub complete_response: Option<&'a str>,
    /// Whatever reply text streamed before the run ended.
    pub streamed_text: &'a str,
    /// The error a failed run reported.
    pub error_message: Option<&'a str>,
    /// The commands the run's tools ran, in order.
    pub tool_commands: &'a [String],
    /// The files the run touched, in order.
    pub file_activity: &'a [PersistedFileActivity],
}

const MAX_SUMMARY_FILES: usize = 20;
const MAX_SUMMARY_COMMANDS: usize = 10;
const MAX_COMMAND_CHARS: usize = 80;
const MAX_ERROR_CHARS: usize = 200;

/// The reply text to save: the streamed reply when there is one, else the rendered one.
pub fn select_persisted_assistant_response<'a>(
    rendered_response: Option<&'a str>,
    complete_response: Option<&'a str>,
) -> Option<&'a str> {
    complete_response.or(rendered_response)
}

/// Cuts `value` to `max_chars` UTF-16 units, ending with an ellipsis.
///
/// A cut inside a surrogate pair leaves half of the pair in the reference, which keeps it
/// from trimming the spaces before it; the half itself is dropped here, as it is when a file
/// holding it is read. So spaces are trimmed only when the cut fell between whole characters.
fn truncate(value: &str, max_chars: usize) -> String {
    if js::utf16_len(value) <= max_chars {
        return value.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let head = js::slice(value, 0, keep as i64);
    let split_pair = js::utf16_len(head) < keep;
    let head = if split_pair { head } else { js::trim_end(head) };
    format!("{head}…")
}

fn join_capped(items: &[String], cap: usize) -> String {
    let shown = items
        .iter()
        .take(cap)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > cap {
        format!("{shown}, +{} more", items.len() - cap)
    } else {
        shown
    }
}

/// `text.replace(/\s+/g, " ")`: every run of JavaScript whitespace becomes one space.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for scalar in text.chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(scalar);
            in_space = false;
        }
    }
    out
}

/// A short, deterministic record of what a run did, saved with its reply for `/resume`: one
/// line for the files changed and one for the commands run, each capped. Empty when the run
/// did neither.
pub fn format_run_activity_summary(
    tool_commands: &[String],
    file_activity: &[PersistedFileActivity],
) -> String {
    let mut files: IndexMap<&str, RunFileOperation> = IndexMap::new();
    for entry in file_activity {
        let path = js::trim(&entry.path);
        if path.is_empty() {
            continue;
        }
        // A file created during the run stays "created" even if it was edited again.
        if files.get(path) == Some(&RunFileOperation::Created)
            && entry.operation == RunFileOperation::Modified
        {
            continue;
        }
        files.insert(path, entry.operation);
    }
    let mut commands: Vec<String> = Vec::new();
    for command in tool_commands {
        let collapsed = collapse_whitespace(command);
        let command = js::trim(&collapsed);
        if command.is_empty() {
            continue;
        }
        let command = truncate(command, MAX_COMMAND_CHARS);
        if !commands.contains(&command) {
            commands.push(command);
        }
    }

    let mut lines: Vec<String> = Vec::new();
    if !files.is_empty() {
        let entries: Vec<String> = files
            .iter()
            .map(|(path, operation)| format!("{path} ({operation})"))
            .collect();
        lines.push(format!(
            "Files changed: {}",
            join_capped(&entries, MAX_SUMMARY_FILES)
        ));
    }
    if !commands.is_empty() {
        lines.push(format!(
            "Commands run: {}",
            join_capped(&commands, MAX_SUMMARY_COMMANDS)
        ));
    }
    lines.join("\n")
}

fn assistant_message(content: String, activity_summary: Option<String>) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role: ConversationMessageRole::Assistant,
        content,
        activity_summary,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

/// The assistant message saved for a finished run, or `None` when there is nothing to save.
///
/// A completed reply is kept unchanged with the activity summary beside it. A canceled or
/// failed run saves the streamed text, a note saying how the run ended (with the first line
/// of the error, for a failure) and the summary, in one message.
pub fn build_persisted_assistant_message(
    input: &PersistedRunOutput<'_>,
) -> Option<ConversationMessage> {
    let summary = format_run_activity_summary(input.tool_commands, input.file_activity);

    if input.status == PersistedRunStatus::Completed {
        let content =
            select_persisted_assistant_response(input.rendered_response, input.complete_response);
        if let Some(content) = content.filter(|content| !js::trim(content).is_empty()) {
            let summary = (!summary.is_empty()).then_some(summary);
            return Some(assistant_message(content.to_string(), summary));
        }
        return (!summary.is_empty()).then(|| assistant_message(summary, None));
    }

    let partial = js::trim(input.streamed_text);
    if partial.is_empty() && summary.is_empty() {
        return None;
    }
    let first_error_line = input.error_message.and_then(|message| {
        message
            .split('\n')
            .find(|line| !js::trim(line).is_empty())
            .map(js::trim)
    });
    let note = if input.status == PersistedRunStatus::Canceled {
        "[Run canceled before finishing]".to_string()
    } else {
        match first_error_line {
            Some(line) => format!("[Run failed: {}]", truncate(line, MAX_ERROR_CHARS)),
            None => "[Run failed]".to_string(),
        }
    };
    let content = [partial, note.as_str(), summary.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(assistant_message(content, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_inside_a_surrogate_pair_keeps_the_spaces_before_it() {
        // The reference keeps "xxxxabc \ud83d…"; its half character is dropped on reading.
        assert_eq!(truncate("xxxxabc 😀tail", 10), "xxxxabc …");
        // A cut between whole characters trims the spaces.
        assert_eq!(truncate("xxxxabc  tail", 10), "xxxxabc…");
        assert_eq!(truncate("short", 10), "short");
    }

    #[test]
    fn whitespace_runs_collapse_to_one_space() {
        assert_eq!(collapse_whitespace("  npm \t\n test\u{a0} "), " npm test ");
    }
}
