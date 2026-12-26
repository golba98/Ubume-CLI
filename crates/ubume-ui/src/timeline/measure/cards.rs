//! Bordered cards and turn chrome: dash cards, panels, the live window's "rows hidden" row,
//! the user prompt card and the impact summary. Also the turn render item these builders
//! read.
//!
//! Card rows carry frame metadata (the key prefix as id, and the role top, content or bottom)
//! so the live window can tell when a cut would open a card. Content is fitted (cut and
//! padded) to the inner width so the borders land on the declared width and each row stays
//! one terminal line.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use ubume_core::session::types::{
    AssistantEvent, RunEvent, RunStreamItemKind, ShellEvent, UserPromptEvent,
};
use ubume_core::workspace::types::RunFileOperation;
use ubume_text::sanitize::{sanitize_terminal_lines, sanitize_terminal_output};
use ubume_text::{format_duration, js, width as text_width, wrap_plain};

use crate::rows::{
    FrameRole, Row, RowFrame, Span, Tone, create_row, fit_spans_to_width, spans_width,
};

ubume_core::string_enum! {
    /// How strongly a turn is drawn: the newest turns are active or recent, older ones dim.
    pub enum TurnOpacity {
        /// The turn being worked on.
        Active = "active",
        /// A recent finished turn.
        Recent = "recent",
        /// An older turn.
        Dim = "dim",
    }
}

ubume_core::string_enum! {
    /// Where a turn's run is: none, thinking, streaming its answer, or final.
    pub enum TurnRunPhase {
        /// No run yet.
        None = "none",
        /// The provider is thinking.
        Thinking = "thinking",
        /// The answer is streaming.
        Streaming = "streaming",
        /// The run has finished.
        Final = "final",
    }
}

/// The user prompt, run and reply sharing one turn id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnTimelineItem {
    /// The turn id the events share.
    pub turn_id: i64,
    /// The 1-based display position of the turn.
    pub turn_index: usize,
    /// The prompt, once submitted.
    pub user: Option<UserPromptEvent>,
    /// The provider run, once started.
    pub run: Option<RunEvent>,
    /// The reply, once received.
    pub assistant: Option<AssistantEvent>,
}

/// What a turn looks like in this render: its opacity, pending question and run phase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRenderState {
    /// How strongly the turn is drawn.
    pub opacity: TurnOpacity,
    /// The question waiting for the user's answer, if any.
    pub question: Option<String>,
    /// Where the run is.
    pub run_phase: TurnRunPhase,
}

/// A keyed turn ready to render. Its key feeds every row key and cache key, so it stays the
/// same across renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRenderItem {
    /// The stable key.
    pub key: String,
    /// One column of padding on each side when the rows are wrapped.
    pub padded: bool,
    /// The turn's events.
    pub item: TurnTimelineItem,
    /// The turn's render state.
    pub render_state: TurnRenderState,
}

/// Most output lines shown under a failed shell command.
const MAX_SHELL_FAILURE_EXCERPT_LINES: usize = 3;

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

/// The inputs of [`build_dash_card_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DashCardParams<'a> {
    /// The card's frame id and the prefix of its row keys.
    pub key_prefix: &'a str,
    /// The card's width in columns (at least four).
    pub width: usize,
    /// The title in the top border.
    pub title: &'a str,
    /// A badge at the right of the top border; empty or absent shows none.
    pub right_badge: Option<&'a str>,
    /// The border tone; subtle by default.
    pub border_tone: Option<Tone>,
    /// The title tone; muted by default.
    pub title_tone: Option<Tone>,
    /// The badge tone; dim by default.
    pub badge_tone: Option<Tone>,
    /// One span list per content row.
    pub content_rows: &'a [Vec<Span>],
}

/// A rounded card: a top border with title and badge (`╭── title ─…─ badge ──╮`, the fill
/// absorbing the slack), one `│ … │` row per content line fitted to `width - 4`, and a bottom
/// border. Rows are keyed `<prefix>-top`, `<prefix>-content-<n>` and `<prefix>-bottom`.
pub fn build_dash_card_rows(params: &DashCardParams<'_>) -> Vec<Row> {
    let width = params.width.max(4);
    let content_width = width.saturating_sub(4).max(1);
    let border_tone = params.border_tone.unwrap_or(Tone::BorderSubtle);
    let title_tone = params.title_tone.unwrap_or(Tone::Muted);
    let badge_tone = params.badge_tone.unwrap_or(Tone::Dim);
    let badge = params.right_badge.filter(|badge| !badge.is_empty());

    let title_width = text_width(params.title);
    let badge_width = badge.map_or(0, text_width);
    let suffix_width = if badge.is_some() { 4 } else { 3 };
    let fill_spacer_width = if badge.is_some() { 2 } else { 1 };
    let fill_count = (width as i64
        - 4
        - title_width as i64
        - badge_width as i64
        - suffix_width
        - fill_spacer_width)
        .max(1) as usize;
    let fill = "─".repeat(fill_count);
    let mut top = vec![
        toned("╭── ", border_tone),
        toned(params.title, title_tone).bold(),
        toned(
            if badge.is_some() {
                format!(" {fill} ")
            } else {
                format!(" {fill}")
            },
            border_tone,
        ),
    ];
    match badge {
        Some(badge) => {
            top.push(toned(badge, badge_tone));
            top.push(toned(" ──╮", border_tone));
        }
        None => top.push(toned("──╮", border_tone)),
    }

    let frame = |role| {
        Some(RowFrame {
            id: params.key_prefix.to_string(),
            role,
        })
    };
    let mut rows = vec![create_row(
        format!("{}-top", params.key_prefix),
        &fit_spans_to_width(&top, width),
        width,
        frame(FrameRole::Top),
    )];
    for (index, row) in params.content_rows.iter().enumerate() {
        let mut spans = vec![toned("│ ", border_tone)];
        spans.extend(fit_spans_to_width(row, content_width));
        spans.push(toned(" │", border_tone));
        rows.push(create_row(
            format!("{}-content-{index}", params.key_prefix),
            &spans,
            width,
            frame(FrameRole::Content),
        ));
    }
    rows.push(create_row(
        format!("{}-bottom", params.key_prefix),
        &[toned(
            format!("╰{}╯", "─".repeat(width.saturating_sub(2).max(1))),
            border_tone,
        )],
        width,
        frame(FrameRole::Bottom),
    ));
    rows
}

/// The notice a live-window cut leaves inside a card: the card is re-capped with its own top
/// border and this row, so the viewer sees a complete box that says how much was dropped,
/// never a headless box starting mid-sentence.
pub fn build_frame_elision_row(frame_top_row: &Row, hidden_rows: usize) -> Row {
    let row_width = spans_width(&frame_top_row.spans).max(4);
    // The top row may already be wrapped with outer padding, so find the corner glyph
    // rather than assuming the box starts at column zero.
    let row_text: String = frame_top_row
        .spans
        .iter()
        .map(|span| span.text.as_str())
        .collect();
    let left_pad = match row_text.find('╭') {
        Some(corner) if corner > 0 => text_width(&row_text[..corner]),
        _ => 0,
    };
    let border_tone = frame_top_row
        .spans
        .iter()
        .find(|span| span.text.contains('╭'))
        .and_then(|span| span.tone)
        .unwrap_or(Tone::BorderSubtle);
    let box_width = row_width.saturating_sub(left_pad * 2).max(4);
    let content_width = box_width.saturating_sub(4).max(1);

    let full_label = format!(
        "⋯ {hidden_rows} row{} hidden",
        if hidden_rows == 1 { "" } else { "s" }
    );
    // Narrow terminals would cut "rows hidden" to a misleading fragment.
    let label = if text_width(&full_label) <= content_width {
        full_label
    } else {
        format!("⋯ {hidden_rows}")
    };

    let mut spans = Vec::new();
    if left_pad > 0 {
        spans.push(span(" ".repeat(left_pad), None));
    }
    spans.push(toned("│ ", border_tone));
    spans.extend(fit_spans_to_width(
        &[toned(label, Tone::Dim)],
        content_width,
    ));
    spans.push(toned(" │", border_tone));
    if left_pad > 0 {
        spans.push(span(" ".repeat(left_pad), None));
    }
    create_row(
        format!("{}-elided", frame_top_row.key),
        &spans,
        row_width,
        frame_top_row.frame.as_ref().map(|frame| RowFrame {
            id: frame.id.clone(),
            role: FrameRole::Content,
        }),
    )
}

/// The inputs of [`build_panel_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelParams<'a> {
    /// The panel's frame id and the prefix of its row keys.
    pub key_prefix: &'a str,
    /// The panel's width in columns (at least ten).
    pub width: usize,
    /// The title at the left of the top border.
    pub title: &'a str,
    /// A title at the right of the top border; empty or absent shows none.
    pub right_title: Option<&'a str>,
    /// One span list per content row.
    pub content_rows: &'a [Vec<Span>],
}

/// A `╭─ TITLE ─── RIGHT ╮` panel in the active border tone (at least ten columns wide).
pub fn build_panel_rows(params: &PanelParams<'_>) -> Vec<Row> {
    let width = params.width.max(10);
    let right_title = params.right_title.filter(|title| !title.is_empty());
    let left_label = format!(" {} ", params.title);
    let right_label = right_title.map_or(String::new(), |title| format!(" {title} "));
    let dash_count = (width as i64
        - 3
        - text_width(&left_label) as i64
        - text_width(&right_label) as i64)
        .max(0) as usize;
    let frame = |role| {
        Some(RowFrame {
            id: params.key_prefix.to_string(),
            role,
        })
    };
    let mut top = vec![
        toned("╭─", Tone::BorderActive),
        toned(left_label, Tone::Text),
        toned("─".repeat(dash_count), Tone::BorderActive),
    ];
    if right_title.is_some() {
        top.push(toned(right_label, Tone::Dim));
    }
    top.push(toned("╮", Tone::BorderActive));
    let mut rows = vec![create_row(
        format!("{}-top", params.key_prefix),
        &top,
        width,
        frame(FrameRole::Top),
    )];

    let content_width = width.saturating_sub(4).max(1);
    for (index, row) in params.content_rows.iter().enumerate() {
        let mut spans = vec![toned("│ ", Tone::BorderActive)];
        spans.extend(fit_spans_to_width(row, content_width));
        spans.push(toned(" │", Tone::BorderActive));
        rows.push(create_row(
            format!("{}-content-{index}", params.key_prefix),
            &spans,
            width,
            frame(FrameRole::Content),
        ));
    }
    rows.push(create_row(
        format!("{}-bottom", params.key_prefix),
        &[toned(
            format!("╰{}╯", "─".repeat(width.saturating_sub(2).max(1))),
            Tone::BorderActive,
        )],
        width,
        frame(FrameRole::Bottom),
    ));
    rows
}

/// The "PROMPT" card for a turn's user prompt: a `❯` marker before the first line, dimmed
/// when the turn is dim.
pub fn build_user_input_rows(item: &TurnRenderItem, width: usize) -> Vec<Row> {
    let dim = item.render_state.opacity == TurnOpacity::Dim;
    let tone = if dim { Tone::Dim } else { Tone::Text };
    let content_width = (width as i64 - 4).max(1);
    let prompt = item
        .item
        .user
        .as_ref()
        .map_or("", |user| user.prompt.as_str());
    let lines: Vec<Vec<Span>> = wrap_plain(
        &sanitize_terminal_output(prompt),
        (content_width - 2).max(1) as usize,
        None,
    )
    .into_iter()
    .enumerate()
    .map(|(index, line)| {
        vec![
            toned(if index == 0 { "❯ " } else { "  " }, tone),
            toned(
                if line.is_empty() {
                    " ".to_string()
                } else {
                    line
                },
                tone,
            ),
        ]
    })
    .collect();

    build_dash_card_rows(&DashCardParams {
        key_prefix: &format!("{}-user", item.key),
        width,
        title: "PROMPT",
        right_badge: None,
        border_tone: Some(Tone::BorderSubtle),
        title_tone: None,
        badge_tone: None,
        content_rows: &lines,
    })
}

/// Up to three non-empty lines of a failed shell command's output (stderr preferred),
/// skipping a first line that only repeats the summary.
pub fn get_shell_failure_excerpt(event: &ShellEvent) -> Vec<String> {
    let source = if event.stderr_lines.is_empty() {
        &event.lines
    } else {
        &event.stderr_lines
    };
    let summary = js::trim(&sanitize_terminal_output(
        event.summary.value().map_or("", String::as_str),
    ))
    .to_lowercase();
    sanitize_terminal_lines(source)
        .iter()
        .map(|line| js::trim(line).to_string())
        .filter(|line| !line.is_empty())
        .enumerate()
        .filter(|(index, line)| {
            !(*index == 0 && !summary.is_empty() && line.to_lowercase() == summary)
        })
        .map(|(_, line)| line)
        .take(MAX_SHELL_FAILURE_EXCERPT_LINES)
        .collect()
}

fn operation_label(operation: RunFileOperation) -> &'static str {
    match operation {
        RunFileOperation::Created => "CREATED ",
        RunFileOperation::Modified => "MODIFIED",
        RunFileOperation::Deleted => "DELETED ",
    }
}

fn operation_tone(operation: RunFileOperation) -> Tone {
    match operation {
        RunFileOperation::Created => Tone::Success,
        RunFileOperation::Deleted => Tone::Error,
        RunFileOperation::Modified => Tone::Info,
    }
}

/// The compact impact summary of a completed run: file changes and a summary footer. The
/// action count only includes tools that never appeared in the stream (streamed actions have
/// their own rows). Empty when there is nothing to report or the turn has no run.
pub fn build_impact_summary_rows(item: &TurnRenderItem, width: usize) -> Vec<Row> {
    let Some(run) = item.item.run.as_ref() else {
        return Vec::new();
    };
    let summary = run.activity_summary.as_ref();
    let has_files = run.touched_file_count > 0;
    let streamed: HashSet<&str> = run
        .stream_items
        .iter()
        .flatten()
        .filter(|stream_item| stream_item.kind == RunStreamItemKind::Action)
        .map(|stream_item| stream_item.ref_id.as_str())
        .collect();
    let unstreamed = run
        .tool_activities
        .iter()
        .filter(|tool| !streamed.contains(tool.id.as_str()))
        .count();
    if !has_files && unstreamed == 0 {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let recent_files = summary.map_or_else(
        || &run.activity[run.activity.len().saturating_sub(6)..],
        |summary| summary.recent.as_slice(),
    );
    let has_deletes = summary.is_some_and(|summary| summary.deleted > 0);

    // A warning banner for destructive changes.
    if has_deletes {
        rows.push(create_row(
            format!("{}-impact-warn", item.key),
            &[
                span(" ", None),
                toned("⚠ Destructive changes detected:", Tone::Warning),
            ],
            width,
            None,
        ));
    }

    if has_files {
        rows.push(create_row(
            format!("{}-impact-label", item.key),
            &[span("   ", None), toned("Changes:", Tone::Dim)],
            width,
            None,
        ));
        for (index, file) in recent_files.iter().enumerate() {
            let diff_info = if file.added_lines.is_some() || file.removed_lines.is_some() {
                format!(
                    " (+{} -{})",
                    file.added_lines.unwrap_or(0),
                    file.removed_lines.unwrap_or(0)
                )
            } else {
                String::new()
            };
            rows.push(create_row(
                format!("{}-impact-file-{index}", item.key),
                &[
                    span("     ", None),
                    toned(
                        operation_label(file.operation),
                        operation_tone(file.operation),
                    ),
                    toned(format!(" {}", file.path), Tone::Text),
                    toned(diff_info, Tone::Dim),
                ],
                width,
                None,
            ));
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if run.touched_file_count > 0 {
        let count = run.touched_file_count;
        parts.push(format!("{count} file{}", if count == 1 { "" } else { "s" }));
    }
    if unstreamed > 0 {
        parts.push(format!(
            "{unstreamed} action{}",
            if unstreamed == 1 { "" } else { "s" }
        ));
    }
    if let Some(duration) = run.duration_ms {
        parts.push(format_duration(duration));
    }
    rows.push(create_row(
        format!("{}-impact-summary", item.key),
        &[
            span("   ", None),
            toned("✔ ", Tone::Success),
            toned(parts.join(" • "), Tone::Dim),
        ],
        width,
        None,
    ));
    rows
}
