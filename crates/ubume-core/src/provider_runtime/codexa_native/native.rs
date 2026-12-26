//! The PyTorch route: one worker process per loaded checkpoint, which proves the identity of
//! the checkpoint and tokenizer it loaded and streams each answer as numbered events.
//!
//! Protocol (`codexa-native-jsonl-v2`, one JSON object per line, every line carrying
//! `protocol`): the worker announces `ready` with the model id, both SHA-256 sums and a
//! context length of 2048, and may send `status` or `error` without an id while loading.
//! For each `chat` request it answers with events carrying the request id and a `sequence`
//! starting at 1: `context`, `status`, `delta` and finally `done`, or an `error`. Anything
//! else ends the worker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use indexmap::IndexMap;
use ubume_json::{Object, Value};
use ubume_text::js;

use super::js_json::{self, JsValue};
use super::worker::{
    self, Settle, Timer, Utf8Decoder, WorkerCallbacks, WorkerProcess, lock, spawn_failure,
    write_error_message,
};
use super::{CODEXA_PROTOCOL, native_complete_history};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::host::Host;
use crate::latch::Latch;
use crate::process::command_runner::sys::Signal;
use crate::provider_runtime::codexa_native_config::{
    CODEXA_TOKENIZER_SHA256, CodexaModel, CodexaNativeConfig, codexa_model, exists, fs_path,
    resolve_codexa_native_config_value, validate_codexa_generation_value,
    validate_codexa_options_value,
};
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderId, ProviderModelDiscoveryResult,
    RouteReadiness,
};
use crate::providers::run_control::RunControl;
use crate::providers::types::{
    BackendProgressUpdate, GenerationMetadata, ProcessLifecycleEvent, ProviderContextUsage,
    ProviderEvent, SharedRunHandlers,
};
use crate::session::types::RunProgressSource;
use crate::version::channel::is_local_dev_channel;
use crate::workspace::app_data::resolve_ubume_data_dir;

/// How long loading or one generation may take when the settings do not say.
pub(crate) const TIMEOUT_MS: f64 = 180_000.0;
/// The largest protocol line, in UTF-8 bytes, either way.
const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
/// How long a worker asked to stop has before it is killed.
const ESCALATION_MS: f64 = 5_000.0;
/// The largest diagnostics file that is still appended to.
const MAX_DIAGNOSTICS_BYTES: u64 = 1024 * 1024;

const ALREADY_GENERATING: &str =
    "Codexa is already generating; cancel or wait before sending another request.";

pub(super) struct NativeShared {
    pub(super) host: Host,
    clock: Arc<dyn Clock>,
    state: Mutex<NativeState>,
    /// Serializes diagnostics lines, which the reference writes from one thread.
    diagnostics: Mutex<()>,
}

struct NativeState {
    bridge: Option<Arc<NativeBridge>>,
    /// Set once the last worker asked to stop has closed.
    shutdown: Latch,
    request_sequence: u64,
    run_active: bool,
    configured_options: Option<Object>,
}

type EventResult = Result<JsValue, String>;

struct Pending {
    handlers: SharedRunHandlers,
    result: Arc<Settle<EventResult>>,
    sequence: f64,
    text: String,
    timer: Timer,
}

pub(super) struct NativeBridge {
    process: Option<Arc<WorkerProcess>>,
    key: String,
    model: &'static CodexaModel,
    /// The handlers of the run that started the worker; load progress and the exit go here.
    handlers: SharedRunHandlers,
    ready: Settle<EventResult>,
    pending: Mutex<IndexMap<String, Pending>>,
    closed: Latch,
    stopping: AtomicBool,
    startup_timer: Mutex<Option<Timer>>,
}

impl NativeBridge {
    fn clear_startup_timer(&self) {
        if let Some(timer) = lock(&self.startup_timer).as_ref() {
            timer.clear();
        }
    }

    fn reject_pending(&self, message: &str) {
        let pending: Vec<Pending> = lock(&self.pending).drain(..).map(|(_, p)| p).collect();
        for pending in pending {
            pending.timer.clear();
            pending.result.settle(Err(message.to_string()));
        }
    }
}

impl NativeShared {
    pub(super) fn new(host: Host, clock: Arc<dyn Clock>) -> NativeShared {
        NativeShared {
            host,
            clock,
            state: Mutex::new(NativeState {
                bridge: None,
                shutdown: Latch::already_set(),
                request_sequence: 0,
                run_active: false,
                configured_options: None,
            }),
            diagnostics: Mutex::new(()),
        }
    }

    pub(super) fn loaded(&self) -> bool {
        lock(&self.state).bridge.is_some()
    }

    pub(super) fn configured_options(&self) -> Option<Object> {
        lock(&self.state).configured_options.clone()
    }

    pub(super) fn set_configured_options(&self, options: Option<Object>) {
        lock(&self.state).configured_options = options;
    }

    /// Kills the loaded worker without waiting: what the reference does as the process exits.
    pub(super) fn terminate(&self) {
        let bridge = lock(&self.state).bridge.clone();
        if let Some(process) = bridge.and_then(|bridge| bridge.process.clone()) {
            process.kill(Signal::Term);
        }
    }

    /// Appends one line to the diagnostics file unless it has grown past its limit. Nothing
    /// here can fail a chat, and no prompt or generated text is written.
    fn diagnostic(&self, event: &str, fields: &[(&str, Option<JsValue>)]) {
        let _serial = lock(&self.diagnostics);
        let root = self
            .host
            .join(&[&resolve_ubume_data_dir(&self.host), "diagnostics"]);
        let root_path = fs_path(&self.host, &root);
        if crate::config::atomic_file::create_private_dir_all(&root_path).is_err() {
            return;
        }
        let path = self.host.join(&[&root, "codexa-native.jsonl"]);
        let path = fs_path(&self.host, &path);
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= MAX_DIAGNOSTICS_BYTES) {
            return;
        }
        let Some(time) = crate::time::to_iso_string(self.clock.now_ms()) else {
            return;
        };
        let mut line = Object::new();
        line.insert("time".into(), Value::String(time));
        line.insert("event".into(), Value::String(event.to_string()));
        for (key, value) in fields {
            if let Some(value) = value {
                line.insert((*key).to_string(), value.to_json());
            }
        }
        let text = format!("{}\n", ubume_json::stringify(&Value::Object(line)));
        if let Ok(mut file) = super::sys::open_private_append(&path) {
            use std::io::Write;
            let _ = file.write_all(text.as_bytes());
        }
    }

    /// Stops the loaded worker: rejects its readiness and every request with `message`,
    /// asks it to end and kills it if it has not closed five seconds later. With `only`,
    /// nothing happens unless that worker is the loaded one. Returns the latch that is set
    /// once the last stopped worker has closed.
    pub(super) fn unload(
        self: &Arc<Self>,
        message: &str,
        only: Option<&Arc<NativeBridge>>,
    ) -> Latch {
        let active = {
            let mut state = lock(&self.state);
            let Some(active) = state.bridge.clone() else {
                return state.shutdown.clone();
            };
            if only.is_some_and(|only| !Arc::ptr_eq(only, &active)) {
                return state.shutdown.clone();
            }
            state.bridge = None;
            state.shutdown = active.closed.clone();
            active
        };
        active.stopping.store(true, Ordering::SeqCst);
        active.ready.settle(Err(message.to_string()));
        active.reject_pending(message);
        self.diagnostic(
            "unload",
            &[("message", Some(JsValue::String(message.into())))],
        );
        if let Some(process) = active.process.clone() {
            process.kill(Signal::Term);
            let target = Arc::clone(&process);
            let escalation = Timer::start(ESCALATION_MS, move || {
                if target.exit_code().is_none() {
                    target.kill(Signal::Kill);
                }
            });
            active.closed.on_set(move || escalation.clear());
        }
        active.closed.clone()
    }

    /// A protocol or process failure: recorded, then the worker is stopped if it is still
    /// the loaded one.
    fn fail(self: &Arc<Self>, active: &Arc<NativeBridge>, message: &str) {
        self.diagnostic(
            "error",
            &[("message", Some(JsValue::String(message.into())))],
        );
        // The stop is recorded first: the run that waits for the worker reports the failure
        // only once the worker it finds stopping has closed.
        self.unload(message, Some(active));
        active.ready.settle(Err(message.to_string()));
    }

    /// The worker has exited and its output has ended. The exit is reported before whoever
    /// waits for the worker learns of it.
    fn close(&self, active: &Arc<NativeBridge>, code: Option<i64>, signal: Option<String>) {
        active.clear_startup_timer();
        let how = signal
            .unwrap_or_else(|| code.map_or_else(|| "null".to_string(), |code| code.to_string()));
        {
            let mut state = lock(&self.state);
            if state
                .bridge
                .as_ref()
                .is_some_and(|bridge| Arc::ptr_eq(bridge, active))
            {
                state.bridge = None;
            }
        }
        active
            .handlers
            .event(ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::Exit));
        let message = format!("Native Python process exited ({how}).");
        active.ready.settle(Err(message.clone()));
        active.reject_pending(&message);
        active.closed.set();
    }
}

/// `event.message || fallback`, as the message of the error it becomes.
fn message_or(value: Option<&JsValue>, fallback: &str) -> String {
    if js_json::truthy(value) {
        js_json::to_js_string(value)
    } else {
        fallback.to_string()
    }
}

fn progress(id: &str, text: String) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate {
        id: id.to_string(),
        source: RunProgressSource::Stdout,
        text,
    })
}

/// A JavaScript number as an unsigned count: negative and missing values become zero.
fn count(value: f64) -> u64 {
    if value.is_nan() || value <= 0.0 {
        0
    } else {
        value as u64
    }
}

/// One line of the worker's output. Events go to the handlers after every lock is released,
/// so a handler may cancel the run.
fn handle_line(
    shared: &Arc<NativeShared>,
    active: &Arc<NativeBridge>,
    line: &str,
    ready_received: &mut bool,
) -> Result<(), String> {
    let event = js_json::parse(line)?;
    let kind = match event.get("type") {
        Some(JsValue::String(kind))
            if js_json::truthy(Some(&event))
                && js_json::is_str(event.get("protocol"), CODEXA_PROTOCOL) =>
        {
            kind.clone()
        }
        _ => return Err("Invalid native protocol version or event.".to_string()),
    };
    let model = active.model;
    let id = event.get("id");
    if kind == "ready" {
        if *ready_received {
            return Err("Duplicate native readiness event.".to_string());
        }
        *ready_received = true;
        if !js_json::is_str(event.get("model_id"), model.id)
            || !js_json::is_str(event.get("checkpoint_sha256"), model.sha256)
            || !js_json::is_str(event.get("tokenizer_sha256"), CODEXA_TOKENIZER_SHA256)
            || !js_json::is_number(event.get("context_length"), 2048.0)
        {
            return Err("Native process loaded a different model or tokenizer.".to_string());
        }
        shared.diagnostic(
            "ready",
            &[
                ("modelId", Some(JsValue::String(model.id.into()))),
                (
                    "checkpointSha256",
                    Some(JsValue::String(model.sha256.into())),
                ),
                ("loadingSeconds", event.get("loading_seconds").cloned()),
                ("device", event.get("device").cloned()),
            ],
        );
        active.clear_startup_timer();
        active.ready.settle(Ok(event.clone()));
        return Ok(());
    }
    if !js_json::truthy(id) && kind == "status" {
        active.handlers.event(progress(
            "codexa-native-load",
            format!("Codexa: {}", js_json::to_js_string(event.get("stage"))),
        ));
        return Ok(());
    }
    if !js_json::truthy(id) && kind == "error" {
        return Err(message_or(event.get("message"), "Codexa startup failed."));
    }
    let key = js_json::to_js_string(id);
    let mut pending_map = lock(&active.pending);
    let Some(pending) = pending_map.get_mut(&key) else {
        return Err("Unexpected native request identity.".to_string());
    };
    if kind == "error" {
        return Err(message_or(
            event.get("message"),
            "Codexa generation failed.",
        ));
    }
    if !js_json::is_number(event.get("sequence"), pending.sequence + 1.0) {
        return Err("Native stream event order is invalid.".to_string());
    }
    pending.sequence += 1.0;
    let handlers = Arc::clone(&pending.handlers);
    match kind.as_str() {
        "delta" => {
            let Some(text) = event.get("text").and_then(JsValue::as_str) else {
                return Err("Invalid native text delta.".to_string());
            };
            pending.text.push_str(text);
            drop(pending_map);
            handlers.event(ProviderEvent::AssistantDelta(text.to_string()));
        }
        "context" => {
            let input_tokens = event.get("input_tokens");
            if !js_json::is_integer(input_tokens)
                || js_json::to_number(input_tokens) < 1.0
                || !js_json::is_number(event.get("context_length"), 2048.0)
            {
                return Err("Invalid native context accounting.".to_string());
            }
            drop(pending_map);
            let input = count(js_json::to_number(input_tokens));
            let dropped = js_json::to_number(event.get("dropped_turns")) > 0.0;
            handlers.event(ProviderEvent::ContextUsage(ProviderContextUsage {
                input_tokens: input,
                output_tokens: 0,
                context_tokens: input,
                context_window: Some(2048),
                exact: true,
                compacted: Some(dropped),
            }));
            if dropped {
                handlers.event(progress(
                    "codexa-native-context",
                    format!(
                        "Context: omitted {} oldest complete turns; 2048-token limit.",
                        js_json::to_js_string(event.get("dropped_turns"))
                    ),
                ));
            }
        }
        "status" => {
            drop(pending_map);
            handlers.event(progress(
                "codexa-native-stage",
                format!("Codexa: {}", js_json::to_js_string(event.get("stage"))),
            ));
        }
        "done" => {
            if !js_json::is_str(event.get("text"), &pending.text)
                || !js_json::is_str(event.get("model_id"), model.id)
                || !js_json::is_str(event.get("checkpoint_sha256"), model.sha256)
            {
                return Err(
                    "Native final output or model identity differs from the stream.".to_string(),
                );
            }
            let Some(done) = pending_map.shift_remove(&key) else {
                return Ok(());
            };
            drop(pending_map);
            done.timer.clear();
            done.result.settle(Ok(event.clone()));
        }
        _ => return Err("Unknown native protocol event.".to_string()),
    }
    Ok(())
}

/// What the synchronous start of a run decided about the worker.
enum BridgePlan {
    /// The loaded worker already runs this checkpoint.
    Reuse(Arc<NativeBridge>),
    /// A new worker is needed once the previous one, if any, has closed.
    Spawn {
        previous_closed: Latch,
        model: &'static CodexaModel,
        checkpoint: String,
        key: String,
    },
}

/// The paths a worker needs that are not there.
pub(super) fn missing_native_paths(host: &Host, config: &CodexaNativeConfig) -> Vec<String> {
    [&config.python, &config.bridge_script, &config.tokenizer]
        .into_iter()
        .filter(|path| path.is_empty() || !exists(host, path))
        .cloned()
        .collect()
}

fn plan_bridge(
    shared: &Arc<NativeShared>,
    config: &CodexaNativeConfig,
    model_id: &str,
) -> Result<BridgePlan, String> {
    let model = codexa_model(model_id);
    let checkpoint = config.checkpoints.get(model_id);
    let (Some(model), Some(checkpoint)) = (model, checkpoint) else {
        return Err("Select an available Codexa 934M checkpoint explicitly.".to_string());
    };
    if config.configuration_error.is_some()
        || !missing_native_paths(&shared.host, config).is_empty()
        || !exists(&shared.host, checkpoint)
    {
        return Err(config
            .configuration_error
            .clone()
            .unwrap_or_else(|| "Codexa runtime or selected checkpoint is missing.".to_string()));
    }
    let key = ubume_json::stringify(&Value::Array(
        [
            config.python.as_str(),
            config.bridge_script.as_str(),
            checkpoint.as_str(),
            model.sha256,
            config.tokenizer.as_str(),
            config.device.id(),
        ]
        .into_iter()
        .map(|part| Value::String(part.to_string()))
        .collect(),
    ));
    if let Some(bridge) = lock(&shared.state).bridge.clone()
        && bridge.key == key
        && !bridge.stopping.load(Ordering::SeqCst)
        && bridge
            .process
            .as_ref()
            .is_some_and(|process| process.exit_code().is_none())
    {
        return Ok(BridgePlan::Reuse(bridge));
    }
    let previous_closed = shared.unload("Codexa checkpoint changed.", None);
    Ok(BridgePlan::Spawn {
        previous_closed,
        model,
        checkpoint: checkpoint.clone(),
        key,
    })
}

fn spawn_bridge(
    shared: &Arc<NativeShared>,
    config: &CodexaNativeConfig,
    model: &'static CodexaModel,
    checkpoint: &str,
    key: String,
    handlers: &SharedRunHandlers,
    startup_timeout_ms: f64,
) -> Arc<NativeBridge> {
    let args: Vec<String> = [
        config.bridge_script.as_str(),
        "--protocol-version",
        "2",
        "--model-id",
        model.id,
        "--checkpoint",
        checkpoint,
        "--expected-checkpoint-sha256",
        model.sha256,
        "--tokenizer",
        config.tokenizer.as_str(),
        "--expected-tokenizer-sha256",
        CODEXA_TOKENIZER_SHA256,
        "--device",
        config.device.id(),
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let mut env = shared.host.env.clone();
    env.set("PYTHONUNBUFFERED", "1");
    let spawned = worker::spawn(
        &config.python,
        &args,
        fs_path(&shared.host, &config.model_root),
        &env,
    );
    handlers.event(ProviderEvent::ProcessLifecycle(
        ProcessLifecycleEvent::Spawned,
    ));
    let (process, pipes, failure) = match spawned {
        Ok((process, pipes)) => (Some(process), Some(pipes), None),
        Err(error) => (None, None, Some(spawn_failure(&error, &config.python))),
    };
    let active = Arc::new(NativeBridge {
        process,
        key,
        model,
        handlers: Arc::clone(handlers),
        ready: Settle::new(),
        pending: Mutex::new(IndexMap::new()),
        closed: Latch::new(),
        stopping: AtomicBool::new(false),
        startup_timer: Mutex::new(None),
    });
    lock(&shared.state).bridge = Some(Arc::clone(&active));
    let timer = {
        let shared = Arc::clone(shared);
        let target = Arc::clone(&active);
        Timer::start(startup_timeout_ms, move || {
            shared.fail(&target, "Codexa checkpoint loading timed out.");
        })
    };
    *lock(&active.startup_timer) = Some(timer);
    if let Some((message, code)) = failure {
        // The runtime reports a failed start as an error, then a close, in one turn.
        active.clear_startup_timer();
        shared.fail(
            &active,
            &format!("Native Python process could not start: {message}"),
        );
        shared.close(&active, Some(code), None);
        return active;
    }
    let (Some(process), Some(pipes)) = (active.process.clone(), pipes) else {
        return active;
    };
    let mut decoder = Utf8Decoder::default();
    let mut buffer = String::new();
    let mut oversized = false;
    let mut ready_received = false;
    let reader_shared = Arc::clone(shared);
    let reader_active = Arc::clone(&active);
    let close_shared = Arc::clone(shared);
    let close_active = Arc::clone(&active);
    pipes.listen(
        &process,
        WorkerCallbacks {
            on_stdout: Box::new(move |chunk| {
                // Once over the limit the buffer never empties again, so no later line is
                // read; the failure is reported once, as the reference's runtime does when
                // it hands over the waiting output in one chunk.
                if oversized {
                    return;
                }
                buffer.push_str(&decoder.decode(chunk));
                if buffer.len() > MAX_EVENT_BYTES {
                    oversized = true;
                    buffer = String::new();
                    reader_shared.fail(&reader_active, "Oversized native protocol event.");
                    return;
                }
                while let Some(newline) = buffer.find('\n') {
                    let line: String = buffer.drain(..=newline).collect();
                    let line = &line[..line.len() - 1];
                    if let Err(message) =
                        handle_line(&reader_shared, &reader_active, line, &mut ready_received)
                    {
                        reader_shared.fail(&reader_active, &message);
                        return;
                    }
                }
            }),
            on_stdout_end: Box::new(|| {}),
            // Diagnostics stay local; arbitrary standard error is never shown.
            on_stderr: Box::new(|_| {}),
            on_close: Box::new(move |code, signal| close_shared.close(&close_active, code, signal)),
        },
    );
    active
}

/// What the synchronous start of a run settled.
struct Prepared {
    /// The saved settings, checked: every setting the run reads has its proper type.
    options: Option<Object>,
    /// The generation settings with the preset's defaults filled in and any extra keys kept.
    generation: Object,
    config: CodexaNativeConfig,
    plan: BridgePlan,
}

#[derive(Default)]
struct RunFlags {
    canceled: AtomicBool,
    completed: AtomicBool,
    claimed: AtomicBool,
}

fn prepare(
    shared: &Arc<NativeShared>,
    request: &ProviderChatRequest,
    flags: &RunFlags,
) -> Result<Prepared, String> {
    {
        let mut state = lock(&shared.state);
        if state.run_active {
            return Err(ALREADY_GENERATING.to_string());
        }
        state.run_active = true;
    }
    flags.claimed.store(true, Ordering::SeqCst);
    if !is_local_dev_channel(&shared.host.env) {
        return Err("Codexa Native is only available on ubume-dev.".to_string());
    }
    if request
        .image_attachments
        .as_ref()
        .is_some_and(|images| !images.is_empty())
    {
        return Err("Codexa does not support image attachments or tools.".to_string());
    }
    let options = request
        .provider_config
        .as_ref()
        .and_then(|config| config.codexa_native.clone());
    let saved = options.clone().map(Value::Object);
    validate_codexa_options_value(saved.as_ref())?;
    let generation = validate_codexa_generation_value(
        options
            .as_ref()
            .and_then(|options| options.get("generation")),
    )?;
    let config = resolve_codexa_native_config_value(&shared.host, &shared.host.env, saved.as_ref());
    let plan = plan_bridge(shared, &config, &request.route.model_id)?;
    Ok(Prepared {
        options,
        generation,
        config,
        plan,
    })
}

/// The decoding settings sent to the worker: the generation without its preset, numbers
/// written as JavaScript writes them.
fn generation_object(generation: &Object) -> Object {
    let mut decoding = generation.clone();
    decoding.shift_remove("preset");
    decoding
}

/// A whole number of milliseconds from the checked settings.
fn saved_millis(options: Option<&Object>, key: &str) -> Option<f64> {
    options
        .and_then(|options| options.get(key))
        .and_then(Value::as_f64)
}

fn number_field(response: &JsValue, key: &str) -> f64 {
    js_json::to_number(response.get(key))
}

fn optional_number(response: &JsValue, key: &str) -> Option<f64> {
    response.get(key).and_then(JsValue::as_number)
}

fn generate(
    shared: &Arc<NativeShared>,
    request: &ProviderChatRequest,
    handlers: &SharedRunHandlers,
    flags: &RunFlags,
    abort: &CancelToken,
    prepared: Prepared,
) -> Result<(), String> {
    let Prepared {
        options,
        generation,
        config,
        plan,
    } = prepared;
    let model_id = &request.route.model_id;
    // One of the three preset names: the check accepts nothing else.
    let preset = generation
        .get("preset")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let active = match plan {
        BridgePlan::Reuse(bridge) => bridge,
        BridgePlan::Spawn {
            previous_closed,
            model,
            checkpoint,
            key,
        } => {
            previous_closed.wait();
            if abort.is_cancelled() {
                return Err("Codexa loading canceled.".to_string());
            }
            let startup = saved_millis(options.as_ref(), "startupTimeoutMs").unwrap_or(TIMEOUT_MS);
            spawn_bridge(shared, &config, model, &checkpoint, key, handlers, startup)
        }
    };
    let ready = active.ready.wait()?;
    let device = match ready.get("device") {
        None | Some(JsValue::Null) => config.device.id().to_string(),
        device => js_json::to_js_string(device),
    };
    handlers.event(progress(
        "codexa-native-ready",
        format!("{model_id} loaded on {device}; {preset} preset.",),
    ));
    if flags.canceled.load(Ordering::SeqCst) {
        shared.unload("Codexa loading canceled.", None).wait();
        return Ok(());
    }
    if !lock(&active.pending).is_empty() {
        return Err(ALREADY_GENERATING.to_string());
    }
    let id = {
        let mut state = lock(&shared.state);
        state.request_sequence += 1;
        format!("native-{}", state.request_sequence)
    };
    let history = native_complete_history(request.conversation_history.as_deref().unwrap_or(&[]));
    if history.omitted > 0 {
        handlers.event(progress(
            "codexa-native-incomplete-history",
            format!(
                "Context: omitted {} incomplete messages from failed or unanswered turns.",
                history.omitted
            ),
        ));
    }
    let message = |role: &str, content: &str| {
        let mut message = Object::new();
        message.insert("role".into(), Value::String(role.into()));
        message.insert("content".into(), Value::String(content.into()));
        Value::Object(message)
    };
    let mut messages: Vec<Value> = Vec::new();
    if let Some(system) = options
        .as_ref()
        .and_then(|options| options.get("systemPrompt"))
        .and_then(Value::as_str)
        .filter(|system| !system.is_empty())
    {
        messages.push(message("system", system));
    }
    for item in &history.messages {
        messages.push(message(&item.role, &item.content));
    }
    messages.push(message("user", &request.prompt));
    let decoding = generation_object(&generation);
    let result: Arc<Settle<EventResult>> = Arc::new(Settle::new());
    let timer = {
        let shared = Arc::clone(shared);
        let limit = saved_millis(options.as_ref(), "generationTimeoutMs").unwrap_or(TIMEOUT_MS);
        Timer::start(limit, move || {
            shared.unload("Codexa generation timed out.", None);
        })
    };
    lock(&active.pending).insert(
        id.clone(),
        Pending {
            handlers: Arc::clone(handlers),
            result: Arc::clone(&result),
            sequence: 0.0,
            text: String::new(),
            timer: timer.clone(),
        },
    );
    let mut payload = Object::new();
    payload.insert("protocol".into(), Value::String(CODEXA_PROTOCOL.into()));
    payload.insert("type".into(), Value::String("chat".into()));
    payload.insert("id".into(), Value::String(id.clone()));
    payload.insert("messages".into(), Value::Array(messages));
    payload.insert("generation".into(), Value::Object(decoding.clone()));
    let payload = format!("{}\n", ubume_json::stringify(&Value::Object(payload)));
    if payload.len() > MAX_EVENT_BYTES {
        timer.clear();
        lock(&active.pending).shift_remove(&id);
        result.settle(Err(
            "Codexa request exceeds the 2 MiB protocol limit.".to_string()
        ));
    } else if let Some(process) = active.process.as_ref() {
        let shared = Arc::clone(shared);
        process.write(
            &payload,
            Some(Box::new(move |error| {
                if let Some(error) = error {
                    shared.unload(
                        &format!("Native stdin failed: {}", write_error_message(&error)),
                        None,
                    );
                }
            })),
        );
    }
    let response = result.wait()?;
    if flags.canceled.load(Ordering::SeqCst) {
        return Ok(());
    }
    flags.completed.store(true, Ordering::SeqCst);
    shared.diagnostic(
        "done",
        &[
            ("modelId", Some(JsValue::String(model_id.clone()))),
            ("finishReason", response.get("finish_reason").cloned()),
            (
                "terminationCause",
                response.get("termination_cause").cloned(),
            ),
            ("tokens", response.get("generated_tokens").cloned()),
            ("elapsedSeconds", response.get("elapsed_seconds").cloned()),
        ],
    );
    let text = js_json::to_js_string(response.get("text"));
    let first_token = match response.get("first_token_seconds") {
        Some(JsValue::Null) => None,
        value => Some(js_json::to_number(value)),
    };
    let input_tokens = number_field(&response, "input_tokens");
    let generated_tokens = number_field(&response, "generated_tokens");
    handlers.event(ProviderEvent::GenerationMetadata(Box::new(
        GenerationMetadata {
            provider_id: "codexa-native".to_string(),
            model_id: model_id.clone(),
            checkpoint_sha256: js_json::to_js_string(response.get("checkpoint_sha256")),
            preset: preset.to_string(),
            finish_reason: js_json::to_js_string(response.get("finish_reason")),
            termination_cause: js_json::to_js_string(response.get("termination_cause")),
            generated_tokens: count(generated_tokens),
            elapsed_seconds: number_field(&response, "elapsed_seconds"),
            first_token_seconds: first_token,
            tokens_per_second: number_field(&response, "tokens_per_second"),
            raw_output: text.clone(),
            generation: decoding,
            loading_seconds: optional_number(&ready, "loading_seconds"),
            gpu_peak_allocated_bytes: optional_number(&response, "gpu_peak_allocated_bytes")
                .map(count),
            gpu_peak_reserved_bytes: optional_number(&response, "gpu_peak_reserved_bytes")
                .map(count),
            host_peak_bytes: optional_number(&response, "VmHWM").map(count),
        },
    )));
    handlers.event(ProviderEvent::ContextUsage(ProviderContextUsage {
        input_tokens: count(input_tokens),
        output_tokens: count(generated_tokens),
        context_tokens: count(input_tokens + generated_tokens),
        context_window: Some(2048),
        exact: true,
        compacted: None,
    }));
    handlers.event(progress(
        "codexa-native-complete",
        format!(
            "{model_id} · {} · {} tokens · {} tok/s",
            js_json::to_js_string(response.get("termination_cause")),
            js_json::to_js_string(response.get("generated_tokens")),
            js::to_fixed(number_field(&response, "tokens_per_second"), 1)
        ),
    ));
    if js::trim(&text).is_empty() {
        handlers.event(ProviderEvent::error(
            "Codexa stopped without visible answer text; the raw empty result is recorded in generation metadata.",
        ));
        return Ok(());
    }
    handlers.event(ProviderEvent::FinalAnswerObserved(text.clone()));
    handlers.event(ProviderEvent::Response(text));
    Ok(())
}

/// Starts one native run: claims the route, settles the worker plan at once as the
/// reference does before its first wait, and generates on a worker thread.
pub(super) fn run(
    shared: &Arc<NativeShared>,
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
) -> CancelToken {
    let control = RunControl::new(handlers.as_ref());
    let flags = Arc::new(RunFlags::default());
    let abort = CancelToken::new();
    let prepared = prepare(shared, &request, &flags);
    let work = control.track(Latch::new());
    {
        let shared = Arc::clone(shared);
        let flags = Arc::clone(&flags);
        let abort = abort.clone();
        let control = control.clone();
        thread::spawn(move || {
            let result = prepared.and_then(|prepared| {
                generate(&shared, &request, &handlers, &flags, &abort, prepared)
            });
            if let Err(message) = result {
                if flags.claimed.load(Ordering::SeqCst) {
                    let shutdown = lock(&shared.state).shutdown.clone();
                    shutdown.wait();
                }
                if !flags.canceled.load(Ordering::SeqCst) {
                    handlers.event(ProviderEvent::error(message));
                }
            }
            if flags.claimed.load(Ordering::SeqCst) {
                lock(&shared.state).run_active = false;
            }
            work.set();
            control.finish();
        });
    }
    let token = CancelToken::new();
    let shared = Arc::clone(shared);
    token.on_cancel(move || {
        if flags.completed.load(Ordering::SeqCst) {
            return;
        }
        flags.canceled.store(true, Ordering::SeqCst);
        abort.cancel();
        if flags.claimed.load(Ordering::SeqCst) {
            let stopping = shared.unload("Codexa generation canceled.", None);
            control.track(stopping);
        }
    });
    token
}

/// The discovery result while the route is not on the development channel.
pub(super) fn discovery_unavailable(
    message: &str,
    provider: ProviderId,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::NotConfigured,
        provider_id: provider,
        backend_kind: ProviderBackendKind::Unavailable,
        models: Vec::new(),
        message: Some(message.to_string()),
        diagnostics: None,
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;
    use crate::clock::SystemClock;
    use crate::env::{Env, Platform};
    use crate::providers::types::{RunHandlers, ToolApprovalRequest, ToolApprovalResult};

    /// Takes a while over each report, so that whatever does not wait for it comes first.
    struct SlowHandlers(Arc<Mutex<Vec<&'static str>>>);

    impl RunHandlers for SlowHandlers {
        fn event(&self, _event: ProviderEvent) {
            thread::sleep(Duration::from_millis(50));
            lock(&self.0).push("exit reported");
        }

        fn tool_approval(&self, _: ToolApprovalRequest, _: &CancelToken) -> ToolApprovalResult {
            unreachable!("a worker that ends asks for nothing")
        }
    }

    /// A loaded worker without a process, what happens to it in order, and a message once the
    /// run that waits for it to become ready goes on.
    struct Loaded {
        _home: tempfile::TempDir,
        shared: Arc<NativeShared>,
        active: Arc<NativeBridge>,
        order: Arc<Mutex<Vec<&'static str>>>,
        went_on: Receiver<()>,
    }

    fn loaded() -> Loaded {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().to_str().unwrap();
        let host = Host::new(Platform::current(), Env::default(), folder, folder);
        let shared = Arc::new(NativeShared::new(host, Arc::new(SystemClock)));
        let order = Arc::new(Mutex::new(Vec::new()));
        let active = Arc::new(NativeBridge {
            process: None,
            key: String::new(),
            model: codexa_model("codexa-934m-base").unwrap(),
            handlers: Arc::new(SlowHandlers(Arc::clone(&order))),
            ready: Settle::new(),
            pending: Mutex::new(IndexMap::new()),
            closed: Latch::new(),
            stopping: AtomicBool::new(false),
            startup_timer: Mutex::new(None),
        });
        lock(&shared.state).bridge = Some(Arc::clone(&active));
        let (send, went_on) = channel();
        let (waiting, steps) = (Arc::clone(&active), Arc::clone(&order));
        thread::spawn(move || {
            assert!(waiting.ready.wait().is_err());
            lock(&steps).push("run went on");
            let _ = send.send(());
        });
        Loaded {
            _home: home,
            shared,
            active,
            order,
            went_on,
        }
    }

    #[test]
    fn a_failed_worker_is_stopping_before_the_run_goes_on() {
        let case = loaded();
        let state = lock(&case.shared.state);
        let (shared, active) = (Arc::clone(&case.shared), Arc::clone(&case.active));
        let failing = thread::spawn(move || shared.fail(&active, "broken"));
        // The stop cannot be recorded while the state is held here.
        let early = case.went_on.recv_timeout(Duration::from_millis(200));
        assert!(early.is_err(), "the run went on before the stop was known");
        drop(state);
        case.went_on.recv_timeout(Duration::from_secs(10)).unwrap();
        failing.join().unwrap();
        assert!(!lock(&case.shared.state).shutdown.is_set());
    }

    #[test]
    fn the_exit_of_a_worker_is_reported_before_the_run_goes_on() {
        let case = loaded();
        case.shared.close(&case.active, Some(1), None);
        case.went_on.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(*lock(&case.order), ["exit reported", "run went on"]);
    }

    /// The reference carries whatever number the worker sends. Counts here are whole and never
    /// negative: a fraction loses its fractional part, and a negative or missing value is zero.
    #[test]
    fn a_count_the_worker_sends_becomes_a_whole_number_of_at_least_zero() {
        assert_eq!(count(7.0), 7);
        assert_eq!(count(2.9), 2);
        assert_eq!(count(-3.0), 0);
        assert_eq!(count(f64::NAN), 0);
        assert_eq!(count(f64::INFINITY), u64::MAX);
    }
}
