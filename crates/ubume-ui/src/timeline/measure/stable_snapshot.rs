//! The render items the transcript measures, its build options, and the snapshot of the
//! items that never belong to a turn: the startup intro and standalone events.
//!
//! Both are immutable for a given payload, so their rows are cached in the static-row cache
//! by everything they show (an event's id, type, title or command, content or summary,
//! status and duration; every intro field). Each item's rows are wrapped to the full width
//! with a trailing margin row.

use ubume_core::env::Env;
use ubume_core::perf::render_debug;
use ubume_json::{Object, Value};

use super::caches::{StaticRowDetails, TimelineMeasureCaches, row_cache_key, text_cache_token};
use super::cards::TurnRenderItem;
use super::event_rows::{
    EventRenderTimelineItem, StandaloneTimelineEvent, build_intro_rows, build_standalone_event_rows,
};
use super::startup_branding_rows::IntroRenderTimelineItem;
use crate::rows::{BuiltItem, Row, Snapshot, rows_to_snapshot, wrap_item_rows};

/// A keyed item ready to measure: the startup intro, a turn, or a standalone event. `padded`
/// adds one column on each side when the rows are wrapped, so the inner rows are built two
/// columns narrower. Keys feed every row key and cache key, so they stay the same across
/// renders.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderTimelineItem {
    /// The startup header.
    Intro(IntroRenderTimelineItem),
    /// A turn.
    Turn(Box<TurnRenderItem>),
    /// A standalone notice, error or shell command.
    Event(EventRenderTimelineItem),
}

impl RenderTimelineItem {
    /// The item's key.
    pub fn key(&self) -> &str {
        match self {
            RenderTimelineItem::Intro(item) => &item.key,
            RenderTimelineItem::Turn(item) => &item.key,
            RenderTimelineItem::Event(item) => &item.key,
        }
    }

    /// Whether the item is padded by one column on each side.
    pub fn padded(&self) -> bool {
        match self {
            RenderTimelineItem::Intro(item) => item.padded,
            RenderTimelineItem::Turn(item) => item.padded,
            RenderTimelineItem::Event(item) => item.padded,
        }
    }

    /// The reference's `type` string: `intro`, `turn` or `event`.
    pub fn type_name(&self) -> &'static str {
        match self {
            RenderTimelineItem::Intro(_) => "intro",
            RenderTimelineItem::Turn(_) => "turn",
            RenderTimelineItem::Event(_) => "event",
        }
    }
}

/// How the transcript is measured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimelineBuildOptions<'a> {
    /// The full width of the transcript.
    pub total_width: usize,
    /// Verbose mode: action detail rows, uncapped reasoning, no burst compaction.
    pub verbose_mode: bool,
    /// Names the caller in the render diagnostics.
    pub debug_label: Option<&'a str>,
    /// The workspace root, hidden from paths in plans.
    pub workspace_root: Option<&'a str>,
}

/// An item [`build_timeline_snapshot`] measures: the items outside any turn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SnapshotItem<'a> {
    /// The startup header.
    Intro(&'a IntroRenderTimelineItem),
    /// A standalone notice, error or shell command.
    Event(&'a EventRenderTimelineItem),
}

impl SnapshotItem<'_> {
    fn key(&self) -> &str {
        match self {
            SnapshotItem::Intro(item) => &item.key,
            SnapshotItem::Event(item) => &item.key,
        }
    }

    fn padded(&self) -> bool {
        match self {
            SnapshotItem::Intro(item) => item.padded,
            SnapshotItem::Event(item) => item.padded,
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

/// The intro's static-row cache key: every field the header shows, at `inner_width`.
fn intro_cache_key(item: &IntroRenderTimelineItem, inner_width: usize) -> String {
    let intro = &item.intro;
    let text_or_empty = |value: Option<&String>| Value::from(value.map_or("", String::as_str));
    row_cache_key(&[
        Value::from("intro"),
        Value::from(item.key.as_str()),
        Value::from(inner_width),
        Value::from(intro.version.as_str()),
        Value::from(intro.layout_mode.as_str()),
        Value::from(intro.startup_header_mode.map_or("", |mode| mode.as_str())),
        Value::from(intro.auth_label.as_str()),
        Value::from(text_cache_token(&intro.workspace_label)),
        text_or_empty(intro.provider_label.value()),
        text_or_empty(intro.model_label.value()),
        Value::from(intro.middle_line.map_or("provider", |line| line.id())),
        text_or_empty(intro.startup_model_label.value()),
        text_or_empty(intro.usage_label.value()),
        Value::from(text_cache_token(
            intro.workspace_path.value().map_or("", String::as_str),
        )),
        Value::from(intro.logo_style.map_or("normal", |style| style.id())),
        Value::from(
            intro
                .header_layout
                .and_then(|layout| ubume_json::to_string(&layout).ok())
                .unwrap_or_else(|| "null".to_string()),
        ),
        Value::from(
            intro
                .logo_size
                .value()
                .and_then(|size| ubume_json::to_string(size).ok())
                .unwrap_or_else(|| "null".to_string()),
        ),
    ])
}

/// The event's static-row cache key: its identity and everything that changes its rows.
fn event_cache_key(item: &EventRenderTimelineItem, inner_width: usize) -> String {
    let (type_name, id, title, content, status, duration) = match &item.event {
        StandaloneTimelineEvent::System(event) => (
            "system",
            event.id,
            event.title.as_str(),
            event.content.as_str(),
            Value::from(""),
            Value::from(""),
        ),
        StandaloneTimelineEvent::Error(event) => (
            "error",
            event.id,
            event.title.as_str(),
            event.content.as_str(),
            Value::from(""),
            Value::from(""),
        ),
        StandaloneTimelineEvent::Shell(event) => (
            "shell",
            event.id,
            event.command.as_str(),
            event.summary.value().map_or("", String::as_str),
            Value::from(event.status.id()),
            Value::from(event.duration_ms),
        ),
    };
    row_cache_key(&[
        Value::from("event"),
        Value::from(item.key.as_str()),
        Value::from(type_name),
        Value::from(id),
        Value::from(inner_width),
        Value::from(text_cache_token(title)),
        Value::from(text_cache_token(content)),
        status,
        duration,
    ])
}

/// Measures intro and standalone-event items into a snapshot. Each item is built at the
/// total width less its padding (at least one column), served from the static-row cache
/// when nothing it shows has changed, and wrapped to the total width with a trailing margin
/// row keyed under the item key.
///
/// `env` is read for the intro's logo overrides. Fails with the intro builder's message
/// when a header allocation asks for a wordmark height that does not exist.
pub fn build_timeline_snapshot(
    items: &[SnapshotItem<'_>],
    options: &TimelineBuildOptions<'_>,
    caches: &mut TimelineMeasureCaches,
    env: &Env,
) -> Result<Snapshot, String> {
    let verbose = options.verbose_mode;
    render_debug::trace_event("timeline", "buildSnapshot", || {
        fields(vec![
            ("items", Value::from(items.len())),
            ("totalWidth", Value::from(options.total_width)),
            ("verbose", Value::from(verbose)),
        ])
    });
    render_debug::trace_flicker_event("snapshotBuild", || {
        fields(vec![
            (
                "reason",
                Value::from(options.debug_label.unwrap_or("unknown")),
            ),
            ("items", Value::from(items.len())),
            ("totalWidth", Value::from(options.total_width)),
            ("verbose", Value::from(verbose)),
        ])
    });

    let mut built_items = Vec::with_capacity(items.len());
    for item in items {
        let side = if item.padded() { 2 } else { 0 };
        let inner_width = options.total_width.saturating_sub(side).max(1);
        let built_rows: std::sync::Arc<[Row]> = match item {
            SnapshotItem::Intro(intro) => caches.try_get_static_rows(
                &intro_cache_key(intro, inner_width),
                |_| build_intro_rows(intro, inner_width, env),
                &StaticRowDetails {
                    item_key: intro.key.clone(),
                    item_type: "intro".to_string(),
                    inner_width,
                    run_phase: None,
                    opacity: None,
                },
            )?,
            SnapshotItem::Event(event) => caches.get_static_rows(
                &event_cache_key(event, inner_width),
                |_| build_standalone_event_rows(event, inner_width),
                &StaticRowDetails {
                    item_key: event.key.clone(),
                    item_type: "event".to_string(),
                    inner_width,
                    run_phase: None,
                    opacity: None,
                },
            ),
        };
        let rows = wrap_item_rows(&built_rows, options.total_width, item.padded(), item.key());
        built_items.push(BuiltItem {
            key: item.key().to_string(),
            row_count: rows.len(),
            rows,
        });
    }
    Ok(rows_to_snapshot(built_items))
}
