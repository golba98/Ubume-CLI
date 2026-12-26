//! The runnable Codex backend: it starts `codex exec`, writes the prompt to its standard
//! input and turns its output into run reports.
//!
//! Codex is asked for JSON events. Until the first event arrives the output is kept, so a
//! Codex that prints a plain transcript instead is read by the transcript parser from the
//! start; a Codex that refuses the JSON option is run once more without it. A resumed
//! session whose saved Codex session has gone missing is retried in a fresh session.
//!
//! One worker thread owns a run. Every report, and the cleanup a cancellation performs, is
//! made while holding the run's gate, so reports reach the handlers one at a time and in the
//! order the reference makes them; a handler may cancel the run from inside a report.

pub(crate) mod child;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use ubume_json::Tri;
use ubume_text::{js, normalize_line_breaks};

use self::child::{ChildEvent, ChildProcess, ChildSink, KillSignal};
use crate::cancel::CancelToken;
use crate::clock::{Clock, SystemClock};
use crate::codex::codex_exec_args::BuildCodexExecArgsOptions;
use crate::codex::codex_launch::{
    PrepareCodexExecLaunchDependencies, PrepareCodexExecLaunchOptions, prepare_codex_exec_launch,
};
use crate::codex::codex_prompt::{PromptRuntime, build_codex_prompt};
use crate::executables::codex_executable::{
    CodexSpawnOptions, LaunchError, format_codex_launch_error, spawn_codex_process,
};
use crate::external_sessions::types::ExternalSessionSource;
use crate::host::Host;
use crate::latch::Latch;
use crate::perf::profiler as perf;
use crate::process::command_runner::CommandStatus;
use crate::process::output_capture::{OutputBuffer, OutputCapture};
use crate::provider_runtime::failures::pattern::JsRegex;
use crate::provider_runtime::native_continuation::{
    completed_native_session, is_missing_native_session, native_continuation,
};
use crate::provider_runtime::types::{
    PromptPolicy, ProviderBackendKind, ProviderChatRequest, ProviderId, ProviderRoute,
};
use crate::providers::codex_json_stream::{CodexJsonEvent, CodexJsonStreamParser};
use crate::providers::codex_transcript::{
    CodexTranscriptStreamParser, StdoutSanitizer, TranscriptEvent, is_stderr_noise,
    sanitize_codex_transcript, strip_ansi, strip_non_printable_controls,
};
use crate::providers::run_control::RunControl;
use crate::providers::types::{
    BackendAuthState, BackendProgressUpdate, BackendProvider, BackendRunOptions, BenchmarkEvent,
    ProcessLifecycleEvent, ProviderEvent, SharedRunHandlers,
};
use crate::session::conversation::format_conversation_history;
use crate::session::types::RunProgressSource;
use crate::terminal::terminal_title::{
    TerminalTitleSequenceStripper, TitleOrigin, TitleStream, TitleTraceContext,
};

/// Raw output kept in JSON mode, where the answer comes from the events and the raw text
/// only backs a rare empty-answer fallback.
const JSON_MODE_RAW_OUTPUT_CHARS: f64 = 8.0 * 1024.0 * 1024.0;
/// Standard error is diagnostics only: its first and last 512 KiB are kept.
const RAW_STDERR_CHARS: f64 = 1024.0 * 1024.0;
/// How long after the polite stop request a cancelled run's process group is killed.
const KILL_DELAY: Duration = Duration::from_millis(1500);

const RESUME_CONTEXT_NOTICE: &str =
    "Installed Codex cannot safely resume this session; reconstructing saved conversation context.";
const RESUME_MISSING_NOTICE: &str =
    "Saved Codex session is missing; reconstructing saved conversation context in a fresh session.";

/// Codex messages that say the JSON option is not supported.
static UNSUPPORTED_STRUCTURED_OUTPUT: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        "experimental-json|unknown option|unrecognized option|unexpected argument|unexpected option",
        true,
    )
});

/// The line Windows' `taskkill` prints for each process it ends.
static PROCESS_TERMINATION_NOISE: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"^SUCCESS: The process with PID \d+ .* has been terminated\.$",
        false,
    )
});

fn is_process_termination_noise(line: &str) -> bool {
    PROCESS_TERMINATION_NOISE.is_match(js::trim(line))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Empty output buffers to start from: all output, standard error, and JSON-mode output.
#[derive(Clone)]
struct EmptyBuffers {
    full: OutputBuffer,
    stderr: OutputBuffer,
    json_mode: OutputBuffer,
}

impl EmptyBuffers {
    fn new() -> Result<EmptyBuffers, String> {
        Ok(EmptyBuffers {
            full: OutputBuffer::new(OutputCapture::Full)?,
            stderr: OutputBuffer::new(OutputCapture::Bounded {
                max_chars: RAW_STDERR_CHARS,
            })?,
            json_mode: OutputBuffer::new(OutputCapture::Bounded {
                max_chars: JSON_MODE_RAW_OUTPUT_CHARS,
            })?,
        })
    }
}

// ─── The gate ────────────────────────────────────────────────────────────────────────────

/// A lock one thread may take again while it holds it, so a handler that cancels the run
/// from inside a report does not wait for itself.
#[derive(Default)]
struct Gate {
    holder: Mutex<(Option<ThreadId>, usize)>,
    free: Condvar,
}

struct GateGuard<'a> {
    gate: &'a Gate,
}

impl Gate {
    fn enter(&self) -> GateGuard<'_> {
        let me = thread::current().id();
        let mut holder = lock(&self.holder);
        loop {
            match holder.0 {
                None => {
                    *holder = (Some(me), 1);
                    break;
                }
                Some(owner) if owner == me => {
                    holder.1 += 1;
                    break;
                }
                Some(_) => {
                    holder = self
                        .free
                        .wait(holder)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        GateGuard { gate: self }
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut holder = lock(&self.gate.holder);
        holder.1 -= 1;
        if holder.1 == 0 {
            holder.0 = None;
            self.gate.free.notify_one();
        }
    }
}

// ─── Shared run state ────────────────────────────────────────────────────────────────────

enum Message {
    Child(ChildEvent),
    Wake,
}

/// The teardown a cancellation started.
struct Shutdown {
    process: Arc<ChildProcess>,
    latch: Latch,
    escalate_at: Option<Instant>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    cancelled: bool,
    done: bool,
    process: Option<Arc<ChildProcess>>,
    process_exited: bool,
    shutdown: Option<Shutdown>,
    wake: Option<Sender<Message>>,
}

struct Run {
    gate: Gate,
    shared: Mutex<Shared>,
    handlers: SharedRunHandlers,
    control: RunControl,
}

impl Run {
    fn emit(&self, event: ProviderEvent) {
        self.handlers.event(event);
    }

    fn benchmark(&self, event: BenchmarkEvent) {
        self.emit(ProviderEvent::Benchmark(event));
    }

    fn lifecycle(&self, event: ProcessLifecycleEvent) {
        self.emit(ProviderEvent::ProcessLifecycle(event));
    }

    fn stopped_or_done(&self) -> bool {
        let shared = lock(&self.shared);
        shared.cancelled || shared.done
    }

    /// The cleanup the reference returns from `run`: stops the current process tree, if one
    /// is running, and marks the run finished.
    fn cancel(&self) {
        let _gate = self.gate.enter();
        {
            let mut shared = lock(&self.shared);
            shared.cancelled = true;
            shared.done = true;
        }
        self.benchmark(BenchmarkEvent::CleanupStart);
        self.lifecycle(ProcessLifecycleEvent::Cleanup);
        let running = {
            let shared = lock(&self.shared);
            match &shared.process {
                Some(process) if !shared.process_exited && !process.killed() => {
                    Some(Arc::clone(process))
                }
                _ => None,
            }
        };
        let Some(process) = running else {
            self.control.finish();
            self.benchmark(BenchmarkEvent::CleanupComplete { skipped: true });
            return;
        };
        let latch = Latch::new();
        let wake = {
            let mut shared = lock(&self.shared);
            shared.shutdown = Some(Shutdown {
                process: Arc::clone(&process),
                latch: latch.clone(),
                escalate_at: Some(Instant::now() + KILL_DELAY),
                closed: false,
            });
            shared.wake.clone()
        };
        process.kill(KillSignal::Term);
        self.control.track(latch);
        self.control.finish();
        self.benchmark(BenchmarkEvent::CleanupComplete { skipped: false });
        if let Some(wake) = wake {
            let _ = wake.send(Message::Wake);
        }
    }

    /// Stops the current process after the run has already ended with an error (an oversized
    /// output line): a polite request to its group, then the kill after the usual delay
    /// unless it has closed. Reports nothing and does not touch the run's own state.
    fn stop_process(&self) {
        let (process, wake) = {
            let mut shared = lock(&self.shared);
            let process = match &shared.process {
                Some(process) if !shared.process_exited && !process.killed() => Arc::clone(process),
                _ => return,
            };
            shared.shutdown = Some(Shutdown {
                process: Arc::clone(&process),
                latch: Latch::new(),
                escalate_at: Some(Instant::now() + KILL_DELAY),
                closed: false,
            });
            (process, shared.wake.clone())
        };
        process.kill(KillSignal::Term);
        if let Some(wake) = wake {
            let _ = wake.send(Message::Wake);
        }
    }
}

/// The longest a line of structured output may grow, in UTF-16 units like the reference's
/// string length.
const MAX_STDOUT_LINE_CHARS: usize = 8 * 1024 * 1024;

// ─── One attempt ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Undecided,
    Json,
    Legacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

/// What one launch of Codex reads and remembers.
struct Attempt {
    structured_output: bool,
    resuming: bool,
    first_chunk_seen: bool,
    first_stderr_seen: bool,
    raw_stdout: String,
    raw_stderr: String,
    retain_raw_streams: bool,
    stdout_line_buffer: String,
    mode: Mode,
    legacy_progress_sequence: u64,
    active_thinking_id: Option<String>,
    active_thinking_text: String,
    transcript: CodexTranscriptStreamParser,
    stdout_sanitizer: StdoutSanitizer,
    stderr_sanitizer: StdoutSanitizer,
    stdout_title: TerminalTitleSequenceStripper,
    stderr_title: TerminalTitleSequenceStripper,
    json: CodexJsonStreamParser,
}

impl Attempt {
    fn new(structured_output: bool, resuming: bool) -> Attempt {
        Attempt {
            structured_output,
            resuming,
            first_chunk_seen: false,
            first_stderr_seen: false,
            raw_stdout: String::new(),
            raw_stderr: String::new(),
            retain_raw_streams: structured_output,
            stdout_line_buffer: String::new(),
            mode: if structured_output {
                Mode::Undecided
            } else {
                Mode::Legacy
            },
            legacy_progress_sequence: 0,
            active_thinking_id: None,
            active_thinking_text: String::new(),
            transcript: CodexTranscriptStreamParser::new(),
            stdout_sanitizer: StdoutSanitizer::new(),
            stderr_sanitizer: StdoutSanitizer::new(),
            stdout_title: TerminalTitleSequenceStripper::new(TitleTraceContext::new(
                "src/core/providers/codexSubprocess.ts:codex.stdout",
                TitleStream::Stdout,
                TitleOrigin::CodexCli,
            )),
            stderr_title: TerminalTitleSequenceStripper::new(TitleTraceContext::new(
                "src/core/providers/codexSubprocess.ts:codex.stderr",
                TitleStream::Stderr,
                TitleOrigin::CodexCli,
            )),
            json: CodexJsonStreamParser::new(),
        }
    }
}

/// The next launch a closing attempt asks for: structured output, and whether to probe the
/// help output.
type NextAttempt = Option<(bool, bool)>;

// ─── The worker ──────────────────────────────────────────────────────────────────────────

struct Worker {
    run: Arc<Run>,
    host: Host,
    clock: Arc<dyn Clock>,
    prompt: String,
    options: BackendRunOptions,
    request: ProviderChatRequest,
    resume_id: Option<String>,
    thread_id: Option<String>,
    productive: bool,
    final_answer_observed: bool,
    raw_output: OutputBuffer,
    raw_stderr_output: OutputBuffer,
    empty: EmptyBuffers,
    attempt: Attempt,
}

impl Worker {
    fn emit(&self, event: ProviderEvent) {
        self.run.emit(event);
    }

    fn progress(&self, id: String, source: RunProgressSource, text: String) {
        self.emit(ProviderEvent::Progress(BackendProgressUpdate {
            id,
            source,
            text,
        }));
    }

    fn finish_error(&mut self, message: String) {
        {
            let mut shared = lock(&self.run.shared);
            if shared.done {
                return;
            }
            shared.done = true;
        }
        self.run.control.finish();
        self.emit(ProviderEvent::Error {
            message,
            raw_output: Some(self.raw_stderr_output.text()),
            failure: None,
        });
    }

    fn finish_success(&mut self, response: String) {
        {
            let mut shared = lock(&self.run.shared);
            if shared.done {
                return;
            }
            shared.done = true;
        }
        self.run.control.finish();
        self.emit(ProviderEvent::Response(response));
    }

    fn emit_final_answer_observed(&mut self, response: String) {
        if self.final_answer_observed {
            return;
        }
        self.final_answer_observed = true;
        self.emit(ProviderEvent::FinalAnswerObserved(response));
    }

    fn reset_raw_buffers(&mut self) {
        self.raw_output = self.empty.full.clone();
        self.raw_stderr_output = self.empty.stderr.clone();
    }

    // ── Reports from the parsers ──

    fn dispatch_json(&mut self, event: CodexJsonEvent) {
        match event {
            CodexJsonEvent::ThreadStarted(id) => self.thread_id = Some(id),
            CodexJsonEvent::Progress(update) => self.emit(ProviderEvent::Progress(update)),
            CodexJsonEvent::AssistantDelta(text) => {
                self.productive = true;
                self.emit(ProviderEvent::AssistantDelta(text));
            }
            CodexJsonEvent::FinalAnswerObserved(text) => self.emit_final_answer_observed(text),
            CodexJsonEvent::ToolActivity(activity) => {
                self.productive = true;
                self.emit(ProviderEvent::ToolActivity(activity));
            }
        }
    }

    fn reset_transcript_coalescing(&mut self) {
        self.attempt.active_thinking_id = None;
        self.attempt.active_thinking_text.clear();
    }

    fn dispatch_transcript(&mut self, event: TranscriptEvent) {
        match event {
            TranscriptEvent::ThinkingLine(line) => {
                // Consecutive thinking lines accumulate in one progress entry until assistant
                // text or tool activity breaks the run.
                let id = match &self.attempt.active_thinking_id {
                    None => {
                        self.attempt.legacy_progress_sequence += 1;
                        let id = format!(
                            "transcript-thinking-{}",
                            self.attempt.legacy_progress_sequence
                        );
                        self.attempt.active_thinking_id = Some(id.clone());
                        self.attempt.active_thinking_text = line;
                        id
                    }
                    Some(id) => {
                        let id = id.clone();
                        self.attempt.active_thinking_text =
                            format!("{}\n{line}", self.attempt.active_thinking_text);
                        id
                    }
                };
                let text = self.attempt.active_thinking_text.clone();
                self.progress(id, RunProgressSource::Transcript, text);
            }
            TranscriptEvent::AssistantDelta(text) => {
                self.productive = true;
                self.reset_transcript_coalescing();
                self.emit(ProviderEvent::AssistantDelta(text));
            }
            TranscriptEvent::ToolActivity(activity) => {
                self.productive = true;
                self.reset_transcript_coalescing();
                self.emit(ProviderEvent::ToolActivity(activity));
            }
        }
    }

    fn dispatch_transcript_all(&mut self, events: Vec<TranscriptEvent>) {
        for event in events {
            self.dispatch_transcript(event);
        }
    }

    fn emit_legacy_progress(&mut self, source: RunProgressSource, text: &str) {
        if is_process_termination_noise(text) {
            return;
        }
        let display = if js::utf16_len(text) > 80 {
            format!("{}...", js::slice(text, 0, 77))
        } else {
            text.to_string()
        };
        self.attempt.legacy_progress_sequence += 1;
        let id = format!("{}-{}", source.id(), self.attempt.legacy_progress_sequence);
        self.progress(id, source, display);
    }

    // ── Feeding text ──

    fn feed_transcript(&mut self, text: &str, stream: Stream) {
        let clean = match stream {
            Stream::Stdout => self.attempt.stdout_sanitizer.process(text),
            Stream::Stderr => self.attempt.stderr_sanitizer.process(text),
        };
        if clean.is_empty() {
            return;
        }
        let mut events = Vec::new();
        self.attempt
            .transcript
            .feed(&clean, self.clock.as_ref(), &mut |event| events.push(event));
        self.dispatch_transcript_all(events);
    }

    fn poll_transcript(&mut self) {
        let mut events = Vec::new();
        self.attempt
            .transcript
            .poll(self.clock.as_ref(), &mut |event| events.push(event));
        self.dispatch_transcript_all(events);
    }

    fn switch_to_transcript_fallback(&mut self) {
        if self.attempt.mode == Mode::Legacy {
            return;
        }
        self.attempt.mode = Mode::Legacy;
        if self.attempt.resuming && !js::trim(&self.attempt.raw_stdout).is_empty() {
            self.productive = true;
        }
        let raw_stdout = std::mem::take(&mut self.attempt.raw_stdout);
        if !raw_stdout.is_empty() {
            self.feed_transcript(&raw_stdout, Stream::Stdout);
        }
        self.attempt.raw_stdout = raw_stdout;
        let raw_stderr = std::mem::take(&mut self.attempt.raw_stderr);
        if !raw_stderr.is_empty() {
            self.feed_transcript(&raw_stderr, Stream::Stderr);
        }
        self.attempt.raw_stderr = raw_stderr;
        self.attempt.stdout_line_buffer.clear();
    }

    fn enter_json_mode(&mut self) {
        self.attempt.mode = Mode::Json;
        self.attempt.retain_raw_streams = false;
        self.attempt.raw_stdout.clear();
        self.attempt.raw_stderr.clear();
        let mut bounded = self.empty.json_mode.clone();
        bounded.append(&self.raw_output.text());
        self.raw_output = bounded;
    }

    fn process_structured_lines(&mut self, flush: bool) {
        loop {
            let newline = self.attempt.stdout_line_buffer.find('\n');
            let line = match newline {
                Some(index) => {
                    let line = self.attempt.stdout_line_buffer[..index].to_string();
                    self.attempt.stdout_line_buffer.drain(..=index);
                    line
                }
                None => {
                    if !flush || self.attempt.stdout_line_buffer.is_empty() {
                        return;
                    }
                    std::mem::take(&mut self.attempt.stdout_line_buffer)
                }
            };
            let line = line.strip_suffix('\r').unwrap_or(&line).to_string();
            if js::trim(&line).is_empty() {
                continue;
            }
            let mut events = Vec::new();
            let fed = self
                .attempt
                .json
                .feed_line(&line, self.clock.as_ref(), &mut |event| events.push(event));
            for event in events {
                self.dispatch_json(event);
            }
            // An ill-formed event stops the reference app (its parser throws inside the
            // output listener); here the line is read as plain output instead.
            let parsed = fed.unwrap_or(false);
            if !parsed {
                if self.attempt.mode == Mode::Json {
                    self.emit_legacy_progress(RunProgressSource::Stdout, &line);
                    continue;
                }
                self.switch_to_transcript_fallback();
                return;
            }
            if self.attempt.mode != Mode::Json {
                self.enter_json_mode();
            }
        }
    }

    fn ingest_stdout(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.raw_output.append(text);
        if self.attempt.retain_raw_streams {
            self.attempt.raw_stdout.push_str(text);
        }
        if self.attempt.mode == Mode::Legacy {
            if self.attempt.resuming && !js::trim(text).is_empty() {
                self.productive = true;
            }
            self.feed_transcript(text, Stream::Stdout);
            return;
        }
        if js::utf16_len(&self.attempt.stdout_line_buffer) + js::utf16_len(text)
            > MAX_STDOUT_LINE_CHARS
        {
            self.attempt.stdout_line_buffer.clear();
            self.finish_error("Codex CLI output line exceeded 8 MiB limit.".to_string());
            self.run.stop_process();
            return;
        }
        self.attempt.stdout_line_buffer.push_str(text);
        self.process_structured_lines(false);
    }

    fn ingest_stderr(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.raw_output.append(text);
        self.raw_stderr_output.append(text);
        if self.attempt.retain_raw_streams {
            self.attempt.raw_stderr.push_str(text);
        }
        if self.attempt.mode == Mode::Legacy {
            self.feed_transcript(text, Stream::Stderr);
            return;
        }
        let cleaned = strip_non_printable_controls(&strip_ansi(text));
        let normalized = normalize_line_breaks(&cleaned).into_owned();
        for line in normalized.split('\n') {
            let trimmed = js::trim(line);
            if trimmed.is_empty()
                || is_stderr_noise(trimmed)
                || is_process_termination_noise(trimmed)
            {
                continue;
            }
            self.emit_legacy_progress(RunProgressSource::Stderr, trimmed);
        }
    }

    // ── Child events ──

    fn on_stdout(&mut self, bytes: &[u8]) {
        if self.run.stopped_or_done() {
            return;
        }
        if !self.attempt.first_chunk_seen {
            self.attempt.first_chunk_seen = true;
            perf::mark("first_chunk");
            self.run.benchmark(BenchmarkEvent::FirstStdout(None));
        }
        perf::mark("last_chunk");
        let text = self.attempt.stdout_title.process_bytes(bytes);
        self.ingest_stdout(&text);
    }

    fn on_stderr(&mut self, bytes: &[u8]) {
        if self.run.stopped_or_done() {
            return;
        }
        if !self.attempt.first_stderr_seen {
            self.attempt.first_stderr_seen = true;
            self.run.benchmark(BenchmarkEvent::FirstStderr(None));
        }
        let text = self.attempt.stderr_title.process_bytes(bytes);
        self.ingest_stderr(&text);
    }

    /// The close handler. Returns the next attempt when the run starts one; its preparation
    /// has then begun (the start benchmark is reported here, as the reference does).
    fn on_close(&mut self, code: Option<i64>) -> NextAttempt {
        lock(&self.run.shared).process_exited = true;
        self.run.lifecycle(ProcessLifecycleEvent::Exit);
        if self.run.stopped_or_done() {
            return None;
        }
        let rest = self.attempt.stdout_title.flush();
        self.ingest_stdout(&rest);
        let rest = self.attempt.stderr_title.flush();
        self.ingest_stderr(&rest);
        if !self.attempt.first_chunk_seen {
            self.run.benchmark(BenchmarkEvent::FirstStdout(Some(false)));
        }
        if !self.attempt.first_stderr_seen {
            self.run.benchmark(BenchmarkEvent::FirstStderr(Some(false)));
        }

        if self.attempt.mode != Mode::Legacy {
            self.process_structured_lines(true);
        }
        if self.attempt.mode == Mode::Legacy {
            let mut events = Vec::new();
            let remaining = self.attempt.stdout_sanitizer.flush();
            if !remaining.is_empty() {
                self.attempt
                    .transcript
                    .feed(&remaining, self.clock.as_ref(), &mut |event| {
                        events.push(event)
                    });
            }
            let remaining = self.attempt.stderr_sanitizer.flush();
            if !remaining.is_empty() {
                self.attempt
                    .transcript
                    .feed(&remaining, self.clock.as_ref(), &mut |event| {
                        events.push(event)
                    });
            }
            self.attempt
                .transcript
                .flush(self.clock.as_ref(), &mut |event| events.push(event));
            self.dispatch_transcript_all(events);
        }

        self.run.benchmark(BenchmarkEvent::CodexProcessExit(code));

        if self.attempt.structured_output
            && !self.attempt.resuming
            && code != Some(0)
            && !self.attempt.json.has_structured_events()
            && UNSUPPORTED_STRUCTURED_OUTPUT.is_match(&format!(
                "{}\n{}",
                self.attempt.raw_stdout, self.attempt.raw_stderr
            ))
        {
            self.reset_raw_buffers();
            return self.begin_attempt(false, true);
        }

        let structured_failure = self.attempt.json.failure_message().map(str::to_string);
        if self.attempt.resuming
            && !self.productive
            && is_missing_native_session(
                CommandStatus::Failed,
                &self.raw_stderr_output.text(),
                structured_failure.as_deref(),
            )
        {
            self.resume_id = None;
            self.thread_id = None;
            self.reset_raw_buffers();
            self.progress(
                "codex-resume-missing".to_string(),
                RunProgressSource::Stderr,
                RESUME_MISSING_NOTICE.to_string(),
            );
            return self.begin_attempt(true, false);
        }
        // An empty failure message does not fail the run.
        if let Some(failure) = structured_failure.filter(|failure| !failure.is_empty()) {
            self.finish_error(failure);
            return None;
        }

        if code == Some(0) {
            let fallback = || sanitize_codex_transcript(&self.raw_output.text());
            let final_response = if self.attempt.mode == Mode::Json {
                let parsed = js::trim(self.attempt.json.final_response());
                if parsed.is_empty() {
                    fallback()
                } else {
                    parsed.to_string()
                }
            } else {
                fallback()
            };
            if let Some(thread_id) = self.thread_id.as_deref().filter(|id| !id.is_empty()) {
                self.emit(ProviderEvent::NativeSession(completed_native_session(
                    &self.request,
                    ExternalSessionSource::Codex,
                    thread_id,
                    &final_response,
                )));
            }
            self.emit_final_answer_observed(final_response.clone());
            self.finish_success(final_response);
            return None;
        }

        let code = code.map_or_else(|| "null".to_string(), |code| code.to_string());
        self.finish_error(format!("Process exited with code {code}"));
        None
    }

    /// The synchronous start of an attempt: nothing when the run has ended, else the
    /// preparation benchmark.
    fn begin_attempt(&mut self, structured_output: bool, probe: bool) -> NextAttempt {
        if self.run.stopped_or_done() {
            return None;
        }
        self.run.benchmark(BenchmarkEvent::ProviderPrepStart);
        Some((structured_output, probe))
    }

    fn launch_error(&mut self, error: &LaunchError) {
        let message = format_codex_launch_error(error);
        self.finish_error(message);
    }

    fn provider_prompt(&self) -> String {
        let policy = self.options.prompt_policy.unwrap_or(PromptPolicy::Wrapped);
        let history = match &self.options.conversation_history {
            Some(history) if !self.attempt.resuming && !history.is_empty() => format!(
                "Previous conversation:\n{}\n\n",
                format_conversation_history(history)
            ),
            _ => String::new(),
        };
        let base = if policy == PromptPolicy::Raw {
            self.prompt.clone()
        } else {
            build_codex_prompt(
                &self.prompt,
                PromptRuntime::Resolved(&self.options.runtime),
                self.options.project_instructions.as_ref(),
            )
        };
        format!("{history}{base}")
    }

    /// Reports what happens between a launch and the prompt being written.
    fn after_spawn(&mut self, executable: &str, args: &[String]) -> String {
        self.run.lifecycle(ProcessLifecycleEvent::Spawned);
        self.run.benchmark(BenchmarkEvent::CodexProcessSpawned {
            executable: executable.to_string(),
            argv: args.to_vec(),
        });
        perf::mark("spawn_done");
        let prompt = self.provider_prompt();
        self.run.benchmark(BenchmarkEvent::ProviderPromptPrepared {
            policy: self.options.prompt_policy.unwrap_or(PromptPolicy::Wrapped),
            character_count: js::utf16_len(&prompt) as u64,
        });
        prompt
    }

    /// Runs one launch of Codex to its close; returns the next launch when this one asks
    /// for a retry.
    fn run_attempt(&mut self, structured_output: bool, probe: bool) -> NextAttempt {
        let process_cwd = self.host.cwd.clone();
        let launch = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: BuildCodexExecArgsOptions {
                    runtime: &self.options.runtime,
                    cwd: &self.options.workspace_root,
                    process_cwd: &process_cwd,
                    flavor: self.host.flavor(),
                    structured_output: Some(structured_output),
                    image_attachments: self.options.image_attachments.as_deref(),
                    native_session_id: self.resume_id.as_deref(),
                    run_intent: self.options.run_intent,
                },
                probe_capabilities: Some(probe),
                codex_command_path: self.options.runtime.codex_command_path.as_deref(),
            },
            "ubume_core::providers::codex_subprocess",
            &PrepareCodexExecLaunchDependencies::default(),
            &self.host,
        );

        let run = Arc::clone(&self.run);
        let gate = run.gate.enter();
        if self.run.stopped_or_done() {
            return None;
        }
        let launch = match launch {
            Ok(launch) => launch,
            Err(error) => {
                self.launch_error(&error);
                return None;
            }
        };
        if launch.executable.is_empty() {
            self.finish_error("Codex launch preparation did not return an executable.".to_string());
            return None;
        }
        let args = match launch.args {
            Ok(args) => args.args,
            Err(message) => {
                self.finish_error(message);
                return None;
            }
        };
        let resuming = args.get(1).map(String::as_str) == Some("resume");
        if self.resume_id.as_deref().is_some_and(|id| !id.is_empty()) && !resuming {
            self.progress(
                "codex-resume-context".to_string(),
                RunProgressSource::Stderr,
                RESUME_CONTEXT_NOTICE.to_string(),
            );
        }
        self.run.benchmark(BenchmarkEvent::ProviderPrepComplete);
        self.attempt = Attempt::new(structured_output, resuming);

        self.run.lifecycle(ProcessLifecycleEvent::BeforeSpawn);
        let spawned = spawn_codex_process(
            &launch.executable,
            &args,
            &CodexSpawnOptions {
                cwd: Some(self.options.workspace_root.clone()),
                detached: true,
                pipe_stdin: true,
            },
            &self.host,
        );
        let child = match spawned {
            Ok(child) => child,
            // A launch refused before anything started is thrown in the reference.
            Err(error) if error.code.is_none() => {
                self.launch_error(&error);
                return None;
            }
            // The runtime reports a failed start after the process object exists.
            Err(error) => {
                self.after_spawn(&launch.executable, &args);
                self.run.lifecycle(ProcessLifecycleEvent::Error);
                self.launch_error(&error);
                self.run.lifecycle(ProcessLifecycleEvent::Exit);
                return None;
            }
        };

        let (sender, receiver) = mpsc::channel::<Message>();
        let child_sender = Mutex::new(sender.clone());
        let sink: ChildSink = Arc::new(move |event| {
            let _ = lock(&child_sender).send(Message::Child(event));
        });
        let process = ChildProcess::watch(child, sink);
        {
            let mut shared = lock(&self.run.shared);
            shared.process = Some(Arc::clone(&process));
            shared.process_exited = false;
            shared.wake = Some(sender);
        }
        let closed = self.run.control.track(Latch::new());
        let prompt = self.after_spawn(&launch.executable, &args);
        process.write_stdin_and_close(prompt);
        drop(gate);

        self.watch(&process, &receiver, &closed)
    }

    /// The milliseconds until the transcript parser's next timer, if one is pending.
    fn transcript_wait(&self) -> Option<Duration> {
        self.attempt.transcript.next_deadline().map(|deadline| {
            let wait = (deadline - self.clock.now_ms()).max(0.0);
            Duration::from_secs_f64(wait / 1000.0)
        })
    }

    /// Sends the kill a cancellation scheduled on `process` once its time has come; the
    /// teardown is over when the process had already closed. Returns how long until the
    /// kill is due.
    fn tend_shutdown(&self, process: &Arc<ChildProcess>, now: Instant) -> Option<Duration> {
        let mut shared = lock(&self.run.shared);
        let shutdown = shared
            .shutdown
            .as_mut()
            .filter(|shutdown| Arc::ptr_eq(&shutdown.process, process))?;
        let at = shutdown.escalate_at?;
        if now < at {
            return Some(at - now);
        }
        shutdown.escalate_at = None;
        process.kill(KillSignal::Kill);
        if shutdown.closed {
            shutdown.latch.set();
            shared.shutdown = None;
        }
        None
    }

    /// Records the close of a process a cancellation is stopping. Before the kill, the
    /// teardown is over once nothing of the group is left (the kill is then never sent);
    /// after the kill, the close ends it.
    fn shutdown_closed(&self, process: &Arc<ChildProcess>) {
        let mut shared = lock(&self.run.shared);
        shared.wake = None;
        let Some(shutdown) = shared
            .shutdown
            .as_mut()
            .filter(|shutdown| Arc::ptr_eq(&shutdown.process, process))
        else {
            return;
        };
        shutdown.closed = true;
        if shutdown.escalate_at.is_none() || !process.group_alive(false) {
            shutdown.latch.set();
            shared.shutdown = None;
        }
    }

    fn watch(
        &mut self,
        process: &Arc<ChildProcess>,
        receiver: &Receiver<Message>,
        closed: &Latch,
    ) -> NextAttempt {
        let mut process_closed = false;
        loop {
            let (shutdown_wait, transcript_wait) = {
                let run = Arc::clone(&self.run);
                let _gate = run.gate.enter();
                self.poll_transcript();
                (
                    self.tend_shutdown(process, Instant::now()),
                    self.transcript_wait(),
                )
            };
            if process_closed && shutdown_wait.is_none() && transcript_wait.is_none() {
                return None;
            }
            let wait = [shutdown_wait, transcript_wait]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(Duration::from_secs(3600));
            let message = match receiver.recv_timeout(wait) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    if process_closed {
                        Message::Wake
                    } else {
                        Message::Child(ChildEvent::Close(None))
                    }
                }
            };
            let Message::Child(event) = message else {
                continue;
            };
            let run = Arc::clone(&self.run);
            let _gate = run.gate.enter();
            match event {
                ChildEvent::Stdout(bytes) => self.on_stdout(&bytes),
                ChildEvent::Stderr(bytes) => self.on_stderr(&bytes),
                ChildEvent::Close(code) => {
                    process_closed = true;
                    let next = self.on_close(code);
                    closed.set();
                    self.shutdown_closed(process);
                    if next.is_some() {
                        return next;
                    }
                }
            }
        }
    }

    fn run(mut self) {
        let mut next = Some((true, false));
        while let Some((structured_output, probe)) = next.take() {
            next = self.run_attempt(structured_output, probe);
        }
    }
}

// ─── The provider ────────────────────────────────────────────────────────────────────────

/// The Codex backend: each run starts its own `codex exec` processes on a worker thread.
pub struct CodexSubprocessProvider {
    host: Host,
    clock: Arc<dyn Clock>,
}

impl CodexSubprocessProvider {
    /// The backend for `host`, on the system clock.
    pub fn new(host: Host) -> CodexSubprocessProvider {
        CodexSubprocessProvider::with_clock(host, Arc::new(SystemClock))
    }

    /// The backend for `host`, stamping tool activity and timing transcript flushes with
    /// `clock`.
    pub fn with_clock(host: Host, clock: Arc<dyn Clock>) -> CodexSubprocessProvider {
        CodexSubprocessProvider { host, clock }
    }
}

impl BackendProvider for CodexSubprocessProvider {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }

    fn label(&self) -> String {
        "Ubume".to_string()
    }

    fn description(&self) -> String {
        "Direct connection to the Codex neural network.".to_string()
    }

    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }

    fn auth_label(&self) -> String {
        "Authenticated via Codex".to_string()
    }

    fn status_message(&self) -> String {
        "Authentication is managed via Ubume.".to_string()
    }

    fn supports_models(&self, _model: &str) -> bool {
        true
    }

    /// Starts the run and returns the token that cancels it. Cancelling stops the current
    /// Codex process tree (politely, then by force after 1.5 seconds); the run control's
    /// latch is set once everything has stopped.
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let control = RunControl::new(handlers.as_ref());
        let run = Arc::new(Run {
            gate: Gate::default(),
            shared: Mutex::new(Shared::default()),
            handlers,
            control,
        });
        let request = ProviderChatRequest {
            model_descriptor: None,
            prompt: prompt.to_string(),
            prompt_policy: None,
            claude_command_path: None,
            antigravity_command_path: None,
            image_attachments: None,
            route: ProviderRoute {
                provider_id: ProviderId::Openai,
                model_id: options.runtime.model.clone(),
                backend_kind: ProviderBackendKind::CodexCliAuth,
                reasoning: None,
                local_backend: None,
            },
            runtime: options.runtime.clone(),
            workspace_root: options.workspace_root.clone(),
            project_instructions: Tri::Absent,
            local_config: Tri::Absent,
            resolved_local_agent_config: None,
            run_intent: None,
            approval_surface: None,
            conversation_history: options.conversation_history.clone(),
            local_context_checkpoint: None,
            local_harness_session: None,
            native_sessions: options.native_sessions.clone(),
            provider_config: None,
        };
        let resume_id = native_continuation(&request, ExternalSessionSource::Codex)
            .map(|reference| reference.session_id);

        // The first attempt starts at once.
        run.benchmark(BenchmarkEvent::ProviderPrepStart);

        let token = CancelToken::new();
        let cancelled = Arc::clone(&run);
        token.on_cancel(move || cancelled.cancel());

        let empty = match EmptyBuffers::new() {
            Ok(empty) => empty,
            Err(message) => {
                lock(&run.shared).done = true;
                run.control.finish();
                run.emit(ProviderEvent::Error {
                    message,
                    raw_output: Some(String::new()),
                    failure: None,
                });
                return Some(token);
            }
        };
        let worker = Worker {
            run,
            host: self.host.clone(),
            clock: Arc::clone(&self.clock),
            prompt: prompt.to_string(),
            options,
            request,
            resume_id,
            thread_id: None,
            productive: false,
            final_answer_observed: false,
            raw_output: empty.full.clone(),
            raw_stderr_output: empty.stderr.clone(),
            empty,
            attempt: Attempt::new(true, false),
        };
        let failed = Arc::clone(&worker.run);
        if thread::Builder::new()
            .name("ubume-codex-run".into())
            .spawn(move || worker.run())
            .is_err()
        {
            let _gate = failed.gate.enter();
            let first = !lock(&failed.shared).done;
            if first {
                lock(&failed.shared).done = true;
                failed.control.finish();
                failed.emit(ProviderEvent::Error {
                    message: "Could not start a thread for the Codex run.".to_string(),
                    raw_output: Some(String::new()),
                    failure: None,
                });
            }
        }
        Some(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_lets_its_holder_enter_again_and_others_wait() {
        let gate = Arc::new(Gate::default());
        let outer = gate.enter();
        let inner = gate.enter();
        drop(inner);
        let waiting = Arc::clone(&gate);
        let entered = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&entered);
        let other = thread::spawn(move || {
            let _held = waiting.enter();
            *lock(&flag) = true;
        });
        thread::sleep(Duration::from_millis(50));
        assert!(
            !*lock(&entered),
            "another thread waits while the gate is held"
        );
        drop(outer);
        other.join().unwrap();
        assert!(*lock(&entered));
    }

    #[test]
    fn termination_noise_and_unsupported_flags_are_recognized() {
        assert!(is_process_termination_noise(
            "  SUCCESS: The process with PID 1234 (child process of PID 99) has been terminated.  "
        ));
        assert!(!is_process_termination_noise(
            "SUCCESS: The process with PID x has been terminated."
        ));
        assert!(UNSUPPORTED_STRUCTURED_OUTPUT.is_match("error: Unexpected Argument '--x'"));
        assert!(!UNSUPPORTED_STRUCTURED_OUTPUT.is_match("all good"));
    }
}
