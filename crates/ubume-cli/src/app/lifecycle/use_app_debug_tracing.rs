//! Port of `src/app/lifecycle/useAppDebugTracing.ts`: debug-only tracing of rendering and
//! layout, switched on with the `UBUME_*` debug environment variables (see
//! `ubume_core::perf::render_debug`). Nothing here changes what the application does:
//! startup timing, render counts, UI-state transitions, blank frames and changes of the root's
//! measurements are only written to the log.

use ubume_core::Env;
use ubume_core::perf::render_debug::{self, RenderWatch};
use ubume_core::session::chat_lifecycle::ui_state_kind;
use ubume_core::session::types::Screen;
use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_ui::layout::TerminalViewport;

use crate::app::App;
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What only this module remembers: what its effects last ran for, and the values the
/// reference keeps in refs.
#[derive(Default)]
pub struct AppDebugTracingHook {
    startup_key: Effect<String>,
    /// The fields the root's mount was recorded with, which its unmount repeats.
    mounted: Option<Object>,
    watch: RenderWatch,
    transition: Effect<(usize, Screen, usize, &'static str)>,
    previous_kind: Option<&'static str>,
    blank_frame: Effect<(usize, Screen, usize, &'static str)>,
    previous_event_count: Option<usize>,
    measurement: Effect<(usize, u64, usize, usize)>,
    measured: Option<Measurement>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Measurement {
    composer_rows: usize,
    cols: usize,
    rows: usize,
    layout_epoch: u64,
}

impl AppDebugTracingHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

fn fields(pairs: Vec<(&str, Value)>) -> Object {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// Traces what the render of this frame shows, then runs the effects that are due, in the
/// order the reference declares them. The render-time calls come first, as in React, where
/// they run while the component renders and the effects after it.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    let screen = *app.state.screen.get();
    let viewport = *app.state.viewport.get();
    let session = app.session.get();
    let kind = ui_state_kind(&session.ui_state);
    let static_len = session.static_events;
    let active_len = session.active_events;
    let composer_rows = app.derived.composer_rows;
    let header_mode = app.derived.startup_header_mode;
    let active_root = if screen == Screen::Main {
        "TranscriptShell"
    } else {
        "AppShell"
    };

    let mut watch = std::mem::take(&mut app.hooks.app_debug_tracing.watch);
    render_debug::observe_render(&mut watch, "Root", || {
        let ids = |events: &[ubume_core::session::types::TimelineEvent]| {
            Value::Array(events.iter().map(|event| Value::from(event.id())).collect())
        };
        let runtime = app.derived.runtime();
        fields(vec![
            ("screen", Value::from(screen.id())),
            ("activeRoot", Value::from(active_root)),
            ("uiStateKind", Value::from(kind)),
            ("staticEvents", ids(app.session.drawn_static_events())),
            ("activeEvents", ids(app.session.drawn_active_events())),
            ("activeEventsLength", Value::from(active_len)),
            (
                "inputLength",
                Value::from(js::utf16_len(&session.input_value)),
            ),
            (
                "interruptHint",
                app.state
                    .interrupt_hint
                    .get()
                    .map_or(Value::Null, |hint| Value::from(hint.id())),
            ),
            ("cursor", Value::from(session.cursor)),
            ("busy", Value::from(app.busy())),
            ("composerRows", Value::from(composer_rows)),
            ("startupHeaderMode", Value::from(header_mode.as_str())),
            (
                "logoBranchSelected",
                Value::from(header_mode.as_str() == "large"),
            ),
            ("cols", Value::from(viewport.cols)),
            ("rows", Value::from(viewport.rows)),
            ("layoutMode", Value::from(viewport.mode.as_str())),
            ("layoutEpoch", Value::from(viewport.layout_epoch)),
            (
                "planFlowKind",
                Value::from(app.state.plan_flow.get().kind()),
            ),
            ("mode", Value::from(runtime.mode.id())),
            ("model", Value::from(runtime.model.clone())),
            (
                "reasoningLevel",
                Value::from(runtime.reasoning_level.clone()),
            ),
        ])
    });
    app.hooks.app_debug_tracing.watch = watch;
    render_debug::trace_layout_validity(
        "Root",
        &[
            ("cols", Some(viewport.cols as f64)),
            ("rows", Some(viewport.rows as f64)),
            ("rawCols", viewport.raw_cols.map(f64::from)),
            ("rawRows", viewport.raw_rows.map(f64::from)),
            ("composerRows", Some(composer_rows as f64)),
        ],
    );

    // Startup trace: once per distinct startup-relevant state.
    let key = [
        viewport.cols.to_string(),
        viewport.rows.to_string(),
        viewport.mode.as_str().to_string(),
        active_root.to_string(),
        screen.id().to_string(),
        header_mode.as_str().to_string(),
        static_len.to_string(),
        active_len.to_string(),
        kind.to_string(),
    ]
    .join("|");
    if app.hooks.app_debug_tracing.startup_key.due(key) {
        render_debug::trace_event("startup", "state", || {
            fields(vec![
                ("cols", Value::from(viewport.cols)),
                ("rows", Value::from(viewport.rows)),
                ("layoutMode", Value::from(viewport.mode.as_str())),
                ("activeRoot", Value::from(active_root)),
                ("screen", Value::from(screen.id())),
                ("startupHeaderMode", Value::from(header_mode.as_str())),
                (
                    "logoBranchSelected",
                    Value::from(header_mode.as_str() == "large"),
                ),
                ("staticEventsLength", Value::from(static_len)),
                ("activeEventsLength", Value::from(active_len)),
                ("uiStateKind", Value::from(kind)),
            ])
        });
    }

    // The root's mount, recorded once.
    if app.hooks.app_debug_tracing.mounted.is_none() {
        let mount_fields = fields(vec![
            ("screen", Value::from(screen.id())),
            ("uiStateKind", Value::from(kind)),
        ]);
        render_debug::trace_lifecycle_event("App", "mount", || mount_fields.clone());
        app.hooks.app_debug_tracing.mounted = Some(mount_fields);
    }

    // UI-state transitions.
    let previous_kind = *app
        .hooks
        .app_debug_tracing
        .previous_kind
        .get_or_insert(kind);
    if app
        .hooks
        .app_debug_tracing
        .transition
        .due((active_len, screen, static_len, kind))
        && previous_kind != kind
    {
        render_debug::trace_state_transition(|| {
            fields(vec![
                ("component", Value::from("App")),
                ("prevKind", Value::from(previous_kind)),
                ("nextKind", Value::from(kind)),
                ("activeEventsLength", Value::from(active_len)),
                ("staticEventsLength", Value::from(static_len)),
                ("screen", Value::from(screen.id())),
            ])
        });
        app.hooks.app_debug_tracing.previous_kind = Some(kind);
    }

    // Blank-frame detection: the transcript going from events to none.
    let count = static_len + active_len;
    let previous_count = *app
        .hooks
        .app_debug_tracing
        .previous_event_count
        .get_or_insert(count);
    if app
        .hooks
        .app_debug_tracing
        .blank_frame
        .due((active_len, screen, static_len, kind))
    {
        if previous_count > 0 && count == 0 {
            render_debug::trace_blank_frame("Root", || {
                fields(vec![
                    ("reason", Value::from("event-count-dropped-to-zero")),
                    ("previousCount", Value::from(previous_count)),
                    ("staticEventsLength", Value::from(static_len)),
                    ("activeEventsLength", Value::from(active_len)),
                    ("uiStateKind", Value::from(kind)),
                    ("screen", Value::from(screen.id())),
                ])
            });
        }
        app.hooks.app_debug_tracing.previous_event_count = Some(count);
    }

    // Root measurement changes: composer rows, terminal size, layout epoch.
    if app.hooks.app_debug_tracing.measurement.due((
        composer_rows,
        viewport.layout_epoch,
        viewport.cols,
        viewport.rows,
    )) {
        let now = Measurement {
            composer_rows,
            cols: viewport.cols,
            rows: viewport.rows,
            layout_epoch: viewport.layout_epoch,
        };
        let mut changed = Vec::new();
        match app.hooks.app_debug_tracing.measured {
            None => changed.push("mount"),
            Some(previous) => {
                if previous.composer_rows != now.composer_rows {
                    changed.push("composerRows");
                }
                if previous.cols != now.cols {
                    changed.push("width");
                }
                if previous.rows != now.rows {
                    changed.push("height");
                }
                if previous.layout_epoch != now.layout_epoch {
                    changed.push("layoutEpoch");
                }
            }
        }
        if !changed.is_empty() {
            render_debug::trace_event("layout", "rootMeasurementUpdate", || {
                fields(vec![
                    ("reason", Value::from(changed.join(","))),
                    ("composerRows", Value::from(composer_rows)),
                    ("cols", Value::from(viewport.cols)),
                    ("rows", Value::from(viewport.rows)),
                    ("layoutEpoch", Value::from(viewport.layout_epoch)),
                ])
            });
        }
        app.hooks.app_debug_tracing.measured = Some(now);
    }
}

/// Records the root's unmount with the fields its mount was recorded with.
pub fn ended(app: &mut App) {
    if let Some(mount_fields) = app.hooks.app_debug_tracing.mounted.take() {
        render_debug::trace_lifecycle_event("App", "unmount", || mount_fields);
    }
}

/// Records the layout a new terminal size gives, when `UBUME_LAYOUT_DEBUG` asks for it.
pub fn trace_viewport(env: &Env, viewport: &TerminalViewport) {
    if env.get("UBUME_LAYOUT_DEBUG") != Some("1") {
        return;
    }
    render_debug::trace_event("layout", "advanceViewport", || {
        fields(vec![
            ("cols", Value::from(viewport.cols)),
            ("rows", Value::from(viewport.rows)),
            ("contentWidth", Value::from(viewport.content_width)),
            ("isCramped", Value::from(viewport.is_cramped)),
            ("isResizing", Value::from(viewport.is_resizing)),
            ("mode", Value::from(viewport.mode.as_str())),
        ])
    });
}
