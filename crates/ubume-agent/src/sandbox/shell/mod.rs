//! Running a command so that it can only write where its policy allows. Reference:
//! `dsh-sandbox-local`, and the part of `dsh-bash-sandbox` that reads how a command ended.
//!
//! [`ShellSandbox::confine`] turns a command line into one that confines itself first. It gives
//! back the bare command only for full access; for every other mode the answer is a confined
//! command or an error, so a caller cannot run one unconfined by mistake.

mod bubblewrap;
pub(in crate::sandbox) mod landlock;
mod seatbelt;
mod windows_acl;

use std::ffi::OsString;
use std::io;
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ubume_core::terminal::external_editor::temp_dir;
use ubume_core::{Host, Platform};

use super::{SandboxMode, SandboxPolicy, sys};
use crate::tool::ToolError;

/// How long trying out a way to confine may take.
const PROBE_LIMIT: Duration = Duration::from_secs(5);

/// How often a probe is looked at.
const PROBE_STEP: Duration = Duration::from_millis(5);

/// A way to confine a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// `sandbox-exec`, on macOS.
    Seatbelt,
    /// `bwrap`, on Linux.
    Bubblewrap,
    /// This program as a launcher that confines itself, on Linux without a usable `bwrap`.
    Landlock,
    /// This program as a runner that restricts what the command's token may write, on Windows.
    WindowsAcl,
}

impl Backend {
    /// The ways to confine on `platform`, best first.
    const fn candidates(platform: Platform) -> &'static [Backend] {
        match platform {
            Platform::Darwin => &[Backend::Seatbelt],
            Platform::Linux => &[Backend::Bubblewrap, Backend::Landlock],
            Platform::Win32 => &[Backend::WindowsAcl],
            Platform::Other => &[],
        }
    }

    /// What programs write to their error output, in lower case, when this backend refuses
    /// them a file.
    const fn denial_texts(self) -> &'static [&'static str] {
        match self {
            Backend::Seatbelt => &["operation not permitted"],
            Backend::Bubblewrap => &["read-only file system"],
            Backend::Landlock => &["permission denied"],
            Backend::WindowsAcl => &[
                "access is denied",
                "access to the path",
                "permission denied",
            ],
        }
    }

    /// Whether a command that ended like this was probably refused a file. It only decides
    /// whether the model is told how to ask for more: what is refused does not depend on it.
    pub fn denied(self, exit_code: Option<i32>, stderr: &str) -> bool {
        let failed = exit_code.is_some_and(|code| code != 0);
        let stderr = stderr.to_lowercase();
        failed && self.denial_texts().iter().any(|text| stderr.contains(text))
    }

    /// The line that shows the backend itself failed, so the command never ran.
    pub fn runner_failure(self, exit_code: Option<i32>, stderr: &str) -> Option<String> {
        let code = exit_code.filter(|code| *code != 0)?;
        // The programs written for this have an exit code of their own for it.
        let (mark, own_code) = match self {
            Backend::Seatbelt => ("sandbox-exec: ", None),
            Backend::Bubblewrap => ("bwrap: ", None),
            Backend::Landlock => ("landlock-run: ", Some(landlock::FAILURE_EXIT)),
            Backend::WindowsAcl => ("windows-acl-run: ", Some(windows_acl::FAILURE_EXIT)),
        };
        if own_code.is_some_and(|own| code != i32::from(own)) {
            return None;
        }
        lines(stderr)
            .into_iter()
            .find(|line| {
                let lower = line.to_lowercase();
                let note =
                    self == Backend::Landlock && lower == landlock::PARTIAL_NOTE.to_lowercase();
                !note && lower.contains(mark)
            })
            .map(str::to_string)
    }
}

/// `text` split at line feeds, each with or without a carriage return before it.
fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len() - 1;
    for line in &mut lines[..last] {
        *line = line.strip_suffix('\r').unwrap_or(line);
    }
    lines
}

/// A command line ready to be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confined {
    pub argv: Vec<String>,
    /// What confines it. None only under full access.
    pub backend: Option<Backend>,
}

/// The failure of a call whose command cannot be confined. Nothing has run.
pub fn unavailable(mode: SandboxMode, detail: Option<&str>) -> ToolError {
    let detail = detail.map_or(String::new(), |detail| format!(" Runner failure: {detail}"));
    ToolError::with_info(
        "SandboxUnavailableError",
        "SANDBOX_UNAVAILABLE",
        format!(
            "sandbox mode \"{mode}\" is requested but no sandbox backend is usable on this host; \
             refusing to run the command unconfined. Install bubblewrap or run a \
             Landlock-enforcing kernel (Linux), ensure sandbox-exec is usable (macOS), or ensure \
             the ACL restricted-token runner can start (Windows) — otherwise switch the consumer \
             to danger-full-access.{detail}"
        ),
    )
}

/// Whether `error`, from starting a confined command in `folder`, means that the program that
/// confines it is missing or may not be run. Otherwise the folder is to blame.
pub fn runner_missing(error: &io::Error, folder: &str) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
    ) && sys::can_enter(folder)
}

/// Confines the commands of one runtime. What the machine can do is found out once.
pub struct ShellSandbox {
    host: Host,
    /// This program, which confines commands itself on Windows and on some Linux machines.
    program: String,
    chosen: OnceLock<Option<Backend>>,
    /// The permissions commands were given on Windows. They end with this value.
    grants: Mutex<windows_acl::Grants>,
}

impl ShellSandbox {
    /// `program` is the absolute path of a program that starts with [`launcher`]: this one. It
    /// must come from the system and not from the environment, which must not be able to choose
    /// what confines a command.
    pub fn new(host: Host, program: String) -> ShellSandbox {
        ShellSandbox {
            host,
            program,
            chosen: OnceLock::new(),
            grants: Mutex::default(),
        }
    }

    /// The command line that runs `argv` for the session `session_id` under `policy`.
    pub fn confine(
        &self,
        policy: &SandboxPolicy,
        session_id: &str,
        argv: Vec<String>,
    ) -> Result<Confined, ToolError> {
        if policy.mode == SandboxMode::DangerFullAccess {
            return Ok(Confined {
                argv,
                backend: None,
            });
        }
        let backend = self
            .chosen
            .get_or_init(|| self.choose())
            .ok_or_else(|| unavailable(policy.mode, None))?;
        let mut confined = self.runner(backend, policy, session_id)?;
        confined.push("--".to_string());
        confined.extend(argv);
        Ok(Confined {
            argv: confined,
            backend: Some(backend),
        })
    }

    /// The program and the arguments that confine what follows them.
    fn runner(
        &self,
        backend: Backend,
        policy: &SandboxPolicy,
        session_id: &str,
    ) -> Result<Vec<String>, String> {
        let itself = |argument: &str| vec![self.program.clone(), argument.to_string()];
        let (program, arguments) = match backend {
            Backend::Seatbelt => (
                vec![seatbelt::PROGRAM.to_string()],
                seatbelt::profile(policy, &self.host),
            ),
            Backend::Bubblewrap => (
                vec![bubblewrap::PROGRAM.to_string()],
                bubblewrap::profile(policy),
            ),
            Backend::Landlock => (itself(landlock::LAUNCH_ARGUMENT), landlock::grants(policy)),
            Backend::WindowsAcl => {
                let mut grants = self.grants.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    itself(windows_acl::LAUNCH_ARGUMENT),
                    grants.arguments(policy, session_id, &temp_dir(&self.host))?,
                )
            }
        };
        Ok([program, arguments].concat())
    }

    /// The first way to confine that works here. A platform's only way is not tried out: when
    /// it does not work, the command does not run either.
    fn choose(&self) -> Option<Backend> {
        match Backend::candidates(self.host.platform) {
            [] => None,
            [only] => Some(*only),
            several => several.iter().copied().find(|backend| self.works(*backend)),
        }
    }

    /// Whether `backend` can confine a command on this machine.
    fn works(&self, backend: Backend) -> bool {
        let argv = if backend == Backend::Landlock {
            [&self.program, landlock::LAUNCH_ARGUMENT, "--probe"]
                .map(str::to_string)
                .to_vec()
        } else {
            let policy = SandboxPolicy {
                mode: SandboxMode::ReadOnly,
                workspace_root: "/".to_string(),
            };
            let Ok(mut argv) = self.runner(backend, &policy, "") else {
                return false;
            };
            argv.extend(["--".to_string(), "true".to_string()]);
            argv
        };
        succeeds(&argv, &self.host)
    }
}

impl Drop for ShellSandbox {
    fn drop(&mut self) {
        let grants = self
            .grants
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for problem in grants.close() {
            eprintln!("Ubume's local runtime could not take a permission back: {problem}");
        }
    }
}

/// What this program does instead of starting normally when a [`ShellSandbox`] started it to
/// confine a command. `arguments` are the program's own, without its name. Must be asked before
/// the program starts any thread.
pub fn launcher(arguments: &[OsString]) -> Option<ExitCode> {
    let (first, rest) = arguments.split_first()?;
    if first == landlock::LAUNCH_ARGUMENT {
        Some(landlock::launch(rest))
    } else if first == windows_acl::LAUNCH_ARGUMENT {
        Some(windows_acl::launch(rest))
    } else {
        None
    }
}

/// Whether `argv` ends with exit code 0 in time.
fn succeeds(argv: &[String], host: &Host) -> bool {
    let Some((program, arguments)) = argv.split_first() else {
        return false;
    };
    let started = Command::new(program)
        .args(arguments)
        .env_clear()
        .envs(host.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = started else {
        return false;
    };
    let deadline = Instant::now() + PROBE_LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(PROBE_STEP),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ubume_core::Env;
    use ubume_json::Value;

    use super::*;

    fn sandbox(platform: Platform, path: &str) -> ShellSandbox {
        let env = Env::from_pairs(platform, [("PATH", path)]);
        let host = Host::new(platform, env, "/home/someone", "/work");
        ShellSandbox::new(host, "/missing/ubume".to_string())
    }

    fn policy(mode: SandboxMode) -> SandboxPolicy {
        SandboxPolicy {
            mode,
            workspace_root: "/work".to_string(),
        }
    }

    const COMMAND: [&str; 3] = ["bash", "-c", "true"];

    #[test]
    fn a_machine_that_cannot_confine_runs_nothing_but_full_access() {
        for platform in [Platform::Linux, Platform::Other] {
            let sandbox = sandbox(platform, "/missing");
            for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
                let refused = sandbox
                    .confine(&policy(mode), "s", COMMAND.map(String::from).to_vec())
                    .unwrap_err();
                assert_eq!(
                    refused.info,
                    Some(("SandboxUnavailableError", "SANDBOX_UNAVAILABLE"))
                );
                assert!(refused.message.starts_with(&format!(
                    "sandbox mode \"{mode}\" is requested but no sandbox backend"
                )));
            }
            let full = sandbox
                .confine(
                    &policy(SandboxMode::DangerFullAccess),
                    "s",
                    COMMAND.map(String::from).to_vec(),
                )
                .unwrap();
            assert_eq!(full.argv, COMMAND);
            assert_eq!(full.backend, None);
        }
    }

    #[test]
    fn the_command_follows_the_separator_untouched() {
        let sandbox = sandbox(Platform::Darwin, "/missing");
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let argv = ["bash", "-c", "echo -- \"$HOME\""]
                .map(String::from)
                .to_vec();
            let confined = sandbox.confine(&policy(mode), "s", argv.clone()).unwrap();
            assert_eq!(confined.backend, Some(Backend::Seatbelt));
            assert_eq!(confined.argv[..2], ["sandbox-exec", "-p"]);
            assert_eq!(confined.argv[3], "--");
            assert_eq!(confined.argv[4..], argv);
        }
    }

    #[test]
    fn a_refused_file_is_recognised_only_when_the_command_failed() {
        let text = "bash: x: Operation Not Permitted\n";
        assert!(Backend::Seatbelt.denied(Some(1), text));
        assert!(!Backend::Seatbelt.denied(Some(0), text));
        assert!(!Backend::Seatbelt.denied(None, text));
        assert!(!Backend::Landlock.denied(Some(1), text));
        assert!(Backend::Landlock.denied(Some(2), "Permission denied"));
        assert!(Backend::Bubblewrap.denied(Some(2), "x: Read-only file system"));
    }

    #[test]
    fn a_failure_of_the_runner_is_told_from_one_of_the_command() {
        let failure = |backend: Backend, code, text: &str| backend.runner_failure(code, text);
        let text = "first\r\nsandbox-exec: bad profile\r\nlast";
        assert_eq!(
            failure(Backend::Seatbelt, Some(65), text).as_deref(),
            Some("sandbox-exec: bad profile")
        );
        assert_eq!(failure(Backend::Seatbelt, Some(0), text), None);
        assert_eq!(failure(Backend::Seatbelt, None, text), None);
        assert_eq!(failure(Backend::Bubblewrap, Some(1), text), None);
        assert_eq!(
            failure(Backend::Bubblewrap, Some(1), "bwrap: no permission").as_deref(),
            Some("bwrap: no permission")
        );
        let text = format!("{}\nlandlock-run: exec failed: x", landlock::PARTIAL_NOTE);
        assert_eq!(
            failure(Backend::Landlock, Some(125), &text).as_deref(),
            Some("landlock-run: exec failed: x")
        );
        assert_eq!(failure(Backend::Landlock, Some(1), &text), None);
        assert_eq!(
            failure(Backend::Landlock, Some(125), landlock::PARTIAL_NOTE),
            None
        );
    }

    fn backend(name: &str) -> Backend {
        match name {
            "darwin" => Backend::Seatbelt,
            "bubblewrap" => Backend::Bubblewrap,
            "landlock" => Backend::Landlock,
            "windows" => Backend::WindowsAcl,
            other => panic!("unknown backend {other}"),
        }
    }

    #[test]
    fn command_lines_and_endings_match_the_reference() {
        // Half characters are dropped when the golden is read (`DIVERGENCES.md`, entry 4).
        let file = ubume_testkit::golden_dir("agent").join("sandbox.json");
        let golden = ubume_json::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        let text = |value: &Value| value.as_str().unwrap().to_string();
        let texts = |value: &Value| {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(text)
                .collect::<Vec<_>>()
        };
        let env = Env::from_pairs(Platform::Darwin, [("TMPDIR", text(&golden["temp"]))]);
        let host = Host::new(Platform::Darwin, env, "/home/someone", "/work");
        let mut report = ubume_testkit::Report::default();
        for case in golden["profiles"].as_array().unwrap() {
            let backend = backend(&text(&case["backend"]));
            let sandbox = ShellSandbox {
                host: host.clone(),
                program: "LAUNCHER".to_string(),
                chosen: OnceLock::from(Some(backend)),
                grants: Mutex::default(),
            };
            let policy = SandboxPolicy {
                mode: SandboxMode::from_id(&text(&case["mode"])).unwrap(),
                workspace_root: text(&case["workspaceRoot"]),
            };
            let confined = sandbox
                .confine(&policy, "s", texts(&case["command"]))
                .unwrap();
            let mut argv = confined.argv;
            if backend == Backend::Landlock {
                // The reference's launcher is a program of its own.
                assert_eq!(argv.remove(1), landlock::LAUNCH_ARGUMENT);
            }
            // `/tmp` is a link on macOS.
            let argv: Vec<String> = argv
                .iter()
                .map(|part| part.replace("\"/private/tmp\"", "\"/tmp\""))
                .collect();
            report.check(
                || format!("{backend:?} under {policy:?}"),
                argv,
                texts(&case["argv"]),
            );
        }
        for (index, case) in golden["endings"].as_array().unwrap().iter().enumerate() {
            let backend = backend(&text(&case["backend"]));
            let mode = SandboxMode::from_id(&text(&case["mode"])).unwrap();
            let exit_code = case["exitCode"]
                .as_i64()
                .map(|code| i32::try_from(code).unwrap());
            let stderr = text(&case["stderr"]);
            let got = match backend.runner_failure(exit_code, &stderr) {
                Some(line) => Err(unavailable(mode, Some(&line))),
                None => Ok(backend.denied(exit_code, &stderr)),
            };
            let want = match case.get("error") {
                Some(message) => Err(ToolError::with_info(
                    "SandboxUnavailableError",
                    "SANDBOX_UNAVAILABLE",
                    text(message),
                )),
                None => Ok(case["denied"].as_bool().unwrap()),
            };
            report.check(
                || format!("ending {index} {backend:?} {stderr:?}"),
                got,
                want,
            );
        }
        report.finish("sandbox");
    }

    #[test]
    fn a_missing_folder_is_not_blamed_on_the_runner() {
        let missing = io::Error::from(io::ErrorKind::NotFound);
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().to_string_lossy().into_owned();
        assert!(runner_missing(&missing, &folder));
        assert!(!runner_missing(&missing, &format!("{folder}/missing")));
        let other = io::Error::from(io::ErrorKind::OutOfMemory);
        assert!(!runner_missing(&other, &folder));
    }
}
