//! Opt-in prompt and run phase timings, counters and the session performance summary, on when
//! `UBUME_PERF=1`. A session holds marks (milliseconds of monotonic time), counters,
//! accumulated durations and metadata; finished sessions are appended to
//! `~/.ubume-perf.jsonl`.

use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;
use ubume_json::{Object, Value};
use ubume_text::js;

use super::record::{Timebase, append_debug_text, json_line, number};
use crate::host::Host;
use crate::path::Flavor;

/// One profiled prompt run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PerfSession {
    /// The run the session profiles.
    pub run_id: String,
    /// Monotonic milliseconds at which each phase was reached.
    pub marks: IndexMap<String, f64>,
    /// Event counts, such as `chunks` and `flushes`.
    pub counters: IndexMap<String, f64>,
    /// Durations added up across the run, in milliseconds.
    pub accumulations: IndexMap<String, f64>,
    /// Caller-supplied facts about the run; never sensitive values.
    pub metadata: Object,
}

/// A key a plain object assignment ignores.
fn assignable(key: &str) -> bool {
    key != "__proto__"
}

fn numbers(map: &IndexMap<String, f64>) -> Value {
    let mut object = Object::new();
    for (key, value) in map {
        object.insert(key.clone(), number(*value));
    }
    Value::Object(object)
}

impl PerfSession {
    /// A session with nothing recorded.
    pub fn new(run_id: &str) -> PerfSession {
        PerfSession {
            run_id: run_id.to_string(),
            ..PerfSession::default()
        }
    }

    /// The session as JSON: `{runId, marks, counters, accumulations, metadata}`.
    pub fn to_object(&self) -> Object {
        let mut object = Object::new();
        object.insert("runId".into(), Value::from(self.run_id.clone()));
        object.insert("marks".into(), numbers(&self.marks));
        object.insert("counters".into(), numbers(&self.counters));
        object.insert("accumulations".into(), numbers(&self.accumulations));
        object.insert("metadata".into(), Value::Object(self.metadata.clone()));
        object
    }
}

/// The profiler of one process: on or off for its whole life, with at most one session.
pub struct Profiler {
    enabled: bool,
    timebase: Arc<Timebase>,
    log_path: String,
    flavor: Flavor,
    session: Mutex<Option<PerfSession>>,
}

impl Profiler {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> Profiler {
        Profiler {
            enabled: host.env.get("UBUME_PERF") == Some("1"),
            timebase,
            log_path: host.join(&[&host.home, ".ubume-perf.jsonl"]),
            flavor: host.flavor(),
            session: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<PerfSession>> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether profiling is on.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Starts a session, replacing any other, when profiling is on.
    pub fn start_session(&self, run_id: &str) {
        if self.enabled {
            *self.lock() = Some(PerfSession::new(run_id));
        }
    }

    /// Records the current monotonic time under `label` in the active session, if any.
    pub fn mark(&self, label: &str) {
        let now = self.timebase.perf_now();
        if let Some(session) = self.lock().as_mut()
            && assignable(label)
        {
            session.marks.insert(label.to_string(), now);
        }
    }

    /// Adds `by` to a counter of the active session, if any.
    pub fn inc(&self, counter: &str, by: f64) {
        if let Some(session) = self.lock().as_mut()
            && assignable(counter)
        {
            *session.counters.entry(counter.to_string()).or_insert(0.0) += by;
        }
    }

    /// Adds `ms` to an accumulated duration of the active session, if any.
    pub fn accumulate(&self, key: &str, ms: f64) {
        if let Some(session) = self.lock().as_mut()
            && assignable(key)
        {
            *session.accumulations.entry(key.to_string()).or_insert(0.0) += ms;
        }
    }

    /// Attaches a fact to the active session, if any.
    pub fn set_meta(&self, key: &str, value: Value) {
        if let Some(session) = self.lock().as_mut()
            && assignable(key)
        {
            session.metadata.insert(key.to_string(), value);
        }
    }

    /// A copy of the active session, or `None` before a session starts.
    pub fn session(&self) -> Option<PerfSession> {
        self.lock().clone()
    }

    /// Appends `session` with the current time as `ts` to `~/.ubume-perf.jsonl`. Failures are
    /// ignored.
    pub fn persist_session(&self, session: &PerfSession) {
        let mut record = session.to_object();
        record.insert("ts".into(), number(self.timebase.now_ms()));
        append_debug_text(&self.log_path, &json_line(record), false, self.flavor);
    }
}

/// The stages of the report: from mark, to mark, label and note.
const STAGE_ROWS: [(&str, &str, &str, &str); 11] = [
    (
        "submit",
        "dispatch_start",
        "submit → dispatch_start",
        "pre-dispatch overhead",
    ),
    (
        "dispatch_start",
        "provider_run_start",
        "dispatch_start → provider_run_start",
        "orchestration setup",
    ),
    (
        "exec_resolve_start",
        "exec_resolve_end",
        "exec_resolve",
        "cached after first run",
    ),
    (
        "caps_probe_start",
        "caps_probe_end",
        "caps_probe",
        "cached after first run",
    ),
    (
        "provider_run_start",
        "spawn_done",
        "provider_run_start → spawn_done",
        "spawn overhead",
    ),
    (
        "spawn_done",
        "first_chunk",
        "spawn_done → first_chunk  (TTFT)",
        "← backend latency",
    ),
    (
        "first_chunk",
        "first_render",
        "first_chunk → first_render",
        "render dispatch",
    ),
    (
        "first_chunk",
        "last_chunk",
        "streaming duration",
        "total stream time",
    ),
    (
        "last_chunk",
        "response_cb_start",
        "last_chunk → response_cb",
        "",
    ),
    (
        "snapshot_start",
        "snapshot_end",
        "workspace_snapshot  (blocking)",
        "← post-run overhead",
    ),
    (
        "finalize_start",
        "finalize_done",
        "finalize_start → finalize_done",
        "",
    ),
];

fn pad_end(text: &str, width: usize) -> String {
    let length = js::utf16_len(text);
    format!("{text}{}", " ".repeat(width.saturating_sub(length)))
}

fn pad_start(text: &str, width: usize) -> String {
    let length = js::utf16_len(text);
    format!("{}{text}", " ".repeat(width.saturating_sub(length)))
}

/// `String(value)` for a JSON value.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(n) => js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn count(map: &IndexMap<String, f64>, key: &str) -> String {
    js::number_to_string(map.get(key).copied().unwrap_or(0.0))
}

/// The session performance report: each stage's duration in rounded milliseconds (`?` where a
/// mark is missing), the counters, the metadata and the slowest stage.
pub fn build_summary(session: &PerfSession) -> String {
    let mut lines = vec![
        "┌── UBUME PERF REPORT ─────────────────────────────────────────".to_string(),
        "│ Stage                                         ms".to_string(),
    ];
    let mut durations: Vec<(&str, f64)> = Vec::new();
    for (from, to, label, note) in STAGE_ROWS {
        let ms = match (session.marks.get(from), session.marks.get(to)) {
            (Some(a), Some(b)) => Some(js::round(b - a)),
            _ => None,
        };
        let ms_text = ms.map_or_else(
            || "   ?".to_string(),
            |ms| pad_start(&js::number_to_string(ms), 4),
        );
        let note_text = if note.is_empty() {
            String::new()
        } else {
            format!("  {note}")
        };
        lines.push(format!("│  {} {ms_text}ms{note_text}", pad_end(label, 44)));
        if let Some(ms) = ms {
            durations.push((label, ms));
        }
    }
    let counters = &session.counters;
    lines.push("│".to_string());
    lines.push(format!(
        "│  Counters   chunks={}  flushes={}  progress_updates={}",
        count(counters, "chunks"),
        count(counters, "flushes"),
        count(counters, "progress_updates")
    ));
    let sanitize = session
        .accumulations
        .get("sanitize_ms")
        .copied()
        .unwrap_or(0.0);
    lines.push(format!(
        "│  Sanitise   accumulated {}ms across {} chunks",
        js::number_to_string(js::round(sanitize)),
        count(counters, "chunks")
    ));
    let mut metadata = session.metadata.clone();
    ubume_json::js_key_order(&mut metadata);
    if !metadata.is_empty() {
        lines.push("│".to_string());
        for (key, value) in &metadata {
            lines.push(format!("│  {key}: {}", js_string(value)));
        }
    }
    if let Some(first) = durations.first() {
        let top = durations
            .iter()
            .skip(1)
            .fold(*first, |top, item| if item.1 > top.1 { *item } else { top });
        lines.push("│".to_string());
        lines.push(format!(
            "│  ► BOTTLENECK: {} = {}ms",
            top.0,
            js::number_to_string(top.1)
        ));
    }
    lines.push("└───────────────────────────────────────────────────────────────".to_string());
    lines.join("\n")
}

// ─── Process-wide calls, on the installed diagnostics ────────────────────────

fn installed_profiler() -> Option<std::sync::Arc<super::Diagnostics>> {
    super::installed_for(super::Channel::Profile)
}

/// [`Profiler::start_session`] when profiling is on.
pub fn start_session(run_id: &str) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.start_session(run_id);
    }
}

/// [`Profiler::mark`] when profiling is on.
pub fn mark(label: &str) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.mark(label);
    }
}

/// [`Profiler::inc`] when profiling is on.
pub fn inc(counter: &str, by: f64) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.inc(counter, by);
    }
}

/// [`Profiler::accumulate`] when profiling is on.
pub fn accumulate(key: &str, ms: f64) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.accumulate(key, ms);
    }
}

/// [`Profiler::set_meta`] when profiling is on; `value` is built only then.
pub fn set_meta(key: &str, value: impl FnOnce() -> Value) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.set_meta(key, value());
    }
}

/// The active session, if profiling is on and one has started.
pub fn session() -> Option<PerfSession> {
    installed_profiler().and_then(|diagnostics| diagnostics.profiler.session())
}

/// [`Profiler::persist_session`] when profiling is on.
pub fn persist_session(session: &PerfSession) {
    if let Some(diagnostics) = installed_profiler() {
        diagnostics.profiler.persist_session(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_follow_javascript() {
        use ubume_json::json;
        assert_eq!(
            js_string(&json!([1, null, [2, [3]], {"a": 1}, true])),
            "1,,2,3,[object Object],true"
        );
        assert_eq!(js_string(&json!(null)), "null");
        assert_eq!(js_string(&json!(1e21)), "1e+21");
    }

    #[test]
    fn the_first_of_equal_stages_is_the_bottleneck() {
        let mut session = PerfSession::new("1");
        for (label, value) in [
            ("submit", 0.0),
            ("dispatch_start", 5.0),
            ("provider_run_start", 10.0),
        ] {
            session.marks.insert(label.into(), value);
        }
        assert!(build_summary(&session).contains("► BOTTLENECK: submit → dispatch_start = 5ms"));
    }
}
