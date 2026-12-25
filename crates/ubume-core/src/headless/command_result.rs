//! The vocabulary headless command handlers use to report results: exit codes, the typed
//! [`CommandError`], the [`CommandOutcome`] a handler returns, the streams it writes to and
//! the shared workspace resolution.
//!
//! Scripts and CI jobs branch on these process exit codes, and `--json` callers branch on the
//! `error.code` strings. Both are a public contract: add new values rather than renumbering
//! existing ones.

use std::io::Write;
use std::sync::{Arc, Mutex};

use ubume_json::Value;

use crate::cancel::CancelToken;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::provider_runtime::registry::ProviderRegistry;
use crate::workspace::conversation_store::StoreError;
use crate::workspace::ownership::OwnershipError;
use crate::workspace::workspace_root::{resolve_workspace_root, strip_verbatim_prefix};

/// Process exit codes returned by every headless command.
pub mod exit_code {
    /// The command succeeded.
    pub const OK: i32 = 0;
    /// The provider run failed, `doctor` found a failing check, or an unexpected error escaped.
    pub const FAILED: i32 = 1;
    /// Invalid arguments or input; nothing was executed.
    pub const USAGE: i32 = 2;
    /// A provider, session, model list or workspace lock is unavailable or busy.
    pub const UNAVAILABLE: i32 = 3;
    /// SIGINT/SIGTERM (or the caller's cancel token) interrupted the command.
    pub const INTERRUPTED: i32 = 130;
}

/// An expected, user-facing failure with a stable exit code and machine-readable code.
///
/// Return it from anywhere below the command dispatcher, which turns it into the stderr
/// message or the JSON envelope. Unexpected errors are [`CommandFailure::Error`] instead, so
/// they surface as `FAILED`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    /// The human-readable message, redacted before it is printed.
    pub message: String,
    /// The process exit code.
    pub exit_code: i32,
    /// The envelope's error code, such as `USAGE`, `UNAVAILABLE` or `MIGRATION_REQUIRED`.
    pub code: String,
}

impl CommandError {
    /// A failure with exit code 3 and code `UNAVAILABLE`, the defaults of the reference's
    /// constructor.
    pub fn new(message: impl Into<String>) -> CommandError {
        CommandError::with_code(message, exit_code::UNAVAILABLE, "UNAVAILABLE")
    }

    /// A failure with an explicit exit code and envelope code.
    pub fn with_code(
        message: impl Into<String>,
        exit_code: i32,
        code: impl Into<String>,
    ) -> CommandError {
        CommandError {
            message: message.into(),
            exit_code,
            code: code.into(),
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

/// A [`CommandError`] with exit code 2 and code `USAGE`.
pub fn usage_error(message: impl Into<String>) -> CommandError {
    CommandError::with_code(message, exit_code::USAGE, "USAGE")
}

/// Anything a command handler can fail with: an expected [`CommandError`], or an unexpected
/// error that only carries a message and, for ownership conflicts, an exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandFailure {
    /// An expected failure with its own exit code and envelope code.
    Command(CommandError),
    /// An unexpected error. `exit_code` is set when the error names one (a busy lease gives 3);
    /// otherwise the command fails with exit code 1.
    Error {
        /// The error's message.
        message: String,
        /// The exit code the error carries, if any.
        exit_code: Option<i32>,
    },
}

impl CommandFailure {
    /// An unexpected error with no exit code of its own.
    pub fn error(message: impl Into<String>) -> CommandFailure {
        CommandFailure::Error {
            message: message.into(),
            exit_code: None,
        }
    }

    /// The failure's message.
    pub fn message(&self) -> &str {
        match self {
            CommandFailure::Command(error) => &error.message,
            CommandFailure::Error { message, .. } => message,
        }
    }

    /// The expected failure, when this is one.
    pub fn command_error(&self) -> Option<&CommandError> {
        match self {
            CommandFailure::Command(error) => Some(error),
            CommandFailure::Error { .. } => None,
        }
    }

    /// The exit code of an uninterrupted command that failed this way: the command error's
    /// own, else the exit code the error carries, else 1.
    pub fn exit_code(&self) -> i32 {
        match self {
            CommandFailure::Command(error) => error.exit_code,
            CommandFailure::Error { exit_code, .. } => exit_code.unwrap_or(exit_code::FAILED),
        }
    }
}

impl std::fmt::Display for CommandFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CommandFailure {}

impl From<CommandError> for CommandFailure {
    fn from(error: CommandError) -> CommandFailure {
        CommandFailure::Command(error)
    }
}

impl From<String> for CommandFailure {
    fn from(message: String) -> CommandFailure {
        CommandFailure::error(message)
    }
}

impl From<OwnershipError> for CommandFailure {
    fn from(error: OwnershipError) -> CommandFailure {
        let exit_code = match &error {
            OwnershipError::Busy { .. } => Some(error.exit_code()),
            OwnershipError::Failed(_) => None,
        };
        CommandFailure::Error {
            message: error.message().to_string(),
            exit_code,
        }
    }
}

impl From<StoreError> for CommandFailure {
    fn from(error: StoreError) -> CommandFailure {
        match error {
            StoreError::Ownership(error) => error.into(),
            StoreError::Failed(message) => CommandFailure::error(message),
        }
    }
}

/// Resolves the workspace a command operates on: `cwd` (`--cwd`) if given and not empty,
/// else the detected workspace root. A relative `cwd` is taken from the working directory.
///
/// The result has its symbolic links resolved, so that session ownership and data-folder
/// keys agree across linked paths. A missing or inaccessible path, or one that is not a
/// directory, is a usage error.
pub fn command_workspace(host: &Host, cwd: Option<&str>) -> Result<String, CommandFailure> {
    let target = match cwd.filter(|cwd| !cwd.is_empty()) {
        Some(cwd) => host.flavor().resolve(&host.cwd, &[cwd]),
        None => resolve_workspace_root(host),
    };
    let workspace = match std::fs::canonicalize(&target) {
        Ok(real) => strip_verbatim_prefix(&real.to_string_lossy()),
        Err(_) => {
            return Err(
                usage_error("Workspace directory does not exist or is inaccessible.").into(),
            );
        }
    };
    match std::fs::metadata(&workspace) {
        Ok(metadata) if metadata.is_dir() => Ok(workspace),
        Ok(_) => Err(usage_error("--cwd must select a directory.").into()),
        Err(error) => Err(CommandFailure::error(path_error_message(
            &error, "stat", &workspace,
        ))),
    }
}

/// The `error` member of the JSON envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeError {
    /// The machine-readable code, such as `USAGE`.
    pub code: String,
    /// The human-readable message.
    pub message: String,
}

/// What a command handler returns. Only the dispatcher turns it into output.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    /// The dispatcher prints `data` as the JSON envelope, or prints `human` (falling back to
    /// pretty JSON) on stdout, or `error.message` on stderr.
    Result {
        /// The envelope's `data`.
        data: Value,
        /// The exit code; `None` means [`exit_code::OK`].
        exit_code: Option<i32>,
        /// The envelope's `error`; `None` writes `null`.
        error: Option<EnvelopeError>,
        /// The human-readable form; `None` means `JSON.stringify(data, null, 2)`.
        human: Option<String>,
    },
    /// The handler already streamed its own output (human-mode `exec`); only the exit code is
    /// returned.
    Written {
        /// The process exit code.
        exit_code: i32,
    },
}

impl CommandOutcome {
    /// A successful `result` outcome with no human form.
    pub fn result(data: Value) -> CommandOutcome {
        CommandOutcome::Result {
            data,
            exit_code: None,
            error: None,
            human: None,
        }
    }

    /// A successful `result` outcome printed as `human` in human mode.
    pub fn with_human(data: Value, human: impl Into<String>) -> CommandOutcome {
        CommandOutcome::Result {
            data,
            exit_code: None,
            error: None,
            human: Some(human.into()),
        }
    }
}

/// A stream a command writes text to, shared by everything that reports on it. Write errors
/// are ignored, as a closed pipe must not turn a finished run into a failure.
#[derive(Clone)]
pub struct OutputStream {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl std::fmt::Debug for OutputStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OutputStream")
            .finish_non_exhaustive()
    }
}

impl OutputStream {
    /// A stream writing to `writer`.
    pub fn new(writer: impl Write + Send + 'static) -> OutputStream {
        OutputStream {
            writer: Arc::new(Mutex::new(Box::new(writer))),
        }
    }

    /// The process's standard output.
    pub fn stdout() -> OutputStream {
        OutputStream::new(std::io::stdout())
    }

    /// The process's standard error.
    pub fn stderr() -> OutputStream {
        OutputStream::new(std::io::stderr())
    }

    /// A stream that keeps what is written, with the handle that reads it back.
    pub fn capture() -> (OutputStream, CapturedOutput) {
        let captured = CapturedOutput::default();
        (OutputStream::new(captured.clone()), captured)
    }

    /// Writes `text` and flushes it.
    pub fn write(&self, text: &str) {
        let mut writer = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writer.write_all(text.as_bytes());
        let _ = writer.flush();
    }
}

/// What an [`OutputStream::capture`] stream has been given.
#[derive(Debug, Clone, Default)]
pub struct CapturedOutput {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl CapturedOutput {
    /// Everything written so far, as text.
    pub fn text(&self) -> String {
        let bytes = self
            .bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Write for CapturedOutput {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The two output channels of a headless command.
#[derive(Debug, Clone)]
pub struct CommandIo {
    /// Answers and results.
    pub stdout: OutputStream,
    /// Diagnostics and errors.
    pub stderr: OutputStream,
}

impl CommandIo {
    /// The process's own standard output and error.
    pub fn process() -> CommandIo {
        CommandIo {
            stdout: OutputStream::stdout(),
            stderr: OutputStream::stderr(),
        }
    }
}

/// Per-invocation state shared with command handlers.
pub struct CommandEnv {
    /// Where the command writes.
    pub io: CommandIo,
    /// Cancelled on SIGINT/SIGTERM or by an embedding caller.
    pub cancel: Option<CancelToken>,
    /// Injected stdin (tests and embedders); `None` reads the process's standard input.
    pub stdin: Option<Box<dyn std::io::Read + Send>>,
    /// Output mode. `exec` overwrites it with its parsed `--json` flag.
    pub json: bool,
    /// Extra values to redact. Handlers append configured API keys as soon as they are known.
    pub secrets: Vec<String>,
    /// The outcome `--help` gives.
    pub help_outcome: fn() -> CommandOutcome,
    /// The registry of a command that can leave model refreshes running in the background. The
    /// dispatcher waits for them once everything is printed.
    pub registry: Option<ProviderRegistry>,
}

impl std::fmt::Debug for CommandEnv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandEnv")
            .field("io", &self.io)
            .field("json", &self.json)
            .field("secrets", &self.secrets.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_the_reference_defaults() {
        let error = CommandError::new("gone");
        assert_eq!((error.exit_code, error.code.as_str()), (3, "UNAVAILABLE"));
        let usage = usage_error("bad");
        assert_eq!((usage.exit_code, usage.code.as_str()), (2, "USAGE"));
        assert_eq!(CommandFailure::from(usage).exit_code(), 2);
        assert_eq!(CommandFailure::error("boom").exit_code(), 1);
        let busy = CommandFailure::Error {
            message: "busy".into(),
            exit_code: Some(3),
        };
        assert_eq!(busy.exit_code(), 3);
        assert_eq!(busy.message(), "busy");
        assert!(busy.command_error().is_none());
    }

    #[test]
    fn captured_streams_keep_what_was_written() {
        let (stream, captured) = OutputStream::capture();
        stream.write("a");
        stream.clone().write("b\n");
        assert_eq!(captured.text(), "ab\n");
    }
}
