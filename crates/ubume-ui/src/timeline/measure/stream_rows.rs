//! Row builders for a turn's stream (reasoning, actions, response segments, plans) and the
//! transforms that keep a live turn stable.
//!
//! While a run is running, its measured height may only grow and its block order may only
//! be appended to: a shrink or an insert above lets the transcript re-reveal content the
//! user already scrolled past. Hence [`collect_stream_events`] withholds reasoning blocks
//! until the run finishes, [`compact_action_bursts`] (which reduces height) only runs for
//! finished runs, and row keys derive from stream positions, never list indexes.
//!
//! Block rows go through the streaming-block cache (content-token keys), finished action
//! rows through the completed-action cache, summary cards through the frozen row-group cache
//! and action descriptors through the action display cache, all in
//! [`TimelineMeasureCaches`].

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::perf::render_debug;
use ubume_core::session::types::{
    RunEvent, RunProgressBlock, RunProgressSource, RunResponseSegment, RunStatus,
    RunStreamItemKind, RunToolActivity, StreamStatus, ToolStatus,
};
use ubume_core::workspace::plan_storage::normalize_plan_review_markdown;
use ubume_json::{Object, Value};
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{clamp_visual, format_duration, js, width as text_width, wrap_plain};

use super::caches::{
    ActionDisplayDescriptor, TimelineMeasureCaches, row_cache_key, text_cache_token,
};
use super::cards::{
    DashCardParams, TurnOpacity, TurnRenderItem, TurnRunPhase, build_dash_card_rows,
};
use super::markdown_rows::{MarkdownRowOptions, build_markdown_rows};
use crate::layout::TRANSCRIPT_CONTENT_INDENT;
use crate::render::markdown_parser::MarkdownOptions;
use crate::render::terminal_answer_format::{JS_SPACE_CLASS, pattern};
use crate::rows::{Row, Span, Tone, create_row};
use crate::timeline::progress_entries::format_progress_block_body_lines;
use crate::timeline::run_activity_view::{
    ThinkingEvent, coalesce_consecutive_thinking, get_friendly_action_label, normalize_command,
    tool_activity_label,
};

/// Body lines a reasoning block shows outside verbose mode.
const COMPACT_PROCESSING_BODY_LINE_CAP: usize = 4;

/// Actions kept before a compacted burst's summary card.
const ACTION_COMPACT_KEEP_HEAD: usize = 2;
/// Actions kept after a compacted burst's summary card.
const ACTION_COMPACT_KEEP_TAIL: usize = 2;
/// The shortest burst that is compacted.
const ACTION_COMPACT_MIN_COUNT: usize = ACTION_COMPACT_KEEP_HEAD + ACTION_COMPACT_KEEP_TAIL + 2;

/// The two friendly labels whose bursts are compacted.
const READ_FILE_LABEL: &str = "Read file";
const LIST_FILES_LABEL: &str = "List files";

/// A leading `name:` and the whitespace after it, as in `exec_command: ls`.
static COMMAND_NAME_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!(r"^((?i-u:[a-z][a-z0-9_]*)):[{JS_SPACE_CLASS}]+")));

/// One block of a run's stream, in stream (creation) order. `ActionSummary` is synthetic:
/// [`compact_action_bursts`] makes it for finished turns only.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A reasoning block.
    Thinking {
        /// The block's stream position.
        stream_seq: u64,
        /// The reasoning block.
        block: RunProgressBlock,
    },
    /// A segment of the answer.
    Response {
        /// The segment's stream position.
        stream_seq: u64,
        /// The response segment.
        segment: RunResponseSegment,
    },
    /// A tool call.
    Action {
        /// The tool call's stream position.
        stream_seq: u64,
        /// The tool call.
        tool: RunToolActivity,
    },
    /// A card standing in for the hidden middle of a burst of reads or listings.
    ActionSummary {
        /// The stream position of the first hidden action.
        stream_seq: u64,
        /// Stable id built from the label and the burst's first and last positions.
        id: String,
        /// The burst's friendly label, `Read file` or `List files`.
        label: String,
        /// How many actions the card hides.
        count: usize,
    },
    /// The run's plan.
    Plan {
        /// The plan's stream position.
        stream_seq: u64,
        /// The plan's text.
        plan_text: String,
        /// Whether the plan was approved.
        approved: bool,
    },
}

impl StreamEvent {
    /// The event's stream position.
    pub fn stream_seq(&self) -> u64 {
        match self {
            StreamEvent::Thinking { stream_seq, .. }
            | StreamEvent::Response { stream_seq, .. }
            | StreamEvent::Action { stream_seq, .. }
            | StreamEvent::ActionSummary { stream_seq, .. }
            | StreamEvent::Plan { stream_seq, .. } => *stream_seq,
        }
    }

    /// The reference's `kind` string: `thinking`, `response`, `action`, `actionSummary` or
    /// `plan`.
    pub fn kind(&self) -> &'static str {
        match self {
            StreamEvent::Thinking { .. } => "thinking",
            StreamEvent::Response { .. } => "response",
            StreamEvent::Action { .. } => "action",
            StreamEvent::ActionSummary { .. } => "actionSummary",
            StreamEvent::Plan { .. } => "plan",
        }
    }
}

impl ThinkingEvent for StreamEvent {
    fn thinking_block(&self) -> Option<&RunProgressBlock> {
        match self {
            StreamEvent::Thinking { block, .. } => Some(block),
            _ => None,
        }
    }

    fn with_thinking_block(&self, block: RunProgressBlock) -> Self {
        StreamEvent::Thinking {
            stream_seq: self.stream_seq(),
            block,
        }
    }
}

/// The trace fields of one record.
fn fields(entries: Vec<(&str, Value)>) -> Object {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// A tone as the string it is stored as.
fn tone_value(tone: Tone) -> Value {
    ubume_json::to_value(&tone).unwrap_or(Value::Null)
}

/// The label a completed read or listing is grouped on, or `None` for any other event.
fn compactable_action_label(event: &StreamEvent) -> Option<&'static str> {
    let StreamEvent::Action { tool, .. } = event else {
        return None;
    };
    if tool.status != ToolStatus::Completed {
        return None;
    }
    get_friendly_action_label(&normalize_command(&tool.command))
        .filter(|label| *label == READ_FILE_LABEL || *label == LIST_FILES_LABEL)
}

/// `label.toLowerCase().replace(/\s+/g, "-")`.
fn slug_label(label: &str) -> String {
    let mut slug = String::with_capacity(label.len());
    let mut in_space = false;
    for scalar in label.to_lowercase().chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                slug.push('-');
            }
            in_space = true;
        } else {
            slug.push(scalar);
            in_space = false;
        }
    }
    slug
}

/// Collapses each burst of six or more consecutive completed actions with the same label
/// (`Read file` or `List files`) into its first two actions, one summary card for the
/// hidden middle, and its last two actions.
///
/// This reduces height, so it only runs for a finished turn (`finalized`, which callers set
/// from the run status, not the render phase): compacting a live turn would shrink it
/// mid-stream and re-reveal content the user already scrolled past. Verbose mode never
/// compacts.
pub fn compact_action_bursts(
    events: Vec<StreamEvent>,
    verbose: bool,
    finalized: bool,
) -> Vec<StreamEvent> {
    if verbose || !finalized {
        return events;
    }

    let mut compacted = Vec::with_capacity(events.len());
    let mut index = 0;
    while index < events.len() {
        let Some(label) = compactable_action_label(&events[index]) else {
            compacted.push(events[index].clone());
            index += 1;
            continue;
        };

        let mut end = index + 1;
        while end < events.len() && compactable_action_label(&events[end]) == Some(label) {
            end += 1;
        }

        let group = &events[index..end];
        if group.len() < ACTION_COMPACT_MIN_COUNT {
            compacted.extend(group.iter().cloned());
            index = end;
            continue;
        }

        let hidden = &group[ACTION_COMPACT_KEEP_HEAD..group.len() - ACTION_COMPACT_KEEP_TAIL];
        let first_seq = group[0].stream_seq();
        let last_seq = group[group.len() - 1].stream_seq();
        compacted.extend(group[..ACTION_COMPACT_KEEP_HEAD].iter().cloned());
        compacted.push(StreamEvent::ActionSummary {
            stream_seq: hidden.first().map_or(first_seq, StreamEvent::stream_seq),
            id: format!("{}-{first_seq}-{last_seq}", slug_label(label)),
            label: label.to_string(),
            count: hidden.len(),
        });
        compacted.extend(
            group[group.len() - ACTION_COMPACT_KEEP_TAIL..]
                .iter()
                .cloned(),
        );
        index = end;
    }
    compacted
}

/// A borderless block: a bold muted label row ("Ubume", "Reasoning", …) and the content
/// rows, all indented by the transcript content indent. An empty content row shows one
/// space.
fn build_codex_plain_rows(
    key_prefix: &str,
    width: usize,
    content_rows: Vec<Vec<Span>>,
    label: &str,
) -> Vec<Row> {
    let indent = " ".repeat(TRANSCRIPT_CONTENT_INDENT);
    let mut rows = Vec::with_capacity(content_rows.len() + 1);
    rows.push(create_row(
        format!("{key_prefix}-label"),
        &[
            Span::plain(indent.as_str()),
            Span::toned(label, Tone::Muted).bold(),
        ],
        width,
        None,
    ));
    for (index, row) in content_rows.into_iter().enumerate() {
        let mut spans = Vec::with_capacity(row.len() + 1);
        spans.push(Span::plain(indent.as_str()));
        if row.is_empty() {
            spans.push(Span::plain(" "));
        } else {
            spans.extend(row);
        }
        rows.push(create_row(
            format!("{key_prefix}-content-{index}"),
            &spans,
            width,
            None,
        ));
    }
    rows
}

/// The "Reasoning" block of one thinking event: its sanitized body lines in the dim tone,
/// at most four outside verbose mode followed by a `… (N more lines)` row. Cached in the
/// streaming-block cache by the block's id, status, update time, text, width and mode.
pub fn build_codex_thinking_rows(
    caches: &mut TimelineMeasureCaches,
    key_prefix: &str,
    width: usize,
    stream_seq: u64,
    block: &RunProgressBlock,
    verbose: bool,
) -> Vec<Row> {
    render_debug::trace_render("ThinkingBlock", Some(block.status.id()), || {
        fields(vec![
            ("keyPrefix", Value::from(key_prefix)),
            ("streamSeq", Value::from(stream_seq)),
            ("textLength", Value::from(js::utf16_len(&block.text))),
        ])
    });

    let cache_key = row_cache_key(&[
        Value::from("thinking"),
        Value::from(key_prefix),
        Value::from(block.id.as_str()),
        Value::from(block.status.id()),
        Value::from(block.updated_at),
        Value::from(text_cache_token(&block.text)),
        Value::from(width),
        Value::from(verbose),
    ]);

    caches
        .get_cached_streaming_block_rows(&cache_key, |_| {
            let content_width = width.saturating_sub(TRANSCRIPT_CONTENT_INDENT).max(1);
            let body_lines = format_progress_block_body_lines(&block.text, content_width);
            let line_cap = if verbose {
                body_lines.len()
            } else {
                COMPACT_PROCESSING_BODY_LINE_CAP
            };
            let visible = body_lines.len().min(line_cap);
            let overflow = body_lines.len() - visible;
            let mut content_rows: Vec<Vec<Span>> = body_lines[..visible]
                .iter()
                .map(|line| {
                    let text = if line.is_empty() { " " } else { line.as_str() };
                    vec![Span::toned(text, Tone::Dim)]
                })
                .collect();
            if overflow > 0 {
                let plural = if overflow == 1 { "" } else { "s" };
                content_rows.push(vec![Span::toned(
                    format!("… ({overflow} more line{plural})"),
                    Tone::Dim,
                )]);
            }
            build_codex_plain_rows(key_prefix, width, content_rows, "Reasoning")
        })
        .to_vec()
}

/// The serialized descriptor: the action row cache key and the descriptor equality check.
fn action_display_token(descriptor: &ActionDisplayDescriptor) -> String {
    row_cache_key(&[
        Value::from(descriptor.id.as_str()),
        Value::from(descriptor.status.id()),
        descriptor.label.as_deref().map_or(Value::Null, Value::from),
        Value::from(descriptor.command.as_str()),
        Value::from(descriptor.duration.as_str()),
        Value::from(descriptor.summary.as_str()),
        Value::from(descriptor.icon.as_str()),
        tone_value(descriptor.icon_tone),
        Value::from(descriptor.show_live_cursor),
        tone_value(descriptor.border_tone),
        Value::from(descriptor.width),
        Value::from(descriptor.verbose),
    ])
}

/// The inputs of [`build_action_event_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActionRowsParams<'a> {
    /// The prefix of the row keys.
    pub key_prefix: &'a str,
    /// The width the rows are built at.
    pub width: usize,
    /// The action's stream position (only traced).
    pub stream_seq: u64,
    /// The tool call.
    pub tool: &'a RunToolActivity,
    /// The card border tone; only part of the cache token, the compact row has no border.
    pub border_tone: Tone,
    /// Verbose mode adds a detail row.
    pub verbose: bool,
    /// Whether this action is the block being produced (a running action shows a cursor).
    pub is_live: bool,
}

/// Everything that decides how the action row looks. The previous descriptor for the same
/// action is kept while nothing visible changed.
fn get_action_display_descriptor(
    caches: &mut TimelineMeasureCaches,
    params: &ActionRowsParams<'_>,
) -> ActionDisplayDescriptor {
    let tool = params.tool;
    // ANSI and control sequences are stripped before measuring: leftover escape bytes would
    // otherwise be counted and clamped character by character.
    let command = normalize_command(&sanitize_terminal_output(&tool.command));
    let label = tool_activity_label(tool, &command);
    let duration = tool
        .completed_at
        .value()
        .map_or_else(String::new, |completed| {
            format_duration(completed - tool.started_at)
        });
    let summary = if params.verbose {
        tool.summary.value().cloned().unwrap_or_default()
    } else {
        String::new()
    };
    let (icon, icon_tone) = match tool.status {
        ToolStatus::Failed => ("✕", Tone::Error),
        ToolStatus::Completed => ("✓", Tone::Success),
        ToolStatus::Running | ToolStatus::Declined => ("•", Tone::Info),
    };
    let descriptor = ActionDisplayDescriptor {
        id: tool.id.clone(),
        status: tool.status,
        label: Some(label),
        command,
        duration,
        summary,
        icon: icon.to_string(),
        icon_tone,
        show_live_cursor: params.is_live && tool.status == ToolStatus::Running,
        border_tone: params.border_tone,
        width: params.width,
        verbose: params.verbose,
    };
    let cache_key = format!("{}:{}", params.key_prefix, tool.id);
    if let Some(cached) = caches.action_display(&cache_key)
        && action_display_token(cached) == action_display_token(&descriptor)
    {
        return cached.clone();
    }
    caches.set_action_display(&cache_key, descriptor.clone());
    descriptor
}

/// The single uncached row drawn while the plain-actions render diagnostic is on.
fn build_plain_action_debug_rows(
    key_prefix: &str,
    width: usize,
    descriptor: &ActionDisplayDescriptor,
) -> Vec<Row> {
    let label = descriptor.label.as_deref().unwrap_or("");
    let status_text = if label.is_empty() {
        descriptor.command.clone()
    } else {
        format!("{label}: {}", descriptor.command)
    };
    let suffix = if descriptor.duration.is_empty() {
        String::new()
    } else {
        format!("  {}", descriptor.duration)
    };
    let text = clamp_visual(
        &format!("{} {status_text}{suffix}", descriptor.icon),
        width.saturating_sub(1).max(1),
    );
    render_debug::trace_event("action", "plainActionRow", || {
        fields(vec![
            ("actionId", Value::from(descriptor.id.as_str())),
            ("status", Value::from(descriptor.status.id())),
            ("keyPrefix", Value::from(key_prefix)),
            ("width", Value::from(width)),
        ])
    });
    let text = if text.is_empty() {
        " ".to_string()
    } else {
        text
    };
    vec![create_row(
        format!("{key_prefix}-plain"),
        &[Span::toned(text, descriptor.icon_tone)],
        width,
        None,
    )]
}

/// The row text: `name: rest` loses its colon; otherwise a friendly label leads.
fn compact_action_text(descriptor: &ActionDisplayDescriptor) -> String {
    let command = COMMAND_NAME_PREFIX.replacen(&descriptor.command, 1, "${1} ");
    let label = descriptor.label.as_deref().unwrap_or("");
    if !label.is_empty() && command == descriptor.command {
        format!("{label} {command}")
    } else {
        command.into_owned()
    }
}

/// One `icon label command  duration  ▌` row, the command clamped so the row never wraps,
/// plus a detail row in verbose mode.
fn build_compact_action_rows(
    key_prefix: &str,
    width: usize,
    descriptor: &ActionDisplayDescriptor,
) -> Vec<Row> {
    let duration_suffix = if descriptor.duration.is_empty() {
        String::new()
    } else {
        format!("  {}", descriptor.duration)
    };
    let live_suffix = if descriptor.show_live_cursor {
        "  ▌"
    } else {
        ""
    };
    let reserved =
        text_width(&descriptor.icon) + 1 + text_width(&duration_suffix) + text_width(live_suffix);
    let available_width = width.saturating_sub(reserved).max(1);
    let text = clamp_visual(&compact_action_text(descriptor), available_width);
    let mut spans = vec![
        Span::toned(format!("{} ", descriptor.icon), descriptor.icon_tone),
        Span::toned(
            if text.is_empty() {
                " ".to_string()
            } else {
                text
            },
            Tone::Text,
        ),
    ];
    if !duration_suffix.is_empty() {
        spans.push(Span::toned(duration_suffix, Tone::Dim));
    }
    if !live_suffix.is_empty() {
        spans.push(Span::toned(live_suffix, Tone::Accent));
    }
    let mut rows = vec![create_row(
        format!("{key_prefix}-plain"),
        &spans,
        width,
        None,
    )];

    if descriptor.verbose {
        let detail = if descriptor.show_live_cursor {
            "running"
        } else {
            let summary = js::trim(&descriptor.summary);
            if summary.is_empty() {
                "completed"
            } else {
                summary
            }
        };
        rows.push(create_row(
            format!("{key_prefix}-detail"),
            &[
                Span::plain("  "),
                Span::toned(
                    clamp_visual(detail, width.saturating_sub(2).max(1)),
                    Tone::Muted,
                ),
            ],
            width,
            None,
        ));
    }
    rows
}

/// The rows of one tool call: a compact single line, plus a detail line in verbose mode.
/// A running action is cached in the streaming-block cache, a finished one (any other
/// status) in the completed-action cache, both keyed by the descriptor token so any visible
/// change gives new rows. While the plain-actions render diagnostic is on, one uncached
/// debug row is drawn instead.
pub fn build_action_event_rows(
    caches: &mut TimelineMeasureCaches,
    params: &ActionRowsParams<'_>,
) -> Vec<Row> {
    let tool = params.tool;
    let descriptor = get_action_display_descriptor(caches, params);
    let displayed_token = action_display_token(&descriptor);
    render_debug::trace_render("ActionLog", Some(tool.status.id()), || {
        fields(vec![
            ("keyPrefix", Value::from(params.key_prefix)),
            ("streamSeq", Value::from(params.stream_seq)),
            ("isLive", Value::from(params.is_live)),
            ("commandLength", Value::from(js::utf16_len(&tool.command))),
            ("displayedToken", Value::from(displayed_token.as_str())),
        ])
    });

    if render_debug::is_plain_actions_debug_enabled() {
        return build_plain_action_debug_rows(params.key_prefix, params.width, &descriptor);
    }

    let cache_key = row_cache_key(&[
        Value::from("action"),
        Value::from(params.key_prefix),
        Value::from(displayed_token.as_str()),
    ]);
    let completed_token_key = format!("{}:{}", params.key_prefix, tool.id);

    if tool.status != ToolStatus::Running {
        let cached = caches.completed_action_rows(&cache_key);
        if caches
            .completed_action_token(&completed_token_key)
            .is_some_and(|previous| !previous.is_empty() && previous != displayed_token)
        {
            render_debug::trace_event("action", "completedSnapshotInvalidation", || {
                fields(vec![
                    ("actionId", Value::from(tool.id.as_str())),
                    ("status", Value::from(tool.status.id())),
                    ("rowKey", Value::from(params.key_prefix)),
                ])
            });
        }
        render_debug::trace_flicker_event("actionRowBuild", || {
            fields(vec![
                (
                    "cache",
                    Value::from(if cached.is_some() {
                        "hit-completed"
                    } else {
                        "miss-completed"
                    }),
                ),
                ("actionId", Value::from(tool.id.as_str())),
                ("status", Value::from(tool.status.id())),
                ("rowKey", Value::from(params.key_prefix)),
                ("displayedToken", Value::from(displayed_token.as_str())),
            ])
        });
        if let Some(rows) = cached {
            return rows.to_vec();
        }
        let rows = build_compact_action_rows(params.key_prefix, params.width, &descriptor);
        caches.set_completed_action_rows(&cache_key, rows.clone().into());
        caches.set_completed_action_token(&completed_token_key, &displayed_token);
        return rows;
    }

    let hit = caches.has_streaming_block_rows(&cache_key);
    render_debug::trace_flicker_event("actionRowBuild", || {
        fields(vec![
            (
                "cache",
                Value::from(if hit {
                    "hit-streaming"
                } else {
                    "miss-streaming"
                }),
            ),
            ("actionId", Value::from(tool.id.as_str())),
            ("status", Value::from(tool.status.id())),
            ("rowKey", Value::from(params.key_prefix)),
            ("displayedToken", Value::from(displayed_token.as_str())),
        ])
    });
    caches
        .get_cached_streaming_block_rows(&cache_key, |_| {
            build_compact_action_rows(params.key_prefix, params.width, &descriptor)
        })
        .to_vec()
}

/// The inputs of [`build_action_summary_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActionSummaryRowsParams<'a> {
    /// The card's frame id and the prefix of its row keys.
    pub key_prefix: &'a str,
    /// The card's width.
    pub width: usize,
    /// The summary event's id.
    pub id: &'a str,
    /// The burst's friendly label.
    pub label: &'a str,
    /// How many actions the card stands for.
    pub count: usize,
    /// The card's border tone.
    pub border_tone: Tone,
}

/// The "action" card standing in for a compacted burst: `✓ N repeated read activity
/// summarized` (or `list activity` for listings). Cached in the frozen row-group cache.
pub fn build_action_summary_rows(
    caches: &mut TimelineMeasureCaches,
    params: &ActionSummaryRowsParams<'_>,
) -> Vec<Row> {
    let activity = if params.label == READ_FILE_LABEL {
        "read activity"
    } else {
        "list activity"
    };
    let cache_key = row_cache_key(&[
        Value::from("action-summary"),
        Value::from(params.key_prefix),
        Value::from(params.width),
        Value::from(params.id),
        Value::from(params.label),
        Value::from(params.count),
        tone_value(params.border_tone),
    ]);
    caches
        .get_cached_frozen_rows(&cache_key, |_| {
            let content_rows = vec![vec![
                Span::toned("✓ ", Tone::Success),
                Span::toned(format!("{} repeated {activity}", params.count), Tone::Text),
                Span::toned(" summarized", Tone::Dim),
            ]];
            build_dash_card_rows(&DashCardParams {
                key_prefix: params.key_prefix,
                width: params.width,
                title: "action",
                right_badge: None,
                border_tone: Some(params.border_tone),
                title_tone: None,
                badge_tone: None,
                content_rows: &content_rows,
            })
        })
        .to_vec()
}

/// The inputs of [`build_codex_response_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResponseRowsParams<'a> {
    /// The prefix of the row keys; also part of the markdown parser's stream key.
    pub key_prefix: &'a str,
    /// The width the rows are built at.
    pub width: usize,
    /// The run the segment belongs to.
    pub run: &'a RunEvent,
    /// The segment's stream position (only traced).
    pub stream_seq: u64,
    /// The response segment.
    pub segment: &'a RunResponseSegment,
    /// Whether the turn's answer is streaming.
    pub streaming: bool,
    /// Whether this is the last event of the turn.
    pub is_last_event: bool,
    /// Whether this segment is the block being produced (only traced).
    pub is_live: bool,
    /// Whether verbose mode is on.
    pub verbose: bool,
}

/// The "Ubume" response block: the segment parsed as markdown and laid out four columns in.
/// When the turn is not streaming, the run failed and this is the last event, the run's
/// failure message (in the error tone, `✕ ` first) comes before the answer.
///
/// A settled segment is cached in the streaming-block cache by its content; an active one
/// is rebuilt on every call (the markdown parser still reuses its unchanged prefix). Row
/// keys contain `-codex-response-`.
pub fn build_codex_response_rows(
    caches: &mut TimelineMeasureCaches,
    params: &ResponseRowsParams<'_>,
) -> Vec<Row> {
    let segment_text = params.segment.text();
    render_debug::trace_render("ActiveMessage", Some(params.segment.status.id()), || {
        fields(vec![
            ("keyPrefix", Value::from(params.key_prefix)),
            ("streamSeq", Value::from(params.stream_seq)),
            ("streaming", Value::from(params.streaming)),
            ("isLive", Value::from(params.is_live)),
            ("chunkCount", Value::from(params.segment.chunks.len())),
            ("textLength", Value::from(js::utf16_len(&segment_text))),
        ])
    });

    let segment_streaming = params.segment.status == StreamStatus::Active;
    let shows_failure =
        !params.streaming && params.run.status == RunStatus::Failed && params.is_last_event;
    let raw_failure = || {
        params
            .run
            .error_message
            .value()
            .cloned()
            .unwrap_or_else(|| params.run.summary.clone())
    };

    let build_rows = |caches: &mut TimelineMeasureCaches| -> Vec<Row> {
        let content_width = params
            .width
            .saturating_sub(TRANSCRIPT_CONTENT_INDENT)
            .max(1);
        let stream_key = format!("{}:{}", params.key_prefix, params.segment.id);
        let segments = caches.parser.parse_markdown(
            &segment_text,
            MarkdownOptions {
                streaming: segment_streaming,
                cache_key: Some(&stream_key),
            },
        );
        let mut response_rows = build_markdown_rows(
            &mut caches.markdown,
            &segments,
            content_width,
            MarkdownRowOptions::default(),
        );
        if shows_failure {
            let failure_message = sanitize_terminal_output(&raw_failure());
            let mut failure_rows: Vec<Vec<Span>> = wrap_plain(
                &failure_message,
                content_width.saturating_sub(2).max(1),
                None,
            )
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                vec![
                    Span::toned(if index == 0 { "✕ " } else { "  " }, Tone::Error),
                    Span::toned(
                        if row.is_empty() { " ".to_string() } else { row },
                        Tone::Error,
                    ),
                ]
            })
            .collect();
            failure_rows.append(&mut response_rows);
            response_rows = failure_rows;
        }
        build_codex_plain_rows(params.key_prefix, params.width, response_rows, "Ubume")
    };

    if segment_streaming {
        return build_rows(caches);
    }

    let failure_message = if shows_failure {
        raw_failure()
    } else {
        String::new()
    };
    let cache_key = row_cache_key(&[
        Value::from("response"),
        Value::from(params.key_prefix),
        Value::from(params.segment.id.as_str()),
        Value::from(params.segment.status.id()),
        Value::from(text_cache_token(&segment_text)),
        Value::from(params.width),
        Value::from(params.verbose),
        Value::from(params.streaming),
        Value::from(params.run.status.id()),
        Value::from(params.is_last_event),
        Value::from(text_cache_token(&failure_message)),
    ]);
    caches
        .get_cached_streaming_block_rows(&cache_key, build_rows)
        .to_vec()
}

/// The inputs of [`build_approved_plan_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanRowsParams<'a> {
    /// The card's frame id and the prefix of its row keys.
    pub key_prefix: &'a str,
    /// The card's width.
    pub width: usize,
    /// The plan's markdown.
    pub plan_text: &'a str,
    /// Whether the card carries the "approved" badge.
    pub approved: bool,
    /// The workspace root, hidden from paths in the plan.
    pub workspace_root: Option<&'a str>,
}

/// The "Plan" card: the plan cleaned for review and rendered as markdown inside an accent
/// border, with an "approved" badge once approved. Not cached.
pub fn build_approved_plan_rows(
    caches: &mut TimelineMeasureCaches,
    params: &PlanRowsParams<'_>,
) -> Vec<Row> {
    let content_width = params.width.saturating_sub(4).max(1);
    let normalized = normalize_plan_review_markdown(params.plan_text, params.workspace_root);
    let formatted = caches
        .parser
        .parse_markdown(&normalized, MarkdownOptions::default());
    let content_rows = build_markdown_rows(
        &mut caches.markdown,
        &formatted,
        content_width,
        MarkdownRowOptions::default(),
    );
    build_dash_card_rows(&DashCardParams {
        key_prefix: params.key_prefix,
        width: params.width,
        title: "Plan",
        right_badge: params.approved.then_some("approved"),
        border_tone: Some(Tone::Accent),
        title_tone: Some(Tone::Text),
        badge_tone: Some(Tone::Success),
        content_rows: &content_rows,
    })
}

/// Whether a progress entry of `source` can show as reasoning.
fn is_visible_thinking_source(source: RunProgressSource) -> bool {
    matches!(
        source,
        RunProgressSource::Reasoning | RunProgressSource::Todo
    )
}

/// A run's stream items resolved into events in stream order.
///
/// Reasoning is withheld while the run is running: a reasoning block takes its stream
/// position when it starts but finishes later, so showing it mid-stream would insert it
/// above blocks that streamed after it. Plans show their text (the approved plan for an
/// item that is not the run's plan block) when it is not blank. Older runs without stream
/// items fall back to reasoning, tools and segments in that order; a first render with only
/// reply text (or a streaming answer) gets one synthetic segment. Consecutive reasoning
/// blocks are merged. A turn without a run has no events.
pub fn collect_stream_events(item: &TurnRenderItem) -> Vec<StreamEvent> {
    let Some(run) = item.item.run.as_ref() else {
        return Vec::new();
    };
    let assistant = item.item.assistant.as_ref();
    let streaming = item.render_state.run_phase == TurnRunPhase::Streaming;
    let running = run.status == RunStatus::Running;

    // Later entries with the same id win, as with a JavaScript `Map`.
    let block_by_id = |id: &str| {
        run.progress_entries
            .iter()
            .flat_map(|entry| entry.blocks.iter())
            .rfind(|block| block.id == id)
    };
    let tool_by_id = |id: &str| run.tool_activities.iter().rfind(|tool| tool.id == id);
    let segments = run.response_segments.as_deref().unwrap_or(&[]);
    let segment_by_id = |id: &str| segments.iter().rfind(|segment| segment.id == id);

    let mut sorted_items: Vec<_> = run.stream_items.as_deref().unwrap_or(&[]).iter().collect();
    sorted_items.sort_by_key(|stream_item| stream_item.stream_seq);

    let mut events = Vec::new();
    for stream_item in &sorted_items {
        let stream_seq = stream_item.stream_seq;
        match stream_item.kind {
            RunStreamItemKind::Thinking => {
                if running {
                    continue;
                }
                if let Some(block) = block_by_id(&stream_item.ref_id)
                    && !js::trim(&block.text).is_empty()
                {
                    events.push(StreamEvent::Thinking {
                        stream_seq,
                        block: block.clone(),
                    });
                }
            }
            RunStreamItemKind::Action => {
                if let Some(tool) = tool_by_id(&stream_item.ref_id) {
                    events.push(StreamEvent::Action {
                        stream_seq,
                        tool: tool.clone(),
                    });
                }
            }
            RunStreamItemKind::Response => {
                if let Some(segment) = segment_by_id(&stream_item.ref_id) {
                    events.push(StreamEvent::Response {
                        stream_seq,
                        segment: segment.clone(),
                    });
                }
            }
            RunStreamItemKind::Plan => {
                let plan_text = match run.plan.value() {
                    Some(plan) if plan.id == stream_item.ref_id => plan.text(),
                    _ => run.approved_plan.clone().unwrap_or_default(),
                };
                if !js::trim(&plan_text).is_empty() {
                    events.push(StreamEvent::Plan {
                        stream_seq,
                        plan_text,
                        approved: run
                            .approved_plan
                            .as_deref()
                            .is_some_and(|plan| !plan.is_empty()),
                    });
                }
            }
        }
    }

    // Older sessions predate stream items.
    if events.is_empty() && sorted_items.is_empty() {
        let mut legacy_seq = 0;
        for entry in &run.progress_entries {
            if !is_visible_thinking_source(entry.source) {
                continue;
            }
            for block in &entry.blocks {
                // The same rule as above: reasoning waits until the run has finished.
                if js::trim(&block.text).is_empty() || running {
                    continue;
                }
                legacy_seq += 1;
                events.push(StreamEvent::Thinking {
                    stream_seq: legacy_seq,
                    block: block.clone(),
                });
            }
        }
        for tool in &run.tool_activities {
            legacy_seq += 1;
            events.push(StreamEvent::Action {
                stream_seq: legacy_seq,
                tool: tool.clone(),
            });
        }
        for segment in segments {
            if js::trim(&segment.text()).is_empty() && !streaming {
                continue;
            }
            legacy_seq += 1;
            events.push(StreamEvent::Response {
                stream_seq: legacy_seq,
                segment: segment.clone(),
            });
        }
    }

    // A first render with nothing resolvable yet but reply text.
    let content = assistant
        .map(|event| event.full_content())
        .unwrap_or_default();
    if events.is_empty() && (!content.is_empty() || streaming) {
        events.push(StreamEvent::Response {
            stream_seq: 1,
            segment: RunResponseSegment {
                id: format!("synthetic-{}", run.id),
                stream_seq: 1,
                chunks: vec![content],
                status: if streaming {
                    StreamStatus::Active
                } else {
                    StreamStatus::Completed
                },
                started_at: run.started_at,
            },
        });
    }

    coalesce_consecutive_thinking(&events)
}

/// The rows of a turn without a run (a recorded dialogue): the reply as inert markdown in a
/// "Ubume" block keyed `<item key>-recorded-answer`. Empty without reply text.
pub fn build_recorded_answer_rows(
    caches: &mut TimelineMeasureCaches,
    item: &TurnRenderItem,
    width: usize,
) -> Vec<Row> {
    let text = item
        .item
        .assistant
        .as_ref()
        .map(|event| event.full_content())
        .unwrap_or_default();
    if text.is_empty() {
        return Vec::new();
    }
    let segments = caches
        .parser
        .parse_markdown(&sanitize_terminal_output(&text), MarkdownOptions::default());
    let content_rows = build_markdown_rows(
        &mut caches.markdown,
        &segments,
        width.saturating_sub(TRANSCRIPT_CONTENT_INDENT).max(1),
        MarkdownRowOptions::default(),
    );
    build_codex_plain_rows(
        &format!("{}-recorded-answer", item.key),
        width,
        content_rows,
        "Ubume",
    )
}

/// The inputs of [`build_stream_event_rows`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamEventRowsParams<'a> {
    /// The turn the event belongs to.
    pub item: &'a TurnRenderItem,
    /// The event.
    pub event: &'a StreamEvent,
    /// Whether the event is the block being produced.
    pub is_live: bool,
    /// Whether the event is the turn's last.
    pub is_last_event: bool,
    /// The width the rows are built at.
    pub inner_width: usize,
    /// Whether verbose mode is on.
    pub verbose: bool,
    /// The workspace root, hidden from paths in plans.
    pub workspace_root: Option<&'a str>,
    /// Draw a response segment as completed, so a block that is not the live one never
    /// shows streaming-only state and is served from the settled-response cache.
    pub force_stable: bool,
}

/// The rows of one stream event, without gap rows. Keys are `<item key>-codex-thinking-<seq>`,
/// `-action-<seq>`, `-action-summary-<seq>`, `-codex-response-<seq>` or `-plan-<seq>`. Action
/// cards use the subtle border on dim turns and the active border otherwise. Response
/// events of a turn without a run draw nothing.
pub fn build_stream_event_rows(
    caches: &mut TimelineMeasureCaches,
    params: &StreamEventRowsParams<'_>,
) -> Vec<Row> {
    let item = params.item;
    let key = &item.key;
    let streaming = item.render_state.run_phase == TurnRunPhase::Streaming;
    let action_border_tone = if item.render_state.opacity == TurnOpacity::Dim {
        Tone::BorderSubtle
    } else {
        Tone::BorderActive
    };
    let width = params.inner_width;

    match params.event {
        StreamEvent::Thinking { stream_seq, block } => build_codex_thinking_rows(
            caches,
            &format!("{key}-codex-thinking-{stream_seq}"),
            width,
            *stream_seq,
            block,
            params.verbose,
        ),
        StreamEvent::Action { stream_seq, tool } => build_action_event_rows(
            caches,
            &ActionRowsParams {
                key_prefix: &format!("{key}-action-{stream_seq}"),
                width,
                stream_seq: *stream_seq,
                tool,
                border_tone: action_border_tone,
                verbose: params.verbose,
                is_live: params.is_live,
            },
        ),
        StreamEvent::ActionSummary {
            stream_seq,
            id,
            label,
            count,
        } => build_action_summary_rows(
            caches,
            &ActionSummaryRowsParams {
                key_prefix: &format!("{key}-action-summary-{stream_seq}"),
                width,
                id,
                label,
                count: *count,
                border_tone: action_border_tone,
            },
        ),
        StreamEvent::Response {
            stream_seq,
            segment,
        } => {
            let Some(run) = item.item.run.as_ref() else {
                return Vec::new();
            };
            let stable;
            let segment = if params.force_stable {
                stable = RunResponseSegment {
                    status: StreamStatus::Completed,
                    ..segment.clone()
                };
                &stable
            } else {
                segment
            };
            build_codex_response_rows(
                caches,
                &ResponseRowsParams {
                    key_prefix: &format!("{key}-codex-response-{stream_seq}"),
                    width,
                    run,
                    stream_seq: *stream_seq,
                    segment,
                    streaming,
                    is_last_event: params.is_last_event,
                    is_live: params.is_live,
                    verbose: params.verbose,
                },
            )
        }
        StreamEvent::Plan {
            stream_seq,
            plan_text,
            approved,
        } => build_approved_plan_rows(
            caches,
            &PlanRowsParams {
                key_prefix: &format!("{key}-plan-{stream_seq}"),
                width,
                plan_text,
                approved: *approved,
                workspace_root: params.workspace_root,
            },
        ),
    }
}
