//! The persistent local harness process and the run it is serving. Starts the harness with
//! its profile, resumes or flushes sessions, answers tool policy, approval and browser
//! requests, continues turns that ran out of output and shuts the harness down. A replaced
//! child or a finished run can never affect its successor.
//!
//! Threads stand in for the reference's promises: one reader per child stream, a thread per
//! incoming request, and the caller's thread blocked on the run's outcome. Reports reach the
//! run's handlers in order and never while the runtime's state is locked.

pub(crate) mod child;
mod images;
pub mod transport;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::Duration;

use ubume_json::{Object, Value, json};
use ubume_text::js;

use self::child::{ChildExit, ChildPipes, HarnessChild, ProgramChild, Signal};
use self::transport::{HarnessTransport, LineTransport, RequestOptions, request_blocking};
use super::bridge_policy::{action_signature, decide_tool_policy, normalized_args, paths_from};
use super::config::{
    HARNESS_MAX_RSS_BYTES, HARNESS_VERSION, HarnessConfig, INTERNAL_PROVIDER, build_harness_env,
    hash_json, history_values, local_config, model_config, process_settings,
    resolve_harness_config, resolve_harness_sandbox_mode, route_fingerprint, sanitized_endpoint,
    secret_fingerprint, session_fits, transcript_hash,
};
use super::messages::{
    HarnessError, abort_error, describe_local_route, format_tokens, harness_memory_limit_message,
    redact_stderr,
};
use super::notifications::{
    CallKey, HarnessRunState, HarnessUsage, KnownToolCall, NotificationProcess, route_notification,
};
use super::profile::{ensure_harness_home, prepare_session_scratch};
use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis, SystemClock};
use crate::computer_use::browser::tools::{
    browser_description, is_browser_interaction, is_browser_tool, is_truthy, js_string,
    validate_browser_arguments,
};
use crate::computer_use::browser::{
    BrowserBackend, BrowserManager, is_loopback_url, same_identity,
};
use crate::computer_use::capability::{
    CapabilityStatus, ComputerUseCapability, resolve_browser_capability,
};
use crate::computer_use::types::{BrowserToolName, ComputerUsePolicy, ComputerUseRequest};
use crate::config::runtime_types::{ResolvedApprovalPolicy, ResolvedSandboxMode};
use crate::env::{Env, Platform};
use crate::host::Host;
use crate::latch::Latch;
use crate::perf::{Channel, trace};
use crate::provider_runtime::execution::ExecutionDiagnostic;
use crate::provider_runtime::types::ProviderChatRequest;
use crate::providers::tool_approval::{selected_tool_approval_action, tool_approval_request_id};
use crate::providers::types::{
    BackendProgressUpdate, ProcessLifecycleEvent, ProviderEvent, ProviderEventKind,
    SharedRunHandlers, ToolApprovalDecision, ToolApprovalKind, ToolApprovalRequest,
};
use crate::session::types::RunProgressSource;
use crate::time::to_iso_string;
use crate::workspace::conversation_store::LocalHarnessSessionMetadata;
use crate::workspace::scratch_dir::{
    ensure_session_scratch_dir, remove_unused_session_scratch_dir,
};

pub use self::images::{MAX_IMAGES_PER_MESSAGE, build_local_harness_prompt_content_blocks};

/// How often the harness's resident memory is checked on Linux.
const HARNESS_MEMORY_POLL: Duration = Duration::from_millis(500);

/// This program, to be started again.
pub fn own_program(env: &Env) -> Result<&str, String> {
    env.get("UBUME_RELAUNCH_EXECUTABLE")
        .ok_or_else(|| "The path of the ubume program is not known.".to_string())
}

/// The argument that makes this program serve as the local runtime instead of starting the
/// application.
pub const NATIVE_RUNTIME_ARGUMENT: &str = "--ubume-local-runtime";

/// Tells the native runtime the model's protocol. The harness reads it from its profile.
pub const PROTOCOL_ENV: &str = "UBUME_DSH_PROTOCOL";

/// How long a request to the harness may take before it fails.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the harness has to acknowledge a shutdown or a session close.
const GRACE: Duration = Duration::from_millis(1_500);

/// The most stderr kept for failure messages, in UTF-16 units.
const STDERR_LIMIT: i64 = 12_000;

/// The resident memory of process `pid` from `/proc/<pid>/status`, in bytes.
fn read_linux_process_rss_bytes(pid: u32) -> Option<f64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|line| {
        let rest = line.strip_prefix("VmRSS:")?;
        let digits = rest.trim_start().strip_suffix(" kB")?;
        let spaced = rest.len() > rest.trim_start().len();
        (spaced && !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| digits.parse::<f64>().ok())
            .flatten()
            .map(|kib| kib * 1024.0)
    })
}

/// Runs one request in the harness, and owns the harness process between requests.
pub trait LocalHarnessRunner: Send + Sync {
    /// Runs one request; the app runs one at a time. Saved state is resumed only when it
    /// matches. Success waits until the session is durably saved; cancellation or failure
    /// invalidates the session.
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError>;

    /// Stops polling and browser work, asks the harness to shut down and waits until it has
    /// exited.
    fn shutdown(&self);

    /// Tears the transport and browser down at once and escalates to a kill later, without
    /// waiting for the harness to exit.
    fn terminate(&self);

    /// Drops a saved session's browser and harness state; a no-op where unsupported.
    fn close_session(&self, _session_id: &str) -> Result<(), HarnessError> {
        Ok(())
    }

    /// The real harness process behind this runner, when it is one.
    fn harness_process(&self) -> Option<&LocalHarnessProcess> {
        None
    }
}

/// A browser action allowed, or awaiting approval, for one call.
#[derive(Debug, Clone)]
struct BrowserGrant {
    /// Tells this grant from a later one for the same call.
    id: u64,
    session_id: String,
    digest: String,
    identity: Option<Value>,
    description: String,
    allowed: bool,
}

/// The current child and the number that identifies it.
struct ChildSlot {
    id: u64,
    child: Arc<dyn HarnessChild>,
}

/// Makes the browser backend for a capability.
pub(crate) type BrowserFactory =
    Box<dyn Fn(Option<ComputerUseCapability>) -> Arc<dyn BrowserBackend> + Send + Sync>;

/// Starts the harness child: the executable, its arguments, the working folder, the child's
/// environment and the host's. Returns the child and its pipes.
pub(crate) type Spawner = Box<
    dyn Fn(&str, &[String], &str, &Env, &Env) -> Result<(Arc<ProgramChild>, ChildPipes), String>
        + Send
        + Sync,
>;

struct State {
    browser: Arc<dyn BrowserBackend>,
    browser_grants: HashMap<String, BrowserGrant>,
    grant_counter: u64,
    browser_calls: HashMap<String, CancelToken>,
    child: Option<ChildSlot>,
    child_counter: u64,
    transport: Option<Arc<dyn HarnessTransport>>,
    fingerprint: String,
    active: Option<HarnessRunState>,
    run_counter: u64,
    stderr: String,
    redactions: Vec<String>,
    dsh_home: String,
    memory_poll: Option<CancelToken>,
    failed_session_cleanup: Latch,
    /// Where startup hears that its child exited before `initialize` answered.
    startup: Option<(u64, mpsc::Sender<Result<(), String>>)>,
    /// Approval prompts still open for the active run, withdrawn when it ends.
    approval_prompts: Vec<CancelToken>,
    /// Reports waiting to reach their handlers, in order.
    outbox: VecDeque<(SharedRunHandlers, ProviderEvent)>,
}

struct Inner {
    host: Host,
    clock: Arc<dyn Clock>,
    browser_factory: BrowserFactory,
    spawner: Spawner,
    state: Mutex<State>,
    deliver_lock: Mutex<()>,
}

/// One reusable harness child and the one run it serves at a time. Identity checks on the
/// child and the run keep stale callbacks from touching their replacements; callers wait for
/// cleanup or shutdown before handing the runner to the next run.
#[derive(Clone)]
pub struct LocalHarnessProcess {
    inner: Arc<Inner>,
}

/// The state, locked, with the runtime around it.
struct Ctx<'a> {
    inner: &'a Arc<Inner>,
    state: &'a mut State,
}

/// The answer to a bridge request that no active run owns.
fn unowned_reply(method: &str) -> Value {
    match method {
        "approval/request" => outcome("rejected"),
        "browser/execute" => browser_error(
            "BROWSER_PERMISSION_DENIED",
            "No active Local run owns this browser call.",
        ),
        _ => deny("No active Ubume Local run owns this tool call."),
    }
}

fn browser_error(code: &str, message: &str) -> Value {
    json!({ "ok": false, "error": { "code": code, "message": message } })
}

fn deny(reason: &str) -> Value {
    json!({ "kind": "deny", "reason": reason })
}

fn outcome(value: &str) -> Value {
    json!({ "outcome": value })
}

fn progress(id: &str, source: RunProgressSource, text: String) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate {
        id: id.to_string(),
        source,
        text,
    })
}

/// JavaScript's `Number(text)`.
fn js_number_from_text(text: &str) -> f64 {
    let trimmed = js::trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = trimmed.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |value| value as f64);
        }
    }
    let numeric = trimmed
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-'));
    if numeric {
        trimmed.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// JavaScript's `Number(value)` for a JSON value.
pub(crate) fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => js_number_from_text(text),
        Value::Array(_) => js_number_from_text(&js_string(value)),
        Value::Object(_) => f64::NAN,
    }
}

/// The usage the harness reported, as the context meter counts it: input including cached
/// reads and writes, plus output. `None` when the report has no token counts, so a failed
/// request never resets the meter.
pub fn normalize_usage(usage: &Object, request: &ProviderChatRequest) -> Option<HarnessUsage> {
    let count = |key: &str| usage.get(key).and_then(Value::as_f64);
    if count("inputTokens").is_none() && count("outputTokens").is_none() {
        return None;
    }
    let input_tokens = ["inputTokens", "cacheReadTokens", "cacheWriteTokens"]
        .iter()
        .map(|key| count(key).filter(|value| *value >= 0.0).unwrap_or(0.0))
        .sum::<f64>();
    let output_tokens = count("outputTokens").unwrap_or(0.0);
    let context_window = request
        .resolved_local_agent_config
        .as_ref()
        .map(|resolved| resolved.context_window as f64)
        .or_else(|| {
            model_config(local_config(request), &request.route.model_id)
                .and_then(|model| model.context_length)
                .map(|length| length as f64)
        });
    Some(HarnessUsage {
        input_tokens,
        output_tokens,
        context_tokens: input_tokens + output_tokens,
        context_window,
        exact: true,
    })
}

/// The prompt text that opens or continues a session: the scratch note, the browser note and
/// the conversation, blank-line separated. A fresh session with history gets the visible
/// history restored ahead of the prompt.
pub fn harness_prompt_text(
    request: &ProviderChatRequest,
    resumed: bool,
    scratch_note: Option<&str>,
    browser_note: &str,
) -> String {
    let history = request.conversation_history.as_deref().unwrap_or_default();
    let conversation =
        if !resumed && !history.is_empty() {
            let mut lines = vec![
            "Ubume restored the following visible conversation into a new Local Harness session."
                .to_string(),
            "Treat it as prior dialogue; prior ephemeral tool state is unavailable.".to_string(),
            String::new(),
        ];
            lines.extend(history.iter().map(|message| {
                format!("{}: {}", message.role.id().to_uppercase(), message.content)
            }));
            lines.push(String::new());
            lines.push(format!("USER: {}", request.prompt));
            lines.join("\n")
        } else {
            request.prompt.clone()
        };
    [
        scratch_note.unwrap_or(""),
        browser_note,
        conversation.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n")
}

/// The note on browser tools for a session whose browser state is new.
pub fn browser_note(capability: &ComputerUseCapability) -> String {
    if capability.status == CapabilityStatus::Available {
        "Browser state is ephemeral. Use browser_open to initialize it; previous browser references and logins are unavailable. Browser interaction tools follow Ubume permissions; network-off permits localhost only.".to_string()
    } else {
        format!("Browser tools unavailable: {}", capability.reason)
    }
}

/// The continuation prompt after an output window ran out: a corrective one when the window
/// produced only reasoning.
pub fn continuation_prompt(reasoning_only: bool) -> String {
    let lines: &[&str] = if reasoning_only {
        &[
            "Your previous turn ran out of output budget while reasoning and produced no answer.",
            "Do not restart the analysis. Keep reasoning to a few sentences and begin the work now with tool calls, or give the answer directly.",
        ]
    } else {
        &[
            "Continue the current task exactly where the previous response stopped.",
            "Do not repeat text already emitted or mention output limits or continuation.",
            "If work remains, perform it with tools instead of describing what you will do.",
            "Finish validation and give the final result only when the task is complete.",
        ]
    };
    lines.join(" ")
}

/// Whether harness stderr reports that Node ran out of heap.
fn mentions_heap_exhaustion(stderr: &str) -> bool {
    stderr
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| {
            let line = line.to_lowercase();
            line.contains("heap out of memory")
                || line
                    .find("allocation failed")
                    .is_some_and(|at| line[at..].contains("heap"))
        })
}

/// The secrets redacted from stderr: the API key, when it is long enough to be one.
fn redactions_for(config: &HarnessConfig) -> Vec<String> {
    if js::utf16_len(&config.api_key) >= 6 {
        vec![config.api_key.clone()]
    } else {
        Vec::new()
    }
}

/// `"\n" + text`, or nothing for empty text.
fn on_new_line(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("\n{text}")
    }
}

impl LocalHarnessProcess {
    /// A runtime for `host`. Nothing starts until the first run.
    pub fn new(host: Host) -> LocalHarnessProcess {
        let worker_host = host.clone();
        let factory: BrowserFactory = Box::new(move |capability| {
            Arc::new(BrowserManager::new(capability, worker_host.clone()))
                as Arc<dyn BrowserBackend>
        });
        LocalHarnessProcess::with_parts(host, Arc::new(SystemClock), factory)
    }

    /// A runtime with its clock and browser backend chosen by the caller.
    pub(crate) fn with_parts(
        host: Host,
        clock: Arc<dyn Clock>,
        browser_factory: BrowserFactory,
    ) -> LocalHarnessProcess {
        let browser = browser_factory(None);
        let spawner: Spawner = Box::new(|executable, args, cwd, env, host_env| {
            ProgramChild::spawn(executable, args, cwd, env, host_env)
        });
        LocalHarnessProcess {
            inner: Arc::new(Inner {
                host,
                clock,
                browser_factory,
                spawner,
                state: Mutex::new(State {
                    browser,
                    browser_grants: HashMap::new(),
                    grant_counter: 0,
                    browser_calls: HashMap::new(),
                    child: None,
                    child_counter: 0,
                    transport: None,
                    fingerprint: String::new(),
                    active: None,
                    run_counter: 0,
                    stderr: String::new(),
                    redactions: Vec::new(),
                    dsh_home: String::new(),
                    memory_poll: None,
                    failed_session_cleanup: Latch::already_set(),
                    startup: None,
                    approval_prompts: Vec::new(),
                    outbox: VecDeque::new(),
                }),
                deliver_lock: Mutex::new(()),
            }),
        }
    }

    /// Waits for the cleanup of a failed session and its browser before the app releases or
    /// reuses run ownership.
    pub fn wait_for_cleanup(&self) {
        let cleanup = self
            .inner
            .with(|ctx| ctx.state.failed_session_cleanup.clone());
        cleanup.wait();
    }

    /// The harness's stderr with the connection's secrets redacted.
    pub fn failure_details(&self) -> String {
        self.inner
            .with(|ctx| redact_stderr(&ctx.state.stderr, &ctx.state.redactions))
    }
}

impl LocalHarnessRunner for LocalHarnessProcess {
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        let result = self.inner.run(request, handlers, cancel);
        self.inner.deliver_blocking();
        result
    }

    fn shutdown(&self) {
        self.inner.shutdown();
        self.inner.deliver_blocking();
    }

    fn terminate(&self) {
        self.inner.with(|ctx| ctx.terminate());
    }

    fn close_session(&self, session_id: &str) -> Result<(), HarnessError> {
        self.inner.close_session(session_id)
    }

    fn harness_process(&self) -> Option<&LocalHarnessProcess> {
        Some(self)
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` with the state locked, then delivers the reports it queued.
    fn with<T>(self: &Arc<Self>, f: impl FnOnce(&mut Ctx<'_>) -> T) -> T {
        let value = {
            let mut guard = self.lock();
            let mut ctx = Ctx {
                inner: self,
                state: &mut guard,
            };
            f(&mut ctx)
        };
        self.deliver();
        value
    }

    fn drain_outbox(&self) {
        loop {
            let next = self.lock().outbox.pop_front();
            let Some((handlers, event)) = next else {
                return;
            };
            handlers.event(event);
        }
    }

    /// Delivers queued reports in order, unless another thread (or an outer call on this
    /// one) already is; that one delivers these too.
    fn deliver(&self) {
        loop {
            let guard = match self.deliver_lock.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            self.drain_outbox();
            drop(guard);
            if self.lock().outbox.is_empty() {
                return;
            }
        }
    }

    /// Waits for any delivery in progress and delivers what is left, so a call returns only
    /// after its reports have arrived.
    fn deliver_blocking(&self) {
        let guard = self
            .deliver_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.drain_outbox();
        drop(guard);
    }

    fn run(
        self: &Arc<Self>,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        let cleanup = self.with(|ctx| ctx.state.failed_session_cleanup.clone());
        cleanup.wait();
        if cancel.is_cancelled() {
            return Err(abort_error());
        }
        let config = resolve_harness_config(&request, &self.host.env).map_err(HarnessError::new)?;
        let fingerprint = route_fingerprint(&config, &request);
        let capability = resolve_browser_capability(&self.host.env, &self.host);
        let process_fingerprint = format!(
            "{fingerprint}:{}:{}:{}",
            process_settings(&config),
            secret_fingerprint(&config.api_key),
            capability.to_json()
        );
        if let Err(error) = self.ensure_started(
            &request,
            &config,
            &process_fingerprint,
            &handlers,
            &capability,
            cancel,
        ) {
            self.shutdown();
            return Err(error);
        }
        let metadata = request.local_harness_session.clone();
        let history_length = request.conversation_history.as_ref().map_or(0, Vec::len) as u64;
        let mut resumed = metadata.as_ref().is_some_and(|metadata| {
            metadata.harness_version == HARNESS_VERSION
                && session_fits(&metadata.route_fingerprint, &config, &request)
                && metadata.through_message_count == history_length
                && metadata.transcript_hash == transcript_hash(&request)
        });
        if let Some(metadata) = &metadata
            && !resumed
        {
            self.close_session(&metadata.session_id)?;
            if self.with(|ctx| ctx.state.transport.is_none()) {
                return Err(HarnessError::new(
                    "Local Harness disconnected while closing the previous session. Retry to start a fresh session.",
                ));
            }
        }
        let mut session_id = match &metadata {
            Some(metadata) if resumed => metadata.session_id.clone(),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        let endpoint = sanitized_endpoint(&config.base_url);
        trace(Channel::LocalStream, "harness.session.open", || {
            let mut fields = Object::new();
            fields.insert("sessionId".into(), Value::from(session_id.as_str()));
            fields.insert("model".into(), Value::from(config.model.as_str()));
            fields.insert("resumed".into(), Value::from(resumed));
            fields.insert("endpoint".into(), Value::from(endpoint.as_str()));
            fields
        });
        if let Err(error) = self.open_session(&mut session_id, &mut resumed, &handlers, cancel) {
            let child =
                self.with(|ctx| ctx.state.child.as_ref().map(|slot| Arc::clone(&slot.child)));
            self.shutdown();
            if cancel.is_cancelled() {
                return Err(abort_error());
            }
            let exit = child
                .and_then(|child| child.exit_status())
                .and_then(|exit| exit.describe())
                .unwrap_or_else(|| "unknown".to_string());
            let stderr = self.with(|ctx| redact_stderr(&ctx.state.stderr, &ctx.state.redactions));
            return Err(HarnessError::new(format!(
                "Local Harness session/open failed: {}\nExit: {exit}{}\nYour next prompt will start a fresh Harness session.",
                error.message,
                on_new_line(&stderr)
            )));
        }
        if cancel.is_cancelled() {
            self.shutdown();
            return Err(abort_error());
        }
        let scratch_note =
            prepare_session_scratch(&request, &session_id, resumed, &self.host, &*self.clock);
        let session_metadata = LocalHarnessSessionMetadata {
            version: 1,
            session_id: session_id.clone(),
            harness_version: HARNESS_VERSION.to_string(),
            route_fingerprint: fingerprint.clone(),
            through_message_count: history_length,
            transcript_hash: transcript_hash(&request),
            updated_at: to_iso_string(self.clock.now_ms()).unwrap_or_default(),
        };
        let prompt_request = request.clone();
        let (run_id, outcome, has_browser_session) = self.with(|ctx| {
            ctx.emit_to(
                &handlers,
                ProviderEvent::LocalHarnessSession {
                    session: Some(session_metadata.clone()),
                    session_id: session_id.clone(),
                },
            );
            ctx.state.run_counter += 1;
            let run_id = ctx.state.run_counter;
            let state = HarnessRunState::new(
                run_id,
                &session_id,
                Arc::clone(&handlers),
                request,
                session_metadata,
            );
            let outcome = Arc::clone(&state.outcome);
            ctx.state.active = Some(state);
            ctx.state.approval_prompts.clear();
            (run_id, outcome, ctx.state.browser.has_session(&session_id))
        });
        let inner = Arc::clone(self);
        cancel.on_cancel(move || inner.abort_run(run_id));
        let note = if !resumed || !has_browser_session {
            browser_note(&capability)
        } else {
            String::new()
        };
        let prompt = harness_prompt_text(&prompt_request, resumed, scratch_note.as_deref(), &note);
        let restored = !resumed
            && prompt_request
                .conversation_history
                .as_ref()
                .is_some_and(|history| !history.is_empty());
        if restored {
            self.with(|ctx| {
                ctx.emit_to(
                    &handlers,
                    progress(
                        "local-harness-session-migration",
                        RunProgressSource::Activity,
                        "Restored visible Ubume history into a new Local Harness session; prior ephemeral tool state was not available.".to_string(),
                    ),
                );
            });
        }
        let dsh_home = self.with(|ctx| ctx.state.dsh_home.clone());
        let blocks = build_local_harness_prompt_content_blocks(
            &dsh_home,
            &prompt,
            prompt_request
                .image_attachments
                .as_deref()
                .unwrap_or_default(),
            &self.host,
        );
        match blocks {
            Err(error) => self.with(|ctx| ctx.fail_active(error)),
            Ok(blocks) => self.send_prompt(&session_id, blocks, cancel),
        }
        outcome.wait()
    }

    fn send_prompt(self: &Arc<Self>, session_id: &str, blocks: Vec<Value>, cancel: &CancelToken) {
        let inner = Arc::clone(self);
        self.with(|ctx| {
            let Some(transport) = ctx.state.transport.clone() else {
                ctx.fail_active(HarnessError::new(
                    "null is not an object (evaluating 'this.transport.request')",
                ));
                return;
            };
            let mut params = Object::new();
            params.insert("sessionId".into(), Value::from(session_id));
            params.insert("contentBlocks".into(), Value::Array(blocks));
            transport.request(
                "session/prompt",
                Value::Object(params),
                RequestOptions {
                    cancel: Some(cancel.clone()),
                    timeout: None,
                },
                Box::new(move |reply| {
                    if let Err(error) = reply {
                        inner.with(|ctx| ctx.fail_active(HarnessError::new(error.message)));
                    }
                }),
            );
        });
    }

    /// Opens the session, or a fresh one when the saved state turns out to be missing or
    /// incompatible.
    fn open_session(
        self: &Arc<Self>,
        session_id: &mut String,
        resumed: &mut bool,
        handlers: &SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<(), HarnessError> {
        let opened = self.request_bounded(
            "session/open",
            json!({ "sessionId": session_id.as_str(), "resume": *resumed }),
            Some(cancel),
        )?;
        let unavailable = match &opened {
            Value::Null => {
                return Err(HarnessError::new(
                    "undefined is not an object (evaluating 'opened.resumeUnavailable')",
                ));
            }
            Value::Object(object) => object.get("resumeUnavailable").and_then(Value::as_str),
            _ => None,
        };
        if let Some(state @ ("missing" | "incompatible")) = unavailable {
            *resumed = false;
            *session_id = uuid::Uuid::new_v4().to_string();
            let text = format!(
                "Saved Local Harness state is {state}; recovering the saved conversation into a fresh session."
            );
            self.with(|ctx| {
                ctx.emit_to(
                    handlers,
                    progress("local-harness-recovery", RunProgressSource::Activity, text),
                );
            });
            self.request_bounded(
                "session/open",
                json!({ "sessionId": session_id.as_str(), "resume": false }),
                Some(cancel),
            )?;
        }
        Ok(())
    }

    /// Cancels run `run_id` if it is still the active one, and asks the harness to stop it.
    fn abort_run(self: &Arc<Self>, run_id: u64) {
        let inner = Arc::clone(self);
        self.with(|ctx| {
            let Some(state) = ctx.state.active.as_mut() else {
                return;
            };
            if state.run_id != run_id || state.settled {
                return;
            }
            let session_id = state.session_id.clone();
            trace(Channel::LocalStream, "harness.request.cancel", || {
                let mut fields = Object::new();
                fields.insert("sessionId".into(), Value::from(session_id.as_str()));
                fields
            });
            state.cancelled = true;
            ctx.fail_active(abort_error());
            if let Some(transport) = ctx.state.transport.clone() {
                transport.request(
                    "session/cancel",
                    json!({ "sessionId": session_id }),
                    RequestOptions::default(),
                    Box::new(move |reply| {
                        if reply.is_err() {
                            inner.with(|ctx| ctx.terminate());
                        }
                    }),
                );
            }
        });
    }

    fn ensure_started(
        self: &Arc<Self>,
        request: &ProviderChatRequest,
        config: &HarnessConfig,
        fingerprint: &str,
        handlers: &SharedRunHandlers,
        capability: &ComputerUseCapability,
        cancel: &CancelToken,
    ) -> Result<(), HarnessError> {
        let running = self.with(|ctx| {
            ctx.state.child.is_some()
                && ctx.state.transport.is_some()
                && ctx.state.fingerprint == fingerprint
        });
        if running {
            return Ok(());
        }
        self.shutdown();
        if cancel.is_cancelled() {
            return Err(abort_error());
        }
        self.with(|ctx| {
            ctx.emit_to(
                handlers,
                ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::BeforeSpawn),
            );
        });
        let dsh_home =
            ensure_harness_home(&request.workspace_root, &self.host).map_err(HarnessError::new)?;
        let browser = (self.browser_factory)(Some(capability.clone()));
        self.with(|ctx| {
            ctx.state.dsh_home = dsh_home.clone();
            ctx.state.browser = browser;
        });
        let mut env = build_harness_env(request, config, &dsh_home, &self.host.env);
        env.set(PROTOCOL_ENV, config.protocol_id());
        let program = own_program(&self.host.env).map_err(HarnessError::new)?;
        let args = [NATIVE_RUNTIME_ARGUMENT.to_string()];
        let endpoint = sanitized_endpoint(&config.base_url);
        let spawned = (self.spawner)(
            program,
            &args,
            &request.workspace_root,
            &env,
            &self.host.env,
        );
        let (child, pipes) = match spawned {
            Ok(spawned) => spawned,
            Err(message) => {
                self.with(|ctx| {
                    ctx.state.stderr.clear();
                    ctx.state.redactions = redactions_for(config);
                    ctx.emit_to(
                        handlers,
                        ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::Error),
                    );
                    ctx.fail_active(HarnessError::new(message.clone()));
                });
                self.shutdown();
                if cancel.is_cancelled() {
                    return Err(abort_error());
                }
                return Err(self.startup_failure(config, &endpoint, &message));
            }
        };
        let child_id = self.adopt_child(&child, request, config, handlers, &endpoint);
        let (startup_sender, startup_receiver) = mpsc::channel();
        let transport = LineTransport::new(pipes.stdin);
        self.with(|ctx| {
            ctx.state.startup = Some((child_id, startup_sender.clone()));
            ctx.state.transport =
                Some(Arc::new(Arc::clone(&transport)) as Arc<dyn HarnessTransport>);
        });
        self.watch_stderr(child_id, pipes.stderr);
        let exit_inner = Arc::clone(self);
        let exit_handlers = Arc::clone(handlers);
        child.on_exit(move |exit| exit_inner.on_child_exit(child_id, &exit, &exit_handlers));
        let notify_inner = Arc::clone(self);
        transport.on_notification(Arc::new(move |method, params| {
            notify_inner.on_transport_notification(&method, &params, child_id);
        }));
        let request_inner = Arc::clone(self);
        transport.on_request(Arc::new(move |method, params| {
            request_inner.on_bridge_request(&method, &params, Some(child_id))
        }));
        transport.start(pipes.stdout);
        let params = json!({
            "cwd": request.workspace_root.as_str(),
            "provider": INTERNAL_PROVIDER,
            "model": config.model.as_str(),
            "maxTokens": config.max_tokens,
            "browserCapability": capability.to_value(),
            "supportsVision": config.supports_vision,
            "capabilities": ["tool-details"],
        });
        let initialized = match self.request_options("initialize", Some(cancel)) {
            Err(error) => Err(error.message),
            Ok((transport, options)) => {
                transport.request(
                    "initialize",
                    params,
                    options,
                    Box::new(move |reply| {
                        let _ =
                            startup_sender.send(reply.map(|_| ()).map_err(|error| error.message));
                    }),
                );
                startup_receiver
                    .recv()
                    .unwrap_or_else(|_| Err("JSON-RPC transport closed".to_string()))
            }
        };
        let fingerprint = fingerprint.to_string();
        let succeeded = initialized.is_ok();
        self.with(|ctx| {
            if ctx
                .state
                .startup
                .as_ref()
                .is_some_and(|(id, _)| *id == child_id)
            {
                ctx.state.startup = None;
            }
            if succeeded {
                ctx.state.fingerprint = fingerprint;
            }
        });
        let Err(message) = initialized else {
            return Ok(());
        };
        self.shutdown();
        if cancel.is_cancelled() {
            return Err(abort_error());
        }
        Err(self.startup_failure(config, &endpoint, &message))
    }

    /// Makes a freshly started child the current one, starts watching its memory on Linux
    /// and resets the stderr kept for it. Returns the child's number.
    fn adopt_child(
        self: &Arc<Self>,
        child: &Arc<ProgramChild>,
        request: &ProviderChatRequest,
        config: &HarnessConfig,
        handlers: &SharedRunHandlers,
        endpoint: &str,
    ) -> u64 {
        self.with(|ctx| {
            ctx.state.child_counter += 1;
            let child_id = ctx.state.child_counter;
            ctx.state.child = Some(ChildSlot {
                id: child_id,
                child: Arc::clone(child) as Arc<dyn HarnessChild>,
            });
            ctx.stop_memory_poll();
            if self.host.platform == Platform::Linux
                && let Some(pid) = child.pid()
            {
                let token = CancelToken::new();
                ctx.state.memory_poll = Some(token.clone());
                let inner = Arc::clone(self);
                thread::spawn(move || {
                    loop {
                        thread::sleep(HARNESS_MEMORY_POLL);
                        if token.is_cancelled() {
                            return;
                        }
                        let rss = read_linux_process_rss_bytes(pid);
                        inner.with(|ctx| ctx.check_memory(child_id, rss));
                    }
                });
            }
            trace(Channel::LocalStream, "harness.start", || {
                let mut fields = Object::new();
                fields.insert("model".into(), Value::from(config.model.as_str()));
                fields.insert("endpoint".into(), Value::from(endpoint));
                fields.insert(
                    "workspaceRoot".into(),
                    Value::from(request.workspace_root.as_str()),
                );
                fields
            });
            ctx.state.stderr.clear();
            ctx.state.redactions = redactions_for(config);
            ctx.emit_to(
                handlers,
                ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::Spawned),
            );
            child_id
        })
    }

    fn startup_failure(
        self: &Arc<Self>,
        config: &HarnessConfig,
        endpoint: &str,
        message: &str,
    ) -> HarnessError {
        let stderr = self.with(|ctx| redact_stderr(&ctx.state.stderr, &ctx.state.redactions));
        HarnessError::new(format!(
            "Local Harness startup failed.\n\nModel: {}\nEndpoint: {endpoint}\n\n{message}{}",
            config.model,
            on_new_line(&stderr)
        ))
    }

    /// Keeps the last part of the child's stderr for failure messages.
    fn watch_stderr(self: &Arc<Self>, child_id: u64, mut stderr: impl Read + Send + 'static) {
        let inner = Arc::clone(self);
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                let read = match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => read,
                };
                let chunk = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let mut state = inner.lock();
                // Drain a replaced child's stderr, but never mix generations.
                if state.child.as_ref().is_some_and(|slot| slot.id != child_id) {
                    continue;
                }
                let combined = format!("{}{chunk}", state.stderr);
                state.stderr = js::slice(&combined, -STDERR_LIMIT, i64::MAX).to_string();
            }
        });
    }

    fn on_child_exit(
        self: &Arc<Self>,
        child_id: u64,
        exit: &ChildExit,
        handlers: &SharedRunHandlers,
    ) {
        let browser = self.with(|ctx| {
            if ctx.child_id() != Some(child_id) {
                return None;
            }
            ctx.stop_memory_poll();
            ctx.emit_to(
                handlers,
                ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::Exit),
            );
            ctx.state.child = None;
            let browser = Arc::clone(&ctx.state.browser);
            ctx.state.browser_grants.clear();
            if let Some(transport) = ctx.state.transport.take() {
                transport.close();
            }
            let code = exit
                .code
                .map_or_else(|| "signal".to_string(), |code| code.to_string());
            if let Some((id, sender)) = ctx.state.startup.take() {
                if id == child_id {
                    let _ = sender.send(Err(format!(
                        "Local Harness exited during startup ({code})."
                    )));
                } else {
                    ctx.state.startup = Some((id, sender));
                }
            }
            let unsettled = ctx
                .state
                .active
                .as_ref()
                .is_some_and(|state| !state.settled);
            if unsettled {
                let stderr = redact_stderr(&ctx.state.stderr, &ctx.state.redactions);
                let message = if exit.code == Some(85) || mentions_heap_exhaustion(&stderr) {
                    harness_memory_limit_message()
                } else if exit.code == Some(86) {
                    "Local Harness output exceeded its 16 MiB safety buffer. The turn was stopped; your next prompt will start a fresh Harness session.".to_string()
                } else {
                    format!(
                        "Local Harness exited unexpectedly ({code}).{}",
                        on_new_line(&stderr)
                    )
                };
                ctx.fail_active(HarnessError::new(message));
            }
            Some(browser)
        });
        if let Some(browser) = browser {
            thread::spawn(move || browser.shutdown());
        }
    }

    fn on_transport_notification(self: &Arc<Self>, method: &str, params: &Object, child_id: u64) {
        self.with(|ctx| {
            if method == "browser.cancel" && ctx.child_id() == Some(child_id) {
                let active = ctx
                    .state
                    .active
                    .as_ref()
                    .map(|state| state.session_id.as_str());
                let same = match (params.get("sessionId"), active) {
                    (None, None) => true,
                    (Some(Value::String(session)), Some(active)) => session == active,
                    _ => false,
                };
                if same {
                    let call_id = params
                        .get("callId")
                        .map_or_else(|| "undefined".to_string(), js_string);
                    if let Some(token) = ctx.state.browser_calls.get(&call_id) {
                        token.cancel();
                    }
                    return;
                }
            }
            ctx.on_notification(method, params, Some(child_id));
        });
    }

    /// The transport and the options of a bounded request: cancelled with `cancel`, failed
    /// after ten seconds.
    fn request_options(
        self: &Arc<Self>,
        method: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<(Arc<dyn HarnessTransport>, RequestOptions), HarnessError> {
        let transport = self
            .with(|ctx| ctx.state.transport.clone())
            .ok_or_else(|| {
                HarnessError::new(format!("Local Harness disconnected during {method}."))
            })?;
        Ok((
            transport,
            RequestOptions {
                cancel: cancel.cloned(),
                timeout: Some((
                    REQUEST_TIMEOUT,
                    format!("Local Harness {method} timed out after 10 seconds."),
                )),
            },
        ))
    }

    /// Sends a bounded request and waits for it. A cancelled request fails as a
    /// cancellation.
    fn request_bounded(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        cancel: Option<&CancelToken>,
    ) -> Result<Value, HarnessError> {
        let (transport, options) = self.request_options(method, cancel)?;
        request_blocking(&*transport, method, params, options).map_err(|error| {
            if error.aborted {
                abort_error()
            } else {
                HarnessError::new(error.message)
            }
        })
    }

    fn close_session(self: &Arc<Self>, session_id: &str) -> Result<(), HarnessError> {
        let browser = self.with(|ctx| Arc::clone(&ctx.state.browser));
        browser.close_session(session_id);
        let connected = self.with(|ctx| {
            ctx.state
                .browser_grants
                .retain(|_, grant| grant.session_id != session_id);
            ctx.state.transport.is_some()
        });
        if !connected || session_id.is_empty() {
            return Ok(());
        }
        if let Err(error) =
            self.request_bounded("session/close", json!({ "sessionId": session_id }), None)
        {
            self.shutdown();
            return Err(error);
        }
        Ok(())
    }

    fn shutdown(self: &Arc<Self>) {
        let browser = self.with(|ctx| {
            ctx.stop_memory_poll();
            ctx.abort_browser_calls();
            ctx.state.browser_grants.clear();
            Arc::clone(&ctx.state.browser)
        });
        browser.shutdown();
        let (transport, child) = self.with(|ctx| {
            let transport = ctx.state.transport.take();
            let child = ctx.state.child.take().map(|slot| slot.child);
            ctx.state.fingerprint.clear();
            ctx.state.dsh_home.clear();
            (transport, child)
        });
        let Some(child) = child else {
            return;
        };
        if child.pid().is_none() {
            if let Some(transport) = transport {
                transport.close();
            }
            return;
        }
        trace(Channel::LocalStream, "harness.shutdown", Object::new);
        if let Some(transport) = &transport {
            // The reply or the grace period, whichever comes first; failures are ignored.
            let _ = request_blocking(
                &**transport,
                "shutdown",
                Value::Object(Object::new()),
                RequestOptions {
                    cancel: None,
                    timeout: Some((GRACE, String::new())),
                },
            );
            transport.close();
        }
        if child.exit_status().is_none() {
            child.kill(Signal::Term);
        }
        // Wait for the child to exit, so the next start never overlaps a dying generation.
        if child.exit_status().is_none() && !child.wait_exit(Duration::from_secs(2)) {
            child.kill(Signal::Kill);
            child.wait();
        }
    }

    fn on_bridge_request(
        self: &Arc<Self>,
        method: &str,
        params: &Object,
        source_child: Option<u64>,
    ) -> Result<Value, String> {
        let owner = self.with(|ctx| {
            let child_id = ctx.child_id();
            let state = ctx.state.active.as_ref()?;
            let stale = source_child.is_some_and(|source| Some(source) != child_id);
            let same_session =
                params.get("sessionId").and_then(Value::as_str) == Some(state.session_id.as_str());
            (!state.settled && !stale && same_session).then(|| {
                (
                    state.run_id,
                    state.session_id.clone(),
                    Arc::clone(&state.handlers),
                )
            })
        });
        let Some((run_id, session_id, handlers)) = owner else {
            return Ok(unowned_reply(method));
        };
        match method {
            "browser/execute" => Ok(self.browser_execute(params, run_id, &session_id)),
            "tool/policy" => Ok(self.tool_policy(params, run_id, &session_id)),
            "approval/request" => Ok(self.approval_request(params, run_id, &handlers)),
            _ => Err(format!("Unknown Local Harness bridge request: {method}")),
        }
    }

    fn browser_execute(self: &Arc<Self>, params: &Object, run_id: u64, session_id: &str) -> Value {
        let tool = params
            .get("tool")
            .map_or_else(|| "undefined".to_string(), js_string);
        let call_id = params
            .get("callId")
            .map_or_else(|| "undefined".to_string(), js_string);
        let args = normalized_args(params.get("arguments").unwrap_or(&Value::Null));
        let digest = hash_json(&json!([tool.as_str(), Value::Object(args.clone())]));
        let prepared = self.with(|ctx| {
            let grant = ctx.state.browser_grants.remove(&call_id)?;
            let allowed = is_browser_tool(&tool)
                && grant.allowed
                && grant.session_id == session_id
                && grant.digest == digest;
            if !allowed {
                return None;
            }
            let token = CancelToken::new();
            ctx.state
                .browser_calls
                .insert(call_id.clone(), token.clone());
            Some((grant, token, Arc::clone(&ctx.state.browser)))
        });
        let (Some((grant, token, browser)), Some(tool_name)) =
            (prepared, BrowserToolName::from_id(&tool))
        else {
            return browser_error(
                "BROWSER_PERMISSION_DENIED",
                "This browser action has no matching permission decision.",
            );
        };
        let result = (|| {
            if is_truthy(grant.identity.as_ref()) {
                let Ok(current) =
                    browser.approval_state(session_id, &args, tool == "browser_type", &token)
                else {
                    return browser_error(
                        "BROWSER_STALE_REFERENCE",
                        "Browser target is no longer available. Inspect the page again.",
                    );
                };
                if !same_identity(current.identity.as_ref(), grant.identity.as_ref()) {
                    return browser_error(
                        "BROWSER_PERMISSION_DENIED",
                        "Browser target changed after approval. Inspect again and request fresh approval.",
                    );
                }
            }
            let (network_access, dsh_home) = self.with(|ctx| {
                let run = ctx
                    .state
                    .active
                    .as_ref()
                    .filter(|state| state.run_id == run_id);
                if !run.is_some_and(|state| !state.settled) {
                    token.cancel();
                }
                (
                    run.is_some_and(|state| state.request.runtime.policy.network_access),
                    ctx.state.dsh_home.clone(),
                )
            });
            browser.execute(
                &ComputerUseRequest {
                    session_id: session_id.to_string(),
                    call_id: call_id.clone(),
                    tool: tool_name,
                    arguments: args.clone(),
                },
                &ComputerUsePolicy {
                    network_access,
                    dsh_home,
                },
                &token,
            )
        })();
        self.with(|ctx| {
            ctx.state.browser_calls.remove(&call_id);
        });
        result
    }

    fn tool_policy(self: &Arc<Self>, params: &Object, run_id: u64, session_id: &str) -> Value {
        let tool = params
            .get("tool")
            .filter(|value| !value.is_null())
            .map_or_else(|| "tool".to_string(), js_string);
        let call_id = params
            .get("callId")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, js_string);
        let args = normalized_args(params.get("arguments").unwrap_or(&Value::Null));
        let key = CallKey::new(params, call_id.as_str());
        if is_browser_tool(&tool) {
            // Subagents have no browser, and its grants are kept by the call id alone.
            if key.child.is_some() {
                return deny("This browser belongs to another agent.");
            }
            return self.browser_policy(&tool, &call_id, args, run_id, session_id);
        }
        let host = self.host.clone();
        let decided = self.with(|ctx| {
            let now = ctx.now_ms();
            let state = ctx
                .state
                .active
                .as_mut()
                .filter(|state| state.run_id == run_id)?;
            if !call_id.is_empty() {
                let row_id = state.row_of(&key);
                // What was asked about an earlier browser call with this id is over.
                if key.child.is_none() {
                    ctx.state.browser_grants.remove(&call_id);
                }
                state.policy_arguments.insert(
                    key,
                    KnownToolCall {
                        tool: tool.clone(),
                        arguments: args.clone(),
                        started_at: now,
                        row_id,
                    },
                );
            }
            let outcome = decide_tool_policy(&tool, &args, &state.request, &state.approvals, &host);
            Some((outcome, state.request.workspace_root.clone()))
        });
        let Some((outcome, workspace_root)) = decided else {
            return deny("Local run cancelled.");
        };
        if outcome.ensure_scratch
            && let Err(error) =
                ensure_session_scratch_dir(&workspace_root, session_id, self.host.flavor())
        {
            trace(Channel::LocalStream, "harness.scratch.unavailable", || {
                let mut fields = Object::new();
                fields.insert("sessionId".into(), Value::from(session_id));
                fields.insert("error".into(), Value::from(error.as_str()));
                fields
            });
        }
        outcome.decision.to_value()
    }

    fn browser_policy(
        self: &Arc<Self>,
        tool: &str,
        call_id: &str,
        args: Object,
        run_id: u64,
        session_id: &str,
    ) -> Value {
        if validate_browser_arguments(tool, &args).is_err() {
            return deny("Invalid browser arguments.");
        }
        let interactive = is_browser_interaction(tool);
        let policy = self.with(|ctx| {
            let state = ctx
                .state
                .active
                .as_ref()
                .filter(|state| state.run_id == run_id)?;
            Some((
                resolve_harness_sandbox_mode(&state.request) == ResolvedSandboxMode::ReadOnly,
                state.request.runtime.policy.approval_policy,
            ))
        });
        let Some((read_only, approval_policy)) = policy else {
            return deny("Local run cancelled.");
        };
        if interactive && read_only {
            return deny("Ubume's current runtime policy is read-only.");
        }
        let mut description = browser_description(tool, &args);
        let mut identity = None;
        if interactive {
            let (token, browser) = self.with(|ctx| {
                let token = CancelToken::new();
                ctx.state
                    .browser_calls
                    .insert(call_id.to_string(), token.clone());
                (token, Arc::clone(&ctx.state.browser))
            });
            let target = browser.approval_state(session_id, &args, tool == "browser_type", &token);
            self.with(|ctx| {
                ctx.state.browser_calls.remove(call_id);
            });
            let Ok(target) = target else {
                return deny("Browser target unavailable. Open/inspect the page again.");
            };
            identity = target.identity;
            description.push_str(" — ");
            description.push_str(&target.description);
        }
        let external_navigation = (tool == "browser_open" || tool == "browser_navigate")
            && args
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|url| !is_loopback_url(url));
        let digest = hash_json(&json!([tool, Value::Object(args)]));
        self.with(|ctx| {
            let now = ctx.now_ms();
            let Some(state) = ctx
                .state
                .active
                .as_mut()
                .filter(|state| state.run_id == run_id && !state.settled)
            else {
                return deny("Local run cancelled.");
            };
            let ask = (interactive || external_navigation)
                && approval_policy != ResolvedApprovalPolicy::Never;
            let mut arguments = Object::new();
            arguments.insert("description".into(), Value::from(description.as_str()));
            let key = CallKey {
                child: None,
                call: call_id.to_string(),
            };
            let row_id = state.row_of(&key);
            state.policy_arguments.insert(
                key,
                KnownToolCall {
                    tool: tool.to_string(),
                    arguments,
                    started_at: now,
                    row_id,
                },
            );
            ctx.state.grant_counter += 1;
            let grant = BrowserGrant {
                id: ctx.state.grant_counter,
                session_id: session_id.to_string(),
                digest,
                identity,
                description: description.clone(),
                allowed: !ask,
            };
            ctx.state.browser_grants.insert(call_id.to_string(), grant);
            if ask {
                json!({ "kind": "ask", "reason": description })
            } else {
                json!({ "kind": "allow" })
            }
        })
    }

    /// Asks the run's handlers for consent and waits for the answer. The prompt is withdrawn
    /// if the run ends first.
    fn ask_approval(
        self: &Arc<Self>,
        handlers: &SharedRunHandlers,
        mut approval: ToolApprovalRequest,
    ) -> ToolApprovalDecision {
        // The answer names the request it is for, so both sides need the same identity.
        tool_approval_request_id(&mut approval);
        let withdrawn = CancelToken::new();
        self.with(|ctx| ctx.state.approval_prompts.push(withdrawn.clone()));
        let result = handlers.tool_approval(approval.clone(), &withdrawn);
        selected_tool_approval_action(&approval, &result)
            .map_or(ToolApprovalDecision::Deny, |action| action.decision)
    }

    fn approval_request(
        self: &Arc<Self>,
        params: &Object,
        run_id: u64,
        handlers: &SharedRunHandlers,
    ) -> Value {
        let call_id = params
            .get("callId")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, js_string);
        let can_ask = handlers.handles(ProviderEventKind::ToolApproval);
        let key = CallKey::new(params, call_id.as_str());
        let grant = self.with(|ctx| {
            let grant = ctx.state.browser_grants.get(&call_id)?;
            let state = ctx.state.active.as_ref()?;
            key.child
                .is_none()
                .then(|| (grant.clone(), state.row_of(&key)))
        });
        if let Some((grant, row_id)) = grant {
            if !can_ask {
                return outcome("rejected");
            }
            let approval = ToolApprovalRequest {
                request_id: None,
                tool_use_id: Some(row_id),
                actions: None,
                restriction: None,
                details: None,
                tool: params
                    .get("tool")
                    .map_or_else(|| "undefined".to_string(), js_string),
                signature: format!("browser:{call_id}"),
                command: None,
                paths: Vec::new(),
                description: Some(grant.description.clone()),
                allow_for_run: Some(false),
                provider: None,
                workspace: None,
                kind: None,
                outside_workspace: None,
                reason: None,
            };
            let decision = self.ask_approval(handlers, approval);
            return self.with(|ctx| {
                let live = ctx
                    .state
                    .active
                    .as_ref()
                    .is_some_and(|state| state.run_id == run_id && !state.settled);
                let Some(current) = ctx
                    .state
                    .browser_grants
                    .get_mut(&call_id)
                    .filter(|current| live && current.id == grant.id)
                else {
                    return outcome("cancelled");
                };
                current.allowed = decision == ToolApprovalDecision::AllowOnce;
                let allowed = current.allowed;
                if allowed {
                    ctx.restart_call_clock(&key);
                }
                outcome(if allowed { "allowed-once" } else { "rejected" })
            });
        }
        let known = self.with(|ctx| {
            ctx.state
                .active
                .as_ref()
                .filter(|state| state.run_id == run_id)
                .and_then(|state| state.policy_arguments.get(&key).cloned())
        });
        let matches = |known: &KnownToolCall| match params.get("tool") {
            None => true,
            Some(Value::String(tool)) => *tool == known.tool,
            Some(_) => false,
        };
        let Some(known) = known.filter(matches) else {
            return outcome("rejected");
        };
        if !can_ask {
            return outcome("rejected");
        }
        let args = &known.arguments;
        let signature = action_signature(&known.tool, args);
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string);
        let paths = paths_from(args);
        let kind = if command.is_some() {
            ToolApprovalKind::Command
        } else if !paths.is_empty() {
            ToolApprovalKind::File
        } else {
            ToolApprovalKind::Tool
        };
        let approval = ToolApprovalRequest {
            request_id: None,
            tool_use_id: Some(known.row_id.clone()),
            actions: None,
            restriction: None,
            details: None,
            tool: known.tool.clone(),
            signature: signature.clone(),
            description: command.is_none().then(|| {
                let mut display = args.clone();
                display.shift_remove("_argsDigest");
                ubume_json::stringify(&Value::Object(display))
            }),
            command,
            paths,
            allow_for_run: None,
            provider: None,
            workspace: None,
            kind: Some(kind),
            outside_workspace: None,
            reason: None,
        };
        let decision = self.ask_approval(handlers, approval);
        self.with(|ctx| {
            if decision != ToolApprovalDecision::Deny {
                ctx.restart_call_clock(&key);
            }
            let Some(state) = ctx
                .state
                .active
                .as_mut()
                .filter(|state| state.run_id == run_id && !state.settled)
            else {
                return outcome("cancelled");
            };
            if decision == ToolApprovalDecision::AllowForRun {
                state.approvals.insert(signature);
            }
            outcome(if decision == ToolApprovalDecision::Deny {
                "rejected"
            } else {
                "allowed-once"
            })
        })
    }
}

impl Ctx<'_> {
    fn child_id(&self) -> Option<u64> {
        self.state.child.as_ref().map(|slot| slot.id)
    }

    /// A call that was waiting for the person starts to run now, and is timed from here.
    fn restart_call_clock(&mut self, key: &CallKey) {
        let now = self.now_ms();
        if let Some(state) = self.state.active.as_mut()
            && let Some(call) = state.tool_arguments.get_mut(key)
        {
            call.started_at = now;
        }
    }

    /// Queues `event` for `handlers`.
    fn emit_to(&mut self, handlers: &SharedRunHandlers, event: ProviderEvent) {
        self.state.outbox.push_back((Arc::clone(handlers), event));
    }

    fn stop_memory_poll(&mut self) {
        if let Some(token) = self.state.memory_poll.take() {
            token.cancel();
        }
    }

    fn abort_browser_calls(&mut self) {
        for token in self.state.browser_calls.values() {
            token.cancel();
        }
    }

    fn check_memory(&mut self, child_id: u64, rss_bytes: Option<f64>) {
        let Some(rss) = rss_bytes else {
            return;
        };
        if self.child_id() != Some(child_id) || rss < HARNESS_MAX_RSS_BYTES as f64 {
            return;
        }
        self.fail_active(HarnessError::new(harness_memory_limit_message()));
        self.terminate();
    }

    fn on_notification(&mut self, method: &str, params: &Object, source_child: Option<u64>) {
        let from_current = source_child.is_none_or(|source| Some(source) == self.child_id());
        if method == "harness.inference" && from_current && self.on_inference(params) {
            return;
        }
        if !from_current {
            return;
        }
        route_notification(method, params, self);
    }

    /// Reports the local model's progress for the active run; false when the notification
    /// is not the active run's.
    fn on_inference(&mut self, params: &Object) -> bool {
        let pid = self
            .state
            .child
            .as_ref()
            .and_then(|slot| slot.child.pid())
            .unwrap_or_else(std::process::id);
        let Some(state) = self.state.active.as_ref().filter(|state| {
            params.get("sessionId").and_then(Value::as_str) == Some(state.session_id.as_str())
        }) else {
            return false;
        };
        let phase = params.get("phase");
        let phase_text = phase.and_then(Value::as_str);
        let mut events = Vec::new();
        if let Some(phase @ ("start" | "first-token" | "response-ready")) = phase_text {
            let text = match phase {
                "start" => format!(
                    "Local model processing request {}.",
                    params
                        .get("count")
                        .filter(|count| !count.is_null())
                        .map_or_else(String::new, js_string)
                ),
                "response-ready" => "Local model response received.".to_string(),
                _ => "Local model generating.".to_string(),
            };
            events.push(progress(
                "local-model-activity",
                RunProgressSource::Activity,
                text,
            ));
        }
        let elapsed = params
            .get("elapsedMs")
            .filter(|value| !value.is_null())
            .map_or(0.0, js_number);
        let workspace_key = hash_json(&Value::from(state.request.workspace_root.as_str()));
        events.push(ProviderEvent::ExecutionDiagnostic(ExecutionDiagnostic {
            run_id: state.session_id.clone(),
            provider_id: "local".to_string(),
            phase: format!(
                "inference-{}",
                phase.map_or_else(|| "undefined".to_string(), js_string)
            ),
            elapsed_ms: js::round(elapsed),
            pid: u64::from(pid),
            workspace_key: js::slice(&workspace_key, 0, 16).to_string(),
        }));
        let handlers = Arc::clone(&state.handlers);
        for event in events {
            self.emit_to(&handlers, event);
        }
        true
    }

    fn output_budget(&self, request: &ProviderChatRequest) -> Option<f64> {
        resolve_harness_config(request, &self.inner.host.env)
            .ok()
            .map(|config| config.max_tokens as f64)
    }

    fn output_budget_exhausted(&self, state: &HarnessRunState) -> bool {
        if state.stop_reason.as_deref() == Some("max-tokens") {
            return true;
        }
        let used = state.last_usage.map_or(0.0, |usage| usage.output_tokens);
        self.output_budget(&state.request)
            .is_some_and(|cap| used >= cap)
    }

    fn fail_active(&mut self, error: HarnessError) {
        if !self
            .state
            .active
            .as_ref()
            .is_some_and(|state| !state.settled)
        {
            return;
        }
        let Some(mut state) = self.state.active.take() else {
            return;
        };
        state.settled = true;
        for prompt in self.state.approval_prompts.drain(..) {
            prompt.cancel();
        }
        self.abort_browser_calls();
        self.state.browser_grants.clear();
        let browser = Arc::clone(&self.state.browser);
        let browser_cleanup = Latch::new();
        let done = browser_cleanup.clone();
        let closing = state.session_id.clone();
        thread::spawn(move || {
            browser.close_session(&closing);
            done.set();
        });
        // Best-effort cleanup never keeps a failed run from settling.
        if !state.request.workspace_root.is_empty() {
            remove_unused_session_scratch_dir(
                &state.request.workspace_root,
                &state.session_id,
                self.inner.host.flavor(),
            );
        }
        self.emit_to(
            &state.handlers,
            ProviderEvent::LocalHarnessSession {
                session: None,
                session_id: state.session_id.clone(),
            },
        );
        let session_cleanup = match (self.state.child.as_ref(), self.state.transport.clone()) {
            (Some(slot), Some(transport)) => {
                let done = Latch::new();
                let finished = done.clone();
                let child_id = slot.id;
                let inner = Arc::clone(self.inner);
                let session_id = state.session_id.clone();
                thread::spawn(move || {
                    let closed = request_blocking(
                        &*transport,
                        "session/close",
                        json!({ "sessionId": session_id }),
                        RequestOptions {
                            cancel: None,
                            timeout: Some((GRACE, String::new())),
                        },
                    );
                    if closed.is_err() && inner.with(|ctx| ctx.child_id() == Some(child_id)) {
                        inner.shutdown();
                    }
                    finished.set();
                });
                done
            }
            _ => self.state.failed_session_cleanup.clone(),
        };
        self.state.failed_session_cleanup = Latch::all(&[session_cleanup, browser_cleanup]);
        trace(Channel::LocalStream, "harness.request.error", || {
            let mut fields = Object::new();
            fields.insert("sessionId".into(), Value::from(state.session_id.as_str()));
            fields.insert("error".into(), Value::from(error.message.as_str()));
            fields.insert(
                "stopReason".into(),
                state
                    .stop_reason
                    .as_deref()
                    .map_or(Value::Null, Value::from),
            );
            fields.insert(
                "outputTokens".into(),
                state
                    .last_usage
                    .map_or(Value::Null, |usage| Value::from(usage.output_tokens)),
            );
            fields
        });
        state.outcome.settle(Err(error));
    }

    fn terminate(&mut self) {
        self.stop_memory_poll();
        self.abort_browser_calls();
        self.state.browser_grants.clear();
        self.state.browser.terminate();
        if let Some(transport) = self.state.transport.take() {
            transport.close();
        }
        if let Some(slot) = self.state.child.take()
            && slot.child.exit_status().is_none()
        {
            let child = slot.child;
            child.kill(Signal::Term);
            thread::spawn(move || {
                if !child.wait_exit(Duration::from_secs(2)) {
                    child.kill(Signal::Kill);
                }
            });
        }
        self.state.fingerprint.clear();
    }

    /// Continues a turn that ran out of output budget inside the same session and run.
    fn try_recover(&mut self) -> bool {
        let Some(state) = self.state.active.as_ref() else {
            return false;
        };
        if state.cancelled || !self.output_budget_exhausted(state) || self.state.transport.is_none()
        {
            return false;
        }
        if state.continuation_count >= 4 {
            self.fail_active(HarnessError::new(
                "Local Harness reached its four-continuation task limit. Partial work is preserved; inspect it before continuing explicitly.",
            ));
            return true;
        }
        let Some(state) = self.state.active.as_mut() else {
            return false;
        };
        let text_length = state.text_length();
        let text_progress = text_length > state.window_start_text_length;
        let tool_progress = state.tool_event_count > state.window_start_tool_event_count;
        state.consecutive_no_progress_windows = if text_progress || tool_progress {
            0
        } else {
            state.consecutive_no_progress_windows + 1
        };
        if state.consecutive_no_progress_windows >= 2 {
            let message = no_progress_failure(&state.request);
            self.fail_active(HarnessError::new(message));
            return true;
        }
        state.continuation_count += 1;
        state.window_start_text_length = text_length;
        state.window_start_tool_event_count = state.tool_event_count;
        let reasoning_progress =
            state.reasoning_event_count > state.window_start_reasoning_event_count;
        state.window_start_reasoning_event_count = state.reasoning_event_count;
        state.running_seen = false;
        state.stop_reason = None;
        state.turn_failure = None;
        state.last_usage = None;
        let reasoning_only = !text_progress && !tool_progress && reasoning_progress;
        let handlers = Arc::clone(&state.handlers);
        let session_id = state.session_id.clone();
        let count = state.continuation_count;
        self.emit_to(
            &handlers,
            progress(
                "local-harness-output-recovery",
                RunProgressSource::Activity,
                format!(
                    "Output window reached; continuing automatically (window {}).",
                    count + 1
                ),
            ),
        );
        trace(Channel::LocalStream, "harness.request.recovery", || {
            let mut fields = Object::new();
            fields.insert("sessionId".into(), Value::from(session_id.as_str()));
            fields.insert("continuationCount".into(), Value::from(count));
            fields.insert("responseCharacters".into(), Value::from(text_length as u64));
            fields.insert("reasoningOnly".into(), Value::from(reasoning_only));
            fields
        });
        if let Some(transport) = self.state.transport.clone() {
            let inner = Arc::clone(self.inner);
            transport.request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "continuation": true,
                    "contentBlocks": [
                        { "type": "text", "text": continuation_prompt(reasoning_only) }
                    ],
                }),
                RequestOptions::default(),
                Box::new(move |reply| {
                    if let Err(error) = reply {
                        inner.with(|ctx| ctx.fail_active(HarnessError::new(error.message)));
                    }
                }),
            );
        }
        true
    }

    /// Starts completing the active run: an answer without visible text fails, anything else
    /// is saved durably before the run resolves.
    fn complete(&mut self) {
        let Some(state) = self.state.active.as_mut() else {
            return;
        };
        if state.settled || state.completing {
            return;
        }
        state.completing = true;
        if js::trim(&state.text).is_empty() {
            let message = self.empty_answer_failure();
            self.fail_active(HarnessError::new(message));
            return;
        }
        let Some(state) = self.state.active.as_ref() else {
            return;
        };
        let run_id = state.run_id;
        let session_id = state.session_id.clone();
        let Some(transport) = self.state.transport.clone() else {
            self.fail_active(HarnessError::new(
                "Local chat checkpoint could not be saved: Local Harness disconnected during session/flush.",
            ));
            return;
        };
        let inner = Arc::clone(self.inner);
        transport.request(
            "session/flush",
            json!({ "sessionId": session_id }),
            RequestOptions {
                cancel: None,
                timeout: Some((
                    REQUEST_TIMEOUT,
                    "Local Harness session/flush timed out after 10 seconds.".to_string(),
                )),
            },
            Box::new(move |reply| inner.with(|ctx| ctx.finish_completion(run_id, reply))),
        );
    }

    /// Why a turn that ended without visible text failed: it spent its output budget on
    /// reasoning, produced reasoning only, or produced nothing.
    fn empty_answer_failure(&self) -> String {
        let Some(state) = self.state.active.as_ref() else {
            return String::new();
        };
        let backend_lines = describe_local_route(&state.request);
        let usage_line = state.last_usage.map(|usage| {
            format!(
                "Usage: {} input tokens, {} output tokens.",
                format_tokens(usage.input_tokens),
                format_tokens(usage.output_tokens)
            )
        });
        let mut lines = Vec::new();
        if self.output_budget_exhausted(state) {
            let cap = self
                .output_budget(&state.request)
                .or(state.last_usage.map(|usage| usage.output_tokens))
                .unwrap_or(0.0);
            lines.push(format!(
                "Local agent request failed: the model used its entire output budget ({} tokens) on reasoning and never started its answer.",
                format_tokens(cap)
            ));
            lines.push(String::new());
            lines.extend(backend_lines);
            lines.extend(usage_line);
            lines.push(String::new());
            lines.push("Raise max_output_tokens for this model in providers.json, or lower its reasoning effort (set supports_reasoning_effort: true for the model and pick a lower reasoning level).".to_string());
        } else if !state.reasoning_text.is_empty() {
            lines.push("Local agent request failed: the model produced reasoning only and no answer or tool calls.".to_string());
            lines.push(String::new());
            lines.extend(backend_lines);
            lines.extend(usage_line);
            lines.push(String::new());
            lines.push("The turn ended normally, so the server delivered no assistant text after the reasoning channel. Check the model's chat template and whether the server streams the final message.".to_string());
        } else {
            lines.push("Local agent request failed: the Harness turn completed without visible assistant output.".to_string());
            lines.push(String::new());
            lines.extend(backend_lines);
            lines.push("Verify the model chat template, streaming response format, and native tool/function-calling support.".to_string());
        }
        lines.join("\n")
    }

    fn finish_completion(&mut self, run_id: u64, reply: Result<Value, transport::RpcError>) {
        let live = |ctx: &Ctx<'_>| {
            ctx.state
                .active
                .as_ref()
                .is_some_and(|state| state.run_id == run_id && !state.settled)
        };
        let failure = match reply {
            Err(error) => Some(error.message),
            Ok(Value::Null) => {
                Some("undefined is not an object (evaluating 'flushed.durable')".to_string())
            }
            Ok(value)
                if value.as_object().and_then(|object| object.get("durable"))
                    == Some(&Value::Bool(true)) =>
            {
                None
            }
            Ok(_) => Some("Local Harness did not acknowledge durable session storage.".to_string()),
        };
        if let Some(failure) = failure {
            if live(self) {
                self.fail_active(HarnessError::new(format!(
                    "Local chat checkpoint could not be saved: {failure}"
                )));
            }
            return;
        }
        if !live(self) {
            return;
        }
        let Some(mut state) = self.state.active.take() else {
            return;
        };
        state.settled = true;
        for prompt in self.state.approval_prompts.drain(..) {
            prompt.cancel();
        }
        if !state.request.workspace_root.is_empty() {
            remove_unused_session_scratch_dir(
                &state.request.workspace_root,
                &state.session_id,
                self.inner.host.flavor(),
            );
        }
        let mut completed = history_values(&state.request);
        completed.push(json!({ "role": "user", "content": state.request.prompt.as_str() }));
        completed.push(json!({ "role": "assistant", "content": state.text.as_str() }));
        let mut metadata = state.session_metadata.clone();
        metadata.through_message_count = completed.len() as u64;
        metadata.transcript_hash = hash_json(&Value::Array(completed));
        metadata.updated_at = to_iso_string(self.inner.clock.now_ms()).unwrap_or_default();
        self.emit_to(
            &state.handlers,
            ProviderEvent::LocalHarnessSession {
                session: Some(metadata),
                session_id: state.session_id.clone(),
            },
        );
        self.emit_to(
            &state.handlers,
            ProviderEvent::FinalAnswerObserved(state.text.clone()),
        );
        let characters = state.text_length() as u64;
        trace(Channel::LocalStream, "harness.request.complete", || {
            let mut fields = Object::new();
            fields.insert("sessionId".into(), Value::from(state.session_id.as_str()));
            fields.insert("responseCharacters".into(), Value::from(characters));
            fields
        });
        state.outcome.settle(Ok(state.text.clone()));
    }
}

/// The failure after two output windows in a row made no visible progress.
fn no_progress_failure(request: &ProviderChatRequest) -> String {
    let backend = request
        .resolved_local_agent_config
        .as_ref()
        .map(|resolved| resolved.local_backend.id())
        .or_else(|| request.route.local_backend.map(|backend| backend.id()))
        .unwrap_or("local");
    let endpoint = request
        .resolved_local_agent_config
        .as_ref()
        .map(|resolved| resolved.base_url.as_str())
        .or_else(|| local_config(request).and_then(|local| local.base_url.as_deref()))
        .unwrap_or("");
    [
        "Local agent request failed: automatic continuation stopped after two output windows made no visible progress.".to_string(),
        String::new(),
        format!("Backend: {backend}"),
        format!("Model: {}", request.route.model_id),
        format!("Endpoint: {}", sanitized_endpoint(endpoint)),
        String::new(),
        "The partial response remains visible. Lower the reasoning effort or raise max_output_tokens if the model supports a larger per-request limit.".to_string(),
    ]
    .join("\n")
}

impl NotificationProcess for Ctx<'_> {
    fn has_child(&self) -> bool {
        self.state.child.is_some()
    }

    fn active(&mut self) -> Option<&mut HarnessRunState> {
        self.state.active.as_mut()
    }

    fn emit(&mut self, event: ProviderEvent) {
        let handlers = self
            .state
            .active
            .as_ref()
            .map(|state| Arc::clone(&state.handlers));
        if let Some(handlers) = handlers {
            self.emit_to(&handlers, event);
        }
    }

    fn now_ms(&self) -> Millis {
        self.inner.clock.now_ms()
    }

    fn check_memory(&mut self, rss_bytes: f64) {
        if let Some(child_id) = self.child_id() {
            Ctx::check_memory(self, child_id, Some(rss_bytes));
        }
    }

    fn fail_active(&mut self, error: HarnessError) {
        Ctx::fail_active(self, error);
    }

    fn try_recover_exhausted_turn(&mut self) -> bool {
        self.try_recover()
    }

    fn complete_active(&mut self) {
        self.complete();
    }

    fn emit_usage(&mut self, usage: &Object) {
        let Some(state) = self.state.active.as_mut() else {
            return;
        };
        let Some(normalized) = normalize_usage(usage, &state.request) else {
            return;
        };
        state.last_usage = Some(normalized);
        let handlers = Arc::clone(&state.handlers);
        self.emit_to(
            &handlers,
            ProviderEvent::ContextUsage(normalized.to_context_usage(None)),
        );
    }
}

/// Runs `request` through `runner`, waiting for failed-session cleanup afterwards and
/// shutting the harness down when the run was cancelled. A disconnect during the prompt is
/// reported with the harness's stderr; the failed turn is never replayed.
pub fn run_local_harness(
    runner: &dyn LocalHarnessRunner,
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    cancel: &CancelToken,
) -> Result<String, HarnessError> {
    let result = runner.run(request, handlers, cancel);
    let process = runner.harness_process();
    let result = match (result, process) {
        (Err(error), Some(process))
            if !cancel.is_cancelled() && is_disconnect_message(&error.message) =>
        {
            process.shutdown();
            Err(HarnessError::new(format!(
                "Local Harness disconnected during session/prompt. {}{}\nYour next prompt will start a fresh Harness session. The failed turn was not retried.",
                error.message,
                on_new_line(&process.failure_details())
            )))
        }
        (result, _) => result,
    };
    if let Some(process) = process {
        process.wait_for_cleanup();
        if cancel.is_cancelled() {
            process.shutdown();
        }
    }
    result
}

/// `/^JSON-RPC.*(?:closed|disconnect)/i`: a transport failure.
fn is_disconnect_message(message: &str) -> bool {
    let first_line = message
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .next()
        .unwrap_or("");
    let lower = first_line.to_lowercase();
    lower.starts_with("json-rpc") && (lower.contains("closed") || lower.contains("disconnect"))
}
