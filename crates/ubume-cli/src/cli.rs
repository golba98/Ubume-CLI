//! Runs the terminal commands (`exec`, `doctor`, `status`, …) as the process.
//!
//! This is the thin shell round [`ubume_core::headless::commands::run_terminal_command`]: it
//! wires SIGINT and SIGTERM to the command's cancel token, so that an interrupt reaches the
//! running provider and a pending standard-input read ends, and gives the command the
//! process's own streams.

use ubume_core::headless::command_result::CommandIo;
use ubume_core::headless::commands::{
    CommandServices, TerminalCommandOptions, run_terminal_command,
};
use ubume_core::{CancelToken, Host};
use ubume_term::sys::{Signal, Stream, is_tty, watch_signals};

/// Runs one terminal command with the process's streams and returns its exit code.
///
/// `argv` holds the arguments after the executable and `host` what surrounds the process. Interrupt and terminate signals cancel the command; it then finishes
/// its cleanup (the provider is stopped and locks are released) and reports exit code 130.
pub fn run_process_command(host: Host, argv: &[String]) -> i32 {
    run_with(host, argv, true)
}

/// [`run_process_command`] with the choice of watching signals, which tests turn off because
/// the watcher lives for the rest of the process.
fn run_with(host: Host, argv: &[String], watch: bool) -> i32 {
    let cancel = CancelToken::new();
    if watch {
        let token = cancel.clone();
        // A process that cannot watch signals still runs; it is then stopped by the default
        // signal action instead of cleaning up.
        let _ = watch_signals(move |signal| {
            if matches!(signal, Signal::Interrupt | Signal::Terminate) {
                token.cancel();
            }
        });
    }
    let services = CommandServices::process(host, is_tty(Stream::Stdin));
    run_terminal_command(
        argv,
        &services,
        CommandIo::process(),
        TerminalCommandOptions {
            cancel: Some(cancel),
            stdin: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_runs_without_a_provider_and_reports_success() {
        assert_eq!(run_with(Host::current(), &["help".to_string()], false), 0);
    }
}
