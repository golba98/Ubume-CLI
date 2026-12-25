//! Works out which package manager installed Ubume and runs the command that updates it.

use std::sync::{Arc, Mutex, PoisonError};

use crate::env::{Env, Platform};
use crate::host::Host;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStreamHandlers, ProcessLifecycle, RunningCommand,
    ShellCommandOptions, run_command, run_shell_command,
};
use crate::process::output_capture::OutputCapture;
use crate::terminal::external_editor::{make_temp_dir, remove_temp_dir, temp_dir};

crate::string_enum! {
    /// A package manager that installs global packages.
    pub enum GlobalPackageManager {
        Npm = "npm",
        Pnpm = "pnpm",
        Yarn = "yarn",
        Bun = "bun",
    }
}

/// How long an update may run, in milliseconds.
pub const UPDATE_TIMEOUT_MS: f64 = 300_000.0;

/// What an update run keeps of its output: it is streamed to the panel, and the result is only
/// scanned for permission errors.
pub const UPDATE_OUTPUT_CAPTURE: OutputCapture = OutputCapture::Bounded {
    max_chars: 256.0 * 1024.0,
};

// Yarn Classic only: Yarn 2 and later removed `yarn global`, but their installs never produce
// the launcher paths detected here.
const NPM_ARGV: &[&str] = &[
    "npm",
    "install",
    "-g",
    "ubume@latest",
    // Refresh registry metadata: freshly published tags can outpace cached manifests.
    "--prefer-online",
    "--legacy-peer-deps",
];
const PNPM_ARGV: &[&str] = &["pnpm", "add", "-g", "ubume@latest"];
const YARN_ARGV: &[&str] = &["yarn", "global", "add", "ubume@latest"];
const BUN_ARGV: &[&str] = &["bun", "add", "-g", "ubume@latest"];

/// Infers the package manager that owns the global install from the launcher's location
/// (`launcher_path_override`, else `UBUME_LAUNCHER_SCRIPT`). Without a location it is npm.
pub fn detect_global_package_manager(
    env: &Env,
    launcher_path_override: Option<&str>,
) -> GlobalPackageManager {
    let launcher_path = launcher_path_override
        .or_else(|| env.get("UBUME_LAUNCHER_SCRIPT"))
        .unwrap_or("");
    let normalized = launcher_path.to_lowercase().replace('\\', "/");
    if normalized.is_empty() {
        return GlobalPackageManager::Npm;
    }
    if normalized.contains("pnpm") {
        return GlobalPackageManager::Pnpm;
    }
    if normalized.contains("/.bun/") || normalized.contains("/bun/install/global/") {
        return GlobalPackageManager::Bun;
    }
    if normalized.contains("/.yarn/")
        || normalized.contains("/yarn/")
        || normalized.contains(".config/yarn")
    {
        return GlobalPackageManager::Yarn;
    }
    GlobalPackageManager::Npm
}

/// The fixed update command of a package manager, as an argument vector and as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCommand {
    pub display_command: String,
    pub argv: &'static [&'static str],
}

/// The update command for `pm`, without running it.
pub fn get_update_command(pm: GlobalPackageManager) -> UpdateCommand {
    let argv = match pm {
        GlobalPackageManager::Npm => NPM_ARGV,
        GlobalPackageManager::Pnpm => PNPM_ARGV,
        GlobalPackageManager::Yarn => YARN_ARGV,
        GlobalPackageManager::Bun => BUN_ARGV,
    };
    UpdateCommand {
        display_command: argv.join(" "),
        argv,
    }
}

/// Runs the update command for `pm` with the host's platform, from a private folder of its
/// own (a repository the user happens to be in must not influence the update). The folder is
/// removed once the process has ended. See [`run_update_command_with`].
///
/// # Errors
/// The folder cannot be created, or the command is refused.
pub fn run_update_command(
    pm: GlobalPackageManager,
    mut handlers: CommandStreamHandlers,
    host: &Host,
) -> Result<RunningCommand, String> {
    let dir = make_temp_dir(&host.join(&[&temp_dir(host), "ubume-update-"]))?;
    let owned = Arc::new(Mutex::new(Some(dir.clone())));
    let remove = {
        let owned = Arc::clone(&owned);
        move || {
            if let Some(dir) = owned.lock().unwrap_or_else(PoisonError::into_inner).take() {
                remove_temp_dir(&dir);
            }
        }
    };
    let mut previous = handlers.on_process_lifecycle.take();
    let on_end = remove.clone();
    handlers.on_process_lifecycle = Some(Box::new(move |event| {
        if matches!(event, ProcessLifecycle::Exit | ProcessLifecycle::Error) {
            on_end();
        }
        if let Some(previous) = previous.as_mut() {
            previous(event);
        }
    }));
    let started = run_update_command_with(
        pm,
        handlers,
        host.platform,
        &dir,
        |spec, handlers| run_command(spec, handlers, host),
        |command, options, handlers| run_shell_command(command, options, handlers, host),
    );
    if started.is_err() {
        remove();
    }
    started
}

/// Runs the update command for `pm` in `cwd`. Unix starts the argument vector directly
/// through `run`; Windows passes the fixed command text through `run_shell` (`cmd.exe`), so
/// the `.cmd` shims npm and pnpm install are found. Either way the run is limited to
/// [`UPDATE_TIMEOUT_MS`] and keeps [`UPDATE_OUTPUT_CAPTURE`] of its output.
pub fn run_update_command_with<R>(
    pm: GlobalPackageManager,
    handlers: CommandStreamHandlers,
    platform: Platform,
    cwd: &str,
    run: impl FnOnce(CommandSpec, CommandStreamHandlers) -> Result<R, String>,
    run_shell: impl FnOnce(&str, ShellCommandOptions, CommandStreamHandlers) -> Result<R, String>,
) -> Result<R, String> {
    let UpdateCommand {
        display_command,
        argv,
    } = get_update_command(pm);
    if platform.is_windows() {
        return run_shell(
            &display_command,
            ShellCommandOptions {
                cwd: cwd.to_string(),
                env: None,
                timeout_ms: Some(UPDATE_TIMEOUT_MS),
                capture: UPDATE_OUTPUT_CAPTURE,
            },
            handlers,
        );
    }
    run(
        CommandSpec {
            executable: argv[0].to_string(),
            args: argv[1..].iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.to_string(),
            timeout_ms: Some(UPDATE_TIMEOUT_MS),
            capture: UPDATE_OUTPUT_CAPTURE,
            ..CommandSpec::default()
        },
        handlers,
    )
}

/// Whether a failed update was refused permission: a launch error of `EACCES` or `EPERM`, or
/// (as npm reports it) a nonzero exit with `EACCES`, `EPERM` or "permission denied" on
/// standard error.
pub fn is_permission_error(result: &CommandResult) -> bool {
    if matches!(result.error_code.as_deref(), Some("EACCES" | "EPERM")) {
        return true;
    }
    if result.exit_code == Some(0) {
        return false;
    }
    let stderr = result.stderr.to_ascii_lowercase();
    stderr.contains("eacces") || stderr.contains("eperm") || stderr.contains("permission denied")
}

/// What to do when the global package folder cannot be written. It never suggests elevated
/// rights; it explains how to fix the folder and shows the command to run by hand.
pub fn format_permission_guidance(pm: GlobalPackageManager) -> String {
    let UpdateCommand {
        display_command, ..
    } = get_update_command(pm);
    let mut lines = vec![format!(
        "{pm} could not write to its global package directory, so the update was not installed."
    )];
    if pm == GlobalPackageManager::Npm {
        lines.push(
            "Check where global packages are installed with `npm config get prefix` and make sure that directory is writable by your user, or switch to a user-writable prefix (for example `npm config set prefix ~/.npm-global`, then add its bin directory to PATH).".to_string(),
        );
    } else {
        lines.push(format!(
            "Make sure the {pm} global package directory is writable by your user."
        ));
    }
    lines.push(format!(
        "You can also run the command manually in a terminal with the right permissions: {display_command}"
    ));
    lines.join("\n")
}
