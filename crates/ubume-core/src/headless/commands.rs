//! The public entry point of the headless command surface.
//!
//! This module owns everything common to all commands:
//! - selecting the command (including a leading `--json`, which is moved behind it);
//! - help;
//! - the output contract: one versioned JSON envelope on stdout with `--json`; otherwise the
//!   result on stdout and errors on stderr;
//! - redaction of everything it prints;
//! - mapping failures onto exit codes and envelope error codes.
//!
//! Command handlers live in [`super::exec_command`], [`super::inspect_commands`] and
//! [`super::session_commands`]. They return a [`CommandOutcome`] or a failure, and never write
//! the envelope themselves.

use std::io::Read;
use std::sync::Arc;

use ubume_json::{Object, Value};

use crate::cancel::CancelToken;
use crate::clock::{Clock, SystemClock};
use crate::headless::command_result::{
    CommandEnv, CommandFailure, CommandIo, CommandOutcome, EnvelopeError, exit_code,
};
use crate::headless::exec_command::run_exec_command;
use crate::headless::inspect_commands::run_inspection_command;
use crate::headless::redact::{redact, redact_text};
use crate::host::Host;
use crate::http::{HttpClient, SystemHttp};
use crate::provider_runtime::registry::ProviderRegistry;
use crate::time::Zone;
use crate::version::channel::app_version;

/// What every command needs from the process: where it runs, how it reaches the network, what
/// time it is and where the package's own files are. Nothing here is global, so tests give
/// each command a world of its own.
#[derive(Clone)]
pub struct CommandServices {
    /// The platform, environment, home and working directory.
    pub host: Host,
    /// How network requests are made.
    pub http: Arc<dyn HttpClient>,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The time zone transcript times are shown in.
    pub zone: Zone,
    /// Whether standard input is a terminal, which `exec --stdin` refuses.
    pub stdin_is_tty: bool,
}

impl CommandServices {
    /// The services of this process, whose surroundings are `host`.
    pub fn process(host: Host, stdin_is_tty: bool) -> CommandServices {
        CommandServices {
            host,
            http: Arc::new(SystemHttp),
            clock: Arc::new(SystemClock),
            zone: Zone::Local,
            stdin_is_tty,
        }
    }

    /// A provider registry for one command. Commands that print help never build one, so help
    /// does not pay for the provider runtimes.
    pub fn registry(&self) -> ProviderRegistry {
        ProviderRegistry::new(
            self.host.clone(),
            Arc::clone(&self.http),
            Arc::clone(&self.clock),
        )
    }
}

/// What a caller adds to a command beyond its arguments.
#[derive(Default)]
pub struct TerminalCommandOptions {
    /// Cancelling interrupts the command; wired to SIGINT and SIGTERM by the binary.
    pub cancel: Option<CancelToken>,
    /// The prompt source for `exec --stdin`; the process's standard input when absent.
    pub stdin: Option<Box<dyn Read + Send>>,
}

/// The help text.
pub fn terminal_help() -> String {
    format!(
        "Ubume {}
Usage:
  ubume                           Open the interactive terminal UI.
  ubume doctor [--probe]           Diagnose local setup; --probe checks auth/network.
  ubume status                    Show workspace, route, ownership and recovery state.
  ubume config                    Show effective configuration and its sources.
  ubume providers                 List providers and local availability.
  ubume models [--provider ID] [--refresh]
  ubume sessions list
  ubume sessions show ID
  ubume sessions transcript ID
  ubume sessions diff ID [--turn NUMBER] [--file PATH]
  ubume exec [options] \"prompt\"
  ubume exec --stdin               Read a prompt from piped stdin.
  ubume exec --resume ID \"prompt\"  Continue a saved session.

All terminal commands accept --cwd DIRECTORY, --json, and --help.
Exec options: --provider ID, --model MODEL, --reasoning EFFORT, --profile NAME,
  -c key=value, --prompt TEXT, --file PATH (repeatable), --no-save, --timing,
  --ubume-prompt-policy raw|wrapped (default raw), --skip-git-repo-check.
Normal exec runs save by default; benchmark runs are transient. Session IDs and
activity go to stderr; answers go to stdout. --json emits one versioned object.
Use -- before a prompt containing option-like words. Diagnostics never send a model prompt.
",
        app_version()
    )
}

/// The outcome of `help` and `--help`.
fn help_outcome() -> CommandOutcome {
    let help = terminal_help();
    let human = help.trim_end().to_string();
    let mut data = Object::new();
    data.insert("help".to_string(), Value::String(help));
    CommandOutcome::with_human(Value::Object(data), human)
}

/// The exit code for a failure: 130 when the command was interrupted (whatever failed),
/// otherwise the failure's own code.
pub fn exit_code_for_error(error: &CommandFailure, aborted: bool) -> i32 {
    if aborted {
        exit_code::INTERRUPTED
    } else {
        error.exit_code()
    }
}

/// The envelope's error code for a failure that ended with `exit`.
pub fn envelope_code_for_error(error: &CommandFailure, exit: i32) -> String {
    if exit == exit_code::INTERRUPTED {
        return "INTERRUPTED".to_string();
    }
    if let Some(error) = error.command_error() {
        return error.code.clone();
    }
    // Other exit-3 failures come from the session and workspace ownership locks.
    if exit == exit_code::UNAVAILABLE {
        return "BUSY".to_string();
    }
    "FAILED".to_string()
}

/// One outcome, ready to print.
struct Emission {
    data: Value,
    code: i32,
    error: Option<EnvelopeError>,
    human: Option<String>,
}

/// Prints one outcome in the mode of `env` and returns its exit code.
fn emit(
    command: &str,
    env: &CommandEnv,
    services: &CommandServices,
    mut emission: Emission,
) -> i32 {
    if env.cancel.as_ref().is_some_and(CancelToken::is_cancelled) && emission.code == exit_code::OK
    {
        emission.code = exit_code::INTERRUPTED;
        emission.error = Some(EnvelopeError {
            code: "INTERRUPTED".to_string(),
            message: "Command interrupted.".to_string(),
        });
    }
    let process_env = &services.host.env;
    if env.json {
        let mut envelope = Object::new();
        envelope.insert("schemaVersion".to_string(), Value::from(1));
        envelope.insert("command".to_string(), Value::String(command.to_string()));
        envelope.insert(
            "ok".to_string(),
            Value::Bool(emission.code == exit_code::OK),
        );
        envelope.insert("data".to_string(), emission.data);
        envelope.insert(
            "error".to_string(),
            match &emission.error {
                Some(error) => {
                    let mut object = Object::new();
                    object.insert("code".to_string(), Value::String(error.code.clone()));
                    object.insert("message".to_string(), Value::String(error.message.clone()));
                    Value::Object(object)
                }
                None => Value::Null,
            },
        );
        let redacted = redact(&Value::Object(envelope), &env.secrets, process_env);
        env.io
            .stdout
            .write(&format!("{}\n", ubume_json::stringify(&redacted)));
    } else if let Some(error) = &emission.error {
        env.io.stderr.write(&format!(
            "{}\n",
            redact_text(&error.message, &env.secrets, process_env)
        ));
    } else {
        let text = emission
            .human
            .unwrap_or_else(|| ubume_json::stringify_pretty(&emission.data));
        env.io.stdout.write(&format!(
            "{}\n",
            redact_text(&text, &env.secrets, process_env)
        ));
    }
    emission.code
}

/// Runs one headless command and returns its process exit code.
///
/// This function never exits the process: every failure becomes an exit code plus an error
/// message (stderr) or envelope (stdout with `--json`). With `--json`, stdout carries exactly
/// one newline-terminated JSON object; streaming diagnostics still go to stderr.
///
/// If `options.cancel` is cancelled, an otherwise successful command reports 130
/// `INTERRUPTED`, so that a caller's Ctrl-C is never mistaken for success.
///
/// `argv` holds the arguments after the executable. The result is 0 on success; 1 for a run
/// or doctor failure; 2 for usage; 3 for unavailable or busy; 130 when interrupted.
pub fn run_terminal_command(
    argv: &[String],
    services: &CommandServices,
    io: CommandIo,
    options: TerminalCommandOptions,
) -> i32 {
    let mut command = argv.first().cloned().unwrap_or_else(|| "help".to_string());
    let mut env = CommandEnv {
        io,
        cancel: options.cancel,
        stdin: options.stdin,
        json: argv.iter().any(|arg| arg == "--json"),
        secrets: Vec::new(),
        help_outcome,
        registry: None,
    };

    // `ubume --json status` is equivalent to `ubume status --json`.
    let mut argv: Vec<String> = argv.to_vec();
    if command == "--json" {
        command = argv.get(1).cloned().unwrap_or_else(|| "help".to_string());
        let mut moved = vec![command.clone()];
        moved.extend(argv.iter().skip(2).cloned());
        moved.push("--json".to_string());
        argv = moved;
    }

    let rest = argv.get(1..).unwrap_or_default();
    let outcome: Result<CommandOutcome, CommandFailure> =
        if matches!(command.as_str(), "help" | "--help" | "-h") {
            Ok(help_outcome())
        } else if command == "exec" || command == "--headless-benchmark" {
            run_exec_command(&command, rest, services, &mut env)
        } else {
            run_inspection_command(&command, rest, services, &mut env)
        };

    let code = match outcome {
        // Human-mode exec has already streamed its output; its exit code is final.
        Ok(CommandOutcome::Written { exit_code }) => exit_code,
        Ok(CommandOutcome::Result {
            data,
            exit_code,
            error,
            human,
        }) => emit(
            &command,
            &env,
            services,
            Emission {
                data,
                code: exit_code.unwrap_or(exit_code::OK),
                error,
                human,
            },
        ),
        Err(failure) => {
            let aborted = env.cancel.as_ref().is_some_and(CancelToken::is_cancelled);
            let code = exit_code_for_error(&failure, aborted);
            let error = EnvelopeError {
                code: envelope_code_for_error(&failure, code),
                message: failure.message().to_string(),
            };
            emit(
                &command,
                &env,
                services,
                Emission {
                    data: Value::Null,
                    code,
                    error: Some(error),
                    human: None,
                },
            )
        }
    };
    // The reference's process prints first and then lives until its background work is done. Its
    // signal handlers are gone by then, so an interrupt ends it.
    let finished = env
        .registry
        .take()
        .is_none_or(|registry| registry.wait_for_background(env.cancel.as_ref()));
    if finished {
        code
    } else {
        exit_code::INTERRUPTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::command_result::{CommandError, usage_error};

    #[test]
    fn interruption_wins_over_every_other_failure() {
        let failure = CommandFailure::from(usage_error("bad"));
        assert_eq!(exit_code_for_error(&failure, false), 2);
        assert_eq!(exit_code_for_error(&failure, true), 130);
        assert_eq!(envelope_code_for_error(&failure, 2), "USAGE");
        assert_eq!(envelope_code_for_error(&failure, 130), "INTERRUPTED");
    }

    #[test]
    fn plain_failures_with_exit_three_are_reported_busy() {
        let busy = CommandFailure::Error {
            message: "busy".into(),
            exit_code: Some(3),
        };
        assert_eq!(envelope_code_for_error(&busy, 3), "BUSY");
        assert_eq!(
            envelope_code_for_error(&CommandFailure::error("x"), 1),
            "FAILED"
        );
        let unavailable = CommandFailure::from(CommandError::new("gone"));
        assert_eq!(envelope_code_for_error(&unavailable, 3), "UNAVAILABLE");
    }

    #[test]
    fn the_help_text_names_the_version_and_ends_with_a_newline() {
        let help = terminal_help();
        assert!(help.starts_with(&format!("Ubume {}\nUsage:\n", app_version())));
        assert!(help.ends_with("never send a model prompt.\n"));
    }
}
