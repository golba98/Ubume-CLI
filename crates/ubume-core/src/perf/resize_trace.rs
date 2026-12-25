//! Opt-in resize profiling, on when `UBUME_RESIZE_TRACE` names a file. Records no content and
//! does no work when off.
//!
//! Each line is `{pid, generation, monoNs, stage, ...fields}`; a `notification` stage starts a
//! new generation. Once tracing has started, [`ResizeTrace::poll`] adds a `sample` record every
//! 10 ms with how late the app's loop was (`delayMs`), the process's CPU time and resident
//! memory, and appends held lines every 100 ms. At most 20,000 lines are held; the oldest go
//! first.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ubume_json::{Object, Value};

use super::record::{Timebase, append_trace_text, json_line, number, spread};
use super::sys;
use super::{Channel, installed, installed_for};
use crate::host::Host;

/// How often a `sample` record is taken, in milliseconds.
pub const RESIZE_SAMPLE_INTERVAL_MS: f64 = 10.0;
/// How often held lines are written.
pub const RESIZE_FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// The most lines held between writes.
pub const RESIZE_PENDING_LIMIT: usize = 20_000;

#[derive(Default)]
struct ResizeState {
    generation: u64,
    pending: Vec<String>,
    installed: bool,
    /// When the next sample is due, in [`Timebase::perf_now`] milliseconds.
    expected: f64,
    flush_due: Option<Instant>,
}

/// The resize profile of one process.
pub struct ResizeTrace {
    timebase: Arc<Timebase>,
    file: Option<String>,
    state: Mutex<ResizeState>,
}

impl ResizeTrace {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> ResizeTrace {
        ResizeTrace {
            timebase,
            file: host
                .env
                .get_trimmed("UBUME_RESIZE_TRACE")
                .map(str::to_string),
            state: Mutex::new(ResizeState::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ResizeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether resize profiling is on.
    pub fn enabled(&self) -> bool {
        self.file.is_some()
    }

    /// The number of `notification` stages recorded so far.
    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Records `stage` with `fields`. The first call starts sampling and periodic writes.
    pub fn trace(&self, stage: &str, fields: Option<Object>) {
        if self.file.is_none() {
            return;
        }
        let mut state = self.lock();
        if !state.installed {
            state.installed = true;
            state.expected = self.timebase.perf_now() + RESIZE_SAMPLE_INTERVAL_MS;
            state.flush_due = Some(self.timebase.instant() + RESIZE_FLUSH_INTERVAL);
        }
        self.push(&mut state, stage, fields.unwrap_or_default());
    }

    fn push(&self, state: &mut ResizeState, stage: &str, fields: Object) {
        if stage == "notification" {
            state.generation += 1;
        }
        let mut record = Object::new();
        record.insert("pid".into(), Value::from(self.timebase.pid()));
        record.insert("generation".into(), Value::from(state.generation));
        record.insert("monoNs".into(), Value::from(self.timebase.mono_ns()));
        record.insert("stage".into(), Value::from(stage));
        spread(&mut record, fields);
        state.pending.push(json_line(record));
        if state.pending.len() > RESIZE_PENDING_LIMIT {
            let excess = state.pending.len() - RESIZE_PENDING_LIMIT;
            state.pending.drain(..excess);
        }
    }

    /// Appends every held line. Failures are ignored and the lines dropped.
    pub fn flush(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let lines = std::mem::take(&mut self.lock().pending);
        if lines.is_empty() {
            return;
        }
        append_trace_text(file, &lines.concat());
    }

    /// Times `compute`, the layout pass, and records it as a `yogaLayout` stage with its
    /// `durationMs`, even when it panics. Runs it untouched when profiling is off.
    pub fn time_layout<R>(&self, compute: impl FnOnce() -> R) -> R {
        if self.file.is_none() {
            return compute();
        }
        struct Finish<'a> {
            trace: &'a ResizeTrace,
            start: f64,
        }
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                let mut fields = Object::new();
                fields.insert(
                    "durationMs".into(),
                    number(self.trace.timebase.perf_now() - self.start),
                );
                self.trace.trace("yogaLayout", Some(fields));
            }
        }
        let _finish = Finish {
            trace: self,
            start: self.timebase.perf_now(),
        };
        compute()
    }

    /// When [`ResizeTrace::poll`] next has work: the next sample or write.
    pub fn next_deadline(&self) -> Option<Instant> {
        let state = self.lock();
        if !state.installed {
            return None;
        }
        let behind = state.expected - self.timebase.perf_now();
        let sample =
            self.timebase.instant() + Duration::from_secs_f64((behind.max(0.0) / 1000.0).min(1.0));
        Some(state.flush_due.map_or(sample, |flush| flush.min(sample)))
    }

    /// Takes a `sample` when one is due, measuring how late this call is, and writes held
    /// lines when a write is due. Call it from the app's loop: its lateness is the loop's.
    pub fn poll(&self) {
        let flush = {
            let mut state = self.lock();
            if !state.installed {
                return;
            }
            let now = self.timebase.perf_now();
            if now >= state.expected {
                let fields = sample_fields((now - state.expected).max(0.0));
                state.expected = now + RESIZE_SAMPLE_INTERVAL_MS;
                self.push(&mut state, "sample", fields);
            }
            let instant = self.timebase.instant();
            match state.flush_due {
                Some(due) if due <= instant => {
                    state.flush_due = Some(instant + RESIZE_FLUSH_INTERVAL);
                    true
                }
                _ => false,
            }
        };
        if flush {
            self.flush();
        }
    }
}

/// The fields of a `sample` record: `delayMs`, `cpu: {user, system}` in microseconds and `rss`
/// in bytes. A figure the system cannot give is left out.
fn sample_fields(delay_ms: f64) -> Object {
    let mut fields = Object::new();
    fields.insert("delayMs".into(), number(delay_ms));
    if let Some(cpu) = sys::cpu_usage() {
        let mut usage = Object::new();
        usage.insert("user".into(), Value::from(cpu.user_us));
        usage.insert("system".into(), Value::from(cpu.system_us));
        fields.insert("cpu".into(), Value::Object(usage));
    }
    if let Some(rss) = sys::resident_memory() {
        fields.insert("rss".into(), Value::from(rss));
    }
    fields
}

// ─── Process-wide calls, on the installed diagnostics ────────────────────────

/// Whether resize profiling is on.
pub fn resize_trace_enabled() -> bool {
    super::enabled(Channel::Resize)
}

/// The number of `notification` stages recorded so far; zero when profiling is off.
pub fn resize_generation() -> u64 {
    installed_for(Channel::Resize).map_or(0, |diagnostics| diagnostics.resize.generation())
}

/// [`ResizeTrace::trace`]; `fields` is built only when profiling is on.
pub fn trace_resize(stage: &str, fields: impl FnOnce() -> Option<Object>) {
    if let Some(diagnostics) = installed_for(Channel::Resize) {
        diagnostics.resize.trace(stage, fields());
    }
}

/// [`ResizeTrace::flush`].
pub fn flush_resize_trace() {
    if let Some(diagnostics) = installed() {
        diagnostics.resize.flush();
    }
}

/// [`ResizeTrace::time_layout`]; runs `compute` untouched when profiling is off.
pub fn time_layout<R>(compute: impl FnOnce() -> R) -> R {
    match installed_for(Channel::Resize) {
        Some(diagnostics) => diagnostics.resize.time_layout(compute),
        None => compute(),
    }
}
