//! Workbench state: the saved snapshot, the prompt queue and what is built on them.
//!
//! The snapshot and the queue are defined in their own modules and named here as well, so
//! the workbench has one place to import from. This module owns the two tools that work on
//! workbench data: the per-turn budget for captured tool output, and the entries of the
//! transcript inspection view.

use std::collections::HashMap;
use ubume_text::js;

use ubume_text::sanitize::sanitize_terminal_output;

use super::tool_details::output_tail;
use super::types::{RunToolActivity, TimelineEvent};
use crate::time::{Zone, format_time};

pub use super::prompt_queue::{PromptQueue, QueuedPrompt, queued_prompt};
pub use super::workbench_snapshot::{
    FileAttachment, UnknownFields, WorkbenchRejection, WorkbenchSnapshot, events_before_turn,
    parse_workbench, parse_workbench_detailed, restored_events,
};

/// The most captured output one tool keeps, in UTF-8 bytes.
pub const TOOL_OUTPUT_BYTES: usize = 256 * 1024;
/// The most captured output all tools of one turn keep together, in UTF-8 bytes.
const TURN_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Bounds the tool output captured during one turn.
///
/// One chatty command cannot crowd out the rest: a tool keeps at most [`TOOL_OUTPUT_BYTES`],
/// and the whole turn at most 8 MiB. Repeated updates of the same tool are not charged
/// twice; only its latest accepted output counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutputBudget {
    sizes: HashMap<String, usize>,
}

impl ToolOutputBudget {
    /// An empty budget for a new turn.
    pub fn new() -> ToolOutputBudget {
        ToolOutputBudget::default()
    }

    /// `activity` with its output cut to what is left of the turn's budget.
    ///
    /// A cut ends at a character boundary, never inside a character, and sets
    /// `output_truncated` so the user knows the output is incomplete. A byte order mark at
    /// the start of a cut output is dropped, as the reference's decoder drops it. The end of a
    /// cut output is kept in the details, because that is where a failure shows.
    pub fn bound(&mut self, activity: &RunToolActivity) -> RunToolActivity {
        let Some(output) = activity.output.as_deref() else {
            return activity.clone();
        };
        let occupied_by_others: usize = self
            .sizes
            .iter()
            .filter(|(id, _)| **id != activity.id)
            .map(|(_, bytes)| *bytes)
            .sum();
        let cap = TOOL_OUTPUT_BYTES.min(TURN_OUTPUT_BYTES.saturating_sub(occupied_by_others));
        let over = output.len() > cap;
        let bounded = if over {
            let mut end = cap;
            while !output.is_char_boundary(end) {
                end -= 1;
            }
            let head = &output[..end];
            head.strip_prefix('\u{FEFF}').unwrap_or(head)
        } else {
            output
        };
        self.sizes.insert(activity.id.clone(), bounded.len());
        let mut details = activity.details.clone();
        if over && details.output_tail.is_none() {
            details.output_tail = Some(output_tail(output));
        }
        RunToolActivity {
            output: Some(bounded.to_string()),
            output_truncated: Some(activity.output_truncated.unwrap_or(false) || over),
            details,
            ..activity.clone()
        }
    }
}

/// One entry of the transcript inspection view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectionEntry {
    /// A key unique within the view, such as `run-4` or `tool-4-call_1`.
    pub id: String,
    /// One line: the event's time and what it is.
    pub title: String,
    /// The event's full text.
    pub details: String,
}

fn joined<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts.into_iter().collect::<Vec<_>>().join("\n")
}

/// The entries the workbench inspection view lists: one per prompt, reply, run, shell command
/// and tool call, each titled with the time of its event in `zone`. Titles and details are
/// sanitized, because tool and shell output can hold terminal control sequences.
pub fn inspection_entries(events: &[TimelineEvent], zone: Zone) -> Vec<InspectionEntry> {
    let mut entries: Vec<InspectionEntry> = Vec::new();
    for event in events {
        let time = format_time(event.created_at(), zone);
        match event {
            TimelineEvent::User(user) => entries.push(InspectionEntry {
                id: format!("user-{}", user.id),
                title: format!("{time} · Prompt"),
                details: user.prompt.clone(),
            }),
            TimelineEvent::Assistant(assistant) => entries.push(InspectionEntry {
                id: format!("assistant-{}", assistant.id),
                title: format!("{time} · Answer"),
                details: assistant.full_content(),
            }),
            TimelineEvent::Run(run) => {
                let activity: Vec<String> = run
                    .activity
                    .iter()
                    .map(|item| format!("{}: {}", item.operation, item.path))
                    .collect();
                let details = joined(
                    [
                        run.summary.as_str(),
                        run.error_message.value().map_or("", String::as_str),
                    ]
                    .into_iter()
                    .chain(activity.iter().map(String::as_str))
                    .chain(run.progress_entries.iter().map(|item| item.text.as_str())),
                );
                entries.push(InspectionEntry {
                    id: format!("run-{}", run.id),
                    title: format!("{time} · {} · {}", run.runtime.model, run.status),
                    details,
                });
                entries.extend(run.tool_activities.iter().map(|tool| {
                    InspectionEntry {
                        id: format!("tool-{}-{}", run.id, tool.id),
                        title: format!("{} · {}", tool.status, tool.command),
                        details: joined(
                            [
                                tool.summary.value().map_or("", String::as_str),
                                tool.output.as_deref().unwrap_or(
                                    "Detailed output was not supplied by this provider.",
                                ),
                                if tool.output_truncated == Some(true) {
                                    "[Output truncated]"
                                } else {
                                    ""
                                },
                            ]
                            .into_iter()
                            .filter(|part| !part.is_empty()),
                        ),
                    }
                }));
            }
            TimelineEvent::Shell(shell) => {
                let lost = match shell.earlier_lines {
                    0 => None,
                    1 => Some("[1 earlier line was not kept]".to_string()),
                    lines => Some(format!(
                        "[{} earlier lines were not kept]",
                        js::to_locale_string_en_us(lines as f64)
                    )),
                };
                entries.push(InspectionEntry {
                    id: format!("shell-{}", shell.id),
                    title: format!("{time} · {} · {}", shell.status, shell.command),
                    details: joined(
                        lost.iter()
                            .chain(&shell.lines)
                            .chain(&shell.stderr_lines)
                            .map(String::as_str),
                    ),
                });
            }
            TimelineEvent::System(notice) => entries.push(InspectionEntry {
                id: format!("system-{}", notice.id),
                title: format!("{time} · {}", notice.title),
                details: notice.content.clone(),
            }),
            TimelineEvent::Error(notice) => entries.push(InspectionEntry {
                id: format!("error-{}", notice.id),
                title: format!("{time} · {}", notice.title),
                details: notice.content.clone(),
            }),
        }
    }
    entries
        .into_iter()
        .map(|entry| InspectionEntry {
            id: entry.id,
            title: sanitize_terminal_output(&entry.title),
            details: sanitize_terminal_output(&entry.details),
        })
        .collect()
}
