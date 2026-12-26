//! Supervises the separate worker that drives Chromium for the Local browser tools: this
//! program under another argument. The local runtime owns tool orchestration and approvals;
//! this owns worker generations, the browser state of each session (which is never saved) and
//! the cleanup of the browsers the worker starts.

pub mod tools;
pub mod url;

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use ubume_json::{Object, Value};

use super::capability::{ComputerUseCapability, resolve_browser_capability};
use super::types::{ComputerUsePolicy, ComputerUseRequest};
use crate::cancel::CancelToken;
use crate::env::{Env, Platform};
use crate::host::Host;
use crate::latch::Latch;
use crate::process::command_runner::sys::{self, Signal};
use crate::provider_runtime::local_harness::runtime::child::{HarnessChild, ProgramChild};
use crate::provider_runtime::local_harness::runtime::transport::{
    ABORTED_MESSAGE, HarnessTransport, LineTransport, RequestOptions, RpcError, request_blocking,
};
use crate::provider_runtime::local_harness::runtime::{js_number, own_program};
use crate::terminal::external_editor::{make_temp_dir, temp_dir};

pub use url::{browser_url, is_loopback_url};

/// The argument that makes this program serve as the browser worker instead of starting the
/// application.
pub const BROWSER_WORKER_ARGUMENT: &str = "--ubume-browser-worker";

/// What an approval needs to know about the element an interaction targets, read without
/// performing the interaction.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserApprovalState {
    /// The element in words, for the approval prompt (`String(value)` of what the worker
    /// sent).
    pub description: String,
    /// The element's identity; the action may run only while it is unchanged. `None` when
    /// the worker sent none.
    pub identity: Option<Value>,
}

impl BrowserApprovalState {
    /// Reads the worker's answer: its `description` and `identity`, whatever they are.
    pub fn from_value(value: &Value) -> BrowserApprovalState {
        let field = |key: &str| match value {
            Value::Object(object) => object.get(key).cloned(),
            _ => None,
        };
        BrowserApprovalState {
            description: field("description")
                .map_or_else(|| "undefined".to_string(), |value| tools::js_string(&value)),
            identity: field("identity"),
        }
    }
}

/// Whether two identities are the same, as `===` compares them: objects and arrays are
/// never equal to a separately received copy.
pub fn same_identity(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::Object(_) | Value::Array(_)), _)
        | (_, Some(Value::Object(_) | Value::Array(_))) => false,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// What carries out browser actions for the local harness. Every method blocks the calling
/// thread; `cancel` asks the action to stop, and the call still waits for it to drain.
pub trait BrowserBackend: Send + Sync {
    /// Runs one action. The answer is `{ ok: true, value }` or `{ ok: false, error }`, passed
    /// on to the harness unchanged; a disconnect or cancellation becomes a structured error.
    fn execute(
        &self,
        request: &ComputerUseRequest,
        policy: &ComputerUsePolicy,
        cancel: &CancelToken,
    ) -> Value;

    /// Describes the element an interaction targets, for its approval, without acting.
    fn approval_state(
        &self,
        session_id: &str,
        args: &Object,
        typing: bool,
        cancel: &CancelToken,
    ) -> Result<BrowserApprovalState, String>;

    /// Drops one session's browser state; a failure shuts the whole worker down.
    fn close_session(&self, session_id: &str);

    /// Stops the worker and everything it started, waiting for it.
    fn shutdown(&self);

    /// Kills the known browsers at once and starts shutting the worker down without waiting.
    fn terminate(&self);

    /// Whether this worker holds browser state for the session.
    fn has_session(&self, session_id: &str) -> bool;
}

/// A browser process the worker reported, and how to tell it from a later process that
/// reuses its id.
#[derive(Debug, Clone)]
struct BrowserPid {
    owner: u32,
    start: Option<String>,
}

#[derive(Default)]
struct State {
    child: Option<Arc<ProgramChild>>,
    transport: Option<Arc<LineTransport>>,
    ready: Option<Arc<ReadyCell>>,
    browser_pids: BTreeMap<u32, BrowserPid>,
    worker_directory: Option<String>,
    stopping: Option<(u64, Latch)>,
    stopping_count: u64,
    generation: u64,
    sessions: HashSet<String>,
}

/// The outcome of a worker's `initialize`, shared by everyone waiting for it.
#[derive(Default)]
struct ReadyCell {
    outcome: Mutex<Option<Result<(), String>>>,
    done: Latch,
}

impl ReadyCell {
    fn settle(&self, outcome: Result<(), String>) {
        let mut slot = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(outcome);
            self.done.set();
        }
    }

    fn wait(&self) -> Result<(), String> {
        self.done.wait();
        self.outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or(Ok(()))
    }
}

struct Shared {
    capability: Option<ComputerUseCapability>,
    /// The host whose environment, platform and working folder the worker inherits.
    host: Host,
    state: Mutex<State>,
}

/// Supervises one browser worker: started on first use, replaced after a crash, and
/// stopped with every browser it launched. It carries out actions; it is not an agent.
#[derive(Clone)]
pub struct BrowserManager {
    shared: Arc<Shared>,
}

/// The start time of process `pid` from `/proc/<pid>/stat` on Linux, used to recognise a
/// reused process id; `None` elsewhere or when it cannot be read.
fn process_start(pid: u32, platform: Platform) -> Option<String> {
    if platform != Platform::Linux {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rfind(')').map_or(0, |index| index + 2);
    stat.get(after..)?.split(' ').nth(19).map(str::to_string)
}

/// Whether process `pid` still has `owner` as its parent, from `/proc/<pid>/status`.
fn has_parent(pid: u32, owner: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|status| {
        status.lines().any(|line| {
            line.strip_prefix("PPid:").is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_whitespace())
                    && rest.trim_start() == owner.to_string()
            })
        })
    })
}

impl BrowserManager {
    /// A manager that starts its worker for `host` on first use, with `capability` (or
    /// the host's own, resolved at start) as the worker's browser settings.
    pub fn new(capability: Option<ComputerUseCapability>, host: Host) -> BrowserManager {
        BrowserManager {
            shared: Arc::new(Shared {
                capability,
                host,
                state: Mutex::new(State::default()),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The worker's process id, while one runs.
    pub fn worker_pid(&self) -> Option<u32> {
        self.lock().child.as_ref().and_then(|child| child.pid())
    }

    /// The worker's private temporary folder, while one runs.
    pub fn worker_directory(&self) -> Option<String> {
        self.lock().worker_directory.clone()
    }

    /// Kills the browsers the worker reported, after checking on Linux that each process
    /// still has the reported start time and is still a child of the worker, then forgets
    /// them. Process ids 0 and 1 are never signalled.
    fn kill_browsers(&self, state: &mut State) {
        let platform = self.shared.host.platform;
        for (pid, record) in std::mem::take(&mut state.browser_pids) {
            if pid <= 1 {
                continue;
            }
            if platform == Platform::Linux {
                let Some(start) = &record.start else {
                    continue;
                };
                if process_start(pid, platform).as_deref() != Some(start.as_str()) {
                    continue;
                }
                if !has_parent(pid, record.owner) {
                    continue;
                }
            }
            if platform.is_windows() {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            } else {
                // Playwright launches the browser as the leader of its own process group.
                let _ = sys::send_signal(pid, true, Signal::Kill);
            }
        }
    }

    fn remove_worker_directory(state: &mut State, directory: Option<&str>) {
        if let Some(directory) = directory {
            let _ = std::fs::remove_dir_all(directory);
        }
        if state.worker_directory.as_deref() == directory {
            state.worker_directory = None;
        }
    }

    /// Starts the worker when none runs and waits for it to be ready.
    fn ensure_started(&self) -> Result<Arc<LineTransport>, String> {
        let stopping = self.lock().stopping.clone();
        if let Some((_, stopping)) = stopping {
            stopping.wait();
        }
        let ready = {
            let mut state = self.lock();
            if state.child.is_none() || state.transport.is_none() {
                self.start_worker(&mut state);
            }
            state.ready.clone()
        };
        let outcome = ready.map_or(Ok(()), |ready| ready.wait());
        if let Err(error) = outcome {
            self.shutdown();
            return Err(error);
        }
        self.lock()
            .transport
            .clone()
            .ok_or_else(|| "Browser worker disconnected.".to_string())
    }

    fn start_worker(&self, state: &mut State) {
        state.generation += 1;
        let generation = state.generation;
        let host = &self.shared.host;
        let ready = Arc::new(ReadyCell::default());
        state.ready = Some(Arc::clone(&ready));
        let prefix = host.join(&[&temp_dir(host), "ubume-browser-worker-"]);
        let directory = match make_temp_dir(&prefix) {
            Ok(directory) => directory,
            Err(error) => {
                ready.settle(Err(error));
                return;
            }
        };
        state.worker_directory = Some(directory.clone());
        let env = build_browser_worker_env(host, &directory);
        let spawned = own_program(&host.env).and_then(|program| {
            let arguments = [BROWSER_WORKER_ARGUMENT.to_string()];
            ProgramChild::spawn(program, &arguments, &host.cwd, &env, &host.env)
        });
        let (child, pipes) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                Self::remove_worker_directory(state, Some(&directory));
                ready.settle(Err(error));
                return;
            }
        };
        let transport = LineTransport::new(pipes.stdin);
        state.child = Some(Arc::clone(&child));
        state.transport = Some(Arc::clone(&transport));
        // Browser protocol logs, arguments and error call logs are never shown.
        let mut stderr = pipes.stderr;
        thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        let manager = self.clone();
        let owner = Arc::clone(&child);
        transport.on_notification(Arc::new(move |method, params| {
            if method != "browser.process" {
                return;
            }
            let mut state = manager.lock();
            if !state
                .child
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &owner))
            {
                return;
            }
            let Some(pid) = params.get("pid").and_then(reported_pid) else {
                return;
            };
            let Some(owner_pid) = owner.pid() else {
                return;
            };
            if tools::is_truthy(params.get("closed")) {
                state.browser_pids.remove(&pid);
            } else if manager.shared.host.platform != Platform::Linux || has_parent(pid, owner_pid)
            {
                let start = process_start(pid, manager.shared.host.platform);
                state.browser_pids.insert(
                    pid,
                    BrowserPid {
                        owner: owner_pid,
                        start,
                    },
                );
            }
        }));
        let manager = self.clone();
        let failed_child = Arc::clone(&child);
        let failed_transport = Arc::clone(&transport);
        let failed_directory = directory.clone();
        child.on_exit(move |_| {
            let mut state = manager.lock();
            let current = state
                .child
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &failed_child));
            if !current || state.generation != generation {
                return;
            }
            // Reap the browsers before forgetting the worker that owned them.
            manager.kill_browsers(&mut state);
            state.sessions.clear();
            failed_transport.close();
            Self::remove_worker_directory(&mut state, Some(&failed_directory));
            state.child = None;
            state.transport = None;
            state.ready = None;
        });
        transport.start(pipes.stdout);
        let capability = self
            .shared
            .capability
            .clone()
            .unwrap_or_else(|| resolve_browser_capability(&host.env, host));
        let mut params = Object::new();
        params.insert("capability".into(), capability.to_value());
        let cell = Arc::clone(&ready);
        transport.request(
            "initialize",
            Value::Object(params),
            RequestOptions {
                cancel: None,
                timeout: Some((Duration::from_secs(10), TIMED_OUT.to_string())),
            },
            Box::new(move |reply| cell.settle(reply.map(|_| ()).map_err(|error| error.message))),
        );
    }

    /// Sends one request to the worker, starting it when needed. A cancelled call asks the
    /// worker to drain the action rather than abandoning it; a failed request stops the
    /// worker.
    fn call(&self, method: &str, params: Object, cancel: &CancelToken) -> Result<Value, String> {
        let transport = self.ensure_started()?;
        if cancel.is_cancelled() {
            return Err(ABORTED_MESSAGE.to_string());
        }
        let mut cancel_params = Object::new();
        if let Some(call_id) = params.get("callId") {
            cancel_params.insert("callId".into(), call_id.clone());
        }
        let finished = Arc::new(AtomicBool::new(false));
        {
            let transport = Arc::clone(&transport);
            let finished = Arc::clone(&finished);
            cancel.on_cancel(move || {
                if !finished.load(Ordering::SeqCst) {
                    transport.notify("browser.cancel", Value::Object(cancel_params));
                }
            });
        }
        let reply = request_blocking(
            &transport,
            method,
            Value::Object(params),
            RequestOptions {
                cancel: None,
                timeout: Some((Duration::from_secs(40), TIMED_OUT.to_string())),
            },
        );
        let outcome = match reply {
            Ok(result) => {
                if cancel.is_cancelled() {
                    Err(ABORTED_MESSAGE.to_string())
                } else {
                    Ok(result)
                }
            }
            Err(RpcError { message, .. }) => {
                self.shutdown();
                Err(message)
            }
        };
        finished.store(true, Ordering::SeqCst);
        outcome
    }

    /// Starts stopping the worker, synchronously as far as recording that a shutdown is under
    /// way: what is left to wait for, if anything.
    fn begin_stop(&self) -> StopStep {
        let mut state = self.lock();
        if let Some((_, stopping)) = state.stopping.clone() {
            return StopStep::Join(stopping);
        }
        state.sessions.clear();
        let directory = state.worker_directory.clone();
        let Some(child) = state.child.clone() else {
            self.kill_browsers(&mut state);
            Self::remove_worker_directory(&mut state, directory.as_deref());
            return StopStep::Done;
        };
        let latch = Latch::new();
        state.stopping_count += 1;
        state.stopping = Some((state.stopping_count, latch.clone()));
        StopStep::Run(StopPlan {
            child,
            transport: state.transport.clone(),
            directory,
            id: state.stopping_count,
            latch,
        })
    }

    /// Carries out a shutdown: asks the worker to stop, then escalates, removing every
    /// browser and temporary folder it owned.
    fn finish_stop(&self, plan: StopPlan) {
        if let Some(transport) = &plan.transport {
            let _ = request_blocking(
                transport,
                "shutdown",
                Value::Object(Object::new()),
                RequestOptions {
                    cancel: None,
                    timeout: Some((Duration::from_secs(2), TIMED_OUT.to_string())),
                },
            );
        }
        {
            let mut state = self.lock();
            self.kill_browsers(&mut state);
        }
        if let Some(transport) = &plan.transport {
            transport.close();
        }
        plan.child.kill(Signal::Term);
        if !plan.child.wait_exit(Duration::from_millis(1_500)) {
            plan.child.kill(Signal::Kill);
        }
        let mut state = self.lock();
        if state
            .child
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &plan.child))
        {
            state.child = None;
            state.transport = None;
            state.ready = None;
        }
        Self::remove_worker_directory(&mut state, plan.directory.as_deref());
        if state
            .stopping
            .as_ref()
            .is_some_and(|(id, _)| *id == plan.id)
        {
            state.stopping = None;
        }
        drop(state);
        plan.latch.set();
    }

    /// Stops the worker and waits for it: asks it to shut down, then escalates, removing every
    /// browser and temporary folder it owned. Concurrent calls share one shutdown.
    pub fn stop(&self) {
        match self.begin_stop() {
            StopStep::Done => {}
            StopStep::Join(latch) => latch.wait(),
            StopStep::Run(plan) => self.finish_stop(plan),
        }
    }

    /// Kills the known browsers and removes the worker's temporary folder: what must happen
    /// when the app exits, even without a shutdown.
    pub fn exit_cleanup(&self) {
        let mut state = self.lock();
        self.kill_browsers(&mut state);
        let directory = state.worker_directory.clone();
        Self::remove_worker_directory(&mut state, directory.as_deref());
    }
}

/// What is left of a shutdown once [`BrowserManager::begin_stop`] has run.
enum StopStep {
    /// Nothing ran, so nothing is left.
    Done,
    /// Another shutdown is under way; it sets this latch when done.
    Join(Latch),
    /// This call owns the shutdown.
    Run(StopPlan),
}

/// The worker a shutdown stops, and how to mark the shutdown finished.
struct StopPlan {
    child: Arc<ProgramChild>,
    transport: Option<Arc<LineTransport>>,
    directory: Option<String>,
    id: u64,
    latch: Latch,
}

/// The message of a worker request that ran out of time, as `AbortSignal.timeout` words it.
const TIMED_OUT: &str = "The operation timed out.";

/// A process id the worker reported, read as `Number()` reads it: a safe integer above 1.
fn reported_pid(value: &Value) -> Option<u32> {
    let number = js_number(value);
    (number.is_finite()
        && number.fract() == 0.0
        && number > 1.0
        && number <= 9_007_199_254_740_991.0)
        .then(|| u32::try_from(number as u64).ok())
        .flatten()
}

/// The environment variables the browser worker inherits from the host.
pub const WORKER_ENV_ALLOWLIST: [&str; 19] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "DBUS_SESSION_BUS_ADDRESS",
    "UBUME_BROWSER_EXECUTABLE_PATH",
    "SystemRoot",
    "ComSpec",
    "WINDIR",
    "LOCALAPPDATA",
    "APPDATA",
];

/// The worker's whole environment: fixed values, its private temporary folder, and only the
/// allowlisted variables of the host.
pub fn build_browser_worker_env(host: &Host, worker_directory: &str) -> Env {
    let mut env = Env::new(host.platform);
    for (name, value) in [
        ("DEBUG", ""),
        ("PWDEBUG", "0"),
        ("TMPDIR", worker_directory),
        ("TMP", worker_directory),
        ("TEMP", worker_directory),
        ("NoDefaultCurrentDirectoryInExePath", "1"),
    ] {
        env.set(name, value);
    }
    for name in WORKER_ENV_ALLOWLIST {
        if let Some(value) = host.env.get(name) {
            env.set(name, value);
        }
    }
    env
}

impl BrowserBackend for BrowserManager {
    fn execute(
        &self,
        request: &ComputerUseRequest,
        policy: &ComputerUsePolicy,
        cancel: &CancelToken,
    ) -> Value {
        let mut params = Object::new();
        params.insert("sessionId".into(), Value::from(request.session_id.as_str()));
        params.insert("callId".into(), Value::from(request.call_id.as_str()));
        params.insert("tool".into(), Value::from(request.tool.id()));
        params.insert("arguments".into(), Value::Object(request.arguments.clone()));
        params.insert("networkAccess".into(), Value::from(policy.network_access));
        params.insert("dshHome".into(), Value::from(policy.dsh_home.as_str()));
        let outcome = self
            .call("browser/execute", params, cancel)
            .and_then(|result| {
                let field = |value: &Value, key: &str| match value {
                    Value::Object(object) => object.get(key).cloned(),
                    _ => None,
                };
                if result.is_null() {
                    return Err("null is not an object".to_string());
                }
                let ok = tools::is_truthy(field(&result, "ok").as_ref());
                let tool = request.tool.id();
                if ok && tool == "browser_open" {
                    self.lock().sessions.insert(request.session_id.clone());
                }
                let closed = if tool == "browser_close" {
                    true
                } else if !ok {
                    match field(&result, "error") {
                        None | Some(Value::Null) => {
                            return Err("undefined is not an object".to_string());
                        }
                        Some(error) => field(&error, "code") == Some(Value::from("BROWSER_CLOSED")),
                    }
                } else {
                    false
                };
                if closed {
                    self.lock().sessions.remove(&request.session_id);
                }
                Ok(result)
            });
        outcome.unwrap_or_else(|_| {
            let (code, message) = if cancel.is_cancelled() {
                ("ABORTED", "Browser action cancelled.")
            } else {
                (
                    "BROWSER_CLOSED",
                    "Browser worker disconnected. Call browser_open to start a fresh browser.",
                )
            };
            ubume_json::json!({ "ok": false, "error": { "code": code, "message": message } })
        })
    }

    fn approval_state(
        &self,
        session_id: &str,
        args: &Object,
        typing: bool,
        cancel: &CancelToken,
    ) -> Result<BrowserApprovalState, String> {
        let mut params = Object::new();
        params.insert("sessionId".into(), Value::from(session_id));
        params.insert("arguments".into(), Value::Object(args.clone()));
        params.insert("typing".into(), Value::from(typing));
        params.insert(
            "callId".into(),
            Value::from(format!("approval-{}", uuid::Uuid::new_v4())),
        );
        let value = self.call("browser/approval-state", params, cancel)?;
        if value.is_null() {
            return Err("null is not an object (evaluating 'target.identity')".to_string());
        }
        Ok(BrowserApprovalState::from_value(&value))
    }

    fn close_session(&self, session_id: &str) {
        let transport = {
            let mut state = self.lock();
            state.sessions.remove(session_id);
            state.transport.clone()
        };
        let Some(transport) = transport else {
            return;
        };
        let mut params = Object::new();
        params.insert("sessionId".into(), Value::from(session_id));
        let reply = request_blocking(
            &transport,
            "browser/close-session",
            Value::Object(params),
            RequestOptions {
                cancel: None,
                timeout: Some((Duration::from_secs(35), TIMED_OUT.to_string())),
            },
        );
        if reply.is_err() {
            self.stop();
        }
    }

    fn shutdown(&self) {
        self.stop();
    }

    fn terminate(&self) {
        {
            let mut state = self.lock();
            self.kill_browsers(&mut state);
        }
        if let StopStep::Run(plan) = self.begin_stop() {
            let manager = self.clone();
            thread::spawn(move || manager.finish_stop(plan));
        }
    }

    fn has_session(&self, session_id: &str) -> bool {
        self.lock().sessions.contains(session_id)
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use crate::env::Env;
    use ubume_json::json;

    #[test]
    fn the_worker_gets_an_allowlisted_environment() {
        let env = Env::from_pairs(
            Platform::Linux,
            [
                ("PATH", "/bin"),
                ("HOME", "/home/x"),
                ("DISPLAY", ":0"),
                ("OPENAI_API_KEY", "secret"),
                ("GITHUB_TOKEN", "secret"),
                ("NODE_OPTIONS", "--require /evil.js"),
                ("LD_PRELOAD", "/evil.so"),
                ("UBUME_NODE_PATH", "/opt/node"),
            ],
        );
        let host = Host::new(Platform::Linux, env, "/home/x", "/work");
        let worker = build_browser_worker_env(&host, "/tmp/worker");
        let mut names: Vec<&str> = worker.iter().map(|(name, _)| name).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "DEBUG",
                "DISPLAY",
                "HOME",
                "NoDefaultCurrentDirectoryInExePath",
                "PATH",
                "PWDEBUG",
                "TEMP",
                "TMP",
                "TMPDIR",
            ]
        );
        assert_eq!(worker.get("TMPDIR"), Some("/tmp/worker"));
        assert_eq!(worker.get("PWDEBUG"), Some("0"));
        assert_eq!(worker.get("NoDefaultCurrentDirectoryInExePath"), Some("1"));
    }

    #[test]
    fn reported_process_ids_below_two_or_not_safe_integers_are_refused() {
        for value in [
            json!(0),
            json!(1),
            json!(-5),
            json!(2.5),
            json!("1"),
            json!("abc"),
            json!(null),
            json!(true),
            json!(9_007_199_254_740_993_u64),
            json!(5_000_000_000_u64),
        ] {
            assert_eq!(reported_pid(&value), None, "{value}");
        }
        assert_eq!(reported_pid(&json!(2)), Some(2));
        assert_eq!(reported_pid(&json!(4242)), Some(4242));
        for text in [
            json!("4242"),
            json!(" 4242 "),
            json!("0x1092"),
            json!([4242]),
        ] {
            assert_eq!(reported_pid(&text), Some(4242), "{text}");
        }
    }
}
