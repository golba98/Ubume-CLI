//! Starts a provider's own command-line tool (or any resume command) in the user's terminal:
//! checks the configured command, hands the terminal to the tool with raw mode off, and
//! restores the terminal when it exits.

use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use ubume_text::js;

use crate::env::Env;
use crate::executables::antigravity_executable::{VerifyAgyOptions, verify_agy_executable};
use crate::executables::executable_resolver::build_spawn_spec;
use crate::host::Host;
use crate::process::command_runner::sys::exit_signal;
use crate::process::command_runner::{exit_code_of, launch_failure};
use crate::process::process_validation::{
    ExecutableValidationOptions, FileProbe, RealFiles, normalize_executable_value,
};
use crate::process::start;
use crate::provider_launcher::types::{ProviderConfig, ProviderId};

/// A checked launch: the executable, its arguments and the folder it runs in. Platform
/// wrapping (Windows batch files) happens when it is started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderLaunchSpec {
    pub executable: String,
    pub args: Vec<String>,
    pub cwd: String,
}

/// How a launch ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ProviderLaunchResult {
    /// The tool ran and exited.
    #[serde(rename_all = "camelCase")]
    Completed {
        /// The exit code; absent when a signal ended the tool.
        exit_code: Option<i64>,
        /// The signal that ended the tool, such as `SIGTERM`.
        signal: Option<String>,
        message: String,
    },
    /// The provider is turned off.
    Disabled { message: String },
    /// No command is configured, or the command is not installed.
    MissingCommand { message: String },
    /// The command is unsafe or could not be started.
    #[serde(rename_all = "camelCase")]
    SpawnError {
        /// The system error code, such as `EACCES`, when there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
        message: String,
    },
}

impl ProviderLaunchResult {
    /// The reference's status string: `completed`, `disabled`, `missing-command` or
    /// `spawn-error`.
    pub fn status(&self) -> &'static str {
        match self {
            ProviderLaunchResult::Completed { .. } => "completed",
            ProviderLaunchResult::Disabled { .. } => "disabled",
            ProviderLaunchResult::MissingCommand { .. } => "missing-command",
            ProviderLaunchResult::SpawnError { .. } => "spawn-error",
        }
    }

    /// The message for the user.
    pub fn message(&self) -> &str {
        match self {
            ProviderLaunchResult::Completed { message, .. }
            | ProviderLaunchResult::Disabled { message }
            | ProviderLaunchResult::MissingCommand { message }
            | ProviderLaunchResult::SpawnError { message, .. } => message,
        }
    }
}

/// A terminal input whose raw mode the launch turns off and back on.
pub trait RawModeStream {
    /// Whether raw mode is on.
    fn is_raw(&self) -> bool;
    /// Turns raw mode on or off. A failure is ignored by the launcher: redirected input
    /// cannot change mode.
    fn set_raw_mode(&mut self, enabled: bool) -> Result<(), String>;
}

/// How a started tool exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliExit {
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
}

/// Why a tool could not be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliSpawnError {
    /// The system error code, such as `ENOENT`, when there is one.
    pub code: Option<String>,
    pub message: String,
}

/// Starts a tool attached to the terminal and waits for it to exit.
pub trait CliSpawner {
    /// Runs `executable` with `args` in `cwd`, sharing this process's terminal.
    fn run(&self, executable: &str, args: &[String], cwd: &str) -> Result<CliExit, CliSpawnError>;
}

impl<F> CliSpawner for F
where
    F: Fn(&str, &[String], &str) -> Result<CliExit, CliSpawnError>,
{
    fn run(&self, executable: &str, args: &[String], cwd: &str) -> Result<CliExit, CliSpawnError> {
        self(executable, args, cwd)
    }
}

/// The real spawner: the tool inherits standard input, output and error, and gets `env` as
/// its whole environment.
#[derive(Debug, Clone, Copy)]
pub struct TerminalSpawner<'a> {
    pub env: &'a Env,
}

impl CliSpawner for TerminalSpawner<'_> {
    fn run(&self, executable: &str, args: &[String], cwd: &str) -> Result<CliExit, CliSpawnError> {
        let failure = |error: &std::io::Error| {
            let failure = launch_failure(error, executable, executable);
            CliSpawnError {
                code: Some(failure.code),
                message: failure.message,
            }
        };
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(self.env.iter())
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = start::spawn(&mut command).map_err(|error| failure(&error))?;
        let status = child.wait().map_err(|error| failure(&error))?;
        Ok(CliExit {
            exit_code: exit_code_of(&status),
            signal: exit_signal(&status),
        })
    }
}

/// Checks that an executable exists, without starting it.
pub type CommandExistsFn<'a> = dyn Fn(&str) -> bool + 'a;
/// Checks that the Google executable is the Antigravity CLI: `(executable, cwd)`.
pub type VerifyAgyFn<'a> = dyn Fn(&str, &str) -> Result<(), String> + 'a;

/// What a launch does around the tool, and the seams tests replace.
#[derive(Default)]
pub struct LaunchCliOptions<'a> {
    /// The terminal input whose raw mode is turned off for the tool and restored after.
    pub stdin: Option<&'a mut dyn RawModeStream>,
    /// Runs before raw mode is turned off, for example to suspend the interface.
    pub before_launch: Option<&'a mut dyn FnMut()>,
    /// Runs after the tool exits and raw mode is restored.
    pub after_launch: Option<&'a mut dyn FnMut()>,
    /// Starts the tool; [`TerminalSpawner`] with the host's environment when absent.
    pub spawn: Option<&'a dyn CliSpawner>,
    /// Checks the executable first; [`command_exists_on_path`] with [`RealFiles`] when absent.
    pub command_exists: Option<&'a CommandExistsFn<'a>>,
    /// Checks a Google executable; [`verify_agy_executable`] when absent.
    pub verify_agy: Option<&'a VerifyAgyFn<'a>>,
}

/// Checks a provider's configured launch command and returns the launch, or the result that
/// explains why it cannot run: the provider is disabled, has no command, or its command
/// carries shell syntax or arguments.
pub fn build_provider_launch_spec(
    provider: &ProviderConfig,
    cwd: &str,
    host: &Host,
) -> Result<ProviderLaunchSpec, ProviderLaunchResult> {
    let name = &provider.display_name;
    if !provider.enabled {
        return Err(ProviderLaunchResult::Disabled {
            message: format!(
                "{name} is disabled. Configure a command in Ubume's provider settings before launching it."
            ),
        });
    }
    let Some(command) = provider
        .launch_command
        .as_ref()
        .filter(|command| !js::trim(&command.executable).is_empty())
    else {
        return Err(ProviderLaunchResult::MissingCommand {
            message: format!("{name} does not have a launch command configured."),
        });
    };
    let label = format!("{name} launch command");
    let executable = normalize_executable_value(
        &command.executable,
        &ExecutableValidationOptions {
            label: &label,
            cwd: Some(cwd),
            ..ExecutableValidationOptions::default()
        },
        host,
        &RealFiles,
    )
    .map_err(|message| ProviderLaunchResult::SpawnError {
        message: format!("{name} has an unsafe launch command. {message}"),
        error_code: None,
    })?;
    Ok(ProviderLaunchSpec {
        executable,
        args: command.args.clone(),
        cwd: cwd.to_string(),
    })
}

fn set_raw_mode(stdin: &mut Option<&mut dyn RawModeStream>, enabled: bool) {
    if let Some(stdin) = stdin {
        // Test streams and redirected terminals may not support raw-mode changes.
        let _ = stdin.set_raw_mode(enabled);
    }
}

static DRIVE_PREFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z]:"));
static FILE_EXTENSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"\.[A-Za-z0-9_-]+$"));

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

fn executable_looks_like_path(executable: &str) -> bool {
    executable.contains(['\\', '/']) || DRIVE_PREFIX.is_match(executable)
}

/// Whether `path` may be started. A relative path is read from the host's working folder,
/// as the reference's file checks read it from the process's.
fn can_access_executable(path: &str, host: &Host, files: &dyn FileProbe) -> bool {
    let flavor = host.flavor();
    let path = if flavor.is_absolute(path) {
        path.to_string()
    } else {
        flavor.resolve(&host.cwd, &[path])
    };
    if host.platform.is_windows() {
        files.exists(&path)
    } else {
        files.is_executable(&path)
    }
}

fn path_executable_candidates(executable: &str, host: &Host) -> Vec<String> {
    if !host.platform.is_windows() || FILE_EXTENSION.is_match(executable) {
        return vec![executable.to_string()];
    }
    let extensions: Vec<String> = match host.env.get("PATHEXT") {
        Some(value) => value
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(str::to_string)
            .collect(),
        None => [".COM", ".EXE", ".BAT", ".CMD"]
            .iter()
            .map(|ext| (*ext).to_string())
            .collect(),
    };
    std::iter::once(executable.to_string())
        .chain(
            extensions
                .iter()
                .map(|ext| format!("{executable}{}", ext.to_lowercase())),
        )
        .collect()
}

/// Whether `executable` can be started, without starting it: a path must be executable (on
/// Windows, exist); a bare name must be found in a `PATH` folder, with the `PATHEXT`
/// extensions tried on Windows. A value carrying shell syntax or arguments is never found.
pub fn command_exists_on_path(executable: &str, host: &Host, files: &dyn FileProbe) -> bool {
    let Ok(candidate) = normalize_executable_value(
        executable,
        &ExecutableValidationOptions {
            label: "Provider launch command",
            allow_bare_executable: Some(true),
            ..ExecutableValidationOptions::default()
        },
        host,
        files,
    ) else {
        return false;
    };
    let trimmed = js::trim(&candidate);
    if executable_looks_like_path(trimmed) {
        return can_access_executable(trimmed, host, files);
    }
    let delimiter = if host.platform.is_windows() { ';' } else { ':' };
    let flavor = host.flavor();
    let entries = host.env.get("PATH").unwrap_or("");
    entries
        .split(delimiter)
        .filter(|dir| !dir.is_empty())
        .any(|dir| {
            path_executable_candidates(trimmed, host)
                .iter()
                .any(|name| can_access_executable(&flavor.join(&[dir, name]), host, files))
        })
}

fn format_spawn_error(
    display_name: &str,
    executable: &str,
    error: &CliSpawnError,
) -> ProviderLaunchResult {
    match error.code.as_deref() {
        Some("ENOENT") => ProviderLaunchResult::MissingCommand {
            message: format!(
                "{display_name} could not be launched because `{executable}` is not installed or not available on PATH."
            ),
        },
        Some(code @ ("EACCES" | "EPERM")) => ProviderLaunchResult::SpawnError {
            error_code: Some(code.to_string()),
            message: format!(
                "{display_name} could not be launched because permission was denied for `{executable}`."
            ),
        },
        code => ProviderLaunchResult::SpawnError {
            error_code: code.map(str::to_string),
            message: format!("{display_name} could not be launched. {}", error.message),
        },
    }
}

/// Checks a provider's launch command and hands the terminal to it in `cwd`. Every setup or
/// launch failure is returned as a result. A Google command must be the Antigravity CLI.
pub fn launch_provider_cli(
    provider: &ProviderConfig,
    cwd: &str,
    options: LaunchCliOptions<'_>,
    host: &Host,
) -> ProviderLaunchResult {
    let spec = match build_provider_launch_spec(provider, cwd, host) {
        Ok(spec) => spec,
        Err(result) => return result,
    };
    if provider.id == ProviderId::Google {
        let verified = match options.verify_agy {
            Some(verify) => verify(&spec.executable, cwd),
            None => verify_agy_executable(
                &spec.executable,
                &VerifyAgyOptions {
                    cwd: cwd.to_string(),
                    ..VerifyAgyOptions::default()
                },
                host,
            ),
        };
        if let Err(message) = verified {
            return ProviderLaunchResult::MissingCommand { message };
        }
    }
    launch_cli_command(&provider.display_name, &spec, options, host)
}

/// Turns raw mode off and gives the terminal to `spec` until it exits, then restores raw
/// mode (when it was on) and runs `after_launch`. Used for provider launches and for
/// resuming Claude Code, Codex and Vibe sessions in their own tools. A missing executable is
/// reported before the terminal is touched.
pub fn launch_cli_command(
    display_name: &str,
    spec: &ProviderLaunchSpec,
    mut options: LaunchCliOptions<'_>,
    host: &Host,
) -> ProviderLaunchResult {
    let available = match options.command_exists {
        Some(command_exists) => command_exists(&spec.executable),
        None => command_exists_on_path(&spec.executable, host, &RealFiles),
    };
    if !available {
        return ProviderLaunchResult::MissingCommand {
            message: format!(
                "{display_name} could not be launched because `{}` is not installed or not available on PATH.",
                spec.executable
            ),
        };
    }

    let was_raw = options.stdin.as_ref().is_some_and(|stdin| stdin.is_raw());
    if let Some(before_launch) = options.before_launch.as_mut() {
        before_launch();
    }
    set_raw_mode(&mut options.stdin, false);

    let result = match build_spawn_spec(&spec.executable, &spec.args, host.platform, host) {
        Err(message) => format_spawn_error(
            display_name,
            &spec.executable,
            &CliSpawnError {
                code: None,
                message,
            },
        ),
        Ok(spawn_spec) if spawn_spec.executable.is_empty() => ProviderLaunchResult::SpawnError {
            message: "Executable path is empty after resolution.".to_string(),
            error_code: None,
        },
        Ok(spawn_spec) => {
            let terminal = TerminalSpawner { env: &host.env };
            let spawner: &dyn CliSpawner = options.spawn.unwrap_or(&terminal);
            match spawner.run(&spawn_spec.executable, &spawn_spec.args, &spec.cwd) {
                Ok(exit) => ProviderLaunchResult::Completed {
                    message: format!(
                        "{display_name} launch finished{}.",
                        exit.exit_code
                            .map_or_else(String::new, |code| format!(" with exit code {code}"))
                    ),
                    exit_code: exit.exit_code,
                    signal: exit.signal,
                },
                Err(error) => format_spawn_error(display_name, &spec.executable, &error),
            }
        }
    };

    if was_raw {
        set_raw_mode(&mut options.stdin, true);
    }
    if let Some(after_launch) = options.after_launch.as_mut() {
        after_launch();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Platform;

    #[test]
    fn windows_candidates_add_lowercased_path_extensions() {
        let host = Host::new(
            Platform::Win32,
            Env::from_pairs(Platform::Win32, [("PATHEXT", ".EXE;;.CMD")]),
            "C:\\Users\\me",
            "C:\\work",
        );
        assert_eq!(
            path_executable_candidates("codex", &host),
            ["codex", "codex.exe", "codex.cmd"]
        );
        assert_eq!(
            path_executable_candidates("codex.cmd", &host),
            ["codex.cmd"]
        );
        let bare = Host::new(Platform::Win32, Env::new(Platform::Win32), "C:\\", "C:\\");
        assert_eq!(
            path_executable_candidates("codex", &bare),
            ["codex", "codex.com", "codex.exe", "codex.bat", "codex.cmd"]
        );
        let unix = Host::new(Platform::Linux, Env::new(Platform::Linux), "/h", "/w");
        assert_eq!(path_executable_candidates("codex", &unix), ["codex"]);
    }
}
