//! `bash`, or `pwsh` on Windows. Reference: `dsh-tool-bash` and `dsh-tool-pwsh` with the
//! executors under them (`dsh-bash-local`, `dsh-bash-sandbox`, `dsh-pwsh-local`,
//! `dsh-pwsh-sandbox`) and the environment of `dsh-shell-env`.
//!
//! Every command is started as [`ShellSandbox::confine`] gives it back, so it is confined as
//! the session's policy says or it does not run.

mod output;
mod process;
pub mod render;
mod schema;
mod sys;

use std::io;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ubume_core::terminal::external_editor::temp_dir;
use ubume_core::{Env, Host, Platform};
use ubume_json::{Object, Value};
use ubume_text::js;

use self::output::SpillDir;
use self::process::{Bounds, Ending, Process};
use self::render::{
    ProcessRead, RunResult, SandboxFacts, last_lines, process_outcome, render_process_read,
    render_result,
};
use crate::context::prompt::order;
use crate::jobs::{JobEnd, JobRegistry, JobSpec, JobWork};
use crate::message::ToolSchema;
use crate::runtime::{Kit, Shared};
use crate::sandbox::shell::{Confined, ShellSandbox, runner_missing, unavailable};
use crate::sandbox::{
    Escalation, SandboxMode, SandboxPolicy, approve_escalation, validate_escalation,
};
use crate::tool::{SessionContext, Tool, ToolCall, ToolError, ToolOutput};
use crate::tools::jobs::tool_schema;

/// What the system prompt says about `bash`.
pub const BASH_PROMPT: &str =
    "Check the [exit code: N] marker on every bash result; investigate failures before moving on.";

/// What the system prompt says about `pwsh`.
pub const PWSH_PROMPT: &str = "Non-zero exits are reported as `[exit code: N]` markers; \
    investigate failures before moving on. On Windows a killed process settles as \
    `[exit code: 1]` without a signal marker; treat a bare exit 1 after an interruption as a \
    termination, not a command failure.";

/// Makes PowerShell write what is read here as UTF-8.
const ENCODING_PREAMBLE: &str = "[Console]::OutputEncoding = \
    [System.Text.UTF8Encoding]::new($false); $OutputEncoding = \
    [System.Text.UTF8Encoding]::new($false); ";

/// Finds the log of a session by its id, where it has one.
pub type SessionFile = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What the shell tools work with.
pub struct ShellServices {
    pub sandbox: Arc<ShellSandbox>,
    pub jobs: Arc<JobRegistry>,
    pub dsh_home: String,
    /// The path of a session's log, for `DSH_SESSION_JSONL`.
    pub session_file: SessionFile,
}

/// How long a command may take and how much of it is kept.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellLimits {
    pub default_timeout_ms: f64,
    pub max_timeout_ms: f64,
    /// Of each output, what the model may get.
    pub max_output_bytes: usize,
    /// Of each output, what the file may hold.
    pub max_spill_bytes: u64,
    /// The time between asking a command to end and making it, and the longest its outputs
    /// are waited for once it ended.
    pub grace: Duration,
}

impl ShellLimits {
    /// The reference's limits on `platform`.
    pub fn new(platform: Platform) -> ShellLimits {
        ShellLimits {
            default_timeout_ms: if platform.is_windows() {
                120_000.0
            } else {
                60_000.0
            },
            max_timeout_ms: 600_000.0,
            max_output_bytes: 64_000,
            max_spill_bytes: 64 * 1024 * 1024,
            grace: Duration::from_millis(3000),
        }
    }
}

/// Which shell the tool runs.
enum Shell {
    Bash,
    /// PowerShell, at this path.
    Pwsh(String),
}

impl Shell {
    fn name(&self) -> &'static str {
        match self {
            Shell::Bash => "bash",
            Shell::Pwsh(_) => "pwsh",
        }
    }

    fn argv(&self, command: &str) -> Vec<String> {
        let words = match self {
            Shell::Bash => vec!["bash", "-c"],
            Shell::Pwsh(path) => vec![path, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command"],
        };
        let mut argv: Vec<String> = words.into_iter().map(str::to_string).collect();
        argv.push(match self {
            Shell::Bash => command.to_string(),
            Shell::Pwsh(_) => format!("{ENCODING_PREAMBLE}{command}"),
        });
        argv
    }
}

/// PowerShell 7 where it is installed, else a `pwsh` on the path, else the one Windows ships.
fn pwsh_path(host: &Host) -> String {
    use ubume_core::path::win32;
    let env = &host.env;
    let program_files = env.get("ProgramFiles").unwrap_or("C:\\Program Files");
    let system = env.get("SystemRoot").unwrap_or("C:\\Windows");
    let mut candidates = vec![win32::join(&[program_files, "PowerShell", "7", "pwsh.exe"])];
    for entry in env.get("PATH").unwrap_or("").split(';') {
        let entry = js::trim(entry);
        let entry = entry.strip_prefix('"').unwrap_or(entry);
        let entry = entry.strip_suffix('"').unwrap_or(entry);
        if !entry.is_empty() {
            candidates.push(win32::join(&[entry, "pwsh.exe"]));
        }
    }
    let shipped = [
        system,
        "System32",
        "WindowsPowerShell",
        "v1.0",
        "powershell.exe",
    ];
    candidates.push(win32::join(&shipped));
    let exists = |path: &String| {
        // The Store's alias cannot be followed, so the entry itself is looked at.
        std::fs::symlink_metadata(path).is_ok_and(|found| !found.is_dir())
    };
    let found = candidates.into_iter().find(exists);
    found.unwrap_or_else(|| "pwsh".to_string())
}

/// The environment a command gets: the runtime's own without what looks like a secret, set up
/// for reading its output, and with what Ubume tells it about itself.
pub fn command_env(host: &Host, dsh_home: &str, session_id: &str, log: Option<&str>) -> Env {
    let mut env = Env::new(host.platform);
    for (name, value) in host.env.iter() {
        let upper = name.to_ascii_uppercase();
        let secret = ["KEY", "PASSWORD", "SECRET", "TOKEN"]
            .iter()
            .any(|word| upper.contains(word));
        if !secret && !name.to_uppercase().starts_with("DSH_") {
            env.set(name, value);
        }
    }
    env.set("NO_COLOR", "1");
    // A terminal type means nothing to PowerShell.
    if !host.platform.is_windows() {
        env.set("TERM", "dumb");
    }
    env.set("PAGER", "cat");
    env.set("GIT_PAGER", "cat");
    env.set("DSH_HOME", dsh_home);
    env.set("DSH_SESSION_ID", session_id);
    if let Some(log) = log {
        env.set("DSH_SESSION_JSONL", log);
    }
    env.set("DSH_SHELL", "1");
    env
}

/// A call that was given up.
fn aborted() -> ToolError {
    ToolError::with_info("AbortError", "ABORTED", "tool call aborted")
}

/// What Node says of a command it could not start, and whether it says it once the job of a
/// background command exists rather than instead of it.
fn spawn_failure(platform: Platform, program: &str, error: &io::Error) -> (String, bool) {
    // Windows numbers its errors differently.
    let number = error.raw_os_error().filter(|_| !platform.is_windows());
    let code = match (number, error.kind()) {
        // EPERM, which Rust counts as a refused permission.
        (Some(1), _) => None,
        (_, io::ErrorKind::NotFound) => Some("ENOENT"),
        (_, io::ErrorKind::PermissionDenied) => Some("EACCES"),
        (_, io::ErrorKind::WouldBlock) => Some("EAGAIN"),
        (Some(23), _) => Some("ENFILE"),
        (Some(24), _) => Some("EMFILE"),
        _ => None,
    };
    if let Some(code) = code {
        return (format!("spawn {program} {code}"), true);
    }
    let message = ubume_core::node_error::code_and_description(error)
        .map_or_else(|| error.to_string(), |(code, _)| format!("spawn {code}"));
    (message, false)
}

/// The exit code as the sandbox reads it: Windows codes are the same bits without a sign.
fn narrow(code: Option<i64>) -> Option<i32> {
    code.map(|code| code as i32)
}

/// A call's arguments, once they make sense.
struct Arguments<'a> {
    command: &'a str,
    timeout_ms: Option<f64>,
    workdir: Option<&'a str>,
    background: bool,
    /// The wider mode asked for, and why.
    escalation: Option<(&'a str, &'a str)>,
}

impl<'a> Arguments<'a> {
    fn read(arguments: &'a Object) -> Result<Arguments<'a>, String> {
        let text = |name: &str| arguments.get(name).and_then(Value::as_str);
        let command = text("command").unwrap_or_default();
        if js::trim(command).is_empty() {
            return Err("invalid command: expected a non-empty string".to_string());
        }
        if js::trim(text("description").unwrap_or_default()).is_empty() {
            return Err("invalid description: expected a non-empty string".to_string());
        }
        let timeout_ms = arguments.get("timeoutMs").and_then(Value::as_f64);
        if let Some(timeout) = timeout_ms
            && (!timeout.is_finite() || timeout <= 0.0)
        {
            let got = if timeout.is_finite() {
                js::number_to_string(timeout)
            } else {
                "null".to_string()
            };
            return Err(format!(
                "invalid timeoutMs: expected a positive number, got {got}"
            ));
        }
        let permissions = text("sandbox_permissions");
        let justification = text("justification");
        validate_escalation(permissions, justification)?;
        Ok(Arguments {
            command,
            timeout_ms,
            workdir: text("workdir"),
            background: arguments.get("run_in_background") == Some(&Value::Bool(true)),
            escalation: permissions.zip(justification),
        })
    }
}

/// One command of one call, ready to be confined and started.
struct Job {
    mode: SandboxMode,
    argv: Vec<String>,
    workdir: String,
    env: Env,
    platform: Platform,
    spill: Arc<SpillDir>,
}

impl Job {
    /// The command as it is started. The only one made for a model's command.
    fn command(&self, confined: &Confined) -> Command {
        let mut argv = confined.argv.iter();
        let mut command = Command::new(argv.next().map_or("", String::as_str));
        command
            .args(argv)
            .current_dir(&self.workdir)
            .env_clear()
            .envs(self.env.iter());
        command
    }
}

/// What has happened to a background command since it started.
#[derive(Default)]
struct Progress {
    killed: bool,
    /// How much of each output was read.
    stdout_read: u64,
    stderr_read: u64,
    /// Why it never started, until that has been read.
    failure: Option<String>,
    sandbox: Option<SandboxFacts>,
}

struct Background {
    /// None when it could not be started.
    process: Option<Process>,
    progress: Arc<Mutex<Progress>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl JobWork for Background {
    fn cancel(&self, _reason: Option<&str>) {
        let Some(process) = &self.process else {
            return;
        };
        if process.lock().ending.is_some() {
            return;
        }
        locked(&self.progress).killed = true;
        process.terminate();
    }

    fn read_output(&self) -> Option<String> {
        let mut progress = locked(&self.progress);
        let (stdout, mut stderr) = match &self.process {
            Some(process) => {
                let state = process.lock();
                let (stdout, out_read) = state.stdout.read_from(progress.stdout_read);
                let (stderr, err_read) = state.stderr.read_from(progress.stderr_read);
                progress.stdout_read = out_read;
                progress.stderr_read = err_read;
                (stdout, stderr)
            }
            None => Default::default(),
        };
        if stderr.text.is_empty() {
            stderr.text = progress.failure.take().unwrap_or_default();
        }
        let read = ProcessRead::new(stdout, stderr);
        Some(render_process_read(&read, progress.sandbox.as_ref()))
    }
}

struct ShellTool {
    shell: Shell,
    schema: ToolSchema,
    services: Arc<ShellServices>,
    limits: ShellLimits,
    spill: Mutex<Option<Arc<SpillDir>>>,
    /// Every command of which something may still run.
    processes: Mutex<Vec<Process>>,
}

/// `pwsh` on Windows, `bash` elsewhere.
///
/// Dropping the tool ends everything its commands left running, as the harness does when its
/// process service is disposed of. It is to be kept as long as the runtime.
pub fn kit(shared: &Shared) -> Kit {
    let host = &shared.host;
    let (name, order, text) = match host.platform {
        Platform::Win32 => ("tool:pwsh", order::PWSH, PWSH_PROMPT),
        _ => ("tool:bash", order::BASH, BASH_PROMPT),
    };
    let (agents, store) = (Arc::clone(&shared.agents), Arc::clone(&shared.store));
    let services = Arc::new(ShellServices {
        sandbox: Arc::new(ShellSandbox::new(host.clone(), shared.program.clone())),
        jobs: Arc::clone(&shared.jobs),
        dsh_home: shared.config.home.clone(),
        session_file: Arc::new(move |id| {
            let agent = agents.get(id)?;
            let header = agent.session().with_log(|log| log.header().clone());
            store.path_of(&header)
        }),
    });
    Kit::new(vec![shell_tool(host, services)], name, order, text)
}

pub fn shell_tool(host: &Host, services: Arc<ShellServices>) -> Arc<dyn Tool> {
    shell_tool_with(host, services, ShellLimits::new(host.platform))
}

/// [`shell_tool`] with other limits.
pub fn shell_tool_with(
    host: &Host,
    services: Arc<ShellServices>,
    limits: ShellLimits,
) -> Arc<dyn Tool> {
    let (shell, schema) = if host.platform.is_windows() {
        (Shell::Pwsh(pwsh_path(host)), schema::PWSH)
    } else {
        (Shell::Bash, schema::BASH)
    };
    Arc::new(ShellTool {
        shell,
        schema: tool_schema(schema),
        services,
        limits,
        spill: Mutex::default(),
        processes: Mutex::default(),
    })
}

impl ShellTool {
    /// The folder a command runs in.
    fn workdir(&self, asked: Option<&str>, session: &SessionContext) -> String {
        // The two tools of the reference start from different spellings of the workspace.
        let base = match self.shell {
            Shell::Bash => &session.policy.workspace_root,
            Shell::Pwsh(_) => &session.cwd,
        };
        let flavor = session.host.flavor();
        match asked {
            None => base.clone(),
            Some(asked) if flavor.is_absolute(asked) => asked.to_string(),
            Some(asked) => flavor.resolve(&session.host.cwd, &[base, asked]),
        }
    }

    fn spill_dir(&self, host: &Host) -> Arc<SpillDir> {
        let mut spill = locked(&self.spill);
        let made =
            spill.get_or_insert_with(|| Arc::new(SpillDir::new(temp_dir(host), host.flavor())));
        Arc::clone(made)
    }

    /// Starts `command` and keeps hold of it for as long as something of it may run.
    fn spawn(
        &self,
        job: &Job,
        confined: &Confined,
        ended: impl FnOnce(&Process, &Ending) + Send + 'static,
    ) -> io::Result<Process> {
        let bounds = Bounds {
            max_output_bytes: self.limits.max_output_bytes,
            max_spill_bytes: self.limits.max_spill_bytes,
            grace: self.limits.grace,
        };
        let command = job.command(confined);
        let process = Process::spawn(command, job.platform, bounds, &job.spill, ended)?;
        let mut processes = locked(&self.processes);
        processes.retain(|process| !process.finished());
        processes.push(process.clone());
        Ok(process)
    }

    fn confine(
        &self,
        job: &Job,
        policy: &SandboxPolicy,
        session: &str,
    ) -> Result<Confined, ToolError> {
        let policy = policy.with_mode(job.mode);
        self.services
            .sandbox
            .confine(&policy, session, job.argv.clone())
    }

    /// Runs a command and waits for it to end.
    fn run(
        &self,
        job: &Job,
        policy: &SandboxPolicy,
        timeout_ms: Option<f64>,
        call: &ToolCall<'_>,
    ) -> Result<ToolOutput, ToolError> {
        let confined = self.confine(job, policy, &call.session.id)?;
        if call.cancel.is_cancelled() {
            return Err(aborted());
        }
        let timeout_ms = timeout_ms
            .unwrap_or(self.limits.default_timeout_ms)
            .min(self.limits.max_timeout_ms);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_ms / 1000.0);
        let process = self.spawn(job, &confined, |_, _| {}).map_err(|error| {
            let program = confined.argv.first().map_or("", String::as_str);
            let (message, _) = spawn_failure(job.platform, program, &error);
            if confined.backend.is_some() && runner_missing(&error, &job.workdir) {
                unavailable(job.mode, Some(&format!("Error: {message}")))
            } else {
                ToolError::new(message)
            }
        })?;
        let waker = process.clone();
        let rung = call.cancel.on_cancel(move || waker.wake());
        let mut timed_out = false;
        let mut given_up = false;
        let ending = process.wait(Some(deadline), || call.cancel.is_cancelled());
        let ending = ending.unwrap_or_else(|| {
            given_up = call.cancel.is_cancelled();
            timed_out = !given_up;
            process.terminate();
            process.wait(None, || false).unwrap_or_default()
        });
        call.cancel.remove(rung);
        given_up = given_up || (!timed_out && call.cancel.is_cancelled());
        let (stdout, stderr) = {
            let state = process.lock();
            (state.stdout.read_from(0).0, state.stderr.read_from(0).0)
        };
        let exit_code = narrow(ending.exit_code);
        let mut denied = None;
        if let Some(backend) = confined.backend {
            if let Some(line) = backend.runner_failure(exit_code, &stderr.text) {
                return Err(unavailable(job.mode, Some(&line)));
            }
            if backend.denied(exit_code, &stderr.text) {
                denied = Some(job.mode);
            }
        }
        if given_up {
            return Err(aborted());
        }
        let result = RunResult {
            exit_code: ending.exit_code,
            signal: ending.signal.map(str::to_string),
            timed_out,
            timeout_ms,
            stdout,
            stderr,
            denied,
        };
        let mut output = ToolOutput::text(render_result(&result));
        // A command that was out of time may still end with 0, which says nothing. One ended by a
        // signal has no code.
        if !result.timed_out {
            output.details.exit_code = result.exit_code;
        }
        output.details.output_tail = Some(last_lines(&result));
        Ok(output)
    }

    /// Starts a command as a job's work. `end` is told when it ends.
    fn start(
        &self,
        job: &Job,
        policy: &SandboxPolicy,
        session: &str,
        end: JobEnd,
    ) -> Result<Arc<dyn JobWork>, ToolError> {
        let confined = self.confine(job, policy, session)?;
        let progress = Arc::new(Mutex::new(Progress::default()));
        let (backend, mode) = (confined.backend, job.mode);
        let seen = Arc::clone(&progress);
        let done = end.clone();
        let spawned = self.spawn(job, &confined, move |process, ending| {
            let stderr = process.lock().stderr.read_from(0).0.text;
            let exit_code = narrow(ending.exit_code);
            let killed = {
                let mut progress = locked(&seen);
                progress.sandbox = backend.map(|backend| {
                    let runner_failed = backend.runner_failure(exit_code, &stderr).is_some();
                    SandboxFacts {
                        mode,
                        denied: !runner_failed && backend.denied(exit_code, &stderr),
                        runner_failed,
                    }
                });
                progress.killed || ending.signal.is_some()
            };
            done.settle(process_outcome(killed, ending.signal, ending.exit_code));
        });
        let process = match spawned {
            Ok(process) => Some(process),
            Err(error) => {
                let program = confined.argv.first().map_or("", String::as_str);
                let (message, later) = spawn_failure(job.platform, program, &error);
                if !later {
                    return Err(ToolError::new(message));
                }
                let mut progress = locked(&progress);
                progress.failure = Some(format!("spawn failed: Error: {message}"));
                progress.sandbox = backend.map(|_| SandboxFacts {
                    mode,
                    denied: false,
                    runner_failed: runner_missing(&error, &job.workdir),
                });
                drop(progress);
                end.settle(process_outcome(true, None, None));
                None
            }
        };
        Ok(Arc::new(Background { process, progress }))
    }
}

impl Tool for ShellTool {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let arguments = Arguments::read(arguments)?;
        let session = call.session;
        let policy = &session.policy;
        let mode = match arguments.escalation {
            None => policy.mode,
            Some((requested, justification)) => approve_escalation(
                Escalation {
                    requested,
                    justification,
                    current: policy.mode,
                    subject: "command",
                },
                session.approver.as_ref(),
                &session.id,
                self.shell.name(),
                call.id,
                call.cancel,
            )?,
        };
        let log = (self.services.session_file)(&session.id);
        let job = Job {
            mode,
            argv: self.shell.argv(arguments.command),
            workdir: self.workdir(arguments.workdir, session),
            env: command_env(
                &session.host,
                &self.services.dsh_home,
                &session.id,
                log.as_deref(),
            ),
            platform: session.host.platform,
            spill: self.spill_dir(&session.host),
        };
        if !arguments.background {
            return self.run(&job, policy, arguments.timeout_ms, call);
        }
        if call.cancel.is_cancelled() {
            return Err(aborted());
        }
        let spec = JobSpec {
            kind: self.shell.name(),
            label: arguments.command.to_string(),
            owner: session.id.clone(),
            output_limit_bytes: None,
        };
        let mut refused = None;
        let started = self.services.jobs.start(spec, |end| {
            self.start(&job, policy, &session.id, end).map_err(|error| {
                let message = error.message.clone();
                refused = Some(error);
                message
            })
        });
        match started {
            Ok(id) => Ok(ToolOutput::text(format!("started background job {id}"))),
            Err(message) => Err(refused.unwrap_or_else(|| ToolError::new(message))),
        }
    }
}

impl Drop for ShellTool {
    fn drop(&mut self) {
        let processes = self
            .processes
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        Process::end_all(processes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_cannot_be_started_is_worded_as_node_words_it() {
        let says = |platform, number| {
            spawn_failure(platform, "bash", &io::Error::from_raw_os_error(number))
        };
        // The numbers are those of the systems that are not Windows.
        if !Platform::current().is_windows() {
            assert_eq!(
                says(Platform::Linux, 2),
                ("spawn bash ENOENT".to_string(), true)
            );
            assert_eq!(
                says(Platform::Linux, 13),
                ("spawn bash EACCES".to_string(), true)
            );
            assert_eq!(
                says(Platform::Linux, 24),
                ("spawn bash EMFILE".to_string(), true)
            );
            assert_eq!(says(Platform::Linux, 1), ("spawn EPERM".to_string(), false));
            assert_eq!(
                says(Platform::Linux, 20),
                ("spawn ENOTDIR".to_string(), false)
            );
        }
    }

    #[test]
    fn the_powershell_command_line_is_the_reference_s() {
        let file = ubume_testkit::golden_dir("agent").join("shell_tools.json");
        let golden = ubume_json::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        let shell = Shell::Pwsh("PWSH".to_string());
        let got = shell.argv("Get-Item 'a b'; exit 2");
        let want = golden["argv"]["pwsh"].as_array().unwrap();
        let want: Vec<&str> = want.iter().filter_map(Value::as_str).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn powershell_is_left_to_the_path_when_none_is_installed() {
        let env = Env::from_pairs(
            Platform::Win32,
            [
                ("ProgramFiles", "/ubume-missing"),
                ("SystemRoot", "/ubume-missing"),
                ("Path", " \"/ubume-missing\" ;;"),
            ],
        );
        let host = Host::new(Platform::Win32, env, "C:\\Users\\someone", "C:\\work");
        assert_eq!(pwsh_path(&host), "pwsh");
    }
}
