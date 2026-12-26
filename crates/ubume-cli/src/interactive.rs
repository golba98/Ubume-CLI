//! Starting the interface: what is decided before anything is drawn.
//!
//! A port of the opening of the reference's `src/index.tsx` (`startApp`): whether this terminal
//! can run the interface at all, the launch arguments, the line `UBUME_DEBUG_LAUNCH=1` asks
//! for, the window title, and whether to switch the terminal to the kitty keyboard protocol.
//! Everything here is a decision returned as a value; the caller does the writing.

use ubume_core::config::launch_args::{LaunchArgs, parse_launch_args};
use ubume_core::config::persistence::AppSettings;
use ubume_core::env::Env;
use ubume_core::terminal::terminal_title::derive_terminal_title;
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_core::{Host, Platform};
use ubume_json::{Object, Value};
use ubume_term::{EnvVars, terminal_capability};

use crate::launcher::Terminals;

/// The exit code when the interface cannot start.
pub const REFUSED_EXIT_CODE: u8 = 1;

/// The exit code when the interface is ended by an interrupt or a termination signal. The
/// terminal is restored first; ending this way is not an error.
pub const SIGNAL_EXIT_CODE: u8 = 0;

/// After a resize, when a terminal that shows the logo as an image is asked about its image
/// support again, in milliseconds.
pub const GRAPHICS_REPROBE_DELAY_MS: u64 = 50;

/// After a resize, when the placements of the logo image are sent again, in milliseconds: once
/// after the repaint, and once more for slow (large or remote) frames. Kitty can leave an image
/// unpainted while a window resize settles.
pub const KITTY_PLACEMENT_REFRESH_DELAYS_MS: [u64; 2] = [350, 1200];

/// What starting the interface comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preflight {
    /// The interface cannot start: write `stderr` and exit with [`REFUSED_EXIT_CODE`].
    Refuse { stderr: String },
    /// The interface starts.
    Proceed(Box<Checked>),
}

/// A start that passed its checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// What to write to standard error first: the debug line and any warning.
    pub stderr: String,
    /// The parsed launch arguments.
    pub launch_args: LaunchArgs,
    /// Whether to turn on the kitty keyboard protocol (with its "disambiguate escape codes"
    /// flag) without asking the terminal first.
    pub kitty_keyboard: bool,
}

/// The environment as the terminal checks read it.
struct Vars<'a>(&'a Env);

impl EnvVars for Vars<'_> {
    fn var(&self, name: &str) -> Option<&str> {
        self.0.get(name)
    }
}

/// Whether to turn on the kitty keyboard protocol. A kitty terminal is known to support it,
/// so it is enabled without a query whose reply could leak into the first frame and the
/// composer; no other terminal is asked.
pub fn kitty_keyboard(env: &Env) -> bool {
    env.get("TERM").unwrap_or("").to_lowercase() == "xterm-kitty"
}

/// The line `UBUME_DEBUG_LAUNCH=1` asks for when the interface starts. `args` are the
/// application's arguments, without the program name.
pub fn debug_launch_line(env: &Env, terminals: Terminals, args: &[String]) -> Option<String> {
    if env.get("UBUME_DEBUG_LAUNCH") != Some("1") {
        return None;
    }
    let mut fields = Object::new();
    fields.insert("phase".into(), "startApp".into());
    fields.insert("resolvedLaunchMode".into(), "interactive-ui".into());
    fields.insert("stdinIsTTY".into(), terminals.stdin.into());
    fields.insert("stdoutIsTTY".into(), terminals.stdout.into());
    fields.insert("stderrIsTTY".into(), terminals.stderr.into());
    for name in ["TERM", "WT_SESSION", "TERM_PROGRAM"] {
        if let Some(value) = env.get(name) {
            fields.insert(name.into(), value.into());
        }
    }
    fields.insert(
        "argv".into(),
        Value::Array(args.iter().cloned().map(Value::String).collect()),
    );
    Some(format!(
        "[ubume:launch] {}\n",
        ubume_json::stringify(&Value::Object(fields))
    ))
}

/// Checks whether the interface can start with these arguments on this terminal. Nothing is
/// read from disk and nothing is written.
pub fn preflight(
    args: &[String],
    env: &Env,
    platform: Platform,
    terminals: Terminals,
) -> Preflight {
    let mut stderr = debug_launch_line(env, terminals, args).unwrap_or_default();
    let capability = terminal_capability(
        terminals.stdin,
        terminals.stdout,
        platform == Platform::Win32,
        &Vars(env),
    );
    if !capability.supported {
        stderr.push_str(capability.message);
        stderr.push('\n');
        return Preflight::Refuse { stderr };
    }
    if let Some(warning) = capability.warning {
        stderr.push_str(warning);
        stderr.push('\n');
    }
    match parse_launch_args(args) {
        Ok(launch_args) => Preflight::Proceed(Box::new(Checked {
            stderr,
            launch_args,
            kitty_keyboard: kitty_keyboard(env),
        })),
        Err(error) => {
            stderr.push_str(&error);
            stderr.push('\n');
            Preflight::Refuse { stderr }
        }
    }
}

/// The window title the interface starts with: the workspace's folder name or the app's name,
/// as the title setting says.
pub fn startup_title(host: &Host, settings: &AppSettings) -> String {
    derive_terminal_title(
        &resolve_workspace_root(host),
        settings.ui.terminal_title_mode,
        host,
    )
}

/// What to write to standard error when the interface ended to restart in another workspace
/// and the new session could not be started. `error` is the reason, as
/// `ubume_core::workspace::workspace_handoff::run_workspace_handoff` reports it.
pub fn relaunch_failure_message(error: &str) -> String {
    format!("Workspace relaunch failed: Error: {error}\n")
}

/// The arguments the interface starts again with after a failed move to another workspace:
/// the flags it was started with, and the conversation the user was in.
pub fn return_args(launch_args: &LaunchArgs, return_resume_id: Option<&str>) -> Vec<String> {
    let mut args = launch_args.passthrough_args.clone();
    if launch_args.no_clear {
        args.push("--no-clear".to_string());
    }
    if let Some(id) = return_resume_id.filter(|id| !id.is_empty()) {
        args.push("--resume".to_string());
        args.push(id.to_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(args: &[&str]) -> LaunchArgs {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        parse_launch_args(&args).expect("valid launch arguments")
    }

    #[test]
    fn a_failed_move_returns_to_the_conversation_with_the_original_flags() {
        let started = launch(&["--model", "gpt-5", "--no-clear", "--profile", "work"]);
        assert_eq!(
            return_args(&started, Some("abc123")),
            [
                "--model",
                "gpt-5",
                "--profile",
                "work",
                "--no-clear",
                "--resume",
                "abc123"
            ]
        );
        assert_eq!(return_args(&launch(&[]), None), Vec::<String>::new());
        assert_eq!(return_args(&launch(&[]), Some("")), Vec::<String>::new());
    }

    #[test]
    fn a_failed_move_is_reported_as_the_reference_reports_it() {
        assert_eq!(
            relaunch_failure_message("Executable not found in $PATH: \"ubume\""),
            "Workspace relaunch failed: Error: Executable not found in $PATH: \"ubume\"\n"
        );
    }
}
