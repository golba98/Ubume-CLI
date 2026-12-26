//! Runs child processes with streamed output, cancellation, timeouts and summaries, and
//! stops the whole process tree a child started.
//!
//! A run is driven by one worker thread: two reader threads feed it the raw output, and it
//! decodes it, strips title sequences, retains it under the capture policy, calls the stream
//! handlers, enforces the timeout and reports the result once the process has exited and
//! both output streams have closed.

pub(crate) mod sys;

use std::collections::VecDeque;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use ubume_text::js;
use ubume_text::normalize_line_breaks;
use ubume_text::sanitize::{sanitize_terminal_output, sanitize_terminal_stream_chunk};

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis, SystemClock};
use crate::env::{Env, Platform};
use crate::host::Host;
use crate::latch::Latch;
use crate::process::output_capture::{OutputBuffer, OutputCapture};
use crate::process::process_validation::{
    ExecutableValidationOptions, FileProbe, RealFiles, validate_executable_for_spawn,
};
use crate::process::start;
use crate::terminal::terminal_title::{
    TerminalTitleSequenceStripper, TitleOrigin, TitleStream, TitleTraceContext,
};

crate::string_enum! {
    /// How a run ended.
    pub enum CommandStatus {
        Completed = "completed",
        Failed = "failed",
        SpawnError = "spawn_error",
        Timeout = "timeout",
        Canceled = "canceled",
    }
}

crate::string_enum! {
    /// A point in a child process's life, reported so the terminal title can be reasserted
    /// around it.
    pub enum ProcessLifecycle {
        BeforeSpawn = "before-spawn",
        Spawned = "spawned",
        Exit = "exit",
        Error = "error",
        Cancel = "cancel",
    }
}

/// Characters a bounded capture dropped from each stream, in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OmittedOutputChars {
    pub stdout: u64,
    pub stderr: u64,
}

/// What a finished run reports.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandResult {
    pub status: CommandStatus,
    /// The exit code; absent when the process was ended by a signal or never started.
    pub exit_code: Option<i64>,
    /// The signal that ended the process, such as `SIGTERM`.
    pub signal: Option<String>,
    /// Retained standard output, sanitized.
    pub stdout: String,
    /// Retained standard error, sanitized.
    pub stderr: String,
    pub started_at: Millis,
    pub ended_at: Millis,
    pub duration_ms: Millis,
    /// The system error code of a failed launch, such as `ENOENT`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// One line for the user saying how the run went.
    pub user_message: String,
    /// Detail for diagnostics: the launch error or the timeout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_message: Option<String>,
    /// Characters a bounded capture dropped, when any were.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted_output_chars: Option<OmittedOutputChars>,
}

impl CommandResult {
    /// A completed run with no output, stamped at zero: a starting point for fake runners
    /// and tests.
    pub fn completed() -> CommandResult {
        CommandResult {
            status: CommandStatus::Completed,
            exit_code: Some(0),
            signal: None,
            stdout: String::new(),
            stderr: String::new(),
            started_at: 0.0,
            ended_at: 0.0,
            duration_ms: 0.0,
            error_code: None,
            user_message: "Command completed.".to_string(),
            debug_message: None,
            omitted_output_chars: None,
        }
    }
}

/// A process to run: an executable and its argument vector, never a shell string.
#[derive(Debug, Clone, Default)]
pub struct CommandSpec {
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: String,
    /// The child's whole environment; the host's environment when absent.
    pub env: Option<Env>,
    /// Stop the process after this many milliseconds; no limit when absent or not positive.
    pub timeout_ms: Option<f64>,
    /// Text written to the child's standard input. Without it, standard input is closed.
    pub stdin_data: Option<String>,
    /// Leave standard input open after `stdin_data` for later writes through
    /// [`RunningCommand::stdin`].
    pub keep_stdin_open: bool,
    /// Cancels the run when cancelled.
    pub signal: Option<CancelToken>,
    /// What the result's `stdout` and `stderr` retain. Stream handlers always receive every
    /// chunk.
    pub capture: OutputCapture,
}

/// The options of [`run_shell_command`].
#[derive(Debug, Clone, Default)]
pub struct ShellCommandOptions {
    pub cwd: String,
    /// The child's whole environment; the host's environment when absent.
    pub env: Option<Env>,
    pub timeout_ms: Option<f64>,
    pub capture: OutputCapture,
}

/// A callback receiving sanitized output text.
pub type TextHandler = Box<dyn FnMut(&str) + Send>;
/// A callback receiving lifecycle events.
pub type LifecycleHandler = Box<dyn FnMut(ProcessLifecycle) + Send>;

/// Callbacks for a run. Output handlers run on the run's worker thread with each sanitized
/// chunk; lifecycle events are delivered one at a time, in order.
#[derive(Default)]
pub struct CommandStreamHandlers {
    pub on_stdout: Option<TextHandler>,
    pub on_stderr: Option<TextHandler>,
    pub on_process_lifecycle: Option<LifecycleHandler>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ─── Summaries ────────────────────────────────────────────────────────────────

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

static RG_WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?-u:\b)rg(?-u:\b)"));
static FILES_FLAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"--files(?-u:\b)"));
static LIST_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?:get-childitem|ls|dir)(?-u:\b)"));
static SEARCH_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?:rg|grep|select-string|findstr)(?-u:\b)"));
static PATH_SUFFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i-u:\.[a-z0-9_-]+)$"));
static MISSING_COMMAND: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u:not recognized|not found|no such file)"));

/// The non-blank lines of sanitized output, trimmed.
fn output_lines(text: &str) -> Vec<String> {
    let safe = sanitize_terminal_output(text);
    normalize_line_breaks(&safe)
        .split('\n')
        .map(js::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn pluralize(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn looks_like_path(line: &str) -> bool {
    line.contains(['\\', '/']) || PATH_SUFFIX.is_match(line)
}

/// What [`build_user_message`] needs to know about a finished run.
#[derive(Debug, Clone, Copy)]
pub struct UserMessageInput<'a> {
    /// The executable or shell command as shown to the user.
    pub executable: &'a str,
    /// The launch error code, such as `ENOENT`.
    pub code: Option<&'a str>,
    pub exit_code: Option<i64>,
    /// Raw standard error.
    pub stderr: &'a str,
    pub signal: Option<&'a str>,
    pub status: CommandStatus,
}

/// The one line shown for a finished run: why it failed, or that it completed.
pub fn build_user_message(input: &UserMessageInput<'_>) -> String {
    let sanitized = sanitize_terminal_output(input.stderr);
    let stderr_line = sanitized
        .split('\n')
        .map(|line| js::trim(line.strip_suffix('\r').unwrap_or(line)))
        .find(|line| !line.is_empty());
    let executable = input.executable;
    if input.status == CommandStatus::SpawnError && input.code == Some("ENOENT") {
        return format!("`{executable}` is not installed or not available on PATH.");
    }
    if input.status == CommandStatus::SpawnError && input.code == Some("EACCES") {
        return format!("`{executable}` could not be executed because permission was denied.");
    }
    if input.status == CommandStatus::Timeout {
        return "Command timed out before it could finish.".to_string();
    }
    if input.status == CommandStatus::Canceled {
        return "Command was canceled.".to_string();
    }
    if let Some(signal) = input.signal.filter(|signal| !signal.is_empty()) {
        return format!("Command exited after receiving signal {signal}.");
    }
    if input.exit_code == Some(1)
        && let Some(line) = stderr_line.filter(|line| MISSING_COMMAND.is_match(line))
    {
        return line.to_string();
    }
    if input.exit_code == Some(1) && executable == "rg" && stderr_line.is_none() {
        return "ripgrep returned no matches.".to_string();
    }
    if let Some(code) = input.exit_code.filter(|code| *code != 0) {
        return stderr_line.map_or_else(
            || format!("Command exited with code {code}."),
            str::to_string,
        );
    }
    "Command completed.".to_string()
}

/// A short summary of a run for display: the failure message when it failed, otherwise a
/// count of what the output holds, judged from the command and the sanitized output.
pub fn summarize_command_result(command: &str, result: &CommandResult) -> String {
    if result.status != CommandStatus::Completed
        || result.exit_code != Some(0)
        || result
            .signal
            .as_deref()
            .is_some_and(|signal| !signal.is_empty())
    {
        return result.user_message.clone();
    }

    let lines = output_lines(&result.stdout);
    let Some(first_line) = lines.first() else {
        return "Completed with no output.".to_string();
    };
    let count = lines.len();
    let all_paths = lines.iter().all(|line| looks_like_path(line));

    let lower_command = command.to_lowercase();
    if RG_WORD.is_match(&lower_command) && FILES_FLAG.is_match(&lower_command) {
        return format!("Found {}.", pluralize(count, "file", "files"));
    }
    if LIST_COMMAND.is_match(&lower_command) {
        return format!("Listed {}.", pluralize(count, "item", "items"));
    }
    if SEARCH_COMMAND.is_match(&lower_command) {
        return format!("Found {}.", pluralize(count, "match", "matches"));
    }
    if count == 1 {
        return first_line.clone();
    }
    if all_paths {
        return format!("Returned {}.", pluralize(count, "path", "paths"));
    }
    format!("Produced {} of output.", pluralize(count, "line", "lines"))
}

// ─── Shared run state ─────────────────────────────────────────────────────────

/// Delivers lifecycle events one at a time and in order, even when a handler reports an
/// event itself or another thread reports one meanwhile.
#[derive(Default)]
struct LifecycleQueue {
    handler: Option<LifecycleHandler>,
    queue: VecDeque<ProcessLifecycle>,
    busy: bool,
}

#[derive(Default)]
struct ControlState {
    closed: bool,
    canceled: bool,
}

struct Control {
    state: Mutex<ControlState>,
    events: Mutex<Option<SyncSender<Event>>>,
    lifecycle: Mutex<LifecycleQueue>,
}

impl Control {
    fn emit(&self, event: ProcessLifecycle) {
        let mut slot = lock(&self.lifecycle);
        slot.queue.push_back(event);
        if slot.busy {
            return;
        }
        slot.busy = true;
        while let Some(next) = slot.queue.pop_front() {
            let mut handler = slot.handler.take();
            drop(slot);
            if let Some(handler) = handler.as_mut() {
                handler(next);
            }
            slot = lock(&self.lifecycle);
            slot.handler = handler;
        }
        slot.busy = false;
    }

    fn cancel(&self) {
        {
            let mut state = lock(&self.state);
            if state.closed || state.canceled {
                return;
            }
            state.canceled = true;
        }
        self.emit(ProcessLifecycle::Cancel);
        // Only wakes a worker that waits for output. With a full queue it is awake, and it looks
        // at the state above before each piece it takes.
        if let Some(events) = lock(&self.events).as_ref() {
            let _ = events.try_send(Event::Stop);
        }
    }

    fn is_canceled(&self) -> bool {
        lock(&self.state).canceled
    }
}

/// Where the result of a run is handed over.
#[derive(Default)]
struct ResultSlot {
    value: Mutex<Option<CommandResult>>,
    ready: Condvar,
}

impl ResultSlot {
    fn put(&self, result: CommandResult) {
        let mut value = lock(&self.value);
        if value.is_none() {
            *value = Some(result);
        }
        drop(value);
        self.ready.notify_all();
    }
}

#[derive(Default)]
struct StdinState {
    pipe: Option<ChildStdin>,
    /// The spec's `stdin_data`, written before anything else.
    pending: Option<String>,
    close_after_pending: bool,
}

impl StdinState {
    fn flush_pending(&mut self) {
        let Some(data) = self.pending.take() else {
            return;
        };
        if let Some(pipe) = self.pipe.as_mut() {
            // A child that exits before reading closes the pipe; its exit reports that.
            let _ = pipe.write_all(data.as_bytes()).and_then(|()| pipe.flush());
        }
        if self.close_after_pending {
            self.pipe = None;
        }
    }
}

/// A child's standard input, shared so it can be written from any thread.
#[derive(Clone, Default)]
pub struct StdinHandle {
    state: Arc<Mutex<StdinState>>,
}

impl StdinHandle {
    /// Writes `text` after the spec's `stdin_data`; false when standard input is closed or
    /// the child stopped reading.
    pub fn write(&self, text: &str) -> bool {
        let mut state = lock(&self.state);
        state.flush_pending();
        match state.pipe.as_mut() {
            Some(pipe) => pipe
                .write_all(text.as_bytes())
                .and_then(|()| pipe.flush())
                .is_ok(),
            None => false,
        }
    }

    /// Closes standard input, so the child sees the end of its input.
    pub fn end(&self) {
        let mut state = lock(&self.state);
        state.flush_pending();
        state.pipe = None;
    }

    /// Whether standard input is still open.
    pub fn is_open(&self) -> bool {
        lock(&self.state).pipe.is_some()
    }
}

impl std::fmt::Debug for StdinHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StdinHandle")
            .field("open", &self.is_open())
            .finish()
    }
}

/// Cancels a run from any thread.
#[derive(Clone)]
pub struct Canceler {
    control: Arc<Control>,
}

impl Canceler {
    /// Cancels the run: the result becomes `canceled` and the process tree is stopped. Does
    /// nothing once the process has closed, or after the first call.
    pub fn cancel(&self) {
        self.control.cancel();
    }
}

impl std::fmt::Debug for Canceler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Canceler")
    }
}

/// A started run. The result is reported once the process has exited and its output has
/// closed; [`RunningCommand::stopped`] is set once the process tree has been torn down,
/// which after a cancellation can be later. Callers that cancel wait for it before releasing
/// what the process used.
pub struct RunningCommand {
    pid: Option<u32>,
    slot: Arc<ResultSlot>,
    stopped: Latch,
    control: Arc<Control>,
    stdin: StdinHandle,
}

impl std::fmt::Debug for RunningCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunningCommand")
            .field("pid", &self.pid)
            .field("stopped", &self.stopped.is_set())
            .finish()
    }
}

impl RunningCommand {
    /// The child's process id; absent when it never started.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Blocks until the result is reported.
    pub fn wait(&self) -> CommandResult {
        let mut value = lock(&self.slot.value);
        loop {
            if let Some(result) = value.as_ref() {
                return result.clone();
            }
            value = self
                .slot
                .ready
                .wait(value)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Blocks until the result is reported or `limit` passes.
    pub fn wait_timeout(&self, limit: Duration) -> Option<CommandResult> {
        let value = lock(&self.slot.value);
        let (value, _) = self
            .slot
            .ready
            .wait_timeout_while(value, limit, |value| value.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        value.clone()
    }

    /// The result, if it has been reported.
    pub fn try_result(&self) -> Option<CommandResult> {
        lock(&self.slot.value).clone()
    }

    /// Set once the process tree has been torn down.
    pub fn stopped(&self) -> Latch {
        self.stopped.clone()
    }

    /// Cancels the run. See [`Canceler::cancel`].
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// A handle that cancels this run from another thread.
    pub fn canceler(&self) -> Canceler {
        Canceler {
            control: Arc::clone(&self.control),
        }
    }

    /// The child's standard input; open after the spec's data only when the spec asked to
    /// keep it open.
    pub fn stdin(&self) -> StdinHandle {
        self.stdin.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    fn index(self) -> usize {
        match self {
            Stream::Stdout => 0,
            Stream::Stderr => 1,
        }
    }
}

enum Event {
    Output(Stream, Vec<u8>),
    Closed(Stream),
    /// The run was cancelled.
    Stop,
}

/// How many pieces of output, each up to 64 KiB, may wait to be handled. After that the program
/// waits for its reader, as it does in the reference, which reads and handles output on one
/// thread. Without a limit a program that prints without end fills the memory.
///
/// Large enough that a program which first prints megabytes and only then reads its input does
/// not lock up with a handler that is answering it.
const QUEUED_OUTPUT: usize = 256;

// ─── Starting ─────────────────────────────────────────────────────────────────

/// Starts `spec.executable` with `spec.args` directly, without a shell. An executable that
/// carries shell syntax or arguments is refused with an error before anything starts; a
/// launch failure is reported in the result instead.
pub fn run_command(
    spec: CommandSpec,
    handlers: CommandStreamHandlers,
    host: &Host,
) -> Result<RunningCommand, String> {
    run_process(spec, None, handlers, host, Arc::new(SystemClock))
}

/// [`run_command`] with the clock that stamps the result.
pub fn run_command_with_clock(
    spec: CommandSpec,
    handlers: CommandStreamHandlers,
    host: &Host,
    clock: Arc<dyn Clock>,
) -> Result<RunningCommand, String> {
    run_process(spec, None, handlers, host, clock)
}

/// Runs shell text through `/bin/sh -c`, or `cmd.exe /d /s /c` when the host is Windows.
/// The caller owns the decision that the text is safe to run; cancellation still stops the
/// whole tree.
pub fn run_shell_command(
    command: &str,
    options: ShellCommandOptions,
    handlers: CommandStreamHandlers,
    host: &Host,
) -> Result<RunningCommand, String> {
    let (executable, args) = shell_invocation(command, host.platform);
    let executable = if host.platform.is_windows() {
        resolve_windows_system_binary(WindowsSystemBinary::CmdExe, host, &RealFiles)
    } else {
        executable.to_string()
    };
    let spec = CommandSpec {
        executable,
        args,
        cwd: options.cwd,
        env: options.env,
        timeout_ms: options.timeout_ms,
        capture: options.capture,
        ..CommandSpec::default()
    };
    run_process(spec, Some(command), handlers, host, Arc::new(SystemClock))
}

/// The system programs the app starts by full path on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsSystemBinary {
    CmdExe,
    TaskkillExe,
    WhereExe,
}

impl WindowsSystemBinary {
    fn file_name(self) -> &'static str {
        match self {
            WindowsSystemBinary::CmdExe => "cmd.exe",
            WindowsSystemBinary::TaskkillExe => "taskkill.exe",
            WindowsSystemBinary::WhereExe => "where.exe",
        }
    }
}

/// Where a Windows system program is, so that a program of the same name in the current
/// folder is never started. Off Windows, and when nothing is found at the full path, the bare
/// name. `cmd.exe` is `ComSpec` when that exists; otherwise the program is looked for in
/// `%SystemRoot%\System32` (`C:\Windows` when `SystemRoot` is unset or empty).
pub fn resolve_windows_system_binary(
    binary: WindowsSystemBinary,
    host: &Host,
    files: &dyn FileProbe,
) -> String {
    let name = binary.file_name();
    if !host.platform.is_windows() {
        return name.to_string();
    }
    if binary == WindowsSystemBinary::CmdExe
        && let Some(comspec) = host.env.get_trimmed("ComSpec")
        && files.exists(comspec)
    {
        return comspec.to_string();
    }
    let root = host
        .env
        .get("SystemRoot")
        .filter(|root| !root.is_empty())
        .unwrap_or("C:\\Windows");
    let system32 = host.flavor().join(&[root, "System32", name]);
    if files.exists(&system32) {
        system32
    } else {
        name.to_string()
    }
}

/// The environment a child starts with: `env`, or the host's when there is none. On Windows
/// the current folder is also never searched for programs.
pub fn child_environment(env: Option<&Env>, host: &Host) -> Env {
    let mut env = env.cloned().unwrap_or_else(|| host.env.clone());
    if host.platform.is_windows() {
        env.set("NoDefaultCurrentDirectoryInExePath", "1");
    }
    env
}

/// The shell and arguments that run `command` on `platform`.
pub fn shell_invocation(command: &str, platform: Platform) -> (&'static str, Vec<String>) {
    if platform.is_windows() {
        (
            "cmd.exe",
            vec!["/d".into(), "/s".into(), "/c".into(), command.to_string()],
        )
    } else {
        ("/bin/sh", vec!["-c".into(), command.to_string()])
    }
}

/// Runs `spec`, waits for the result and for the process tree to stop, and returns the
/// result: for callers that only need the outcome.
pub fn run_command_to_completion(spec: CommandSpec, host: &Host) -> Result<CommandResult, String> {
    let runner = run_command(spec, CommandStreamHandlers::default(), host)?;
    let result = runner.wait();
    runner.stopped().wait();
    Ok(result)
}

/// A launch that failed before the process existed: the system error code, such as
/// `ENOENT`, and the runtime's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnFailure {
    pub(crate) code: String,
    pub(crate) message: String,
}

fn spawn_failure(code: &str, description: &str, path: &str) -> SpawnFailure {
    let call = if Platform::current().is_windows() {
        "uv_spawn"
    } else {
        "posix_spawn"
    };
    SpawnFailure {
        code: code.to_string(),
        message: format!("{code}: {description}, {call} '{path}'"),
    }
}

fn not_on_path(executable: &str) -> SpawnFailure {
    SpawnFailure {
        code: "ENOENT".to_string(),
        message: format!("Executable not found in $PATH: \"{executable}\""),
    }
}

fn describe_spawn_error(error: &std::io::Error) -> (&'static str, &'static str) {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
        ErrorKind::ArgumentListTooLong => ("E2BIG", "argument list too long"),
        ErrorKind::ExecutableFileBusy => ("ETXTBSY", "text file is busy"),
        ErrorKind::OutOfMemory => ("ENOMEM", "not enough memory"),
        ErrorKind::InvalidInput => ("EINVAL", "invalid argument"),
        _ => ("UNKNOWN", "unknown error"),
    }
}

/// The file a launcher runs for a bare `name`: the first regular, executable file of that
/// name on `path_list`, with relative entries read from `cwd`.
fn search_path(name: &str, path_list: &str, cwd: &str) -> Option<String> {
    path_list
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| crate::path::posix::resolve(cwd, &[cwd, dir, name]))
        .find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file())
                && sys::can_execute(std::path::Path::new(candidate))
        })
}

/// Starts `executable` the way the reference's runtime does: a bare name is looked up on the
/// `PATH` of `env` (or of `host_env` when `env` has none), a missing working folder or
/// executable is reported with the runtime's error code and message, and standard output
/// and error are piped. `new_group` puts the child in a process group of its own.
pub(crate) fn spawn_child(
    executable: &str,
    args: &[String],
    cwd: &str,
    env: &Env,
    host_env: &Env,
    stdin: Stdio,
    new_group: bool,
) -> Result<Child, SpawnFailure> {
    let windows = Platform::current().is_windows();
    let bare = if windows {
        !executable.contains(['\\', '/'])
    } else {
        !executable.contains('/')
    };
    if !std::fs::metadata(cwd).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(spawn_failure(
            "ENOENT",
            "no such file or directory",
            executable,
        ));
    }
    let program = if bare && !windows {
        let path_list = env
            .get("PATH")
            .or_else(|| host_env.get("PATH"))
            .unwrap_or("");
        search_path(executable, path_list, cwd).ok_or_else(|| not_on_path(executable))?
    } else {
        executable.to_string()
    };

    let mut command = Command::new(&program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter())
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if new_group {
        sys::start_new_process_group(&mut command);
    }
    start::spawn(&mut command).map_err(|error| launch_failure(&error, executable, &program))
}

/// The exit code the reference's runtime reports for `status`: none for a signal, and
/// unsigned on Windows.
pub(crate) fn exit_code_of(status: &std::process::ExitStatus) -> Option<i64> {
    status.code().map(|code| {
        if Platform::current().is_windows() {
            i64::from(code.cast_unsigned())
        } else {
            i64::from(code)
        }
    })
}

/// The code and message the reference's runtime gives when starting `executable` (run as
/// `program`) failed with `error`.
pub(crate) fn launch_failure(
    error: &std::io::Error,
    executable: &str,
    program: &str,
) -> SpawnFailure {
    let bare = if Platform::current().is_windows() {
        !executable.contains(['\\', '/'])
    } else {
        !executable.contains('/')
    };
    if bare && error.kind() == std::io::ErrorKind::NotFound {
        return not_on_path(executable);
    }
    let (code, description) = describe_spawn_error(error);
    spawn_failure(code, description, program)
}

fn run_process(
    spec: CommandSpec,
    display_executable: Option<&str>,
    handlers: CommandStreamHandlers,
    host: &Host,
    clock: Arc<dyn Clock>,
) -> Result<RunningCommand, String> {
    let started_at = clock.now_ms();
    let executable = validate_executable_for_spawn(
        &spec.executable,
        &ExecutableValidationOptions {
            label: "Command executable",
            cwd: Some(&spec.cwd),
            ..ExecutableValidationOptions::default()
        },
        host,
        &RealFiles,
    )?;
    let display_executable = display_executable.map_or_else(|| executable.clone(), str::to_string);
    let buffers = [
        OutputBuffer::new(spec.capture)?,
        OutputBuffer::new(spec.capture)?,
    ];
    let strippers = [
        TerminalTitleSequenceStripper::new(TitleTraceContext::new(
            "src/core/process/commandRunner.ts:shell.stdout",
            TitleStream::Stdout,
            TitleOrigin::Shell,
        )),
        TerminalTitleSequenceStripper::new(TitleTraceContext::new(
            "src/core/process/commandRunner.ts:shell.stderr",
            TitleStream::Stderr,
            TitleOrigin::Shell,
        )),
    ];

    let control = Arc::new(Control {
        state: Mutex::new(ControlState::default()),
        events: Mutex::new(None),
        lifecycle: Mutex::new(LifecycleQueue {
            handler: handlers.on_process_lifecycle,
            ..LifecycleQueue::default()
        }),
    });
    let slot = Arc::new(ResultSlot::default());
    let stopped = Latch::new();
    let stdin = StdinHandle::default();
    let watch_signal = |control: &Arc<Control>| {
        if let Some(token) = &spec.signal {
            let control = Arc::clone(control);
            token.on_cancel(move || control.cancel());
        }
    };

    control.emit(ProcessLifecycle::BeforeSpawn);
    let env = child_environment(spec.env.as_ref(), host);
    let spawned = spawn_child(
        &executable,
        &spec.args,
        &spec.cwd,
        &env,
        &host.env,
        if spec.stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        },
        true,
    );
    control.emit(ProcessLifecycle::Spawned);

    let mut worker = Worker {
        control: Arc::clone(&control),
        slot: Arc::clone(&slot),
        stopped: stopped.clone(),
        clock,
        started_at,
        display_executable,
        timeout_ms: spec.timeout_ms,
        buffers,
        strippers,
        handlers: [handlers.on_stdout, handlers.on_stderr],
        pid: None,
        child: None,
        taskkill: resolve_windows_system_binary(WindowsSystemBinary::TaskkillExe, host, &RealFiles),
    };

    let mut child = match spawned {
        Ok(child) => child,
        Err(failure) => {
            watch_signal(&control);
            worker.fail_to_spawn(failure);
            return Ok(RunningCommand {
                pid: None,
                slot,
                stopped,
                control,
                stdin,
            });
        }
    };
    let pid = child.id();
    worker.pid = Some(pid);
    // Cancelled before the start: stopped here, as the reference does it, and not only once the
    // threads below run. On a busy machine the program would get to work in the meantime.
    let mut teardown = Teardown::default();
    if spec.signal.as_ref().is_some_and(CancelToken::is_cancelled) {
        control.cancel();
        worker.stop(&mut teardown);
    }

    if let Some(data) = spec.stdin_data.clone() {
        let mut state = lock(&stdin.state);
        state.pipe = child.stdin.take();
        state.pending = Some(data);
        state.close_after_pending = !spec.keep_stdin_open;
        drop(state);
        // Written off this thread, so a child that is slow to read cannot block the caller.
        let shared = stdin.clone();
        let _ = thread::Builder::new()
            .name("ubume-stdin".into())
            .spawn(move || lock(&shared.state).flush_pending());
    }

    let (sender, receiver) = mpsc::sync_channel(QUEUED_OUTPUT);
    let outputs = child.stdout.take().zip(child.stderr.take());
    let events = sender.clone();
    let reader = thread::Builder::new()
        .name("ubume-output".into())
        .spawn(move || {
            const STREAMS: [Stream; 2] = [Stream::Stdout, Stream::Stderr];
            if let Some((stdout, stderr)) = outputs {
                sys::read_outputs(stdout, stderr, &|index, bytes| {
                    events.send(Event::Output(STREAMS[index], bytes)).is_ok()
                });
            }
            for stream in STREAMS {
                let _ = events.send(Event::Closed(stream));
            }
        });
    if let Err(error) = reader {
        let _ = child.kill();
        return Err(format!("Could not read the command's output: {error}"));
    }
    *lock(&control.events) = Some(sender);
    watch_signal(&control);

    worker.child = Some(child);
    let started = Instant::now();
    thread::Builder::new()
        .name("ubume-command".into())
        .spawn(move || worker.drive(&receiver, started, teardown))
        .map_err(|error| format!("Could not start the command worker: {error}"))?;

    Ok(RunningCommand {
        pid: Some(pid),
        slot,
        stopped,
        control,
        stdin,
    })
}

// ─── Driving ──────────────────────────────────────────────────────────────────

/// How long after the polite stop request the tree is killed.
const KILL_DELAY: Duration = Duration::from_millis(1500);

/// How often the exit is polled once both output streams have closed.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// The longest delay a JavaScript timer accepts; a longer one fires after one millisecond.
const MAX_TIMER_MS: f64 = 2_147_483_647.0;

struct Worker {
    control: Arc<Control>,
    slot: Arc<ResultSlot>,
    stopped: Latch,
    clock: Arc<dyn Clock>,
    started_at: Millis,
    display_executable: String,
    timeout_ms: Option<f64>,
    buffers: [OutputBuffer; 2],
    strippers: [TerminalTitleSequenceStripper; 2],
    handlers: [Option<TextHandler>; 2],
    pid: Option<u32>,
    child: Option<Child>,
    /// What stops a Windows process tree: `taskkill.exe` by its full path when it exists.
    taskkill: String,
}

struct Finish {
    status: CommandStatus,
    exit_code: Option<i64>,
    signal: Option<String>,
    error_code: Option<String>,
    debug_message: Option<String>,
}

/// The timer state of a run.
#[derive(Default)]
struct Teardown {
    stopping: bool,
    timed_out: bool,
    kill_deadline: Option<Instant>,
    /// Whether the tree was killed. Nothing more can be done about it then.
    killed: bool,
}

impl Worker {
    fn fail_to_spawn(mut self, failure: SpawnFailure) {
        self.control.emit(ProcessLifecycle::Error);
        let status = if self.control.is_canceled() {
            CommandStatus::Canceled
        } else {
            CommandStatus::SpawnError
        };
        self.finish(Finish {
            status,
            exit_code: None,
            signal: None,
            error_code: Some(failure.code),
            debug_message: Some(failure.message),
        });
        lock(&self.control.state).closed = true;
        self.stopped.set();
        self.control.emit(ProcessLifecycle::Exit);
    }

    fn finish(&mut self, outcome: Finish) {
        for index in 0..2 {
            let rest = self.strippers[index].flush();
            self.buffers[index].append(&rest);
        }
        let ended_at = self.clock.now_ms();
        let stderr_text = self.buffers[1].text();
        let omitted = [
            self.buffers[0].omitted_chars(),
            self.buffers[1].omitted_chars(),
        ];
        let user_message = build_user_message(&UserMessageInput {
            executable: &self.display_executable,
            code: outcome.error_code.as_deref(),
            exit_code: outcome.exit_code,
            stderr: &stderr_text,
            signal: outcome.signal.as_deref(),
            status: outcome.status,
        });
        self.slot.put(CommandResult {
            status: outcome.status,
            exit_code: outcome.exit_code,
            signal: outcome.signal,
            stdout: sanitize_terminal_stream_chunk(&self.buffers[0].text()).into_owned(),
            stderr: sanitize_terminal_stream_chunk(&stderr_text).into_owned(),
            started_at: self.started_at,
            ended_at,
            duration_ms: ended_at - self.started_at,
            error_code: outcome.error_code,
            user_message,
            debug_message: outcome.debug_message,
            omitted_output_chars: (omitted[0] + omitted[1] > 0).then_some(OmittedOutputChars {
                stdout: omitted[0],
                stderr: omitted[1],
            }),
        });
    }

    fn output(&mut self, stream: Stream, bytes: &[u8]) {
        let index = stream.index();
        let text = self.strippers[index].process_bytes(bytes);
        self.buffers[index].append(&text);
        if let Some(handler) = self.handlers[index].as_mut() {
            handler(&sanitize_terminal_stream_chunk(&text));
        }
    }

    /// Sends `signal` (`TERM` or `KILL`) to the child's whole tree.
    fn kill(&mut self, signal: &str) {
        let Some(pid) = self.pid else {
            return;
        };
        if Platform::current().is_windows() {
            let taskkill = Command::new(&self.taskkill)
                .args(["/pid", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if taskkill.is_err()
                && let Some(child) = self.child.as_mut()
            {
                let _ = child.kill();
            }
            return;
        }
        let signal = if signal == "KILL" {
            sys::Signal::Kill
        } else {
            sys::Signal::Term
        };
        if sys::send_signal(pid, true, signal).is_ok() {
            return;
        }
        // The group is gone or refused the signal: signal the child alone.
        if signal == sys::Signal::Kill {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
            }
        } else {
            let _ = sys::send_signal(pid, false, signal);
        }
    }

    /// Whether any process of the child's group is still alive.
    fn group_alive(&self) -> bool {
        let Some(pid) = self.pid else {
            return false;
        };
        if Platform::current().is_windows() {
            return false;
        }
        // Only "no such process" means gone; a refusal still means something is there.
        match sys::send_signal(pid, true, sys::Signal::Probe) {
            Ok(()) => true,
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn stop(&mut self, teardown: &mut Teardown) {
        if teardown.stopping {
            return;
        }
        teardown.stopping = true;
        self.kill("TERM");
        teardown.kill_deadline = Some(Instant::now() + KILL_DELAY);
    }

    fn drive(mut self, receiver: &Receiver<Event>, started: Instant, mut teardown: Teardown) {
        let timeout_deadline = self.timeout_ms.filter(|ms| *ms > 0.0).map(|ms| {
            let ms = if ms > MAX_TIMER_MS { 1.0 } else { ms.max(1.0) };
            started + Duration::from_secs_f64(ms / 1000.0)
        });
        let mut timeout_pending = timeout_deadline.is_some();
        let mut open = [true, true];
        let mut exit: Option<Option<ExitStatus>> = None;

        loop {
            // Not when the request comes up in the queue: it would wait behind all the output.
            if self.control.is_canceled() {
                self.stop(&mut teardown);
            }
            let now = Instant::now();
            if let Some(deadline) = timeout_deadline
                && timeout_pending
                && now >= deadline
            {
                timeout_pending = false;
                if !self.control.is_canceled() {
                    teardown.timed_out = true;
                    self.stop(&mut teardown);
                }
            }
            if let Some(deadline) = teardown.kill_deadline
                && now >= deadline
            {
                teardown.kill_deadline = None;
                teardown.killed = true;
                self.kill("KILL");
            }
            if !open[0] && !open[1] {
                let Some(child) = self.child.as_mut() else {
                    break;
                };
                if exit.is_none() {
                    exit = match child.try_wait() {
                        Ok(Some(status)) => Some(Some(status)),
                        Ok(None) => None,
                        Err(_) => Some(child.wait().ok()),
                    };
                }
                if exit.is_some() {
                    break;
                }
            }

            let mut wait = Duration::from_secs(3600);
            if let Some(deadline) = timeout_deadline.filter(|_| timeout_pending) {
                wait = wait.min(deadline.saturating_duration_since(now));
            }
            if let Some(deadline) = teardown.kill_deadline {
                wait = wait.min(deadline.saturating_duration_since(now));
            }
            if !open[0] && !open[1] {
                wait = wait.min(EXIT_POLL);
            }
            match receiver.recv_timeout(wait) {
                Ok(Event::Output(stream, bytes)) => self.output(stream, &bytes),
                Ok(Event::Closed(stream)) => open[stream.index()] = false,
                Ok(Event::Stop)
                | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
            }
        }

        // The process has exited and its output has closed.
        let canceled = {
            let mut state = lock(&self.control.state);
            state.closed = true;
            state.canceled
        };
        lock(&self.control.events).take();
        let status = exit.flatten();
        let exit_code = status.as_ref().and_then(exit_code_of);
        let signal = status.as_ref().and_then(sys::exit_signal);

        // A leader can exit while a detached descendant ignores the polite request. After a
        // kill, one that still shows is only waiting to be cleared away by the system.
        if !teardown.stopping || teardown.killed || !self.group_alive() {
            teardown.kill_deadline = None;
            self.stopped.set();
        }
        self.control.emit(ProcessLifecycle::Exit);
        let status = if canceled {
            CommandStatus::Canceled
        } else if teardown.timed_out {
            CommandStatus::Timeout
        } else if exit_code == Some(0) {
            CommandStatus::Completed
        } else {
            CommandStatus::Failed
        };
        let debug_message = teardown.timed_out.then(|| {
            format!(
                "Timed out after {}ms",
                js::number_to_string(self.timeout_ms.unwrap_or(0.0))
            )
        });
        self.finish(Finish {
            status,
            exit_code,
            signal,
            error_code: None,
            debug_message,
        });
        if let Some(deadline) = teardown.kill_deadline {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            self.kill("KILL");
            self.stopped.set();
        }
    }
}

/// Asks process `pid` to end with `SIGTERM`; true when the signal was delivered. Always
/// false on Windows, where callers use `taskkill`.
pub(crate) fn terminate_process(pid: u32) -> bool {
    sys::send_signal(pid, false, sys::Signal::Term).is_ok()
}

/// Whether the current user may write `path`, as `access(path, W_OK)` reports it.
pub(crate) fn check_write_access(path: &std::path::Path) -> std::io::Result<()> {
    sys::check_write_access(path)
}
