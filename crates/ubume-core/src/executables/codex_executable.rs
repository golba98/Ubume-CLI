//! Finds the Codex executable, starts it without a shell, captures short runs of it, and
//! explains launch failures.

use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use crate::env::Platform;
use crate::host::Host;
use crate::process::command_runner::{SpawnFailure, exit_code_of, spawn_child, terminate_process};
use crate::process::process_validation::{
    ExecutableValidationOptions, FileProbe, RealFiles, validate_executable_for_spawn,
};
use ubume_text::js;

use super::executable_resolver::{
    CachedExecutableOptions, ExecutableResolverOptions, ResolutionCache, build_spawn_spec,
    resolve_cached,
};

static CODEX_CACHE: ResolutionCache = Mutex::new(None);

/// Forgets the remembered Codex executable.
pub fn reset_codex_executable_cache_for_tests() {
    *CODEX_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Resolves the Codex executable: the configured path, `CODEX_EXECUTABLE`, a Windows
/// `where.exe` lookup of `codex.cmd`, `codex.exe` and `codex`, the Microsoft Store install
/// under `%LOCALAPPDATA%`, then the bare `codex`. A configured path or a given runner is
/// resolved afresh; a default resolution is remembered while the folder and the variables
/// that decide it are unchanged, so a changed environment never reuses another executable.
pub fn resolve_codex_executable(
    options: CachedExecutableOptions<'_>,
    host: &Host,
    files: &dyn FileProbe,
) -> Result<String, String> {
    let windows = host.platform.is_windows();
    let mut known_file_paths = Vec::new();
    if windows
        && let Some(local) = host
            .env
            .get("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
    {
        known_file_paths.push(host.flavor().join(&[
            local,
            "Microsoft",
            "WindowsApps",
            "codex.exe",
        ]));
    }
    let command_names: Vec<String> = if windows {
        ["codex.cmd", "codex.exe", "codex"]
            .map(str::to_string)
            .to_vec()
    } else {
        vec!["codex".to_string()]
    };
    let resolution = ExecutableResolverOptions {
        run_command: options.run_command,
        cwd: options.cwd.map(str::to_string),
        configured_path: options.configured_path.map(str::to_string),
        env_overrides: vec!["CODEX_EXECUTABLE".to_string()],
        command_names,
        known_file_paths,
        label: "codex".to_string(),
        ..ExecutableResolverOptions::default()
    };
    let cacheable =
        options.configured_path.is_none_or(str::is_empty) && options.run_command.is_none();
    let extra = [host.env.get("LOCALAPPDATA").map(str::to_string)];
    resolve_cached(&CODEX_CACHE, cacheable, &resolution, &extra, host, files)
}

/// A failed launch: the system error code when there is one, and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    pub code: Option<String>,
    pub message: String,
}

impl From<SpawnFailure> for LaunchError {
    fn from(failure: SpawnFailure) -> LaunchError {
        LaunchError {
            code: Some(failure.code),
            message: failure.message,
        }
    }
}

/// The message for a Codex launch failure, with installation or permission guidance when
/// the executable is missing or blocked.
pub fn format_codex_launch_error(error: &LaunchError) -> String {
    let detail = if error.message.is_empty() {
        String::new()
    } else {
        format!("\n\nDetails: {}", error.message)
    };
    match error.code.as_deref() {
        Some("ENOENT") => format!(
            "Codex executable was not found in PATH.\nSet CODEX_EXECUTABLE to your working command/path, then restart Ubume.\nAlternative: install CLI with `npm install -g @openai/codex`.{detail}"
        ),
        Some("EACCES" | "EPERM") => format!(
            "Codex appears installed but this process cannot launch it (permission blocked).\nSet CODEX_EXECUTABLE to a working CLI command/path and restart Ubume.\nWindows note: Codex docs recommend WSL for the best CLI experience.{detail}"
        ),
        _ => error.message.clone(),
    }
}

/// How [`spawn_codex_process`] starts Codex.
#[derive(Debug, Clone, Default)]
pub struct CodexSpawnOptions {
    /// The working folder; the host's when absent.
    pub cwd: Option<String>,
    /// Start Codex in a process group of its own (ignored on Windows).
    pub detached: bool,
    /// Pipe standard input; otherwise it is closed.
    pub pipe_stdin: bool,
}

/// Starts Codex directly, with standard output and error piped and `.cmd`/`.bat` shims
/// wrapped through the validated `cmd.exe` launch on Windows.
pub fn spawn_codex_process(
    executable: &str,
    args: &[String],
    options: &CodexSpawnOptions,
    host: &Host,
) -> Result<Child, LaunchError> {
    let spec =
        build_spawn_spec(executable, args, host.platform, host).map_err(|message| LaunchError {
            code: None,
            message,
        })?;
    if spec.executable.is_empty() {
        return Err(LaunchError {
            code: None,
            message: "Codex executable path is empty.".to_string(),
        });
    }
    let validated = validate_executable_for_spawn(
        &spec.executable,
        &ExecutableValidationOptions {
            label: "Codex command executable",
            cwd: options.cwd.as_deref(),
            ..ExecutableValidationOptions::default()
        },
        host,
        &RealFiles,
    )
    .map_err(|message| LaunchError {
        code: None,
        message,
    })?;
    let cwd = options.cwd.as_deref().unwrap_or(&host.cwd);
    let stdin = if options.pipe_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let detached = options.detached && !Platform::current().is_windows();
    Ok(spawn_child(
        &validated, &spec.args, cwd, &host.env, &host.env, stdin, detached,
    )?)
}

/// The complete output of a short Codex run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedProcessOutput {
    /// The exit code; absent when the process was ended by a signal.
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
}

/// The longest either stream of a probe may grow, in UTF-16 units like the reference's
/// string length.
const MAX_PROBE_STREAM_CHARS: usize = 8 * 1024 * 1024;

/// What the watcher threads report: the finished output, or the stream that grew too long.
enum Report {
    Output(CapturedProcessOutput),
    TooLong(&'static str),
}

/// Reads a stream to its end, decoding each chunk on its own as the reference does. Past the
/// limit it reports once, keeps nothing more, and keeps reading so the process is not
/// blocked while it is being stopped.
fn read_all(mut pipe: impl Read, name: &'static str, reports: &mpsc::Sender<Report>) -> String {
    let mut text = String::new();
    let mut length = 0usize;
    let mut capped = false;
    let mut buffer = vec![0u8; 65536];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if capped {
                    continue;
                }
                let chunk = String::from_utf8_lossy(&buffer[..read]);
                let added = js::utf16_len(&chunk);
                if length + added > MAX_PROBE_STREAM_CHARS {
                    capped = true;
                    text.clear();
                    let _ = reports.send(Report::TooLong(name));
                    continue;
                }
                length += added;
                text.push_str(&chunk);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    text
}

fn request_stop(pid: u32) {
    if Platform::current().is_windows() {
        let _ = std::process::Command::new("taskkill")
            .args(["/pid", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        terminate_process(pid);
    }
}

/// Runs Codex with `args` and captures both streams until it closes. A launch failure or
/// the time limit is an error (the limit also asks the process to stop); a non-zero exit is
/// an ordinary result.
pub fn capture_codex_process_output(
    executable: &str,
    args: &[String],
    timeout_ms: f64,
    host: &Host,
) -> Result<CapturedProcessOutput, LaunchError> {
    let mut child = spawn_codex_process(executable, args, &CodexSpawnOptions::default(), host)?;
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (sender, receiver) = mpsc::channel();
    let stderr_sender = sender.clone();
    let stdout_sender = sender.clone();
    let worker = thread::Builder::new()
        .name("ubume-codex-capture".into())
        .spawn(move || {
            let stderr_reader =
                stderr.map(|pipe| thread::spawn(move || read_all(pipe, "stderr", &stderr_sender)));
            let stdout_text = stdout
                .map(|pipe| read_all(pipe, "stdout", &stdout_sender))
                .unwrap_or_default();
            let stderr_text = stderr_reader
                .and_then(|reader| reader.join().ok())
                .unwrap_or_default();
            let status = child.wait().ok();
            let _ = sender.send(Report::Output(CapturedProcessOutput {
                exit_code: status.as_ref().and_then(exit_code_of),
                stdout: stdout_text,
                stderr: stderr_text,
            }));
        });
    if let Err(error) = worker {
        return Err(LaunchError {
            code: None,
            message: format!("Could not watch the Codex command: {error}"),
        });
    }
    let limit = Duration::from_secs_f64(timeout_ms.max(1.0) / 1000.0);
    match receiver.recv_timeout(limit) {
        Ok(Report::Output(output)) => Ok(output),
        Ok(Report::TooLong(name)) => {
            request_stop(pid);
            Err(LaunchError {
                code: None,
                message: format!("Codex probe {name} exceeded 8 MiB limit."),
            })
        }
        Err(_) => {
            request_stop(pid);
            Err(LaunchError {
                code: Some("ETIME".to_string()),
                message: format!("Timed out waiting for Codex command: {}", args.join(" ")),
            })
        }
    }
}
