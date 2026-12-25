//! Short-lived `codex app-server --listen stdio://` sessions shared by model discovery and
//! usage queries. A session performs the `initialize` handshake, matches responses to
//! requests by id, ignores the server's own notifications and requests, enforces one
//! deadline and a cancel token, and always stops the server's process group before it
//! returns.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::config::settings::{APP_NAME, APP_VERSION};
use crate::env::Platform;
use crate::executables::executable_resolver::build_spawn_spec;
use crate::host::Host;
use crate::process::command_runner::spawn_child;
use crate::process::output_capture::{OutputBuffer, OutputCapture};
use crate::process::process_validation::{
    ExecutableValidationOptions, RealFiles, validate_executable_for_spawn,
};
use crate::providers::codex_subprocess::child::{ChildEvent, ChildProcess, ChildSink, KillSignal};
use crate::terminal::terminal_title::Utf8StreamDecoder;

/// How long after the polite stop request the server's group is killed.
const KILL_DELAY: Duration = Duration::from_millis(1500);

/// The longest delay a JavaScript timer accepts; a longer one fires after one millisecond.
const MAX_TIMER_MS: f64 = 2_147_483_647.0;

/// How a session runs.
#[derive(Debug, Clone, Default)]
pub struct CodexAppServerSessionOptions {
    /// The deadline for the whole session, in milliseconds.
    pub timeout_ms: f64,
    /// The folder the server runs in; the host's when absent.
    pub cwd: Option<String>,
    /// Ends the session early when cancelled.
    pub signal: Option<CancelToken>,
    /// Names the operation in timeout, cancel and exit errors, such as
    /// "Codex model discovery".
    pub operation: String,
}

/// The message for an error value a server reported: its `message` when it has one, the
/// text itself for a string, and the JSON of anything else.
pub fn describe_app_server_error(error: &Value) -> String {
    match error {
        Value::String(text) => text.clone(),
        Value::Object(record) => match record.get("message") {
            Some(Value::String(message)) => message.clone(),
            _ => ubume_json::stringify(error),
        },
        other => ubume_json::stringify(other),
    }
}

type Outcome = Result<Value, String>;

struct SessionState {
    next_request_id: u64,
    /// Why the session no longer takes requests; set once.
    closed_error: Option<String>,
    /// Set when the failure reaches the caller's work: it was waiting for an answer, an
    /// answer was delivered by the same read that failed the session, the failure came from
    /// the deadline or a cancellation, or the work asked something afterwards.
    failure_reached_work: bool,
    /// An answer was delivered while handling the current piece of output.
    answered_now: bool,
    /// Requests sent and not yet collected, with their answer once it is known.
    pending: HashMap<u64, Option<Outcome>>,
    stdout_buffer: String,
    stdout_decoder: Utf8StreamDecoder,
    stderr: OutputBuffer,
    stderr_decoder: Utf8StreamDecoder,
    /// The server has exited and its output has ended.
    closed: bool,
}

/// The longest a line of the server's output may grow before the session fails, in UTF-16
/// units like the reference's string length.
const MAX_STDOUT_LINE_CHARS: usize = 8 * 1024 * 1024;

struct Session {
    state: Mutex<SessionState>,
    /// The server, once started, so an oversized line can stop it at once.
    process: OnceLock<Weak<ChildProcess>>,
    changed: Condvar,
    operation: String,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, SessionState> {
        lock(&self.state)
    }

    /// Ends the session with `error`: every waiting request gets it, and the first error
    /// wins.
    fn fail(&self, state: &mut SessionState, error: String) {
        self.fail_with(state, error, false);
    }

    /// Ends the session with `error`; `external` marks a deadline or a cancellation, which
    /// reaches the work wherever it is.
    fn fail_with(&self, state: &mut SessionState, error: String, external: bool) {
        if state.closed_error.is_some() {
            return;
        }
        let mut waiting = false;
        for answer in state.pending.values_mut() {
            if answer.is_none() {
                *answer = Some(Err(error.clone()));
                waiting = true;
            }
        }
        if waiting || external || state.answered_now {
            state.failure_reached_work = true;
        }
        state.closed_error = Some(error);
        self.changed.notify_all();
    }

    fn parse_line(&self, state: &mut SessionState, line: &str) {
        if js::trim(line).is_empty() {
            return;
        }
        let message = match ubume_json::parse(line) {
            Ok(message) => message,
            Err(error) => {
                self.fail(
                    state,
                    format!("Unable to parse Codex app-server response: {error}"),
                );
                return;
            }
        };
        // Requests from the server carry their own ids; only responses answer ours.
        let Value::Object(message) = message else {
            return;
        };
        if message.contains_key("method") {
            return;
        }
        let Some(id) = message.get("id").and_then(Value::as_f64) else {
            return;
        };
        if id.fract() != 0.0 || id < 1.0 || id > u64::MAX as f64 {
            return;
        }
        let id = id as u64;
        let Some(slot) = state.pending.get_mut(&id) else {
            return;
        };
        if slot.is_some() {
            return;
        }
        let answer = match message.get("error") {
            Some(error) if !error.is_null() => Err(format!(
                "Codex app-server request failed: {}",
                describe_app_server_error(error)
            )),
            _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        *slot = Some(answer);
        state.answered_now = true;
        self.changed.notify_all();
    }

    fn process_stdout(&self, state: &mut SessionState, flush: bool) {
        loop {
            let Some(newline) = state.stdout_buffer.find('\n') else {
                if flush && !js::trim(&state.stdout_buffer).is_empty() {
                    let line = std::mem::take(&mut state.stdout_buffer);
                    self.parse_line(state, &line);
                }
                return;
            };
            let line = state.stdout_buffer[..newline].to_string();
            let line = line.strip_suffix('\r').unwrap_or(&line).to_string();
            state.stdout_buffer.drain(..=newline);
            self.parse_line(state, &line);
        }
    }

    fn on_event(&self, event: ChildEvent) {
        let mut state = self.lock();
        state.answered_now = false;
        match event {
            ChildEvent::Stdout(bytes) => {
                if state.closed_error.is_some() {
                    return;
                }
                let text = state.stdout_decoder.write(&bytes);
                if js::utf16_len(&state.stdout_buffer) + js::utf16_len(&text)
                    > MAX_STDOUT_LINE_CHARS
                {
                    state.stdout_buffer = String::new();
                    self.fail(
                        &mut state,
                        "Codex app-server response line exceeded 8 MiB limit.".to_string(),
                    );
                    if let Some(process) = self.process.get().and_then(Weak::upgrade) {
                        process.kill(KillSignal::Term);
                    }
                    return;
                }
                state.stdout_buffer.push_str(&text);
                self.process_stdout(&mut state, false);
            }
            ChildEvent::Stderr(bytes) => {
                let text = state.stderr_decoder.write(&bytes);
                state.stderr.append(&text);
            }
            ChildEvent::Close(code) => {
                state.closed = true;
                self.changed.notify_all();
                if state.closed_error.is_some() {
                    return;
                }
                let rest = state.stdout_decoder.end();
                state.stdout_buffer.push_str(&rest);
                let rest = state.stderr_decoder.end();
                state.stderr.append(&rest);
                self.process_stdout(&mut state, true);
                if state.closed_error.is_some() {
                    return;
                }
                let stderr = state.stderr.text();
                let stderr = js::trim(&stderr);
                let summary = if stderr.is_empty() {
                    String::new()
                } else {
                    format!(" stderr: {}", js::slice(stderr, 0, 300))
                };
                let code = code.map_or_else(|| "null".to_string(), |code| code.to_string());
                let message = format!(
                    "Codex app-server exited before {} completed (code {code}).{summary}",
                    self.operation
                );
                self.fail(&mut state, message);
            }
        }
    }
}

/// A connection to one running app server, handed to the session's work.
pub struct CodexAppServerClient {
    session: Arc<Session>,
    process: Arc<ChildProcess>,
    deadline: Instant,
    timeout_message: String,
}

impl CodexAppServerClient {
    /// Sends `method` with `params` (an empty object when absent) and waits for the answer.
    /// A response without a result reads as `null`. Fails with the server's error, or with
    /// the session's error once it has ended (deadline, cancellation, exit or unreadable
    /// output).
    pub fn request(&self, method: &str, params: Option<Object>) -> Result<Value, String> {
        let id = {
            let mut state = self.session.lock();
            if let Some(error) = &state.closed_error {
                let error = error.clone();
                state.failure_reached_work = true;
                return Err(error);
            }
            state.next_request_id += 1;
            let id = state.next_request_id;
            state.pending.insert(id, None);
            id
        };
        let mut message = Object::new();
        message.insert("id".into(), Value::from(id));
        message.insert("method".into(), Value::String(method.to_string()));
        message.insert("params".into(), Value::Object(params.unwrap_or_default()));
        // A server that exits early closes its input; the close reports that failure.
        let _ = self.process.write_stdin(&format!(
            "{}\n",
            ubume_json::stringify(&Value::Object(message))
        ));

        let mut state = self.session.lock();
        loop {
            if let Some(answer) = state.pending.get_mut(&id).and_then(Option::take) {
                state.pending.remove(&id);
                return answer;
            }
            if let Some(error) = &state.closed_error {
                let error = error.clone();
                state.pending.remove(&id);
                return Err(error);
            }
            let now = Instant::now();
            if now >= self.deadline {
                self.session
                    .fail_with(&mut state, self.timeout_message.clone(), true);
                continue;
            }
            let (next, _) = self
                .session
                .changed
                .wait_timeout(state, self.deadline - now)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
    }
}

fn timer_duration(timeout_ms: f64) -> Duration {
    let ms = if timeout_ms.is_nan() || timeout_ms < 1.0 || timeout_ms > MAX_TIMER_MS {
        1.0
    } else {
        timeout_ms
    };
    Duration::from_secs_f64(ms / 1000.0)
}

/// Stops the server the way the command runner does: a polite request to the whole group,
/// then a kill 1.5 seconds later unless everything has ended. Returns once the process has
/// closed and nothing of its group is left, or the kill has been sent after the close.
fn stop_and_wait(session: &Session, process: &ChildProcess) {
    let mut state = session.lock();
    if state.closed {
        return;
    }
    let stopping = !process.killed();
    if stopping {
        process.kill(KillSignal::Term);
    }
    let escalate_at = Instant::now() + KILL_DELAY;
    let mut escalated = false;
    loop {
        if state.closed && (!stopping || escalated || !process.group_alive(true)) {
            return;
        }
        let now = Instant::now();
        if stopping && !escalated && now >= escalate_at {
            escalated = true;
            process.kill(KillSignal::Kill);
            continue;
        }
        let wait = if stopping && !escalated {
            escalate_at.saturating_duration_since(now)
        } else {
            Duration::from_millis(50)
        };
        let (next, _) = session
            .changed
            .wait_timeout(state, wait.max(Duration::from_millis(1)))
            .unwrap_or_else(PoisonError::into_inner);
        state = next;
    }
}

/// Starts `executable app-server --listen stdio://`, completes the `initialize` handshake,
/// runs `run` with the connection and returns its result. The deadline, cancellation,
/// unreadable output or an early exit end the session with an error. Either way the server's
/// process group is stopped, and waited for, before this returns.
pub fn with_codex_app_server<T>(
    executable: &str,
    options: &CodexAppServerSessionOptions,
    host: &Host,
    run: impl FnOnce(&CodexAppServerClient) -> Result<T, String>,
) -> Result<T, String> {
    let canceled = format!("{} canceled.", options.operation);
    if options
        .signal
        .as_ref()
        .is_some_and(CancelToken::is_cancelled)
    {
        return Err(canceled);
    }
    let args: Vec<String> = ["app-server", "--listen", "stdio://"]
        .iter()
        .map(|part| (*part).to_string())
        .collect();
    let spec = build_spawn_spec(executable, &args, host.platform, host)?;
    let cwd = options.cwd.clone().unwrap_or_else(|| host.cwd.clone());
    let program = validate_executable_for_spawn(
        &spec.executable,
        &ExecutableValidationOptions {
            label: "Command executable",
            cwd: Some(&cwd),
            ..ExecutableValidationOptions::default()
        },
        host,
        &RealFiles,
    )?;
    let capture = OutputCapture::Bounded {
        max_chars: 64.0 * 1024.0,
    };
    let session = Arc::new(Session {
        state: Mutex::new(SessionState {
            next_request_id: 0,
            closed_error: None,
            failure_reached_work: false,
            answered_now: false,
            pending: HashMap::new(),
            stdout_buffer: String::new(),
            stdout_decoder: Utf8StreamDecoder::new(),
            stderr: OutputBuffer::new(capture)?,
            stderr_decoder: Utf8StreamDecoder::new(),
            closed: false,
        }),
        changed: Condvar::new(),
        process: OnceLock::new(),
        operation: options.operation.clone(),
    });

    let child = match spawn_child(
        &program,
        &spec.args,
        &cwd,
        &host.env,
        &host.env,
        Stdio::piped(),
        !Platform::current().is_windows(),
    ) {
        Ok(child) => child,
        // The runtime reports a failed launch as the session's error.
        Err(failure) => return Err(failure.message),
    };
    let sink_session = Arc::clone(&session);
    let sink: ChildSink = Arc::new(move |event| sink_session.on_event(event));
    let process = ChildProcess::watch(child, sink);
    let _ = session.process.set(Arc::downgrade(&process));

    let deadline = Instant::now() + timer_duration(options.timeout_ms);
    let timeout_message = format!(
        "Timed out waiting for {} after {}ms.",
        options.operation,
        js::number_to_string(options.timeout_ms)
    );
    let abort = options.signal.as_ref().map(|signal| {
        let session = Arc::clone(&session);
        let canceled = canceled.clone();
        (
            signal.clone(),
            signal.on_cancel(move || {
                let mut state = session.lock();
                session.fail_with(&mut state, canceled, true);
            }),
        )
    });

    let client = CodexAppServerClient {
        session: Arc::clone(&session),
        process: Arc::clone(&process),
        deadline,
        timeout_message,
    };
    let outcome = (|| {
        let mut client_info = Object::new();
        client_info.insert("name".into(), Value::String(APP_NAME.to_lowercase()));
        client_info.insert("title".into(), Value::String(APP_NAME.to_string()));
        client_info.insert("version".into(), Value::String(APP_VERSION.to_string()));
        let mut capabilities = Object::new();
        capabilities.insert("experimentalApi".into(), Value::Bool(true));
        let mut params = Object::new();
        params.insert("clientInfo".into(), Value::Object(client_info));
        params.insert("capabilities".into(), Value::Object(capabilities));
        client.request("initialize", Some(params))?;
        run(&client)
    })();

    if let Some((signal, id)) = abort {
        signal.remove(id);
    }
    let failure = {
        let mut state = session.lock();
        // Work that outlives the deadline without asking anything meets the timer too.
        if Instant::now() >= deadline {
            session.fail_with(&mut state, client.timeout_message.clone(), true);
        }
        let failure = state
            .failure_reached_work
            .then(|| state.closed_error.clone())
            .flatten();
        if state.closed_error.is_none() {
            state.closed_error = Some(format!("{} finished.", options.operation));
        }
        state.pending.clear();
        failure
    };
    process.close_stdin();
    stop_and_wait(&session, &process);
    match failure {
        Some(error) => Err(error),
        None => outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    #[test]
    fn server_errors_are_described_by_their_message_or_json() {
        assert_eq!(describe_app_server_error(&json!("plain")), "plain");
        assert_eq!(
            describe_app_server_error(&json!({"code": -32600, "message": "Invalid request"})),
            "Invalid request"
        );
        assert_eq!(
            describe_app_server_error(&json!({"code": 1, "message": 2})),
            r#"{"code":1,"message":2}"#
        );
        assert_eq!(describe_app_server_error(&json!(42)), "42");
        assert_eq!(describe_app_server_error(&json!([1, "a"])), r#"[1,"a"]"#);
        assert_eq!(describe_app_server_error(&json!(false)), "false");
    }

    #[test]
    fn timer_durations_follow_javascript_timers() {
        assert_eq!(timer_duration(3000.0), Duration::from_millis(3000));
        assert_eq!(timer_duration(0.0), Duration::from_millis(1));
        assert_eq!(timer_duration(f64::NAN), Duration::from_millis(1));
        assert_eq!(timer_duration(3e9), Duration::from_millis(1));
    }
}
