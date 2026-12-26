//! Helpers shared by the `stream_rows_*` tests: the compact row encoding the parity scripts
//! write, event decoding with the shared runtime put back, and the two halves of the
//! transcript build (committed history and the live turn) as `TranscriptShell` makes them.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use serde_json::{Value, json};
use ubume_core::env::{Env, Platform};
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_ui::rows::{Row, Span, TranscriptParts};
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::native_transcript::build_native_transcript_parts;
use ubume_ui::timeline::measure::stable_snapshot::{RenderTimelineItem, TimelineBuildOptions};
use ubume_ui::timeline::timeline_items::{
    TimelineItem, build_active_render_items, build_static_render_items, build_timeline_items,
};

fn flag(value: Option<bool>) -> char {
    match value {
        None => '-',
        Some(false) => '0',
        Some(true) => '1',
    }
}

fn tone_name<T: serde::Serialize>(tone: Option<T>) -> String {
    tone.and_then(|tone| serde_json::to_value(tone).ok())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// One span in the compact encoding: `[text]` or `[text, "tone|backgroundTone|BIUS"]`.
pub fn encode_span(span: &Span) -> Value {
    let style = format!(
        "{}|{}|{}{}{}{}",
        tone_name(span.tone),
        tone_name(span.background_tone),
        flag(span.bold),
        flag(span.italic),
        flag(span.underline),
        flag(span.strikethrough)
    );
    if style == "||----" {
        json!([span.text])
    } else {
        json!([span.text, style])
    }
}

/// One row in the compact encoding: `[key, spans, frame?]`.
pub fn encode_row(row: &Row) -> Value {
    let spans: Vec<Value> = row.spans.iter().map(encode_span).collect();
    let mut encoded = vec![json!(row.key), Value::Array(spans)];
    if let Some(frame) = &row.frame {
        encoded.push(json!([frame.id, tone_name(Some(frame.role))]));
    }
    Value::Array(encoded)
}

/// Rows in the compact encoding.
pub fn encode_rows(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(encode_row).collect())
}

/// Transcript parts as the golden pools them, with the rows spelled out:
/// `{"st": [[key, [row...]]...], "live": [row...]}`.
pub fn encode_parts(parts: &TranscriptParts) -> Value {
    json!({
        "st": parts.static_items.iter().map(|item| json!([item.key, encode_rows(&item.rows)])).collect::<Vec<_>>(),
        "live": encode_rows(&parts.live_rows),
    })
}

/// The same shape out of a golden: row indexes looked up in the pool.
pub fn expand_parts(parts: &Value, rows: &[Value]) -> Value {
    let row = |index: &Value| rows[index.as_u64().expect("row index") as usize].clone();
    json!({
        "st": parts["st"].as_array().expect("static items").iter().map(|item| {
            json!([item[0], item[1].as_array().expect("item rows").iter().map(row).collect::<Vec<_>>()])
        }).collect::<Vec<_>>(),
        "live": parts["live"].as_array().expect("live rows").iter().map(row).collect::<Vec<_>>(),
    })
}

/// Decodes one event from a golden, putting the shared runtime back into run events.
pub fn decode_event(event: &Value, runtime: &Value) -> TimelineEvent {
    let mut event = event.clone();
    if event["type"] == "run" {
        event["runtime"] = runtime.clone();
    }
    match serde_json::from_value(event.clone()) {
        Ok(event) => event,
        Err(error) => panic!("event does not decode ({error}): {event}"),
    }
}

/// The options of one build.
#[derive(Debug, Clone)]
pub struct Config {
    pub width: usize,
    pub verbose: bool,
    pub root: Option<String>,
}

impl Config {
    /// Reads `width`, `verbose` and `root` of a golden build.
    pub fn from_build(build: &Value) -> Config {
        Config {
            width: build["width"].as_u64().expect("width") as usize,
            verbose: build["verbose"].as_bool().expect("verbose"),
            root: build["root"].as_str().map(str::to_string),
        }
    }
}

/// An environment with nothing set.
pub fn empty_env() -> Env {
    Env::new(Platform::Linux)
}

/// Both halves of the transcript as `TranscriptShell` builds them from the committed events
/// and the live ones: the history through the static render items, the live turn through the
/// active render items.
pub fn build_both(
    caches: &mut TimelineMeasureCaches,
    static_events: &[TimelineEvent],
    active_events: &[TimelineEvent],
    ui_state: &UiState,
    config: &Config,
) -> (TranscriptParts, TranscriptParts) {
    let static_items = build_timeline_items(static_events);
    let active_items = build_timeline_items(active_events);
    let turn_ids = |items: &[TimelineItem]| -> Vec<i64> {
        items
            .iter()
            .filter_map(|item| match item {
                TimelineItem::Turn(turn) => Some(turn.turn_id),
                TimelineItem::Event(_) => None,
            })
            .collect()
    };
    let static_turn_ids = turn_ids(&static_items);
    let active_turn_ids = turn_ids(&active_items);
    let all_turn_ids: Vec<i64> = static_turn_ids
        .iter()
        .chain(active_turn_ids.iter())
        .copied()
        .collect();
    let active_turn_id = active_turn_ids.first().copied();
    let options = TimelineBuildOptions {
        total_width: config.width,
        verbose_mode: config.verbose,
        debug_label: Some("parity"),
        workspace_root: config.root.as_deref(),
    };
    let env = empty_env();
    let static_render: Vec<RenderTimelineItem> =
        build_static_render_items(&static_items, &all_turn_ids, active_turn_id, None, None);
    let static_parts = build_native_transcript_parts(&static_render, &options, caches, &env)
        .expect("static parts");
    let active_render = build_active_render_items(&active_items, &all_turn_ids, ui_state);
    let active_parts = build_native_transcript_parts(&active_render, &options, caches, &env)
        .expect("active parts");
    (static_parts, active_parts)
}

fn tri_text(intro: &Value, key: &str) -> ubume_json::Tri<String> {
    match intro.get(key) {
        None => ubume_json::Tri::Absent,
        Some(Value::Null) => ubume_json::Tri::Null,
        Some(value) => ubume_json::Tri::Value(value.as_str().unwrap_or("").to_string()),
    }
}

/// Decodes the startup intro item of a golden.
fn intro_item(
    value: &Value,
) -> ubume_ui::timeline::measure::startup_branding_rows::IntroRenderTimelineItem {
    use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
    use ubume_json::Tri;
    use ubume_ui::layout::{LayoutMode, StartupHeaderMode};
    use ubume_ui::render::responsive_header::ResponsiveHeader;
    use ubume_ui::render::startup_logo_layout::StartupLogoSize;
    use ubume_ui::timeline::measure::startup_branding_rows::{
        IntroDetails, IntroRenderTimelineItem,
    };

    let intro = &value["intro"];
    let text = |key: &str| intro[key].as_str().unwrap_or("").to_string();
    IntroRenderTimelineItem {
        key: value["key"].as_str().unwrap_or("").to_string(),
        padded: value["padded"].as_bool().unwrap_or(false),
        intro: IntroDetails {
            version: text("version"),
            layout_mode: match intro["layoutMode"].as_str() {
                Some("compact") => LayoutMode::Compact,
                Some("regular") => LayoutMode::Regular,
                _ => LayoutMode::Expanded,
            },
            startup_header_mode: match intro["startupHeaderMode"].as_str() {
                Some("large") => Some(StartupHeaderMode::Large),
                Some("compact") => Some(StartupHeaderMode::Compact),
                Some("tiny") => Some(StartupHeaderMode::Tiny),
                _ => None,
            },
            auth_label: text("authLabel"),
            workspace_label: text("workspaceLabel"),
            provider_label: tri_text(intro, "providerLabel"),
            model_label: tri_text(intro, "modelLabel"),
            middle_line: intro["middleLine"]
                .as_str()
                .and_then(StartupHeaderMiddleLine::from_id),
            startup_model_label: tri_text(intro, "startupModelLabel"),
            usage_label: tri_text(intro, "usageLabel"),
            workspace_path: tri_text(intro, "workspacePath"),
            logo_style: intro["logoStyle"]
                .as_str()
                .and_then(StartupLogoStyle::from_id),
            logo_size: match intro.get("logoSize") {
                None => Tri::Absent,
                Some(Value::Null) => Tri::Null,
                Some(size) => Tri::Value(
                    serde_json::from_value::<StartupLogoSize>(size.clone()).expect("logo size"),
                ),
            },
            header_layout: intro.get("headerLayout").map(|layout| {
                serde_json::from_value::<ResponsiveHeader>(layout.clone()).expect("header layout")
            }),
        },
    }
}

/// Decodes one render item of a golden (a turn, a standalone event or the intro), putting the
/// shared runtime back into the run.
pub fn decode_render_item(item: &Value, runtime: &Value) -> RenderTimelineItem {
    use ubume_ui::timeline::measure::cards::TurnRenderItem;
    use ubume_ui::timeline::measure::event_rows::EventRenderTimelineItem;

    match item["type"].as_str() {
        Some("turn") => {
            let mut item = item.clone();
            if let Some(run) = item.pointer_mut("/item/run").and_then(Value::as_object_mut) {
                run.insert("runtime".into(), runtime.clone());
            }
            RenderTimelineItem::Turn(
                match serde_json::from_value::<TurnRenderItem>(item.clone()) {
                    Ok(item) => Box::new(item),
                    Err(error) => panic!("turn item does not decode ({error}): {item}"),
                },
            )
        }
        Some("event") => RenderTimelineItem::Event(
            serde_json::from_value::<EventRenderTimelineItem>(item.clone())
                .unwrap_or_else(|error| panic!("event item does not decode ({error}): {item}")),
        ),
        _ => RenderTimelineItem::Intro(intro_item(item)),
    }
}
