//! The CuPy route: a request/response bridge to a NumPy model run through CuPy. The worker
//! announces `{"type":"ready"}`, then answers each `{"type":"chat","id","prompt"}` line with
//! `{"type":"response","id","text"}` or an error carrying `message`. Lines it cannot parse
//! are ignored, and standard error is shown as load progress.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use indexmap::IndexMap;
use ubume_json::{Object, Value};

use super::js_json::{self, JsValue};
use super::worker::{
    self, Settle, Timer, Utf8Decoder, WorkerCallbacks, WorkerProcess, lock, spawn_failure,
};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::env::Env;
use crate::host::Host;
use crate::latch::Latch;
use crate::process::command_runner::sys::Signal;
use crate::provider_runtime::codexa_native_config::{exists, fs_path};
use crate::provider_runtime::types::ProviderChatRequest;
use crate::providers::run_control::RunControl;
use crate::providers::types::{BackendProgressUpdate, ProviderEvent, SharedRunHandlers};
use crate::session::conversation::format_conversation_history;
use crate::session::types::RunProgressSource;
use crate::version::channel::is_local_dev_channel;

/// How long the CuPy worker may take to load its checkpoint.
pub const CUPY_READY_TIMEOUT_MS: f64 = 60_000.0;

/// How long one prompt may wait for its answer.
pub const CUPY_GENERATION_TIMEOUT_MS: f64 = 180_000.0;

/// The most output the worker may leave unfinished on one line: more is a worker gone wrong,
/// and is stopped rather than buffered.
const MAX_CUPY_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Where the CuPy model and its worker live, from the environment or the built-in folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexaCupyConfig {
    /// The folder holding the NumPy model project.
    pub model_root: String,
    /// The Python interpreter: a path, or a name looked up on `PATH`.
    pub python: String,
    /// The worker script.
    pub bridge_script: String,
    pub checkpoint: String,
    pub tokenizer: String,
    /// The device name passed to the worker, `cuda` unless set.
    pub device: String,
}

/// Settles the CuPy paths from `CODEXA_CUPY_*` variables, falling back to a fixed folder
/// under the home directory.
pub fn resolve_codexa_cupy_config(host: &Host, env: &Env) -> CodexaCupyConfig {
    let flavor = host.flavor();
    let model_root = env
        .get_trimmed("CODEXA_CUPY_MODEL_ROOT")
        .map(str::to_string)
        .unwrap_or_else(|| host.join(&[&host.home, "Development", "2-Python", "32-LLM (NumPy)"]));
    let from_env = |name: &str| env.get_trimmed(name).map(str::to_string);
    CodexaCupyConfig {
        python: from_env("CODEXA_CUPY_PYTHON").unwrap_or_else(|| "python3".to_string()),
        bridge_script: flavor.join(&[&model_root, "scripts", "codexa_cupy_bridge.py"]),
        checkpoint: from_env("CODEXA_CUPY_CHECKPOINT").unwrap_or_else(|| {
            flavor.join(&[
                &model_root,
                "runs",
                "pretraining",
                "pretrain_250m_fineweb_followup_10m",
                "target_final.npz",
            ])
        }),
        tokenizer: from_env("CODEXA_CUPY_TOKENIZER").unwrap_or_else(|| {
            flavor.join(&[
                &model_root,
                "data",
                "tokenized",
                "general-fineweb-10m-v1",
                "tokenizer.json",
            ])
        }),
        device: from_env("CODEXA_CUPY_DEVICE").unwrap_or_else(|| "cuda".to_string()),
        model_root,
    }
}

/// The files the worker needs that are not there. The interpreter is only checked when it
/// is given as a path.
pub fn missing_cupy_paths(host: &Host, config: &CodexaCupyConfig) -> Vec<String> {
    let mut missing: Vec<String> = [&config.bridge_script, &config.checkpoint, &config.tokenizer]
        .into_iter()
        .filter(|path| !exists(host, path))
        .cloned()
        .collect();
    if config.python.contains('/') && !exists(host, &config.python) {
        missing.push(config.python.clone());
    }
    missing
}

type ReplyResult = Result<String, String>;

pub(super) struct CupyBridge {
    process: Option<Arc<WorkerProcess>>,
    ready: Settle<Result<JsValue, String>>,
    pending: Mutex<IndexMap<String, Arc<Settle<ReplyResult>>>>,
    timer: Mutex<Option<Timer>>,
}

impl CupyBridge {
    fn clear_timer(&self) {
        if let Some(timer) = lock(&self.timer).as_ref() {
            timer.clear();
        }
    }

    fn alive(&self) -> bool {
        self.process
            .as_ref()
            .is_some_and(|process| !process.killed() && process.exit_code().is_none())
    }
}

pub(super) struct CupyShared {
    pub(super) host: Host,
    clock: Arc<dyn Clock>,
    ready_timeout_ms: f64,
    generation_timeout_ms: f64,
    state: Mutex<CupyState>,
}

#[derive(Default)]
struct CupyState {
    bridge: Option<Arc<CupyBridge>>,
    sequence: u64,
}

impl CupyShared {
    pub(super) fn new(
        host: Host,
        clock: Arc<dyn Clock>,
        ready_timeout_ms: f64,
        generation_timeout_ms: f64,
    ) -> CupyShared {
        CupyShared {
            host,
            clock,
            ready_timeout_ms,
            generation_timeout_ms,
            state: Mutex::new(CupyState::default()),
        }
    }

    pub(super) fn loaded(&self) -> bool {
        lock(&self.state).bridge.is_some()
    }

    /// Stops whichever worker is loaded now: rejects its requests with `message` and asks it
    /// to end. Comes before its readiness is rejected, so that a run that goes on from there
    /// no longer finds it.
    pub(super) fn stop_bridge(&self, message: &str) {
        let Some(active) = lock(&self.state).bridge.take() else {
            return;
        };
        let pending: Vec<_> = lock(&active.pending).drain(..).map(|(_, p)| p).collect();
        for pending in pending {
            pending.settle(Err(message.to_string()));
        }
        if let Some(process) = active.process.as_ref()
            && !process.killed()
        {
            process.kill(Signal::Term);
        }
    }

    fn close(&self, active: &CupyBridge, how: String) {
        active.clear_timer();
        let message = format!("CuPy process exited ({how}).");
        self.stop_bridge(&message);
        active.ready.settle(Err(message));
    }

    fn start_bridge(
        self: &Arc<Self>,
        config: &CodexaCupyConfig,
        handlers: &SharedRunHandlers,
    ) -> Arc<CupyBridge> {
        if let Some(bridge) = lock(&self.state).bridge.clone()
            && bridge.alive()
        {
            return bridge;
        }
        let args: Vec<String> = [
            config.bridge_script.as_str(),
            "--checkpoint",
            &config.checkpoint,
            "--tokenizer",
            &config.tokenizer,
            "--device",
            &config.device,
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let mut env = self.host.env.clone();
        env.set("PYTHONUNBUFFERED", "1");
        let spawned = worker::spawn(
            &config.python,
            &args,
            fs_path(&self.host, &config.model_root),
            &env,
        );
        let (process, pipes, failure) = match spawned {
            Ok((process, pipes)) => (Some(process), Some(pipes), None),
            Err(error) => (None, None, Some(spawn_failure(&error, &config.python))),
        };
        let active = Arc::new(CupyBridge {
            process,
            ready: Settle::new(),
            pending: Mutex::new(IndexMap::new()),
            timer: Mutex::new(None),
        });
        lock(&self.state).bridge = Some(Arc::clone(&active));
        let timer = {
            let shared = Arc::clone(self);
            let target = Arc::clone(&active);
            Timer::start(self.ready_timeout_ms, move || {
                shared.stop_bridge("CuPy process stopped.");
                target.ready.settle(Err(
                    "CuPy timed out while loading the checkpoint.".to_string()
                ));
            })
        };
        *lock(&active.timer) = Some(timer);
        if let Some((message, code)) = failure {
            // The runtime reports a failed start as an error, then a close, in one turn.
            active.clear_timer();
            self.stop_bridge(&message);
            active.ready.settle(Err(message));
            self.close(&active, code.to_string());
            return active;
        }
        let (Some(process), Some(pipes)) = (active.process.clone(), pipes) else {
            return active;
        };
        let line_target = Arc::clone(&active);
        let line_shared = Arc::clone(self);
        let stderr_handlers = Arc::clone(handlers);
        let close_shared = Arc::clone(self);
        let close_target = Arc::clone(&active);
        let lines = Arc::new(Mutex::new(LineReader::default()));
        pipes.listen(
            &process,
            WorkerCallbacks {
                on_stdout: Box::new(move |chunk| {
                    let mut reader = lock(&lines);
                    if reader.push(chunk) > MAX_CUPY_LINE_BYTES {
                        drop(reader);
                        let message = "CuPy output exceeded maximum line limit.";
                        line_target.clear_timer();
                        line_shared.stop_bridge(message);
                        line_target.ready.settle(Err(message.to_string()));
                        return;
                    }
                    let complete = reader.take_lines();
                    drop(reader);
                    for line in complete {
                        handle_line(&line_target, &line);
                    }
                }),
                // A last line that never got its newline is not an answer.
                on_stdout_end: Box::new(|| {}),
                on_stderr: Box::new(move |chunk| {
                    let text = String::from_utf8_lossy(chunk);
                    let text = ubume_text::js::trim(&text);
                    if !text.is_empty() {
                        stderr_handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
                            id: "codexa-cupy-load".to_string(),
                            source: RunProgressSource::Stderr,
                            text: text.to_string(),
                        }));
                    }
                }),
                on_close: Box::new(move |code, signal| {
                    let how = signal
                        .or_else(|| code.map(|code| code.to_string()))
                        .unwrap_or_else(|| "unknown".to_string());
                    close_shared.close(&close_target, how);
                }),
            },
        );
        active
    }
}

/// Collects the worker's output and splits it at `\n` only (a `\r` stays in the line, where
/// JSON ignores it). The text is held until a whole chunk has been checked against the limit.
#[derive(Default)]
struct LineReader {
    decoder: Utf8Decoder,
    buffer: String,
}

impl LineReader {
    /// Adds a chunk; returns the bytes now held, counting the unfinished line and every line
    /// of this chunk not yet taken.
    fn push(&mut self, chunk: &[u8]) -> usize {
        let text = self.decoder.decode(chunk);
        self.buffer.push_str(&text);
        self.buffer.len()
    }

    /// Every finished line held, without its `\n`.
    fn take_lines(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Some(newline) = self.buffer.find('\n') {
            lines.push(self.buffer[..newline].to_string());
            self.buffer.drain(..=newline);
        }
        lines
    }
}

fn handle_line(active: &CupyBridge, line: &str) {
    let Ok(response) = js_json::parse(line) else {
        return;
    };
    // The reference reads `response.type` here, so a `null` line throws in its event
    // handler; it is ignored instead.
    if response == JsValue::Null {
        return;
    }
    if js_json::is_str(response.get("type"), "ready") {
        active.clear_timer();
        active.ready.settle(Ok(response));
        return;
    }
    let id = response.get("id");
    if !js_json::truthy(id) {
        return;
    }
    let Some(JsValue::String(id)) = id else {
        return;
    };
    let Some(request) = lock(&active.pending).shift_remove(id) else {
        return;
    };
    match response.get("text") {
        Some(JsValue::String(text)) if js_json::is_str(response.get("type"), "response") => {
            request.settle(Ok(text.clone()));
        }
        _ => {
            let message = if js_json::truthy(response.get("message")) {
                js_json::to_js_string(response.get("message"))
            } else {
                "CuPy returned an invalid response.".to_string()
            };
            request.settle(Err(message));
        }
    }
}

fn missing_message(missing: &[String]) -> String {
    format!("CuPy is missing required files:\n{}", missing.join("\n"))
}

fn send_prompt(
    shared: &Arc<CupyShared>,
    config: &CodexaCupyConfig,
    active: &Arc<CupyBridge>,
    prompt: &str,
    handlers: &SharedRunHandlers,
) -> ReplyResult {
    let ready = active.ready.wait()?;
    let device = match ready.get("device") {
        None | Some(JsValue::Null) => config.device.clone(),
        device => js_json::to_js_string(device),
    };
    handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
        id: "codexa-cupy-ready".to_string(),
        source: RunProgressSource::Stdout,
        text: format!("CuPy loaded on {device}"),
    }));
    let id = {
        let mut state = lock(&shared.state);
        state.sequence += 1;
        format!(
            "cupy-{}-{}",
            ubume_text::js::number_to_string(shared.clock.now_ms()),
            state.sequence
        )
    };
    let reply: Arc<Settle<ReplyResult>> = Arc::new(Settle::new());
    lock(&active.pending).insert(id.clone(), Arc::clone(&reply));
    let timer = {
        let reply = Arc::clone(&reply);
        let active = Arc::clone(active);
        let id = id.clone();
        Timer::start(shared.generation_timeout_ms, move || {
            lock(&active.pending).shift_remove(&id);
            reply.settle(Err("CuPy generation timed out.".to_string()));
        })
    };
    let mut line = Object::new();
    line.insert("type".into(), Value::String("chat".into()));
    line.insert("id".into(), Value::String(id));
    line.insert("prompt".into(), Value::String(prompt.to_string()));
    if let Some(process) = active.process.as_ref() {
        process.write(
            &format!("{}\n", ubume_json::stringify(&Value::Object(line))),
            None,
        );
    }
    let answer = reply.wait();
    timer.clear();
    answer
}

/// Starts one CuPy run. The worker is started at once, as the reference starts it before
/// its first wait; the answer is awaited on a worker thread.
pub(super) fn run(
    shared: &Arc<CupyShared>,
    request: &ProviderChatRequest,
    handlers: SharedRunHandlers,
) -> CancelToken {
    let control = RunControl::new(handlers.as_ref());
    if !is_local_dev_channel(&shared.host.env) {
        control.finish();
        handlers.event(ProviderEvent::error(
            "Codexa CuPy is only available on ubume-dev.",
        ));
        return CancelToken::new();
    }
    let canceled = Arc::new(AtomicBool::new(false));
    handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
        id: "codexa-cupy-route".to_string(),
        source: RunProgressSource::Stdout,
        text: if shared.loaded() {
            "Using loaded CuPy model"
        } else {
            "Loading CuPy checkpoint"
        }
        .to_string(),
    }));
    let prompt = match request.conversation_history.as_deref() {
        Some(history) if !history.is_empty() => format!(
            "Previous conversation:\n{}\n\nCurrent request:\n{}",
            format_conversation_history(history),
            request.prompt
        ),
        _ => request.prompt.clone(),
    };
    let config = resolve_codexa_cupy_config(&shared.host, &shared.host.env);
    let missing = missing_cupy_paths(&shared.host, &config);
    let started = if missing.is_empty() {
        Ok(shared.start_bridge(&config, &handlers))
    } else {
        Err(missing_message(&missing))
    };
    let work = control.track(Latch::new());
    {
        let shared = Arc::clone(shared);
        let canceled = Arc::clone(&canceled);
        let control = control.clone();
        thread::spawn(move || {
            let result = started
                .and_then(|active| send_prompt(&shared, &config, &active, &prompt, &handlers));
            if !canceled.load(Ordering::SeqCst) {
                match result {
                    Ok(text) => {
                        handlers.event(ProviderEvent::AssistantDelta(text.clone()));
                        handlers.event(ProviderEvent::FinalAnswerObserved(text.clone()));
                        handlers.event(ProviderEvent::Response(text));
                    }
                    Err(message) => handlers.event(ProviderEvent::error(message)),
                }
            }
            work.set();
            control.finish();
        });
    }
    let token = CancelToken::new();
    let shared = Arc::clone(shared);
    token.on_cancel(move || {
        control.finish();
        canceled.store(true, Ordering::SeqCst);
        shared.stop_bridge("CuPy request canceled.");
    });
    token
}

/// The message shown when CuPy files are missing, and the paths it lists.
pub(super) fn missing_report(host: &Host, config: &CodexaCupyConfig) -> Option<(String, String)> {
    let missing = missing_cupy_paths(host, config);
    (!missing.is_empty()).then(|| (missing_message(&missing), missing.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_at_a_newline_only_and_an_unfinished_line_waits() {
        let mut reader = LineReader::default();
        reader.push(b"a\nb\r\nc\rd");
        assert_eq!(reader.take_lines(), ["a", "b\r"]);
        reader.push(b"e\r\n");
        assert_eq!(reader.take_lines(), ["c\rde\r"]);
        reader.push(b"f");
        assert!(reader.take_lines().is_empty());
    }

    #[test]
    fn a_character_split_between_two_reads_stays_whole() {
        let mut reader = LineReader::default();
        let globe = "🌍".as_bytes();
        reader.push(&globe[..2]);
        reader.push(&globe[2..]);
        reader.push(b"\n");
        assert_eq!(reader.take_lines(), ["🌍"]);
    }

    #[test]
    fn the_held_size_counts_bytes_before_lines_are_taken() {
        let mut reader = LineReader::default();
        assert_eq!(reader.push("é\n".as_bytes()), 3);
        assert_eq!(reader.push(b"x\n"), 5);
        assert_eq!(reader.take_lines().len(), 2);
        assert_eq!(reader.push(b"y"), 1);
    }

    /// The reference reads a property of whatever the line parsed to, so a line that is the
    /// word `null` throws inside its line handler. Here the line is skipped and the worker
    /// stays usable.
    #[test]
    fn a_line_that_is_null_is_skipped() {
        let bridge = CupyBridge {
            process: None,
            ready: Settle::new(),
            pending: Mutex::new(IndexMap::new()),
            timer: Mutex::new(None),
        };
        let waiting = Arc::new(Settle::new());
        lock(&bridge.pending).insert("cupy-1".to_string(), Arc::clone(&waiting));

        handle_line(&bridge, "null");
        assert_eq!(lock(&bridge.pending).len(), 1);

        handle_line(&bridge, r#"{"type":"ready","device":"cuda"}"#);
        handle_line(
            &bridge,
            r#"{"type":"response","id":"cupy-1","text":"hello"}"#,
        );
        assert!(bridge.ready.wait().is_ok());
        assert_eq!(waiting.wait(), Ok("hello".to_string()));
    }
}
