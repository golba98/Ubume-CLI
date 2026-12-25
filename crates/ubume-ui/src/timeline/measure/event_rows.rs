//! Rows for content outside a run's stream: the verbose file-scan card, the action-required
//! question card, standalone notice, error and shell events, and the startup intro (logo and
//! metadata). Also the standalone event render item these builders read.
//!
//! Every row goes through the row builder, so each row is one terminal line padded to the
//! width. Callers cache the results; these functions are pure.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use ubume_core::env::Env;
use ubume_core::session::types::{ErrorEvent, ShellEvent, SystemEvent, ToolStatus};
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{clamp_visual, js, width as text_width, wrap_plain};

use super::cards::{
    DashCardParams, TurnRenderItem, build_dash_card_rows, get_shell_failure_excerpt,
};
use super::startup_branding_rows::{IntroRenderTimelineItem, build_compact_startup_rows_settled};
use crate::layout::{LayoutMode, StartupHeaderMode};
use crate::render::logo_variants::{LOGO_COMPACT, LOGO_COMPACT_MIN_COLS, select_logo_variant};
use crate::render::responsive_header::{HeaderArrangement, HeaderLogo};
use crate::render::terminal_answer_format::pattern;
use crate::render::wordmark_art::{wordmark_art, wordmark_band};
use crate::rows::{
    Row, Span, Tone, build_indented_rows, build_prefixed_content_rows, create_blank_row, create_row,
};
use crate::timeline::run_activity_view::select_visible_run_activity;

/// A transcript event that stands alone, outside any turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum StandaloneTimelineEvent {
    /// A notice from the app.
    System(SystemEvent),
    /// An error notice.
    Error(ErrorEvent),
    /// A shell command the user ran.
    Shell(ShellEvent),
}

/// A keyed standalone event ready to render.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRenderTimelineItem {
    /// The stable key; rows are keyed under it.
    pub key: String,
    /// One column of padding on each side when the rows are wrapped.
    pub padded: bool,
    /// The event.
    pub event: StandaloneTimelineEvent,
}

fn span(text: impl Into<String>, tone: Option<Tone>) -> Span {
    Span {
        text: text.into(),
        tone,
        ..Span::default()
    }
}

fn toned(text: impl Into<String>, tone: Tone) -> Span {
    span(text, Some(tone))
}

/// A span in `tone` whose bold flag is set to `bold`, on or off.
fn flagged(text: impl Into<String>, tone: Tone, bold: bool) -> Span {
    Span {
        bold: Some(bold),
        ..toned(text, tone)
    }
}

/// The verbose-mode "Scanning workspace ..." card listing recently touched files. Empty when
/// the turn has no run.
pub fn build_file_scan_rows(item: &TurnRenderItem, width: usize) -> Vec<Row> {
    let Some(run) = item.item.run.as_ref() else {
        return Vec::new();
    };
    let activity = select_visible_run_activity(run);
    let mut content_rows: Vec<Vec<Span>> = Vec::new();
    if activity.hidden_count > 0 {
        content_rows.push(vec![toned(
            format!("... {} more", activity.hidden_count),
            Tone::Dim,
        )]);
    }
    for file in activity.visible {
        content_rows.push(vec![
            toned("● ", Tone::Success),
            toned(file.path.as_str(), Tone::Text),
        ]);
    }
    let count = run.touched_file_count;
    build_dash_card_rows(&DashCardParams {
        key_prefix: &format!("{}-files", item.key),
        width,
        title: "Scanning workspace ...",
        right_badge: Some(&format!(
            "{count} file{}",
            if count == 1 { "" } else { "s" }
        )),
        border_tone: None,
        title_tone: None,
        badge_tone: None,
        content_rows: &content_rows,
    })
}

/// The square-bordered "[N] ACTION REQUIRED" card for the turn's pending question, or no rows
/// when there is none. These rows carry no frame metadata, and the title and label rows are
/// not cut, so they are wider than `width` in very narrow terminals.
pub fn build_action_required_rows(item: &TurnRenderItem, width: usize) -> Vec<Row> {
    let Some(question) = item
        .render_state
        .question
        .as_deref()
        .filter(|question| !question.is_empty())
    else {
        return Vec::new();
    };
    let content_width = width.saturating_sub(4).max(1);
    let wrapped_question: Vec<String> = question
        .split('\n')
        .flat_map(|line| {
            let rows = wrap_plain(line, content_width, None);
            if rows.is_empty() {
                vec![String::new()]
            } else {
                rows
            }
        })
        .collect();
    let border = |left: &str, right: &str| {
        toned(
            format!(
                "{left}{}{right}",
                "─".repeat(width.saturating_sub(2).max(1))
            ),
            Tone::BorderActive,
        )
    };

    let mut rows = vec![create_row(
        format!("{}-question-top", item.key),
        &[border("┌", "┐")],
        width,
        None,
    )];
    let title = format!("[{}] ACTION REQUIRED", item.item.turn_index);
    let title_width = text_width(&title) + text_width("⚡");
    let padding = content_width.saturating_sub(title_width).max(1);
    rows.push(create_row(
        format!("{}-question-title", item.key),
        &[
            toned("│ ", Tone::BorderActive),
            toned(title, Tone::Text).bold(),
            span(" ".repeat(padding), None),
            toned("⚡", Tone::Text).bold(),
            toned(" │", Tone::BorderActive),
        ],
        width,
        None,
    ));
    rows.push(create_blank_row(
        format!("{}-question-gap", item.key),
        width,
    ));
    let label = "Verification Question";
    rows.push(create_row(
        format!("{}-question-label", item.key),
        &[
            toned("│ ", Tone::BorderActive),
            toned(label, Tone::Text).bold(),
            span(
                " ".repeat(content_width.saturating_sub(text_width(label))),
                None,
            ),
            toned(" │", Tone::BorderActive),
        ],
        width,
        None,
    ));
    for (index, row) in wrapped_question.iter().enumerate() {
        let text = if row.is_empty() { " " } else { row.as_str() };
        rows.push(create_row(
            format!("{}-question-row-{index}", item.key),
            &[
                toned("│ ", Tone::BorderActive),
                toned(text, Tone::Text),
                span(
                    " ".repeat(content_width.saturating_sub(text_width(text))),
                    None,
                ),
                toned(" │", Tone::BorderActive),
            ],
            width,
            None,
        ));
    }
    rows.push(create_blank_row(
        format!("{}-question-end-gap", item.key),
        width,
    ));
    rows.push(create_row(
        format!("{}-question-bottom", item.key),
        &[border("└", "┘")],
        width,
        None,
    ));
    rows
}

/// Sanitized lines of `text` that are not blank, each wrapped to `width - 2` columns as one
/// span row in `tone`.
fn content_rows(text: &str, width: usize, tone: Tone) -> Vec<Vec<Span>> {
    sanitize_terminal_output(text)
        .split('\n')
        .filter(|line| !js::trim(line).is_empty())
        .flat_map(|line| {
            wrap_plain(line, width.saturating_sub(2).max(1), None)
                .into_iter()
                .map(move |row| vec![toned(if row.is_empty() { " ".into() } else { row }, tone)])
        })
        .collect()
}

/// Rows for a standalone event: shell runs (heading, summary, and a stderr excerpt on
/// failure), errors, and notices (title and the full multi-line content, indented by two
/// columns). Stderr excerpt lines are not wrapped.
pub fn build_standalone_event_rows(item: &EventRenderTimelineItem, width: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    match &item.event {
        StandaloneTimelineEvent::Shell(event) => {
            let command = sanitize_terminal_output(&event.command);
            let summary =
                sanitize_terminal_output(event.summary.value().map_or("", String::as_str));
            let failed = event.status == ToolStatus::Failed;
            let marker = if failed { "✕ " } else { "✧ " };
            let marker_tone = if failed { Tone::Error } else { Tone::Accent };
            let verb = match event.status {
                ToolStatus::Running => "Executing shell",
                ToolStatus::Completed => "Executed shell",
                // A declined command reads as failed, without the failure marker.
                ToolStatus::Failed | ToolStatus::Declined => "Shell failed",
            };
            let status_bits: Vec<String> = [
                event
                    .exit_code
                    .filter(|_| event.status != ToolStatus::Running)
                    .map(|code| format!("exit {code}")),
                event
                    .duration_ms
                    .map(|duration| format!("{}s", js::to_fixed(duration / 1000.0, 2))),
            ]
            .into_iter()
            .flatten()
            .collect();
            let status_bits = status_bits.join(" • ");
            let heading = if status_bits.is_empty() {
                format!("{verb}: {command}")
            } else {
                format!("{verb}: {command}  •  {status_bits}")
            };
            rows.extend(build_prefixed_content_rows(
                &format!("{}-shell", item.key),
                &[toned(marker, marker_tone)],
                &[toned("  ", marker_tone)],
                &[toned(heading, Tone::Text)],
                width,
            ));

            if !summary.is_empty() && event.status != ToolStatus::Running {
                let tone = if failed { Tone::Error } else { Tone::Muted };
                let summary_rows: Vec<Vec<Span>> =
                    wrap_plain(&summary, width.saturating_sub(2).max(1), None)
                        .into_iter()
                        .map(|row| vec![toned(if row.is_empty() { " ".into() } else { row }, tone)])
                        .collect();
                rows.extend(build_indented_rows(
                    &format!("{}-summary", item.key),
                    &summary_rows,
                    width,
                    2,
                ));
            }

            if failed {
                let excerpt: Vec<Vec<Span>> = get_shell_failure_excerpt(event)
                    .into_iter()
                    .map(|line| vec![toned(line, Tone::Error)])
                    .collect();
                rows.extend(build_indented_rows(
                    &format!("{}-stderr", item.key),
                    &excerpt,
                    width,
                    2,
                ));
            }
        }
        StandaloneTimelineEvent::Error(event) => {
            rows.extend(build_prefixed_content_rows(
                &format!("{}-error", item.key),
                &[toned("✕ ", Tone::Error)],
                &[toned("  ", Tone::Error)],
                &[toned(sanitize_terminal_output(&event.title), Tone::Error)],
                width,
            ));
            // The full content, not just the first line: errors can span many lines (stack
            // traces, multi-step explanations) and cutting them hides the diagnosis.
            let wrapped = content_rows(&event.content, width, Tone::Muted);
            if !wrapped.is_empty() {
                rows.extend(build_indented_rows(
                    &format!("{}-error-content", item.key),
                    &wrapped,
                    width,
                    2,
                ));
            }
        }
        StandaloneTimelineEvent::System(event) => {
            rows.extend(build_prefixed_content_rows(
                &format!("{}-system", item.key),
                &[toned("• ", Tone::Info)],
                &[toned("  ", Tone::Info)],
                &[toned(sanitize_terminal_output(&event.title), Tone::Text)],
                width,
            ));
            // The full content: notices carry multi-line payloads (help, auth status, model
            // lists, workspace summaries) that the first line alone would hide.
            let wrapped = content_rows(&event.content, width, Tone::Dim);
            if !wrapped.is_empty() {
                rows.extend(build_indented_rows(
                    &format!("{}-system-content", item.key),
                    &wrapped,
                    width,
                    2,
                ));
            }
        }
    }
    rows
}

/// Line breaks that would split one metadata line over two rows.
static METADATA_LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| pattern("[\r\n\u{2028}\u{2029}]"));

/// The intro's metadata lines: version, workspace (when named) and the provider or, without
/// one, the authentication label.
fn intro_metadata(item: &IntroRenderTimelineItem) -> Vec<String> {
    let intro = &item.intro;
    let workspace_name = get_workspace_display_name(&intro.workspace_label);
    let mut lines = vec![format!("Ubume v{}", intro.version)];
    if !workspace_name.is_empty() {
        lines.push(format!("Workspace: {workspace_name}"));
    }
    lines.push(
        match intro
            .provider_label
            .value()
            .filter(|label| !label.is_empty())
        {
            Some(provider) => format!("Startup Provider: {provider}"),
            None => format!("Auth: {}", intro.auth_label),
        },
    );
    lines.retain(|line| !line.is_empty());
    lines
}

/// The classic logo's tone for a row: the six-row wordmark is banded, the compact mark is in
/// the accent tone, anything else in the primary logo tone.
fn classic_logo_tone(logo: &[&str], row: usize) -> Tone {
    if logo.len() == 6 {
        match row {
            2 | 3 => Tone::LogoSecondary,
            4 | 5 => Tone::LogoShadow,
            _ => Tone::LogoPrimary,
        }
    } else if logo == LOGO_COMPACT {
        Tone::Accent
    } else {
        Tone::LogoPrimary
    }
}

/// The startup header rows. With a resolved header allocation the logo and metadata follow
/// it. Without one, "tiny" mode prints only text lines; otherwise a logo (large mode: the
/// best fitting variant; compact mode: the one-line mark) is laid out beside the metadata
/// when it fits, or stacked above it, followed by one blank row. The compact branding styles
/// (Minimal and Simple) have their own rows.
///
/// `env` is read for the logo overrides. Fails with a range error message when an allocation
/// asks for a wordmark height that does not exist.
pub fn build_intro_rows(
    item: &IntroRenderTimelineItem,
    width: usize,
    env: &Env,
) -> Result<Vec<Row>, String> {
    let intro = &item.intro;
    let safe_width = width.max(1);
    let startup_header_mode =
        intro
            .startup_header_mode
            .unwrap_or(if intro.layout_mode == LayoutMode::Expanded {
                StartupHeaderMode::Large
            } else {
                StartupHeaderMode::Compact
            });

    if let Some(rows) = build_compact_startup_rows_settled(item, safe_width) {
        return Ok(rows);
    }

    let mut rows = Vec::new();
    if let Some(plan) = intro.header_layout {
        let metadata = intro_metadata(item);
        // With two rows, keep identity and provider; the workspace yields first.
        let selected: Vec<&String> = if plan.metadata_rows == 2 {
            metadata
                .first()
                .into_iter()
                .chain(metadata.last())
                .collect()
        } else {
            metadata.iter().take(plan.metadata_rows).collect()
        };
        let logo: &[&str] = if plan.logo == HeaderLogo::Identity {
            LOGO_COMPACT
        } else if let Some(size) = plan.size {
            wordmark_art(f64::from(size.rows))?
        } else {
            &[]
        };
        let top = if plan.arrangement == HeaderArrangement::Stacked {
            logo.len() as i64
        } else {
            ((logo.len() as i64 - selected.len() as i64) as f64 / 2.0)
                .floor()
                .max(0.0) as i64
        };
        let count = plan
            .total_rows
            .saturating_sub(plan.top_rows)
            .saturating_sub(plan.bottom_rows);
        for index in 0..plan.top_rows {
            rows.push(create_blank_row(
                format!("{}-top-gap-{index}", item.key),
                safe_width,
            ));
        }
        for row in 0..count {
            let line = logo.get(row).copied();
            let metadata_index = row as i64 - top;
            let text = usize::try_from(metadata_index)
                .ok()
                .and_then(|index| selected.get(index));
            let mut spans = Vec::new();
            if let Some(line) = line {
                let tone = if plan.logo == HeaderLogo::Identity {
                    Tone::Accent
                } else {
                    match wordmark_band(row as f64, logo.len() as f64) {
                        0 => Tone::LogoPrimary,
                        1 => Tone::LogoSecondary,
                        _ => Tone::LogoShadow,
                    }
                };
                spans.push(toned(line, tone));
            }
            if let (HeaderArrangement::Beside, Some(size)) = (plan.arrangement, plan.size) {
                let room = (size.columns as usize).saturating_sub(text_width(line.unwrap_or("")));
                spans.push(span(" ".repeat(room + size.gap as usize), None));
            }
            if let Some(text) = text {
                let single_line = METADATA_LINE_BREAKS
                    .replace_all(&sanitize_terminal_output(text), " ")
                    .into_owned();
                spans.push(flagged(
                    clamp_visual(&single_line, plan.metadata_width),
                    if metadata_index == 0 {
                        Tone::Text
                    } else {
                        Tone::Muted
                    },
                    metadata_index == 0,
                ));
            }
            rows.push(create_row(
                format!("{}-intro-row-{row}", item.key),
                &spans,
                safe_width,
                None,
            ));
        }
        for index in 0..plan.bottom_rows {
            rows.push(create_blank_row(
                format!("{}-gap-{index}", item.key),
                safe_width,
            ));
        }
        return Ok(rows);
    }

    if startup_header_mode == StartupHeaderMode::Tiny {
        for (index, line) in intro_metadata(item).iter().enumerate() {
            rows.push(create_row(
                format!("{}-resize-{index}", item.key),
                &[flagged(
                    clamp_visual(line, safe_width),
                    if index == 0 { Tone::Text } else { Tone::Muted },
                    index == 0,
                )],
                safe_width,
                None,
            ));
        }
        return Ok(rows);
    }

    // Compact startup mode uses the one-line mark even when the terminal is wide: its row
    // budget is what made the full logo unsafe.
    let logo_rows: &[&str] = if startup_header_mode == StartupHeaderMode::Large {
        select_logo_variant(safe_width as f64, env)
    } else if safe_width as f64 >= LOGO_COMPACT_MIN_COLS {
        LOGO_COMPACT
    } else {
        &[]
    };
    let effective_logo_rows: &[&str] = if logo_rows.is_empty() {
        &["UBUME"]
    } else {
        logo_rows
    };
    if startup_header_mode == StartupHeaderMode::Large {
        rows.push(create_blank_row(
            format!("{}-top-gap", item.key),
            safe_width,
        ));
    }
    let logo_width = effective_logo_rows
        .iter()
        .map(|line| text_width(line))
        .max()
        .unwrap_or(0);
    let meta_lines = intro_metadata(item);
    let gap_width = 2;
    let widest_meta_line = meta_lines
        .iter()
        .map(|line| text_width(line))
        .max()
        .unwrap_or(0);
    let side_by_side =
        !meta_lines.is_empty() && safe_width >= logo_width + gap_width + widest_meta_line;

    if side_by_side {
        let meta_start_row = effective_logo_rows.len().saturating_sub(meta_lines.len()) / 2;
        let row_count = effective_logo_rows
            .len()
            .max(meta_start_row + meta_lines.len());
        let meta_width = safe_width
            .saturating_sub(logo_width)
            .saturating_sub(gap_width)
            .max(1);
        for row_index in 0..row_count {
            let logo_line = effective_logo_rows.get(row_index).copied().unwrap_or("");
            let logo_padding = logo_width.saturating_sub(text_width(logo_line));
            let meta_line = row_index
                .checked_sub(meta_start_row)
                .and_then(|index| meta_lines.get(index).map(|line| (index, line)))
                .map(|(index, line)| (index, sanitize_terminal_output(line)));
            // No bold on logo spans: bold block and box-drawing glyphs leave gaps.
            let mut spans = vec![
                toned(
                    format!("{logo_line}{}", " ".repeat(logo_padding)),
                    classic_logo_tone(effective_logo_rows, row_index),
                ),
                span(" ".repeat(gap_width), None),
            ];
            if let Some((index, line)) = meta_line.filter(|(_, line)| !line.is_empty()) {
                spans.push(flagged(
                    clamp_visual(&line, meta_width),
                    if index == 0 { Tone::Text } else { Tone::Muted },
                    index == 0,
                ));
            }
            rows.push(create_row(
                format!("{}-intro-row-{row_index}", item.key),
                &spans,
                safe_width,
                None,
            ));
        }
    } else {
        for (index, line) in effective_logo_rows.iter().enumerate() {
            rows.push(create_row(
                format!("{}-logo-{index}", item.key),
                &[toned(
                    clamp_visual(line, safe_width),
                    classic_logo_tone(effective_logo_rows, index),
                )],
                safe_width,
                None,
            ));
        }
        for (index, line) in meta_lines.iter().enumerate() {
            for (row_index, row) in wrap_plain(&sanitize_terminal_output(line), safe_width, None)
                .into_iter()
                .enumerate()
            {
                rows.push(create_row(
                    format!("{}-meta-{index}-{row_index}", item.key),
                    &[flagged(
                        if row.is_empty() { " ".to_string() } else { row },
                        if index == 0 { Tone::Text } else { Tone::Muted },
                        index == 0,
                    )],
                    safe_width,
                    None,
                ));
            }
        }
    }

    rows.push(create_blank_row(format!("{}-gap", item.key), safe_width));
    Ok(rows)
}

/// The last path segment of the workspace label, for either separator.
fn get_workspace_display_name(workspace_label: &str) -> String {
    let sanitized = sanitize_terminal_output(workspace_label);
    let sanitized = js::trim(&sanitized);
    if sanitized.is_empty() {
        return String::new();
    }
    sanitized
        .split(['\\', '/'])
        .map(js::trim)
        .rfind(|segment| !segment.is_empty())
        .unwrap_or(sanitized)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::get_workspace_display_name;

    #[test]
    fn workspace_names_are_the_last_path_segment() {
        assert_eq!(get_workspace_display_name("/home/u/project"), "project");
        assert_eq!(get_workspace_display_name("C:\\work\\repo\\"), "repo");
        assert_eq!(get_workspace_display_name("  "), "");
        assert_eq!(get_workspace_display_name("//"), "//");
        assert_eq!(get_workspace_display_name("a / b "), "b");
    }
}
