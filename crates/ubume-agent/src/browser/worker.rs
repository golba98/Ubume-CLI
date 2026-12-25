//! The worker process. Reference: `bin/ubume-browser-worker.js`.
//!
//! Ubume speaks newline-delimited JSON-RPC with it: `initialize`, `browser/execute`,
//! `browser/approval-state`, `browser/close-session` and `shutdown`, and the notifications
//! `browser.cancel` (to it) and `browser.process` (from it). It gives each call its deadline
//! and hands the work to a [`Backend`]. It ends when its input closes or it is told to stop,
//! always closing the browsers first.
//!
//! Lines are read here and not by the harness transport, which starts a thread for each
//! request before the next line is read: a `browser.cancel` right behind its call could then
//! arrive before the call is known, and be lost. Calls still take effect in the order they
//! arrived: each comes to the backend with a [`Place`] in that order.

mod sys;

use std::any::Any;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ubume_core::CancelToken;
use ubume_core::computer_use::types::{BrowserToolName, ComputerUseRequest};
use ubume_core::provider_runtime::local_harness::runtime::transport::{Place, Places};
use ubume_json::{Object, Value, json};
use ubume_text::js;

const MAX_DEADLINE_MS: f64 = 30_000.0;
const ACTION_TIMEOUT_MS: f64 = 10_000.0;
/// Navigation takes longer than an action.
const NAVIGATION_TIMEOUT_MS: f64 = 30_000.0;
const NAVIGATION_TOOLS: [&str; 5] = [
    "browser_open",
    "browser_navigate",
    "browser_back",
    "browser_forward",
    "browser_reload",
];

const UNAVAILABLE: &str = "Browser worker unavailable.";

/// What does the work. Its calls come at the same time; running those of one session one
/// after another, in the order they arrived, is its task.
///
/// Each call is given its [`Place`] in that order. The backend waits for the place, enters
/// the call into its session's queue, releases the place and only then runs the call: a call
/// that runs while it holds its place holds up every session.
pub trait Backend: Send + Sync {
    /// `{ ok, value }` or `{ ok, error }`.
    fn execute(
        &self,
        request: &ComputerUseRequest,
        access: &Access,
        cancel: &CancelToken,
        place: Place,
    ) -> Value;

    /// Describes the element an interaction targets, without acting.
    fn approval_state(
        &self,
        session_id: &str,
        arguments: &Object,
        typing: bool,
        cancel: &CancelToken,
        place: Place,
    ) -> Result<Value, String>;

    /// Marks the session closed while it holds the place, then ends it.
    fn close_session(&self, session_id: &str, place: Place);

    fn shutdown(&self);
}

/// The policy one call runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub network: bool,
    /// The local harness's home folder.
    pub dsh_home: String,
}

/// Tells Ubume that a browser process has started or, with `true`, has ended.
pub type BrowserProcess = Arc<dyn Fn(u32, bool) + Send + Sync>;

/// Makes the backend on `initialize`, from the capability Ubume sends.
pub type MakeBackend = Box<dyn FnOnce(&Value, BrowserProcess) -> Arc<dyn Backend> + Send>;

/// Runs the worker on standard input and output until it is told to end.
pub fn run(make: MakeBackend) -> ExitCode {
    let Some(stop) = sys::stop_signals() else {
        return ExitCode::FAILURE;
    };
    serve_until(std::io::stdin(), std::io::stdout(), make, stop)
}

/// Runs the worker on `input` and `output`.
pub fn serve(
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    make: MakeBackend,
) -> ExitCode {
    static NEVER: AtomicBool = AtomicBool::new(false);
    serve_until(input, output, make, &NEVER)
}

/// As [`serve`], ending also once `stop` is set.
fn serve_until(
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    make: MakeBackend,
    stop: &AtomicBool,
) -> ExitCode {
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        let mut input = BufReader::new(input);
        let mut line = Vec::new();
        // A last line without its newline is never handled.
        while input
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
            && line.pop() == Some(b'\n')
        {
            if sender.send(std::mem::take(&mut line)).is_err() {
                break;
            }
        }
    });
    let mut worker = Worker {
        output: Arc::new(Output(Mutex::new(Box::new(output)))),
        make: Some(make),
        backend: None,
        places: Places::new(),
        calls: Arc::default(),
        gone: Arc::default(),
        answering: Vec::new(),
    };
    while !stop.load(Ordering::SeqCst) {
        match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                if worker.line(&String::from_utf8_lossy(&line)) {
                    return ExitCode::SUCCESS;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    worker.gone.store(true, Ordering::SeqCst);
    worker.end();
    ExitCode::SUCCESS
}

struct Output(Mutex<Box<dyn Write + Send>>);

impl Output {
    fn write(&self, message: &Value) {
        let mut line = ubume_json::stringify(message);
        line.push('\n');
        let mut output = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A reader that has gone ends the input too, which ends the worker.
        let _ = output
            .write_all(line.as_bytes())
            .and_then(|()| output.flush());
    }

    fn answer(&self, id: Value, result: Result<Value, String>) {
        let frame = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(message) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32603, "message": message },
            }),
        };
        self.write(&frame);
    }
}

/// The calls under way, by id.
type Calls = Arc<Mutex<HashMap<String, CancelToken>>>;

fn calls(calls: &Calls) -> MutexGuard<'_, HashMap<String, CancelToken>> {
    calls.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Worker {
    output: Arc<Output>,
    make: Option<MakeBackend>,
    backend: Option<Arc<dyn Backend>>,
    places: Places,
    calls: Calls,
    /// Set when the input has closed or a signal has come: the reference's process is gone
    /// before a call it cancels then is answered.
    gone: Arc<AtomicBool>,
    /// The threads of the calls, so that ending can let them answer.
    answering: Vec<JoinHandle<()>>,
}

impl Worker {
    /// Handles one line; `true` when it was `shutdown`.
    fn line(&mut self, line: &str) -> bool {
        let Ok(Value::Object(frame)) = ubume_json::parse(js::trim(line)) else {
            return false;
        };
        let id = frame
            .get("id")
            .filter(|id| id.is_string() || id.is_number());
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            return false;
        };
        let params = frame
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let Some(id) = id.cloned() else {
            if method == "browser.cancel"
                && let Some(cancel) = calls(&self.calls).get(&text(&params, "callId")).cloned()
            {
                cancel.cancel();
            }
            return false;
        };
        if method == "initialize" {
            let result = match self.make.take() {
                Some(make) => {
                    let output = Arc::clone(&self.output);
                    let process: BrowserProcess = Arc::new(move |pid, closed| {
                        output.write(&json!({
                            "jsonrpc": "2.0",
                            "method": "browser.process",
                            "params": { "pid": pid, "closed": closed },
                        }));
                    });
                    let capability = params.get("capability").unwrap_or(&Value::Null);
                    self.backend = Some(make(capability, process));
                    Ok(json!({}))
                }
                None => Err("Browser worker already initialized.".to_string()),
            };
            self.output.answer(id, result);
            return false;
        }
        let Some(backend) = self.backend.clone() else {
            self.output.answer(id, Err(UNAVAILABLE.to_string()));
            return false;
        };
        match method {
            "shutdown" => {
                self.end();
                // The cancelled calls answer first.
                let deadline = Instant::now() + Duration::from_secs(1);
                while Instant::now() < deadline
                    && !self.answering.iter().all(JoinHandle::is_finished)
                {
                    thread::sleep(Duration::from_millis(5));
                }
                self.output.answer(id, Ok(json!({})));
                return true;
            }
            "browser/close-session" => {
                let place = self.places.next();
                let output = Arc::clone(&self.output);
                thread::spawn(move || {
                    let session = text(&params, "sessionId");
                    let closed = catch_unwind(AssertUnwindSafe(|| {
                        backend.close_session(&session, place);
                    }));
                    let result = closed.map(|()| json!({})).map_err(|panic| thrown(&*panic));
                    output.answer(id, result);
                });
            }
            _ => self.call(id, method.to_string(), params, backend),
        }
        false
    }

    /// One call, with its deadline and its cancellation.
    fn call(&mut self, id: Value, method: String, params: Object, backend: Arc<dyn Backend>) {
        let place = self.places.next();
        let call_id = text(&params, "callId");
        let cancel = CancelToken::new();
        {
            let mut running = calls(&self.calls);
            if running.contains_key(&call_id) {
                drop(running);
                let message = "Duplicate browser call id.".to_string();
                self.output.answer(id, Err(message));
                return;
            }
            running.insert(call_id.clone(), cancel.clone());
        }
        let output = Arc::clone(&self.output);
        let running = Arc::clone(&self.calls);
        let gone = Arc::clone(&self.gone);
        self.answering.retain(|thread| !thread.is_finished());
        self.answering.push(thread::spawn(move || {
            let timed_out = Arc::new(AtomicBool::new(false));
            let (finished, waiting) = mpsc::channel::<()>();
            {
                let limit = Duration::from_secs_f64(deadline_ms(&method, &params) / 1_000.0);
                let timed_out = Arc::clone(&timed_out);
                let cancel = cancel.clone();
                thread::spawn(move || {
                    if waiting.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                        timed_out.store(true, Ordering::SeqCst);
                        cancel.cancel();
                    }
                });
            }
            let done = catch_unwind(AssertUnwindSafe(|| {
                work(&method, &params, &*backend, &cancel, place)
            }));
            drop(finished);
            let result = match done {
                Ok(Ok(_)) if timed_out.load(Ordering::SeqCst) && method == "browser/execute" => {
                    Ok(json!({
                        "ok": false,
                        "error": {
                            "code": "BROWSER_TIMEOUT",
                            "message": "Browser action timed out. Inspect the page before retrying.",
                        },
                    }))
                }
                Ok(Ok(result)) => Ok(result),
                // What the browser said never leaves the worker.
                _ => Err(if cancel.is_cancelled() {
                    "Browser action cancelled.".to_string()
                } else {
                    "Browser target unavailable.".to_string()
                }),
            };
            // The id is free again before the answer can be read.
            calls(&running).remove(&call_id);
            if !gone.load(Ordering::SeqCst) {
                output.answer(id, result);
            }
        }));
    }

    /// Cancels every call and closes the browsers.
    fn end(&mut self) {
        for cancel in calls(&self.calls).values().cloned().collect::<Vec<_>>() {
            cancel.cancel();
        }
        if let Some(backend) = self.backend.clone() {
            // Every call that arrived has entered its queue before the queues are closed.
            self.places.next().wait();
            backend.shutdown();
        }
    }
}

fn work(
    method: &str,
    params: &Object,
    backend: &dyn Backend,
    cancel: &CancelToken,
    place: Place,
) -> Result<Value, String> {
    match method {
        "browser/execute" => {
            // Ubume sends neither another name nor arguments that are no object. These are
            // the backend's answers to them; its types cannot hold them.
            let refused = |code: &str, message: &str| {
                Ok(json!({ "ok": false, "error": { "code": code, "message": message } }))
            };
            let Some(tool) = BrowserToolName::from_id(&text(params, "tool")) else {
                return refused(
                    "BROWSER_FAILED",
                    "Browser action failed. Inspect the page and check the target; no action was retried automatically.",
                );
            };
            let Some(arguments) = params.get("arguments").and_then(Value::as_object) else {
                return refused("BROWSER_INVALID_ARGUMENTS", "Invalid browser arguments.");
            };
            let request = ComputerUseRequest {
                session_id: text(params, "sessionId"),
                call_id: text(params, "callId"),
                tool,
                arguments: arguments.clone(),
            };
            let access = Access {
                network: params.get("networkAccess") == Some(&Value::Bool(true)),
                dsh_home: text(params, "dshHome"),
            };
            Ok(backend.execute(&request, &access, cancel, place))
        }
        "browser/approval-state" => {
            // The reference reads members of the arguments: of nothing or `null` that
            // throws, and any other value has none, like an empty object.
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => return Err("no arguments".to_string()),
                Some(value) => value.as_object().cloned().unwrap_or_default(),
            };
            backend.approval_state(
                &text(params, "sessionId"),
                &arguments,
                params.get("typing") == Some(&Value::Bool(true)),
                cancel,
                place,
            )
        }
        _ => Err("Unsupported browser request.".to_string()),
    }
}

/// What a panic said, where the reference answers with what was thrown.
fn thrown(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| message.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// JavaScript's `String(params[key])`.
fn text(params: &Object, key: &str) -> String {
    fn string(value: &Value) -> String {
        match value {
            Value::Null => "null".to_string(),
            Value::Bool(flag) => flag.to_string(),
            Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
            Value::String(text) => text.clone(),
            Value::Array(items) => items
                .iter()
                .map(|item| match item {
                    Value::Null => String::new(),
                    other => string(other),
                })
                .collect::<Vec<_>>()
                .join(","),
            Value::Object(_) => "[object Object]".to_string(),
        }
    }
    params
        .get(key)
        .map_or_else(|| "undefined".to_string(), string)
}

/// The time a call may take: its own `timeoutMs` when it runs a tool, between 1 ms and 30 s.
/// A value that is no number gives 1 ms, as `setTimeout` of `NaN` does.
fn deadline_ms(method: &str, params: &Object) -> f64 {
    if method != "browser/execute" {
        return ACTION_TIMEOUT_MS;
    }
    let tool = params.get("tool").and_then(Value::as_str);
    let default = if tool.is_some_and(|tool| NAVIGATION_TOOLS.contains(&tool)) {
        NAVIGATION_TIMEOUT_MS
    } else {
        ACTION_TIMEOUT_MS
    };
    let given = match params
        .get("arguments")
        .and_then(|arguments| arguments.get("timeoutMs"))
    {
        None | Some(Value::Null) => default,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(1.0),
        Some(Value::String(number)) => {
            let number = js::trim(number);
            if number.is_empty() {
                0.0
            } else {
                number.parse().unwrap_or(1.0)
            }
        }
        Some(Value::Array(_) | Value::Object(_)) => 1.0,
    };
    if given.is_nan() {
        1.0
    } else {
        given.clamp(1.0, MAX_DEADLINE_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Closing(mpsc::Sender<()>);

    impl Backend for Closing {
        fn execute(&self, _: &ComputerUseRequest, _: &Access, _: &CancelToken, _: Place) -> Value {
            Value::Null
        }

        fn approval_state(
            &self,
            _: &str,
            _: &Object,
            _: bool,
            _: &CancelToken,
            _: Place,
        ) -> Result<Value, String> {
            Ok(Value::Null)
        }

        fn close_session(&self, _: &str, _: Place) {}

        fn shutdown(&self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn a_stop_closes_the_browsers_and_ends_the_worker_with_its_input_still_open() {
        let (closed, was_closed) = mpsc::channel();
        let (input, mut ubume) = std::io::pipe().unwrap();
        let stop: &'static AtomicBool = Box::leak(Box::default());
        let worker = thread::spawn(move || {
            let make: MakeBackend = Box::new(move |_, _| Arc::new(Closing(closed)));
            serve_until(input, std::io::sink(), make, stop)
        });
        writeln!(ubume, r#"{{"id":"a","method":"initialize","params":{{}}}}"#).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(was_closed.try_recv().is_err());
        stop.store(true, Ordering::SeqCst);
        was_closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(worker.join().unwrap(), ExitCode::SUCCESS);
    }
}
