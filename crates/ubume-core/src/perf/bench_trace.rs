//! Benchmark-only tracing channels, each on when its variable names an output file:
//!
//! - `UBUME_STARTUP_TRACE`: startup stage marks ([`BenchTrace::startup_mark`]).
//! - `UBUME_BENCH_TRACE`: streaming stage marks for the sequence tokens `⟦n⟧` that offline
//!   benchmark providers emit ([`BenchTrace::stream_mark`], [`BenchTrace::trace_frame_tokens`]).
//! - `UBUME_BENCH_MEMORY`: on `SIGUSR2`, a memory report ([`MemoryReporter`]).
//!
//! Records are held in memory and appended when [`BenchTrace::poll`] finds the 250 ms flush
//! interval has passed, and by [`BenchTrace::flush`], which the app calls at exit. Each line is
//! `{run, t, monoNs, pid, stage, ...}` where `t` is epoch milliseconds from the process's time
//! origin plus its monotonic time, comparable with a terminal reader's wall clock.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use std::sync::LazyLock;
use ubume_json::{Object, Value};

use super::record::{Timebase, append_trace_text, json_line, number, spread};
use super::sys;
use super::{Channel, installed, installed_for};
use crate::host::Host;

/// How often held records are written.
pub const BENCH_FLUSH_INTERVAL: Duration = Duration::from_millis(250);

static TOKEN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new("⟦([0-9]+)⟧").ok());

/// A set of numbers that remembers the order they were first added in, as a JavaScript `Set`
/// does.
#[derive(Debug, Default)]
struct OrderedSet(Vec<f64>);

impl OrderedSet {
    fn contains(&self, value: f64) -> bool {
        self.0.iter().any(|seen| seen.to_bits() == value.to_bits())
    }

    fn insert(&mut self, value: f64) {
        if !self.contains(value) {
            self.0.push(value);
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Default)]
struct BenchState {
    /// Lines waiting to be appended, by file, in the order the files were first used.
    pending: Vec<(String, Vec<String>)>,
    /// When the next flush is due; `None` until the first record.
    flush_due: Option<Instant>,
    stream_run: u64,
    marked_once: Vec<String>,
    pending_ink: OrderedSet,
    visible_frame: OrderedSet,
}

/// The startup and streaming benchmark traces of one process.
pub struct BenchTrace {
    timebase: Arc<Timebase>,
    startup_file: Option<String>,
    stream_file: Option<String>,
    memory_file: Option<String>,
    run_id: String,
    state: Mutex<BenchState>,
}

/// The sequence numbers of the benchmark tokens in `text`, in order, as `Number` reads them.
fn tokens(text: &str) -> Vec<f64> {
    let Some(token) = TOKEN.as_ref() else {
        return Vec::new();
    };
    token
        .captures_iter(text)
        .filter_map(|capture| capture.get(1)?.as_str().parse::<f64>().ok())
        .collect()
}

impl BenchTrace {
    pub(crate) fn new(host: &Host, timebase: Arc<Timebase>) -> BenchTrace {
        let file = |name: &str| host.env.get_trimmed(name).map(str::to_string);
        BenchTrace {
            timebase,
            startup_file: file("UBUME_STARTUP_TRACE"),
            stream_file: file("UBUME_BENCH_TRACE"),
            memory_file: file("UBUME_BENCH_MEMORY"),
            run_id: host
                .env
                .get("UBUME_BENCH_RUN_ID")
                .unwrap_or("default")
                .to_string(),
            state: Mutex::new(BenchState::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BenchState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether startup stage marks are recorded.
    pub fn startup_trace_enabled(&self) -> bool {
        self.startup_file.is_some()
    }

    /// Whether streaming stage marks are recorded, so callers can skip scanning for tokens.
    pub fn stream_trace_enabled(&self) -> bool {
        self.stream_file.is_some()
    }

    fn push(&self, state: &mut BenchState, file: &str, line: String) {
        match state.pending.iter_mut().find(|(path, _)| path == file) {
            Some((_, lines)) => lines.push(line),
            None => state.pending.push((file.to_string(), vec![line])),
        }
        if state.flush_due.is_none() {
            state.flush_due = Some(self.timebase.instant() + BENCH_FLUSH_INTERVAL);
        }
    }

    fn record(&self, state: &mut BenchState, file: &str, entry: Object) {
        let mut record = Object::new();
        record.insert(
            "run".into(),
            Value::from(format!("{}:{}", self.run_id, state.stream_run)),
        );
        record.insert("t".into(), number(self.timebase.epoch_ms()));
        record.insert("monoNs".into(), Value::from(self.timebase.mono_ns()));
        record.insert("pid".into(), Value::from(self.timebase.pid()));
        spread(&mut record, entry);
        self.push(state, file, json_line(record));
    }

    fn stage_entry(stage: &str, detail: Option<Object>) -> Object {
        let mut entry = Object::new();
        entry.insert("stage".into(), Value::from(stage));
        if let Some(detail) = detail {
            spread(&mut entry, detail);
        }
        entry
    }

    /// Records a startup stage, every time it is called.
    pub fn startup_mark(&self, stage: &str, detail: Option<Object>) {
        let Some(file) = &self.startup_file else {
            return;
        };
        let mut state = self.lock();
        self.record(&mut state, file, Self::stage_entry(stage, detail));
    }

    /// Records a startup stage only the first time it is reached in this process.
    pub fn startup_mark_once(&self, stage: &str, detail: Option<Object>) {
        let Some(file) = &self.startup_file else {
            return;
        };
        let mut state = self.lock();
        if state.marked_once.iter().any(|seen| seen == stage) {
            return;
        }
        state.marked_once.push(stage.to_string());
        self.record(&mut state, file, Self::stage_entry(stage, detail));
    }

    /// Records the process's time origin once as the `bun-process-start` stage, the name the
    /// startup timeline benchmark reads.
    pub fn startup_mark_process_start(&self) {
        let Some(file) = &self.startup_file else {
            return;
        };
        let mut state = self.lock();
        if state
            .marked_once
            .iter()
            .any(|seen| seen == "bun-process-start")
        {
            return;
        }
        state.marked_once.push("bun-process-start".to_string());
        let mut record = Object::new();
        record.insert("t".into(), number(self.timebase.time_origin_ms()));
        record.insert("pid".into(), Value::from(self.timebase.pid()));
        record.insert("stage".into(), Value::from("bun-process-start"));
        self.push(&mut state, file, json_line(record));
    }

    /// Records `stage` for every benchmark sequence token in `text`.
    pub fn stream_mark(&self, stage: &str, text: Option<&str>) {
        let Some(file) = &self.stream_file else {
            return;
        };
        let Some(text) = text.filter(|text| text.contains('⟦')) else {
            return;
        };
        let mut state = self.lock();
        for seq in tokens(text) {
            let mut entry = Object::new();
            entry.insert("stage".into(), Value::from(stage));
            entry.insert("seq".into(), number(seq));
            self.record(&mut state, file, entry);
            if stage == "reduce" {
                state.pending_ink.insert(seq);
            }
        }
    }

    /// Starts a new run identity before a run emits its sequence numbers.
    pub fn begin_stream_trace(&self) {
        let mut state = self.lock();
        state.stream_run += 1;
        state.visible_frame.clear();
        state.pending_ink.clear();
    }

    /// Called after a frame is generated and before it is written: records the `ink` stage for
    /// every token reduced since the previous frame.
    pub fn trace_ink_output_generated(&self) {
        let Some(file) = &self.stream_file else {
            return;
        };
        let mut state = self.lock();
        let seqs = std::mem::take(&mut state.pending_ink.0);
        for seq in seqs {
            let mut entry = Object::new();
            entry.insert("stage".into(), Value::from("ink"));
            entry.insert("seq".into(), number(seq));
            self.record(&mut state, file, entry);
        }
    }

    /// Records a frame write: its size in bytes and the tokens visible in it for the first
    /// time. Frames are whole screens, so only newly appearing tokens are listed.
    pub fn trace_frame_tokens(&self, frame: &str) {
        let Some(file) = &self.stream_file else {
            return;
        };
        let mut seen = OrderedSet::default();
        if frame.contains('⟦') {
            for seq in tokens(frame) {
                seen.insert(seq);
            }
        }
        let mut state = self.lock();
        let fresh: Vec<f64> = seen
            .0
            .into_iter()
            .filter(|seq| !state.visible_frame.contains(*seq))
            .collect();
        let mut entry = Object::new();
        entry.insert("stage".into(), Value::from("frame"));
        entry.insert("bytes".into(), Value::from(frame.len()));
        entry.insert(
            "fresh".into(),
            Value::Array(fresh.iter().map(|seq| number(*seq)).collect()),
        );
        self.record(&mut state, file, entry);
        for seq in fresh {
            state.visible_frame.insert(seq);
        }
    }

    /// Appends every held record to its file. Failures are ignored and the records dropped.
    pub fn flush(&self) {
        let mut state = self.lock();
        for (file, lines) in &mut state.pending {
            if lines.is_empty() {
                continue;
            }
            append_trace_text(file, &lines.concat());
            lines.clear();
        }
    }

    /// When [`BenchTrace::poll`] next has work: the next periodic flush.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.lock().flush_due
    }

    /// Flushes when the periodic flush is due. Call it from the app's loop.
    pub fn poll(&self) {
        let now = self.timebase.instant();
        let due = {
            let mut state = self.lock();
            match state.flush_due {
                Some(due) if due <= now => {
                    let mut next = due;
                    while next <= now {
                        next += BENCH_FLUSH_INTERVAL;
                    }
                    state.flush_due = Some(next);
                    true
                }
                _ => false,
            }
        };
        if due {
            self.flush();
        }
    }

    /// The memory reporter `UBUME_BENCH_MEMORY` asks for, if any. `sizes` adds the app's own
    /// counts to each report.
    pub fn memory_reporter(
        &self,
        sizes: Box<dyn Fn() -> Object + Send + Sync>,
    ) -> Option<MemoryReporter> {
        Some(MemoryReporter {
            file: self.memory_file.clone()?,
            timebase: Arc::clone(&self.timebase),
            sequence: Mutex::new(0),
            sizes,
        })
    }
}

/// Writes one memory report per request to the `UBUME_BENCH_MEMORY` file: `{t, sequence,
/// memoryUsage: {rss}, sizes}`. `rss` is the resident memory of the process in bytes, left out
/// when the system cannot say.
pub struct MemoryReporter {
    file: String,
    timebase: Arc<Timebase>,
    sequence: Mutex<u64>,
    sizes: Box<dyn Fn() -> Object + Send + Sync>,
}

impl MemoryReporter {
    /// Appends one report now. Failures are ignored.
    pub fn report(&self) {
        let mut sequence = self
            .sequence
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *sequence += 1;
        let mut memory = Object::new();
        if let Some(rss) = sys::resident_memory() {
            memory.insert("rss".into(), Value::from(rss));
        }
        let mut report = Object::new();
        report.insert("t".into(), number(self.timebase.epoch_ms()));
        report.insert("sequence".into(), Value::from(*sequence));
        report.insert("memoryUsage".into(), Value::Object(memory));
        report.insert("sizes".into(), Value::Object((self.sizes)()));
        append_trace_text(&self.file, &json_line(report));
    }

    /// Writes a report each time the process receives `SIGUSR2`. Returns whether the signal
    /// could be watched; Windows has no such signal.
    pub fn install(self) -> bool {
        let reporter = Arc::new(self);
        sys::on_memory_signal(Box::new(move || reporter.report()))
    }
}

// ─── Process-wide calls, on the installed diagnostics ────────────────────────

/// [`BenchTrace::startup_mark`] when startup tracing is on.
pub fn startup_mark(stage: &str, detail: Option<Object>) {
    if let Some(diagnostics) = installed_for(Channel::Startup) {
        diagnostics.bench.startup_mark(stage, detail);
    }
}

/// [`BenchTrace::startup_mark_once`] when startup tracing is on.
pub fn startup_mark_once(stage: &str, detail: Option<Object>) {
    if let Some(diagnostics) = installed_for(Channel::Startup) {
        diagnostics.bench.startup_mark_once(stage, detail);
    }
}

/// [`BenchTrace::startup_mark_process_start`] when startup tracing is on.
pub fn startup_mark_process_start() {
    if let Some(diagnostics) = installed_for(Channel::Startup) {
        diagnostics.bench.startup_mark_process_start();
    }
}

/// Whether streaming stage marks are recorded, so callers can skip scanning for tokens.
pub fn stream_trace_enabled() -> bool {
    super::enabled(Channel::Stream)
}

/// [`BenchTrace::stream_mark`] when streaming tracing is on.
pub fn stream_mark(stage: &str, text: Option<&str>) {
    if let Some(diagnostics) = installed_for(Channel::Stream) {
        diagnostics.bench.stream_mark(stage, text);
    }
}

/// [`BenchTrace::begin_stream_trace`].
pub fn begin_stream_trace() {
    if let Some(diagnostics) = installed() {
        diagnostics.bench.begin_stream_trace();
    }
}

/// [`BenchTrace::trace_ink_output_generated`] when streaming tracing is on.
pub fn trace_ink_output_generated() {
    if let Some(diagnostics) = installed_for(Channel::Stream) {
        diagnostics.bench.trace_ink_output_generated();
    }
}

/// [`BenchTrace::trace_frame_tokens`] when streaming tracing is on.
pub fn trace_frame_tokens(frame: &str) {
    if let Some(diagnostics) = installed_for(Channel::Stream) {
        diagnostics.bench.trace_frame_tokens(frame);
    }
}

/// [`BenchTrace::flush`].
pub fn flush_bench_trace() {
    if let Some(diagnostics) = installed() {
        diagnostics.bench.flush();
    }
}

/// Writes a memory report to the `UBUME_BENCH_MEMORY` file each time the process receives
/// `SIGUSR2`. Returns whether a reporter was installed: the variable must name a file and the
/// system must have the signal.
pub fn install_memory_reporter(sizes: Box<dyn Fn() -> Object + Send + Sync>) -> bool {
    installed()
        .and_then(|diagnostics| diagnostics.bench.memory_reporter(sizes))
        .is_some_and(MemoryReporter::install)
}
