//! Measurement for the transcript as the terminal draws it: finished content as
//! append-only static items (printed once into the terminal's scrollback) and the running
//! turn as live rows (redrawn on every flush).
//!
//! A finished turn gives one static item per block (prompt, each stream event, gaps). A
//! running turn gives everything (prompt, blocks, question card, gaps) as live rows and moves
//! to static items only once it finishes, because scrollback cannot be redrawn and a
//! finished turn draws differently (bursts compact, withheld reasoning appears). Items outside
//! turns (the intro and standalone events) are static, except a running shell command, and
//! are measured by [`build_timeline_snapshot`]. Row keys use stream positions, not list
//! indexes, so they stay the same as events arrive.

use ubume_core::env::Env;
use ubume_core::perf::render_debug;
use ubume_core::session::types::{RunEvent, RunStatus, StreamStatus, ToolStatus};
use ubume_json::{Object, Value};

use super::caches::TimelineMeasureCaches;
use super::cards::{TurnRenderItem, build_user_input_rows};
use super::event_rows::{StandaloneTimelineEvent, build_action_required_rows};
use super::stable_snapshot::{
    RenderTimelineItem, SnapshotItem, TimelineBuildOptions, build_timeline_snapshot,
};
use super::stream_rows::{
    StreamEvent, StreamEventRowsParams, build_recorded_answer_rows, build_stream_event_rows,
    collect_stream_events, compact_action_bursts,
};
use crate::rows::{Row, StaticItem, TranscriptParts, create_blank_row, wrap_rows};

/// Whether `event` is the block being produced, which gets a live indicator: the running
/// tool, the active response segment, or an active plan. Always false once the run has
/// finished.
fn is_native_live_stream_event(event: &StreamEvent, run: &RunEvent) -> bool {
    if run.status != RunStatus::Running {
        return false;
    }
    match event {
        StreamEvent::Action { tool, .. } => tool.status == ToolStatus::Running,
        StreamEvent::Response { segment, .. } => {
            run.active_response_segment_id.value() == Some(&segment.id)
        }
        StreamEvent::Plan { .. } => run
            .plan
            .value()
            .is_some_and(|plan| plan.status == StreamStatus::Active),
        StreamEvent::Thinking { .. } | StreamEvent::ActionSummary { .. } => false,
    }
}

/// Wraps an item's rows without the trailing margin row: explicit gap rows take its place.
fn wrap_native_rows(rows: &[Row], total_width: usize, padded: bool, key_prefix: &str) -> Vec<Row> {
    wrap_rows(rows, total_width, padded, key_prefix, false)
}

/// Appends one turn's rows, to the live rows while its run is running and to static items
/// otherwise.
fn append_native_turn_parts(
    output: &mut TranscriptParts,
    item: &TurnRenderItem,
    options: &TimelineBuildOptions<'_>,
    caches: &mut TimelineMeasureCaches,
) {
    let run = item.item.run.as_ref();
    let side = if item.padded { 2 } else { 0 };
    let inner_width = options.total_width.saturating_sub(side).max(10);
    let verbose = options.verbose_mode;
    let running = run.is_some_and(|run| run.status == RunStatus::Running);
    let key = &item.key;

    if item.item.user.is_some() {
        let user_rows = wrap_native_rows(
            &build_user_input_rows(item, inner_width),
            options.total_width,
            item.padded,
            key,
        );
        let prompt_gap_row = create_blank_row(format!("{key}-prompt-gap-row"), options.total_width);
        if running {
            output.live_rows.extend(user_rows);
            output.live_rows.push(prompt_gap_row);
        } else {
            output.static_items.push(StaticItem {
                key: format!("{key}-user"),
                rows: user_rows,
            });
            output.static_items.push(StaticItem {
                key: format!("{key}-prompt-gap"),
                rows: vec![prompt_gap_row],
            });
        }
    }

    let Some(run) = run else {
        let rows = build_recorded_answer_rows(caches, item, inner_width);
        if !rows.is_empty() {
            output.static_items.push(StaticItem {
                key: format!("{key}-recorded-answer"),
                rows: wrap_native_rows(&rows, options.total_width, item.padded, key),
            });
        }
        return;
    };

    let events = compact_action_bursts(collect_stream_events(item), verbose, !running);
    for (event_index, event) in events.iter().enumerate() {
        // The whole running turn stays live and is committed at once when it finishes:
        // scrollback is append-only, and a finished turn draws differently.
        let place_as_live = running;
        // Only the block being produced gets a live indicator; finished blocks draw in their
        // stable form even while the run is still running.
        let is_live_render = place_as_live && is_native_live_stream_event(event, run);
        let mut rows = build_stream_event_rows(
            caches,
            &StreamEventRowsParams {
                item,
                event,
                is_live: is_live_render,
                is_last_event: false,
                inner_width,
                verbose,
                workspace_root: options.workspace_root,
                force_stable: !is_live_render,
            },
        );
        if event_index > 0 {
            rows.insert(
                0,
                create_blank_row(
                    format!("{key}-stream-gap-{}", event.stream_seq()),
                    inner_width,
                ),
            );
        }
        let wrapped = wrap_native_rows(&rows, options.total_width, item.padded, key);
        if place_as_live {
            output.live_rows.extend(wrapped);
        } else {
            output.static_items.push(StaticItem {
                key: format!("{key}-stream-{}", event.stream_seq()),
                rows: wrapped,
            });
        }
    }

    // A pending question comes from transient UI state, not transcript content, so it is
    // always live, even under a finished turn: scrollback could never take it back.
    let question_rows = build_action_required_rows(item, inner_width);
    if !question_rows.is_empty() {
        output.live_rows.extend(wrap_native_rows(
            &question_rows,
            options.total_width,
            item.padded,
            key,
        ));
    }

    let end_gap_row = create_blank_row(format!("{key}-turn-end-gap-row"), options.total_width);
    if running {
        output.live_rows.push(end_gap_row);
    } else {
        output.static_items.push(StaticItem {
            key: format!("{key}-turn-end-gap"),
            rows: vec![end_gap_row],
        });
    }
}

/// Measures `items` into static items and live rows at the options' total width.
///
/// Turns are built at the total width less their padding but never under ten columns. This
/// path draws each stream event on its own (no run footer such as an impact summary or
/// cancel notice) and does not re-tone turns by opacity; opacity only picks the action
/// border tone. A turn without a run shows its recorded reply. `env` is read for the intro's
/// logo overrides; fails with the intro builder's message when a header allocation asks for
/// a wordmark height that does not exist.
pub fn build_native_transcript_parts(
    items: &[RenderTimelineItem],
    options: &TimelineBuildOptions<'_>,
    caches: &mut TimelineMeasureCaches,
    env: &Env,
) -> Result<TranscriptParts, String> {
    render_debug::trace_event("timeline", "buildNativeTranscriptParts", || {
        let mut fields = Object::new();
        fields.insert(
            "debugLabel".into(),
            Value::from(options.debug_label.unwrap_or("native")),
        );
        fields.insert("items".into(), Value::from(items.len()));
        fields.insert("totalWidth".into(), Value::from(options.total_width));
        fields.insert("verbose".into(), Value::from(options.verbose_mode));
        fields
    });

    let mut output = TranscriptParts::default();
    for item in items {
        let snapshot_item = match item {
            RenderTimelineItem::Turn(turn) => {
                append_native_turn_parts(&mut output, turn, options, caches);
                continue;
            }
            RenderTimelineItem::Intro(intro) => SnapshotItem::Intro(intro),
            RenderTimelineItem::Event(event) => SnapshotItem::Event(event),
        };
        let rows = build_timeline_snapshot(&[snapshot_item], options, caches, env)?.rows;
        // A running shell command changes when it finishes, and a static item is printed once
        // and never redrawn, so the running command stays live until its result arrives.
        if let RenderTimelineItem::Event(event) = item
            && let StandaloneTimelineEvent::Shell(shell) = &event.event
            && shell.status == ToolStatus::Running
        {
            output.live_rows.extend(rows);
            continue;
        }
        output.static_items.push(StaticItem {
            key: item.key().to_string(),
            rows,
        });
    }
    Ok(output)
}
