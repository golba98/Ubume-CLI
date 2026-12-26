//! The `ubume exec` and `ubume --headless-benchmark` commands.
//!
//! This module connects the parsed arguments, the prompt source (argument or standard input)
//! and the workspace to [`run_saved_exec`], and picks the output mode:
//! - **human**: the answer streams to stdout as it arrives, and diagnostics and the session id
//!   go to stderr.
//! - **`--json`**: streaming stdout is discarded, and the dispatcher prints one envelope
//!   holding `{ text, sessionId }` at the end, so stdout always parses as a single JSON
//!   document.
//!
//! Benchmark runs (`--headless-benchmark` or `UBUME_HEADLESS_BENCHMARK=1`) are never saved.

use std::io::Read;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use ubume_json::{Value, json};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::headless::command_result::{
    CommandEnv, CommandError, CommandFailure, CommandIo, CommandOutcome, EnvelopeError,
    OutputStream, command_workspace, exit_code, usage_error,
};
use crate::headless::commands::CommandServices;
use crate::headless::exec_args::parse_headless_exec_args;
use crate::headless::exec_timing::HeadlessExecTiming;
use crate::headless::redact::redacting_stream;
use crate::headless::saved_exec::{SavedExecOptions, SecretsCallback, run_saved_exec};

/// The most standard input a prompt may be.
pub const MAX_STDIN_PROMPT_BYTES: usize = 8 * 1024 * 1024;

/// What the reading thread tells the waiting command.
enum StdinMessage {
    Chunk(Vec<u8>),
    End,
    Failed(String),
    Interrupted,
}

fn interrupted() -> CommandError {
    CommandError::with_code("Run interrupted.", exit_code::INTERRUPTED, "INTERRUPTED")
}

/// Reads the whole prompt from `input` as strict UTF-8.
///
/// The read happens on its own thread, and cancellation is raced against each chunk, so an
/// idle pipe cannot keep an interrupted command alive: the thread is left behind blocked in
/// its read, which ends with the process.
///
/// # Errors
/// A command error `INTERRUPTED` (130) on cancellation; `USAGE` (2) when the prompt is empty
/// or larger than 8 MiB; a plain error (1) when the input is not valid UTF-8 or cannot be
/// read.
pub fn read_stdin_prompt(
    input: Box<dyn Read + Send>,
    signal: Option<&CancelToken>,
) -> Result<String, CommandFailure> {
    let (sender, receiver) = mpsc::channel::<StdinMessage>();
    let interrupt = signal.map(|signal| {
        let sender = sender.clone();
        let id = signal.on_cancel(move || {
            let _ = sender.send(StdinMessage::Interrupted);
        });
        (signal, id)
    });
    let reader = {
        let sender = sender.clone();
        std::thread::Builder::new()
            .name("ubume-stdin".to_string())
            .spawn(move || {
                let mut input = input;
                let mut buffer = vec![0u8; 64 * 1024];
                loop {
                    match input.read(&mut buffer) {
                        Ok(0) => {
                            let _ = sender.send(StdinMessage::End);
                            return;
                        }
                        Ok(count) => {
                            if sender
                                .send(StdinMessage::Chunk(buffer[..count].to_vec()))
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => {
                            let _ = sender.send(StdinMessage::Failed(error.to_string()));
                            return;
                        }
                    }
                }
            })
    };
    drop(sender);
    let outcome = (|| {
        reader.map_err(|error| CommandFailure::error(error.to_string()))?;
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            if signal.is_some_and(CancelToken::is_cancelled) {
                return Err(interrupted().into());
            }
            match receiver.recv() {
                Ok(StdinMessage::Chunk(chunk)) => {
                    if signal.is_some_and(CancelToken::is_cancelled) {
                        return Err(interrupted().into());
                    }
                    if bytes.len() + chunk.len() > MAX_STDIN_PROMPT_BYTES {
                        return Err(usage_error("Stdin prompt exceeds 8 MiB.").into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(StdinMessage::End) | Err(_) => break,
                Ok(StdinMessage::Failed(message)) => return Err(CommandFailure::error(message)),
                Ok(StdinMessage::Interrupted) => return Err(interrupted().into()),
            }
        }
        if signal.is_some_and(CancelToken::is_cancelled) {
            return Err(interrupted().into());
        }
        // A byte order mark is consumed by the decoder, which also refuses invalid input.
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            CommandFailure::error("The encoded data was not valid for encoding utf-8")
        })?;
        let prompt = text.strip_prefix('\u{FEFF}').unwrap_or(text).to_string();
        if js::trim(&prompt).is_empty() {
            return Err(usage_error("Stdin prompt is empty.").into());
        }
        Ok(prompt)
    })();
    if let Some((signal, id)) = interrupt {
        signal.remove(id);
    }
    outcome
}

/// `Number(text) || undefined`: a positive or negative number, or nothing for zero, blank and
/// text that is not a number.
fn number_or_none(text: &str) -> Option<f64> {
    let trimmed = js::trim(text);
    let value = match trimmed {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => {
            let radix = [
                ("0x", 16),
                ("0X", 16),
                ("0o", 8),
                ("0O", 8),
                ("0b", 2),
                ("0B", 2),
            ]
            .into_iter()
            .find(|(prefix, _)| trimmed.starts_with(prefix));
            match radix {
                Some((_, radix)) => {
                    let digits = &trimmed[2..];
                    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
                        return None;
                    }
                    digits.chars().fold(0.0, |total, digit| {
                        total * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or(0))
                    })
                }
                None => {
                    let decimal = !trimmed.is_empty()
                        && trimmed.chars().all(|c| {
                            c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')
                        });
                    if !decimal {
                        return None;
                    }
                    trimmed.parse::<f64>().ok()?
                }
            }
        }
    };
    (value != 0.0 && !value.is_nan()).then_some(value)
}

/// Runs `exec` or `--headless-benchmark`.
///
/// Sets `env.json` from the parsed flags, so that a literal `--json` after `--` in the prompt
/// does not switch output modes.
///
/// `command` is `exec` or `--headless-benchmark`; `argv` holds the arguments after it.
///
/// # Errors
/// A usage error for bad arguments, and any error from the saved run that happens before the
/// run starts.
pub fn run_exec_command(
    command: &str,
    argv: &[String],
    services: &CommandServices,
    env: &mut CommandEnv,
) -> Result<CommandOutcome, CommandFailure> {
    let args = parse_headless_exec_args(argv).map_err(usage_error)?;
    env.json = args.json;
    if args.help {
        return Ok((env.help_outcome)());
    }

    if args.stdin && env.stdin.is_none() && services.stdin_is_tty {
        return Err(usage_error("--stdin requires piped or redirected input.").into());
    }
    let prompt = if args.stdin {
        let input: Box<dyn Read + Send> = match env.stdin.take() {
            Some(input) => input,
            None => Box::new(std::io::stdin()),
        };
        read_stdin_prompt(input, env.cancel.as_ref())?
    } else {
        args.prompt.clone()
    };
    let workspace = command_workspace(&services.host, args.cwd.as_deref())?;

    let registry = services.registry();
    env.registry = Some(registry.clone());
    let process_env = &services.host.env;
    // Everything the command prints is redacted per write with the secrets known at that
    // moment: the ones already given, and the provider keys once the context is loaded.
    let live_secrets = Arc::new(Mutex::new(env.secrets.clone()));
    let redacted_stdout = redacting_stream(
        env.io.stdout.clone(),
        Arc::clone(&live_secrets),
        process_env.clone(),
    );
    let redacted_stderr = redacting_stream(
        env.io.stderr.clone(),
        Arc::clone(&live_secrets),
        process_env.clone(),
    );
    let on_secrets: SecretsCallback = {
        let live_secrets = Arc::clone(&live_secrets);
        Arc::new(move |secrets: &[String]| {
            live_secrets
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(secrets);
        })
    };
    let timing = Arc::new(HeadlessExecTiming::new(
        args.timing || process_env.get("UBUME_EXEC_TIMING") == Some("1"),
        redacted_stderr.clone(),
        // The launcher passes its own start time, so that phases cover the whole process.
        process_env
            .get("UBUME_EXEC_TIMING_EPOCH_MS")
            .and_then(number_or_none),
        Arc::clone(&services.clock),
    ));
    let io = if args.json {
        CommandIo {
            stdout: OutputStream::new(std::io::sink()),
            stderr: redacted_stderr.clone(),
        }
    } else {
        CommandIo {
            stdout: redacted_stdout,
            stderr: redacted_stderr.clone(),
        }
    };
    let saved = run_saved_exec(
        &registry,
        SavedExecOptions {
            prompt,
            launch_args: args.launch_args.clone(),
            workspace_root: workspace,
            provider_id: args.provider_id.clone(),
            resume_id: args.resume_id.clone(),
            no_save: args.no_save
                || command == "--headless-benchmark"
                || process_env.get("UBUME_HEADLESS_BENCHMARK") == Some("1"),
            files: args.files.clone(),
            prompt_policy: Some(args.prompt_policy),
            signal: env.cancel.clone(),
            benchmark_diagnostics: Some(timing),
            context: None,
            on_secrets: Some(on_secrets),
        },
        &io,
    );
    // The dispatcher redacts its envelope and error text with `env.secrets`, so hand over
    // what was learned, on failure too.
    env.secrets = live_secrets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let saved = saved?;
    let result = saved.result;

    if args.json {
        let failed = result.exit_code != exit_code::OK;
        let data: Value = json!({
            "text": result.text.clone().unwrap_or_default(),
            "sessionId": saved.session_id,
        });
        return Ok(CommandOutcome::Result {
            data,
            exit_code: Some(result.exit_code),
            error: failed.then(|| EnvelopeError {
                code: if result.exit_code == exit_code::INTERRUPTED {
                    "INTERRUPTED"
                } else {
                    "RUN_FAILED"
                }
                .to_string(),
                message: result
                    .error
                    .clone()
                    .unwrap_or_else(|| "Run failed.".to_string()),
            }),
            human: None,
        });
    }

    // The answer has already streamed. End it with a newline so that the shell prompt starts
    // on its own line.
    if result
        .text
        .as_deref()
        .is_some_and(|text| !text.is_empty() && !text.ends_with('\n'))
    {
        env.io.stdout.write("\n");
    }
    Ok(CommandOutcome::Written {
        exit_code: result.exit_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn read(bytes: &[u8]) -> Result<String, CommandFailure> {
        read_stdin_prompt(Box::new(Cursor::new(bytes.to_vec())), None)
    }

    #[test]
    fn stdin_prompts_keep_surrounding_whitespace() {
        assert_eq!(read(b"  hello world\n").unwrap(), "  hello world\n");
    }

    #[test]
    fn stdin_prompts_reject_empty_oversized_and_non_utf8_input() {
        let empty = read(b" \n").unwrap_err();
        assert_eq!(empty.exit_code(), 2);
        assert_eq!(empty.message(), "Stdin prompt is empty.");

        let oversized = read(&vec![b'a'; 8 * 1024 * 1024 + 1]).unwrap_err();
        assert_eq!(oversized.exit_code(), 2);
        assert_eq!(oversized.message(), "Stdin prompt exceeds 8 MiB.");
        assert!(read(&vec![b'a'; 8 * 1024 * 1024]).is_ok());

        let invalid = read(&[0xff, 0xfe]).unwrap_err();
        assert_eq!(invalid.exit_code(), 1);
        assert!(invalid.command_error().is_none());
    }

    #[test]
    fn a_leading_byte_order_mark_is_consumed() {
        assert_eq!(read(b"\xEF\xBB\xBFhi").unwrap(), "hi");
    }

    struct Idle(mpsc::Receiver<()>);

    impl Read for Idle {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    #[test]
    fn an_idle_pipe_does_not_hold_back_an_interrupt() {
        let (keep_open, receiver) = mpsc::channel();
        let signal = CancelToken::new();
        let trigger = signal.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            trigger.cancel();
        });
        let started = std::time::Instant::now();
        let error = read_stdin_prompt(Box::new(Idle(receiver)), Some(&signal)).unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(error.exit_code(), 130);
        assert_eq!(error.command_error().unwrap().code, "INTERRUPTED");
        assert_eq!(signal.callback_count(), 0);
        drop(keep_open);
        canceller.join().unwrap();
    }

    #[test]
    fn the_timing_epoch_is_a_nonzero_number_or_nothing() {
        assert_eq!(number_or_none("1700000000000"), Some(1_700_000_000_000.0));
        assert_eq!(number_or_none("0x10"), Some(16.0));
        assert_eq!(number_or_none(""), None);
        assert_eq!(number_or_none("0"), None);
        assert_eq!(number_or_none("soon"), None);
        assert_eq!(number_or_none("Infinity"), Some(f64::INFINITY));
    }
}
