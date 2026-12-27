//! Handing the terminal over to a new app process started in another workspace.

use std::process::{Command, ExitStatus, Stdio};

use crate::process::command_runner::sys::{Signal, send_signal};
use crate::process::start;
use crate::workspace::launch_context::WorkspaceRelaunchPlan;
use crate::workspace::workspace_files::node_fs_error;

/// What the app returns when it ends to restart itself in another workspace, and the
/// conversation to resume if that fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceHandoff {
    /// The command that starts the app in the new workspace.
    pub plan: WorkspaceRelaunchPlan,
    /// The conversation to reopen if the new session cannot start.
    pub return_resume_id: Option<String>,
}

/// The exit code a handoff reports for a finished child: its own code, else 1 when a signal
/// ended it.
pub fn handoff_exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// Why a child could not be started, worded as the reference runtime words it.
fn spawn_error_message(error: &std::io::Error, executable: &str) -> String {
    let has_separator = executable.contains('/') || executable.contains('\\');
    if error.kind() == std::io::ErrorKind::NotFound && !has_separator {
        format!("Executable not found in $PATH: \"{executable}\"")
    } else {
        node_fs_error(error, "posix_spawn", executable, None)
    }
}

/// A signal the new session gets because this process got it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffSignal {
    /// Ctrl+C or `SIGINT`.
    Interrupt,
    /// `SIGTERM`.
    Terminate,
}

/// Passes a signal on to the session running as process `pid`. Windows has no signals: a
/// console delivers its own events to every program in it.
pub fn signal_handoff_child(pid: u32, signal: HandoffSignal) {
    let signal = match signal {
        HandoffSignal::Interrupt => Signal::Interrupt,
        HandoffSignal::Terminate => Signal::Term,
    };
    let _ = send_signal(pid, false, signal);
}

/// Runs the relaunch plan with this terminal and waits for it to end, returning its exit code.
/// Call it only after the old renderer and terminal input are gone. `started` gets the new
/// process's id: while it runs, the caller keeps interrupt and termination signals from
/// ending this process and passes them on with [`signal_handoff_child`].
pub fn run_workspace_handoff(
    plan: &WorkspaceRelaunchPlan,
    started: impl FnOnce(u32),
) -> Result<i32, String> {
    let mut command = Command::new(&plan.executable);
    command
        .args(&plan.args)
        .current_dir(&plan.cwd)
        .env_clear()
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for (name, value) in plan.env.iter() {
        command.env(name, value);
    }
    let mut child = start::spawn(&mut command)
        .map_err(|error| spawn_error_message(&error, &plan.executable))?;
    started(child.id());
    let status = child.wait().map_err(|error| error.to_string())?;
    Ok(handoff_exit_code(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    fn plan(executable: &str, args: &[&str], cwd: &str) -> WorkspaceRelaunchPlan {
        WorkspaceRelaunchPlan {
            executable: executable.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: cwd.to_string(),
            env: Env::new(Platform::current()),
            target_workspace_root: cwd.to_string(),
        }
    }

    #[test]
    fn a_missing_executable_is_reported_as_the_runtime_reports_it() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_string_lossy().into_owned();
        assert_eq!(
            run_workspace_handoff(&plan("ubume-handoff-missing-xyz", &[], &cwd), |_| {}),
            Err("Executable not found in $PATH: \"ubume-handoff-missing-xyz\"".to_string())
        );
        let absolute = format!("{cwd}/missing-exe");
        assert_eq!(
            run_workspace_handoff(&plan(&absolute, &[], &cwd), |_| {}),
            Err(format!(
                "ENOENT: no such file or directory, posix_spawn '{absolute}'"
            ))
        );
    }

    #[test]
    fn the_child_runs_in_the_target_folder_and_its_code_is_returned() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_string_lossy().into_owned();
        let me = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // The test binary lists its tests and exits with code 0.
        assert_eq!(
            run_workspace_handoff(&plan(&me, &["--list", "--format", "terse"], &cwd), |_| {}),
            Ok(0)
        );
    }
}
