//! Pure view-model helpers for run activity, shared by every row builder that draws a run so
//! they select, merge and label activity identically.
//!
//! Covers which file activity entries to show, thinking-block coalescing, stripping shell
//! wrappers from action commands, and friendly action labels. The raw-output fallback is
//! kept as two functions that always turn it off.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::clock::Millis;
use ubume_core::session::types::{
    RunEvent, RunProgressBlock, RunStatus, RunToolActivity, ToolAuthorization, ToolStatus,
};
use ubume_core::workspace::types::RunFileActivity;
use ubume_text::js;

use crate::render::terminal_answer_format::{
    JS_SPACE_CLASS, format_terminal_answer_inline, pattern,
};

/// File entries shown while a run is still going.
const MAX_VISIBLE_ACTIVE_ACTIVITY: usize = 6;
/// File entries shown once a run has finished.
const MAX_VISIBLE_SUMMARY_ACTIVITY: usize = 4;

/// The trailing file-activity entries to display, and how many older ones were left out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisibleRunActivity<'a> {
    /// The entries to show, oldest first.
    pub visible: &'a [RunFileActivity],
    /// How many older entries were dropped.
    pub hidden_count: usize,
}

/// Picks the file-activity entries to display: up to six of the live `activity` list while
/// the run is running, otherwise up to four of the summary's recent entries (falling back to
/// `activity` when there is no summary).
pub fn select_visible_run_activity(event: &RunEvent) -> VisibleRunActivity<'_> {
    let running = event.status == RunStatus::Running;
    let source: &[RunFileActivity] = if running {
        &event.activity
    } else {
        event
            .activity_summary
            .as_ref()
            .map_or(&event.activity, |summary| &summary.recent)
    };
    let limit = if running {
        MAX_VISIBLE_ACTIVE_ACTIVITY
    } else {
        MAX_VISIBLE_SUMMARY_ACTIVITY
    };
    let visible = &source[source.len().saturating_sub(limit)..];
    VisibleRunActivity {
        visible,
        hidden_count: source.len() - visible.len(),
    }
}

/// Whether a run's raw output should be shown instead of its structured activity. Always
/// false: the raw-output fallback is turned off.
pub fn should_show_raw_output_fallback(_event: &RunEvent) -> bool {
    false
}

/// The raw output lines the fallback would show. Always empty: the fallback is turned off.
pub fn get_visible_raw_output_lines(_event: &RunEvent) -> Vec<String> {
    Vec::new()
}

/// The one-line `N files touched  +created  ~modified  -deleted` summary, or `None` when
/// there is no summary or no touched file.
pub fn format_run_activity_stats(event: &RunEvent) -> Option<String> {
    let summary = event.activity_summary.as_ref()?;
    if event.touched_file_count == 0 {
        return None;
    }
    let count = event.touched_file_count;
    Some(
        [
            format!("{count} file{} touched", if count == 1 { "" } else { "s" }),
            format!("+{}", summary.created),
            format!("~{}", summary.modified),
            format!("-{}", summary.deleted),
        ]
        .join("  "),
    )
}

/// A stream event that may be a thinking block, for [`coalesce_consecutive_thinking`].
pub trait ThinkingEvent: Clone {
    /// The thinking block when this event is a thinking event, `None` for any other kind.
    fn thinking_block(&self) -> Option<&RunProgressBlock>;

    /// This thinking event carrying `block` instead of its own.
    fn with_thinking_block(&self, block: RunProgressBlock) -> Self;
}

/// `Math.max` over timestamps: NaN wins, and positive zero beats negative zero.
fn js_max(values: impl Iterator<Item = Millis>) -> Millis {
    values.fold(f64::NEG_INFINITY, |largest, value| {
        if largest.is_nan() || value.is_nan() {
            f64::NAN
        } else if value > largest || (value == 0.0 && largest == 0.0 && largest.is_sign_negative())
        {
            value
        } else {
            largest
        }
    })
}

/// Merges each run of consecutive thinking events into one, so contiguous chain-of-thought
/// draws under one header. Local models emit every reasoning paragraph as its own progress
/// item, which would otherwise stack one labelled block per sentence. Thoughts separated by
/// a tool call or response segment stay separate: only uninterrupted runs merge.
///
/// The merged event keeps the first member's identity (stream position, block id), so row
/// keys derived from it stay stable. Its text joins the non-blank member texts with blank
/// lines, its update time is the latest member's, and its status is the last member's.
pub fn coalesce_consecutive_thinking<T: ThinkingEvent>(events: &[T]) -> Vec<T> {
    let mut result = Vec::with_capacity(events.len());
    let mut index = 0;
    while index < events.len() {
        let event = &events[index];
        let Some(first) = event.thinking_block() else {
            result.push(event.clone());
            index += 1;
            continue;
        };
        let mut end = index + 1;
        while end < events.len() && events[end].thinking_block().is_some() {
            end += 1;
        }
        if end - index == 1 {
            result.push(event.clone());
            index = end;
            continue;
        }

        let members: Vec<&RunProgressBlock> = events[index..end]
            .iter()
            .filter_map(ThinkingEvent::thinking_block)
            .collect();
        let mut merged = first.clone();
        merged.text = members
            .iter()
            .map(|block| block.text.as_str())
            .filter(|text| !js::trim(text).is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        merged.updated_at = js_max(members.iter().map(|block| block.updated_at));
        if let Some(last) = members.last() {
            merged.status = last.status;
        }
        result.push(event.with_thinking_block(merged));
        index = end;
    }
    result
}

/// Text between two single or two double quotes loses them.
fn strip_outer_quotes(text: &str) -> &str {
    if (text.starts_with('\'') && text.ends_with('\''))
        || (text.starts_with('"') && text.ends_with('"'))
    {
        return js::slice(text, 1, -1);
    }
    text
}

/// Unescapes `\"`, trims, and compacts local file paths for display.
fn clean_command(command: &str) -> String {
    format_terminal_answer_inline(&js::trim(command).replace("\\\"", "\""))
}

/// A PowerShell executable given by a quoted full path, then `-Command`.
static QUOTED_POWERSHELL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?s)^"[^"]*(?i-u:pwsh|powershell)(?i-u:\.exe)?"[{s}]+(?i-u:-command)[{s}]+(.+)$"#,
        s = JS_SPACE_CLASS
    ))
});
/// A PowerShell executable found on the path, then `-Command`.
static BARE_POWERSHELL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?s)^(?i-u:pwsh|powershell)(?i-u:\.exe)?[{s}]+(?i-u:-command)[{s}]+(.+)$",
        s = JS_SPACE_CLASS
    ))
});
/// `cmd.exe /c`.
static CMD: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?s)^cmd(?:\.exe)?[{s}]+/[cC][{s}]+(.+)$",
        s = JS_SPACE_CLASS
    ))
});
/// `bash -lc`.
static BASH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?s)^bash[{s}]+-lc[{s}]+(.+)$",
        s = JS_SPACE_CLASS
    ))
});

/// Strips a shell-wrapper invocation from a command and returns the inner command that is
/// actually run, cleaned for display.
///
/// Handles `"C:\Program Files\PowerShell\7\pwsh.exe" -Command '...'`, `pwsh.exe -Command
/// "..."`, `powershell.exe -Command '...'`, `cmd.exe /c "..."` and `bash -lc '...'`.
pub fn normalize_command(command: &str) -> String {
    for wrapper in [&*QUOTED_POWERSHELL, &*BARE_POWERSHELL, &*CMD, &*BASH] {
        if let Some(inner) = wrapper.captures(command).and_then(|found| found.get(1)) {
            return clean_command(strip_outer_quotes(js::trim(inner.as_str())));
        }
    }
    clean_command(command)
}

/// The friendly labels and the commands they stand for.
static FRIENDLY_LABELS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let s = JS_SPACE_CLASS;
    vec![
        (
            pattern(r"^(?i-u:Get-ChildItem|dir|ls)(?-u:\b)"),
            "List files",
        ),
        (
            pattern(&format!(r"^(?i-u:rg)[{s}]+(?i-u:--files)(?-u:\b)")),
            "List files",
        ),
        (pattern(r"^(?i-u:Get-Content|cat)(?-u:\b)"), "Read file"),
        (
            pattern(&format!(r"^git[{s}]+status(?-u:\b)")),
            "Check git status",
        ),
        (
            pattern(&format!(r"^git[{s}]+diff(?-u:\b)")),
            "Inspect changes",
        ),
        (
            pattern(&format!(r"^(?:bun|npm)[{s}]+install(?-u:\b)")),
            "Install dependencies",
        ),
        (
            pattern(&format!(r"^(?:bun|npm)[{s}]+test(?-u:\b)")),
            "Run tests",
        ),
        (
            pattern(&format!(
                r"^(?:tsc(?-u:\b)|bun[{s}]+run[{s}]+typecheck(?-u:\b))"
            )),
            "Run typecheck",
        ),
    ]
});

/// A short human-readable label for a normalized command, or `None` when the command itself
/// should be shown. The exact "Read file" and "List files" labels are also what consecutive
/// actions are grouped on, so renaming them changes how bursts compact.
pub fn get_friendly_action_label(normalized_command: &str) -> Option<&'static str> {
    let command = js::trim(normalized_command);
    FRIENDLY_LABELS
        .iter()
        .find(|(matcher, _)| matcher.is_match(command))
        .map(|(_, label)| *label)
}

/// An action's label with its consent state. A provider announcing a tool, or the host
/// asking for consent, must never read as a confirmed execution.
pub fn tool_activity_label(tool: &RunToolActivity, command: &str) -> String {
    let label = get_friendly_action_label(command).unwrap_or("");
    let suffix = match tool.authorization {
        Some(ToolAuthorization::Denied) => "Permission denied",
        Some(ToolAuthorization::Cancelled) => "Cancelled",
        _ if tool.status != ToolStatus::Running => "",
        Some(ToolAuthorization::Pending) => "Awaiting permission",
        Some(ToolAuthorization::Approved) => "Approved; waiting for provider",
        Some(ToolAuthorization::Requested) => "Tool requested",
        Some(ToolAuthorization::Executing) => "Executing tool",
        None => "",
    };
    if suffix.is_empty() {
        label.to_string()
    } else {
        format!("{label} · {suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::js_max;

    #[test]
    fn js_max_follows_math_max() {
        assert_eq!(js_max([1.0, 3.0, 2.0].into_iter()), 3.0);
        assert!(js_max([1.0, f64::NAN].into_iter()).is_nan());
        assert!(js_max([-0.0, 0.0].into_iter()).is_sign_positive());
        assert!(js_max([0.0, -0.0].into_iter()).is_sign_positive());
        assert_eq!(js_max(std::iter::empty()), f64::NEG_INFINITY);
    }
}
