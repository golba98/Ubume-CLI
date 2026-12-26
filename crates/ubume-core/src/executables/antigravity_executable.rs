//! Checks that a configured Google executable is the Antigravity CLI (`agy`) and not the
//! removed Gemini CLI, without sending a prompt or touching authentication.

use std::sync::LazyLock;

use regex::Regex;

use crate::cancel::CancelToken;
use crate::env::Platform;
use crate::host::Host;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, run_command_to_completion,
};

use super::executable_resolver::{RunCommandFn, build_spawn_spec, names_gemini_cli};

/// JavaScript's `\s`.
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

fn pattern(source: &str) -> Regex {
    Regex::new(source).unwrap_or_else(|error| panic!("invalid pattern {source}: {error}"))
}

static MODEL_FLAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"--model(?-u:\b)"));
static CONVERSATION_FLAG: LazyLock<Regex> = LazyLock::new(|| pattern(r"--conversation(?-u:\b)"));
static PRINT_FLAG: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!(r"(?:--print(?-u:\b)|(?:\A|{JS_SPACE})-p(?-u:\b))")));

/// The options of [`verify_agy_executable`].
#[derive(Clone, Default)]
pub struct VerifyAgyOptions<'a> {
    pub cwd: String,
    /// Cancels the check.
    pub signal: Option<CancelToken>,
    /// The platform whose launch rules apply; the host's when absent.
    pub platform: Option<Platform>,
    /// Runs the probe to completion; the real runner when absent.
    pub run_command: Option<RunCommandFn<'a>>,
}

/// Whether help text advertises the Antigravity interface: `--model`, `--conversation`
/// and a print flag (`--print` or `-p`).
pub fn help_exposes_agy_interface(help: &str) -> bool {
    MODEL_FLAG.is_match(help) && CONVERSATION_FLAG.is_match(help) && PRINT_FLAG.is_match(help)
}

/// Runs `executable --help` (time-limited) and checks it is the Antigravity CLI. The
/// removed Gemini CLI, a failed probe, or help text without the Antigravity flags is an
/// error; a launch failure reports the runner's message.
pub fn verify_agy_executable(
    executable: &str,
    options: &VerifyAgyOptions<'_>,
    host: &Host,
) -> Result<(), String> {
    if names_gemini_cli(executable) {
        return Err("Google requires Antigravity (agy), not the removed Gemini CLI.".to_string());
    }
    let platform = options.platform.unwrap_or(host.platform);
    let spawn = build_spawn_spec(executable, &["--help".to_string()], platform, host)?;
    let spec = CommandSpec {
        executable: spawn.executable,
        args: spawn.args,
        cwd: options.cwd.clone(),
        timeout_ms: Some(10_000.0),
        signal: options.signal.clone(),
        ..CommandSpec::default()
    };
    let result: CommandResult = match options.run_command {
        Some(run) => run(spec)?,
        None => run_command_to_completion(spec, host)?,
    };
    let help = format!("{}\n{}", result.stdout, result.stderr);
    if result.status != CommandStatus::Completed
        || result.exit_code != Some(0)
        || !help_exposes_agy_interface(&help)
    {
        return Err(if result.status == CommandStatus::SpawnError {
            result.user_message
        } else {
            "The configured Google executable does not expose the Antigravity CLI interface. Configure agy, not Gemini CLI.".to_string()
        });
    }
    Ok(())
}
