//! Opt-in render counts, lifecycle traces and frame diagnostics.
//!
//! Render diagnostics are on with any of `UBUME_RENDER_DEBUG`, `UBUME_DEBUG_RENDER`,
//! `UBUME_DEBUG_MODEL_STATE`, `UBUME_TERMINAL_TRACE` or `UBUME_DEBUG_RENDER_TRACE` set to `1`.
//! `UBUME_DEBUG_LIFECYCLE=1` adds UI-state transitions, `UBUME_DEBUG_FLICKER=1` (or the render
//! trace flag) flicker events, and `UBUME_DEBUG_PLAIN_ACTIONS=1` switches the action rows to
//! their plain debugging form. Records go to `UBUME_RENDER_DEBUG_FILE`, else
//! `<data>/debug/render-status.log`, one JSON line each:
//! `{ts, pid, sessionId, kind, ...fields}` with `ts` in epoch milliseconds.

use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;
use ubume_json::{Object, Value};
use ubume_text::js;

use super::record::{Timebase, append_debug_text, json_line, number, spread};
use super::{Channel, Diagnostics, installed, installed_for, refresh_channels};
use crate::env::Env;
use crate::host::Host;
use crate::path::Flavor;
use crate::workspace::app_data::resolve_ubume_debug_log_path;

/// Which render diagnostics are on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderFlags {
    /// Render, frame, terminal and counted event records.
    pub enabled: bool,
    /// The compact render trace: render records and flicker events.
    pub render_trace: bool,
    /// UI-state lifecycle transitions.
    pub lifecycle: bool,
    /// Flicker events.
    pub flicker: bool,
    /// Plain action rows instead of the styled ones.
    pub plain_actions: bool,
}

impl RenderFlags {
    /// The flags `env` sets.
    pub fn from_env(env: &Env) -> RenderFlags {
        let on = |name: &str| env.get(name) == Some("1");
        let render_trace = on("UBUME_DEBUG_RENDER_TRACE");
        RenderFlags {
            enabled: on("UBUME_RENDER_DEBUG")
                || on("UBUME_DEBUG_MODEL_STATE")
                || on("UBUME_DEBUG_RENDER")
                || on("UBUME_TERMINAL_TRACE")
                || render_trace,
            render_trace,
            lifecycle: on("UBUME_DEBUG_LIFECYCLE"),
            flicker: on("UBUME_DEBUG_FLICKER"),
            plain_actions: on("UBUME_DEBUG_PLAIN_ACTIONS"),
        }
    }

    /// Whether any record can be written.
    pub fn any(&self) -> bool {
        self.enabled || self.render_trace || self.lifecycle || self.flicker
    }
}

struct RenderState {
    /// The host whose environment is read on first use.
    host: Host,
    configured: bool,
    flags: RenderFlags,
    log_path: String,
    session_id: String,
    counters: IndexMap<String, u64>,
}

/// Render diagnostics for one process: flags, destination, session id and counters.
pub struct RenderDebug {
    timebase: Arc<Timebase>,
    state: Mutex<RenderState>,
}

impl RenderDebug {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> RenderDebug {
        RenderDebug {
            timebase,
            state: Mutex::new(RenderState {
                host: host.clone(),
                configured: false,
                flags: RenderFlags::default(),
                log_path: String::new(),
                session_id: String::new(),
                counters: IndexMap::new(),
            }),
        }
    }

    /// The state, read from the host's environment the first time anything asks.
    fn state(&self) -> MutexGuard<'_, RenderState> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.configured {
            let host = state.host.clone();
            self.configure_from(&mut state, &host);
        }
        state
    }

    fn configure_from(&self, state: &mut RenderState, host: &Host) {
        state.flags = RenderFlags::from_env(&host.env);
        state.log_path = host
            .env
            .get_trimmed("UBUME_RENDER_DEBUG_FILE")
            .map_or_else(|| resolve_ubume_debug_log_path(host), str::to_string);
        state.session_id = format!(
            "{}-{}",
            js::number_to_string(self.timebase.now_ms()),
            self.timebase.pid()
        );
        state.host = host.clone();
        state.configured = true;
    }

    /// Reads the flags and destination from `host`, starts a new session id, clears the
    /// counters, and writes a session-start record when render diagnostics are on.
    pub fn configure(&self, host: &Host) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.configure_from(&mut state, host);
        state.counters.clear();
        if state.flags.enabled {
            let mut fields = Object::new();
            fields.insert("event".into(), Value::from("start"));
            self.write_record(&state, "session", fields);
        }
    }

    /// The flags in effect.
    pub fn flags(&self) -> RenderFlags {
        self.state().flags
    }

    /// Whether render diagnostics are on.
    pub fn is_render_debug_enabled(&self) -> bool {
        self.state().flags.enabled
    }

    /// Whether action rows should take their plain debugging form.
    pub fn is_plain_actions_debug_enabled(&self) -> bool {
        self.state().flags.plain_actions
    }

    /// The file render records go to.
    pub fn render_debug_log_path(&self) -> String {
        self.state().log_path.clone()
    }

    fn next_counter(state: &mut RenderState, name: String) -> u64 {
        let count = state.counters.entry(name).or_insert(0);
        *count += 1;
        *count
    }

    fn write_record(&self, state: &RenderState, kind: &str, fields: Object) {
        let mut record = Object::new();
        record.insert("ts".into(), number(self.timebase.now_ms()));
        record.insert("pid".into(), Value::from(self.timebase.pid()));
        record.insert("sessionId".into(), Value::from(state.session_id.clone()));
        record.insert("kind".into(), Value::from(kind));
        spread(&mut record, sanitize_fields(fields));
        let flavor = state.host.flavor();
        write_line(&state.log_path, &json_line(record), flavor);
    }

    /// Records a counted component lifecycle event (`mount`, `unmount`, `blankFrame`, …).
    pub fn trace_lifecycle_event(&self, component: &str, event: &str, fields: Object) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("lifecycle.{component}.{event}"));
        let mut record = Object::new();
        record.insert("component".into(), Value::from(component));
        record.insert("event".into(), Value::from(event));
        record.insert("count".into(), Value::from(count));
        spread(&mut record, fields);
        self.write_record(&state, "lifecycle", record);
    }

    /// Records a frame that rendered blank, without changing what is shown.
    pub fn trace_blank_frame(&self, component: &str, fields: Object) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("blankFrame.{component}"));
        let mut record = Object::new();
        record.insert("component".into(), Value::from(component));
        record.insert("event".into(), Value::from("blankFrame"));
        record.insert("count".into(), Value::from(count));
        spread(&mut record, fields);
        self.write_record(&state, "blankFrame", record);
    }

    /// Records layout dimensions, listing those that are not positive and finite under
    /// `invalidValues`. A `None` value is an unknown dimension: it is neither listed nor
    /// written. Nothing is repaired.
    pub fn trace_layout_validity(&self, component: &str, fields: &[(&str, Option<f64>)]) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        // The fields as an object: a later duplicate replaces an earlier one in its place.
        let mut values: IndexMap<String, Option<f64>> = IndexMap::new();
        for (key, value) in fields {
            values.insert((*key).to_string(), *value);
        }
        let mut ordered = Object::new();
        for key in values.keys() {
            ordered.insert(key.clone(), Value::Null);
        }
        ubume_json::js_key_order(&mut ordered);
        let invalid: Vec<Value> = ordered
            .keys()
            .filter_map(|key| {
                let value = values.get(key).copied().flatten()?;
                (!value.is_finite() || value <= 0.0).then(|| {
                    let mut entry = Object::new();
                    entry.insert("key".into(), Value::from(key.clone()));
                    entry.insert("value".into(), number(value));
                    Value::Object(entry)
                })
            })
            .collect();
        let count = Self::next_counter(&mut state, format!("layoutValidity.{component}"));
        let mut record = Object::new();
        record.insert(
            "event".into(),
            Value::from(if invalid.is_empty() {
                "validLayout"
            } else {
                "invalidLayout"
            }),
        );
        record.insert("component".into(), Value::from(component));
        record.insert("count".into(), Value::from(count));
        record.insert("invalidValues".into(), Value::Array(invalid));
        for (key, value) in values {
            match value {
                Some(value) => {
                    record.insert(key, number(value));
                }
                // An undefined value replaces the field, and JSON leaves it out.
                None => {
                    record.shift_remove(&key);
                }
            }
        }
        self.write_record(&state, "layout", record);
    }

    /// Records a state transition when render or lifecycle diagnostics are on.
    pub fn trace_state_transition(&self, fields: Object) {
        let state = self.state();
        if !state.flags.enabled && !state.flags.lifecycle {
            return;
        }
        let mut record = Object::new();
        record.insert("event".into(), Value::from("transition"));
        spread(&mut record, fields);
        self.write_record(&state, "state", record);
    }

    /// Records a counted component render and its reason (`unknown` when `None`).
    pub fn trace_render(&self, component: &str, reason: Option<&str>, fields: Object) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("render.{component}"));
        let mut record = Object::new();
        record.insert("component".into(), Value::from(component));
        record.insert("count".into(), Value::from(count));
        record.insert("reason".into(), Value::from(reason.unwrap_or("unknown")));
        spread(&mut record, fields);
        self.write_record(&state, "render", record);
    }

    /// Writes a counted `event` with `kind` set to `channel`.
    pub fn trace_event(&self, channel: &str, event: &str, fields: Object) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("{channel}.{event}"));
        let mut record = Object::new();
        record.insert("event".into(), Value::from(event));
        record.insert("count".into(), Value::from(count));
        spread(&mut record, fields);
        self.write_record(&state, channel, record);
    }

    /// [`RenderDebug::trace_event`], building the fields only when render diagnostics are on.
    pub fn trace_event_lazy(&self, channel: &str, event: &str, fields: impl FnOnce() -> Object) {
        if !self.state().flags.enabled {
            return;
        }
        self.trace_event(channel, event, fields());
    }

    /// Records a render-scheduler flush.
    pub fn trace_scheduler_flush(&self, fields: Object) {
        self.trace_event("scheduler", "flush", fields);
    }

    /// Records a status animation tick, as a render event and a flicker event.
    pub fn trace_status_tick(&self, fields: Object) {
        self.trace_event("status", "tick", fields.clone());
        self.trace_flicker_event("statusTick", fields);
    }

    /// Records a timeline update.
    pub fn trace_timeline_update(&self, fields: Object) {
        self.trace_event("timeline", "update", fields);
    }

    /// Records one UI-state transition when `UBUME_DEBUG_LIFECYCLE=1`.
    pub fn trace_lifecycle_transition(&self, fields: Object) {
        let state = self.state();
        if !state.flags.lifecycle {
            return;
        }
        self.write_record(&state, "lifecycle", fields);
    }

    /// Writes a counted flicker event when render, flicker or render-trace diagnostics are on.
    pub fn trace_flicker_event(&self, event: &str, fields: Object) {
        let mut state = self.state();
        if !state.flags.enabled && !state.flags.flicker && !state.flags.render_trace {
            return;
        }
        let count = Self::next_counter(&mut state, format!("flicker.{event}"));
        let mut record = Object::new();
        record.insert("event".into(), Value::from(event));
        record.insert("count".into(), Value::from(count));
        spread(&mut record, fields);
        self.write_record(&state, "flicker", record);
    }

    /// Records what a direct terminal write contained (clears, resets, mode switches) and its
    /// size, never its text. `stream` is `stdout` or `stderr`. The write itself is not done.
    pub fn trace_terminal_write(&self, stream: &str, source: &str, chunk: &str) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("{stream}.directWrite"));
        let mut record = Object::new();
        record.insert("event".into(), Value::from("directWrite"));
        record.insert("count".into(), Value::from(count));
        record.insert("source".into(), Value::from(source));
        record.insert("bytes".into(), Value::from(chunk.len()));
        for (name, found) in classify_terminal_write(chunk) {
            record.insert(name.into(), Value::from(found));
        }
        self.write_record(&state, stream, record);
    }

    /// [`RenderDebug::trace_terminal_write`] for raw bytes, read as UTF-8 with invalid
    /// sequences replaced.
    pub fn trace_terminal_write_bytes(&self, stream: &str, source: &str, chunk: &[u8]) {
        if !self.state().flags.enabled {
            return;
        }
        self.trace_terminal_write(stream, source, &String::from_utf8_lossy(chunk));
    }

    /// [`RenderDebug::trace_terminal_write`] when only the size of the write is known: every
    /// effect is recorded as absent.
    pub fn trace_terminal_write_size(&self, stream: &str, source: &str, bytes: u64) {
        let mut state = self.state();
        if !state.flags.enabled {
            return;
        }
        let count = Self::next_counter(&mut state, format!("{stream}.directWrite"));
        let mut record = Object::new();
        record.insert("event".into(), Value::from("directWrite"));
        record.insert("count".into(), Value::from(count));
        record.insert("source".into(), Value::from(source));
        record.insert("bytes".into(), Value::from(bytes));
        for (name, _) in classify_terminal_write("") {
            record.insert(name.into(), Value::from(false));
        }
        self.write_record(&state, stream, record);
    }

    /// Records an explicit screen clear.
    pub fn trace_terminal_clear(&self, source: &str, fields: Object) {
        let mut record = Object::new();
        record.insert("source".into(), Value::from(source));
        spread(&mut record, fields);
        self.trace_event("terminal", "clearScreen", record);
    }

    /// The render count of every component since the last configuration, by component name.
    pub fn dump_render_counts(&self) -> Object {
        // Reading the counts does not read the flags.
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut counts = Object::new();
        for (key, value) in &state.counters {
            if let Some(component) = key.strip_prefix("render.") {
                counts.insert(component.to_string(), Value::from(*value));
            }
        }
        ubume_json::js_key_order(&mut counts);
        counts
    }

    /// Counts one render of a component and, when render diagnostics are on, records it with
    /// the watched values that changed since its previous render and a summary of them.
    pub fn observe_render(&self, watch: &mut RenderWatch, component: &str, watched: &Object) {
        let (count, reason) = watch.advance(watched);
        let state = self.state();
        if state.flags.enabled {
            let mut record = Object::new();
            record.insert("component".into(), Value::from(component));
            record.insert("count".into(), Value::from(count));
            record.insert("reason".into(), Value::from(reason));
            record.insert("watched".into(), Value::Object(summarize_watched(watched)));
            self.write_record(&state, "render", record);
        }
    }

    /// Counts one evaluation of a flicker probe and, when flicker or render-trace diagnostics
    /// are on, records which watched values changed.
    pub fn observe_flicker(&self, watch: &mut RenderWatch, event: &str, watched: &Object) {
        let (count, reason) = watch.advance(watched);
        let state = self.state();
        if state.flags.flicker || state.flags.render_trace {
            let mut record = Object::new();
            record.insert("event".into(), Value::from(event));
            record.insert("count".into(), Value::from(count));
            record.insert("reason".into(), Value::from(reason));
            record.insert("watched".into(), Value::Object(summarize_watched(watched)));
            self.write_record(&state, "flicker", record);
        }
    }
}

fn write_line(path: &str, line: &str, flavor: Flavor) {
    append_debug_text(path, line, true, flavor);
}

/// The terminal effects a write is checked for, in record order.
pub fn classify_terminal_write(text: &str) -> [(&'static str, bool); 8] {
    let has = |needle: &str| text.contains(needle);
    [
        ("containsViewportClear", has("\x1b[2J")),
        ("containsScrollbackClear", has("\x1b[3J")),
        ("containsCursorHome", has("\x1b[H")),
        ("containsTerminalReset", has("\x1bc")),
        ("containsAlternateScreen", has("\x1b[?1049h")),
        ("containsTitleSequence", has("\x1b]0;") || has("\x1b]2;")),
        (
            "containsBracketedPaste",
            has("\x1b[?2004h") || has("\x1b[?2004l"),
        ),
        (
            "containsMouseMode",
            ["1000", "1002", "1003", "1006", "1015"]
                .iter()
                .any(|mode| has(&format!("\x1b[?{mode}h")) || has(&format!("\x1b[?{mode}l"))),
        ),
    ]
}

/// Fields as a render record holds them: a `__proto__` key, which a plain assignment cannot
/// create, is left out at every depth.
fn sanitize_fields(fields: Object) -> Object {
    fields
        .into_iter()
        .filter(|(key, _)| key != "__proto__")
        .map(|(key, value)| (key, sanitize_value(value)))
        .collect()
}

fn sanitize_value(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize_value).collect()),
        Value::Object(map) => Value::Object(sanitize_fields(map)),
        other => other,
    }
}

/// The render count and previous watched values of one component instance, kept by the
/// caller between renders.
#[derive(Debug, Clone, Default)]
pub struct RenderWatch {
    render_count: u64,
    previous: Option<Object>,
}

impl RenderWatch {
    /// A component that has not rendered yet.
    pub fn new() -> RenderWatch {
        RenderWatch::default()
    }

    /// How many renders have been counted.
    pub fn render_count(&self) -> u64 {
        self.render_count
    }

    /// Counts a render with `watched` and returns the new count and the reason: `mount` on
    /// the first render, else the changed keys joined by commas, else `parent`.
    pub fn advance(&mut self, watched: &Object) -> (u64, String) {
        self.render_count += 1;
        let reason = diff_keys(self.previous.as_ref(), watched);
        self.previous = Some(watched.clone());
        (self.render_count, reason)
    }
}

fn js_keys(object: &Object) -> Vec<String> {
    let mut ordered = object.clone();
    ubume_json::js_key_order(&mut ordered);
    ordered.keys().cloned().collect()
}

/// `Object.is` between two values, comparing arrays and objects by content.
fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(a), Some(b)) => a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()),
            _ => a == b,
        },
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_value(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            js_keys(a) == js_keys(b)
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| same_value(value, other)))
        }
        _ => left == right,
    }
}

fn diff_keys(previous: Option<&Object>, next: &Object) -> String {
    let Some(previous) = previous else {
        return "mount".to_string();
    };
    let mut keys = js_keys(previous);
    for key in js_keys(next) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let changed: Vec<String> = keys
        .into_iter()
        .filter(|key| match (previous.get(key), next.get(key)) {
            (Some(a), Some(b)) => !same_value(a, b),
            (None, None) => false,
            _ => true,
        })
        .collect();
    if changed.is_empty() {
        "parent".to_string()
    } else {
        changed.join(",")
    }
}

fn summarize_watched_value(value: &Value) -> Value {
    match value {
        Value::String(text) if js::utf16_len(text) > 160 => {
            Value::from(format!("{}...", js::slice(text, 0, 157)))
        }
        Value::Array(items) => {
            let mut summary = Object::new();
            summary.insert("type".into(), Value::from("array"));
            summary.insert("length".into(), Value::from(items.len()));
            Value::Object(summary)
        }
        Value::Object(record) => {
            let mut summary = Object::new();
            if record.contains_key("$$typeof") {
                summary.insert("type".into(), Value::from("reactElement"));
                let name = match record.get("type") {
                    Some(Value::String(name)) => name.clone(),
                    _ => "unknown".to_string(),
                };
                summary.insert("name".into(), Value::from(name));
            } else if let Some(Value::String(kind)) = record.get("kind") {
                summary.insert("type".into(), Value::from("object"));
                summary.insert("kind".into(), Value::from(kind.clone()));
            } else if let Some(Value::String(key)) = record.get("key") {
                summary.insert("type".into(), Value::from("object"));
                summary.insert("key".into(), Value::from(key.clone()));
            } else {
                summary.insert("type".into(), Value::from("object"));
                let keys = js_keys(record).into_iter().take(8).map(Value::from);
                summary.insert("keys".into(), Value::Array(keys.collect()));
            }
            Value::Object(summary)
        }
        other => other.clone(),
    }
}

/// A short, content-free description of watched values: long strings are cut to 160
/// characters, arrays become their length and objects their kind, key or first keys.
pub fn summarize_watched(watched: &Object) -> Object {
    let mut summary = Object::new();
    for key in js_keys(watched) {
        if key == "__proto__" {
            continue;
        }
        if let Some(value) = watched.get(&key) {
            summary.insert(key, summarize_watched_value(value));
        }
    }
    summary
}

/// The fields a component's mount and unmount records carry, fixed when it mounts.
#[derive(Debug, Clone)]
pub struct LifecycleDebug {
    component: String,
    fields: Object,
}

impl LifecycleDebug {
    /// Records the mount of `component` and keeps `fields` for its unmount record.
    pub fn mount(render: &RenderDebug, component: &str, fields: Object) -> LifecycleDebug {
        render.trace_lifecycle_event(component, "mount", fields.clone());
        LifecycleDebug {
            component: component.to_string(),
            fields,
        }
    }

    /// Records the unmount, with the fields given at mount.
    pub fn unmount(self, render: &RenderDebug) {
        render.trace_lifecycle_event(&self.component, "unmount", self.fields);
    }
}

// ─── Process-wide calls, on the installed diagnostics ────────────────────────

fn installed_render() -> Option<Arc<Diagnostics>> {
    installed_for(Channel::Render)
}

/// [`RenderDebug::configure`] on the installed diagnostics, then turns the render channel on
/// or off to match.
pub fn configure(host: &Host) {
    if let Some(diagnostics) = installed() {
        diagnostics.render.configure(host);
        refresh_channels();
    }
}

/// Whether render diagnostics are on.
pub fn is_render_debug_enabled() -> bool {
    installed_render().is_some_and(|diagnostics| diagnostics.render.is_render_debug_enabled())
}

/// Whether action rows should take their plain debugging form.
pub fn is_plain_actions_debug_enabled() -> bool {
    installed().is_some_and(|diagnostics| diagnostics.render.is_plain_actions_debug_enabled())
}

/// The file render records go to, when diagnostics are installed.
pub fn render_debug_log_path() -> Option<String> {
    installed().map(|diagnostics| diagnostics.render.render_debug_log_path())
}

/// [`RenderDebug::trace_lifecycle_event`]; `fields` is built only when the channel is on.
pub fn trace_lifecycle_event(component: &str, event: &str, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics
            .render
            .trace_lifecycle_event(component, event, fields());
    }
}

/// [`RenderDebug::trace_blank_frame`]; `fields` is built only when the channel is on.
pub fn trace_blank_frame(component: &str, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_blank_frame(component, fields());
    }
}

/// [`RenderDebug::trace_layout_validity`].
pub fn trace_layout_validity(component: &str, fields: &[(&str, Option<f64>)]) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_layout_validity(component, fields);
    }
}

/// [`RenderDebug::trace_state_transition`]; `fields` is built only when the channel is on.
pub fn trace_state_transition(fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_state_transition(fields());
    }
}

/// [`RenderDebug::trace_render`]; `fields` is built only when the channel is on.
pub fn trace_render(component: &str, reason: Option<&str>, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_render(component, reason, fields());
    }
}

/// [`RenderDebug::trace_event`]; `fields` is built only when render diagnostics are on.
pub fn trace_event(channel: &str, event: &str, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_event_lazy(channel, event, fields);
    }
}

/// [`RenderDebug::trace_scheduler_flush`]; `fields` is built only when the channel is on.
pub fn trace_scheduler_flush(fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_scheduler_flush(fields());
    }
}

/// [`RenderDebug::trace_status_tick`]; `fields` is built only when the channel is on.
pub fn trace_status_tick(fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_status_tick(fields());
    }
}

/// [`RenderDebug::trace_timeline_update`]; `fields` is built only when the channel is on.
pub fn trace_timeline_update(fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_timeline_update(fields());
    }
}

/// [`RenderDebug::trace_lifecycle_transition`]; `fields` is built only when the channel is on.
pub fn trace_lifecycle_transition(fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_lifecycle_transition(fields());
    }
}

/// [`RenderDebug::trace_flicker_event`]; `fields` is built only when the channel is on.
pub fn trace_flicker_event(event: &str, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_flicker_event(event, fields());
    }
}

/// [`RenderDebug::trace_terminal_write`].
pub fn trace_terminal_write(stream: &str, source: &str, chunk: &str) {
    if let Some(diagnostics) = installed_render() {
        diagnostics
            .render
            .trace_terminal_write(stream, source, chunk);
    }
}

/// [`RenderDebug::trace_terminal_clear`]; `fields` is built only when the channel is on.
pub fn trace_terminal_clear(source: &str, fields: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.trace_terminal_clear(source, fields());
    }
}

/// [`RenderDebug::dump_render_counts`]; empty when nothing is installed.
pub fn dump_render_counts() -> Object {
    installed().map_or_else(Object::new, |diagnostics| {
        diagnostics.render.dump_render_counts()
    })
}

/// [`RenderDebug::observe_render`]. Renders are counted only while the render channel is on,
/// and `watched` is built only then.
pub fn observe_render(watch: &mut RenderWatch, component: &str, watched: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics
            .render
            .observe_render(watch, component, &watched());
    }
}

/// [`RenderDebug::observe_flicker`]. Evaluations are counted only while the render channel is
/// on, and `watched` is built only then.
pub fn observe_flicker(watch: &mut RenderWatch, event: &str, watched: impl FnOnce() -> Object) {
    if let Some(diagnostics) = installed_render() {
        diagnostics.render.observe_flicker(watch, event, &watched());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    fn object(value: Value) -> Object {
        match value {
            Value::Object(map) => map,
            _ => Object::new(),
        }
    }

    #[test]
    fn the_reason_names_changed_keys_or_the_parent() {
        let mut watch = RenderWatch::new();
        assert_eq!(watch.advance(&object(json!({"a": 1}))).1, "mount");
        assert_eq!(watch.advance(&object(json!({"a": 1}))).1, "parent");
        assert_eq!(
            watch.advance(&object(json!({"b": [1], "a": 2, "3": 0}))),
            (3, "a,3,b".to_string())
        );
        assert_eq!(
            watch
                .advance(&object(json!({"b": [1], "a": 2.0, "3": 0})))
                .1,
            "parent"
        );
        assert_eq!(watch.advance(&object(json!({}))).1, "3,b,a");
    }

    #[test]
    fn negative_zero_differs_from_zero() {
        let zero = json!(0.0);
        let negative = Value::from(-0.0_f64);
        assert!(!same_value(&zero, &negative));
        assert!(same_value(&json!(1), &json!(1.0)));
    }

    #[test]
    fn watched_values_are_summarized_without_content() {
        let long = "é".repeat(170);
        let watched = object(json!({
            "text": long,
            "list": [1, 2],
            "element": {"$$typeof": "x", "type": 3},
            "event": {"kind": "assistant", "key": "k"},
            "row": {"key": "row-1"},
            "other": {"b": 1, "a": 2, "9": 3},
            "__proto__": 1,
        }));
        let summary = Value::Object(summarize_watched(&watched));
        assert_eq!(
            summary,
            json!({
                "text": format!("{}...", "é".repeat(157)),
                "list": {"type": "array", "length": 2},
                "element": {"type": "reactElement", "name": "unknown"},
                "event": {"type": "object", "kind": "assistant"},
                "row": {"type": "object", "key": "row-1"},
                "other": {"type": "object", "keys": ["9", "b", "a"]},
            })
        );
    }

    #[test]
    fn a_long_string_cut_inside_an_emoji_drops_the_half() {
        // JavaScript keeps the lone high surrogate; a Rust string cannot hold one.
        let text = format!("{}😀tail", "a".repeat(156)) + &"b".repeat(10);
        let summary = summarize_watched_value(&Value::from(text));
        assert_eq!(summary, Value::from(format!("{}...", "a".repeat(156))));
    }

    #[test]
    fn terminal_writes_are_classified() {
        let all = classify_terminal_write(
            "\x1b[2J\x1b[3J\x1b[H\x1bc\x1b[?1049h\x1b]0;UBUME\x07\x1b[?2004h\x1b[?1000h",
        );
        assert!(all.iter().all(|(_, found)| *found));
        let none = classify_terminal_write("\x1b[?1049l\x1b[?1015 \x1b]1;x");
        assert!(none.iter().all(|(_, found)| !*found));
    }
}
