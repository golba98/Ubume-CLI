//! The plumbing both Codexa routes share: a long-lived worker process with piped standard
//! streams, one-shot results that threads wait on, cancellable timers, and the text decoding
//! Node applies to a child's output.
//!
//! A worker reports its output and its close from background threads, in the order Node
//! emits them: standard output and standard error as they arrive, then one close once the
//! process has exited and both streams have ended.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::env::Env;
use crate::latch::Latch;
use crate::process::command_runner::sys::{Signal, exit_signal, send_signal};
use crate::process::start;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ─── One-shot results ────────────────────────────────────────────────────────────────────

/// A result that is settled once and waited for: the reference's promise with its resolve
/// and reject functions. Later settlements are ignored, as a promise ignores them.
pub(crate) struct Settle<T> {
    value: Mutex<Option<T>>,
    ready: Condvar,
}

impl<T: Clone> Settle<T> {
    pub(crate) fn new() -> Settle<T> {
        Settle {
            value: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    /// Settles with `value` unless already settled; returns whether this call settled it.
    pub(crate) fn settle(&self, value: T) -> bool {
        let mut slot = lock(&self.value);
        if slot.is_some() {
            return false;
        }
        *slot = Some(value);
        drop(slot);
        self.ready.notify_all();
        true
    }

    /// Blocks until settled and returns the value.
    pub(crate) fn wait(&self) -> T {
        let mut slot = lock(&self.value);
        loop {
            if let Some(value) = slot.as_ref() {
                return value.clone();
            }
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

// ─── Timers ──────────────────────────────────────────────────────────────────────────────

/// A one-shot timer: the reference's `setTimeout`, cleared with [`Timer::clear`].
#[derive(Clone)]
pub(crate) struct Timer {
    cleared: Latch,
}

impl Timer {
    /// Runs `callback` on its own thread after `ms` milliseconds unless cleared first.
    pub(crate) fn start(ms: f64, callback: impl FnOnce() + Send + 'static) -> Timer {
        let cleared = Latch::new();
        let watched = cleared.clone();
        let delay = Duration::from_millis(ms.max(1.0) as u64);
        thread::spawn(move || {
            if !watched.wait_timeout(delay) && !watched.is_set() {
                callback();
            }
        });
        Timer { cleared }
    }

    /// Stops the timer from firing; clearing a fired or cleared timer does nothing.
    pub(crate) fn clear(&self) {
        self.cleared.set();
    }
}

// ─── Text decoding ───────────────────────────────────────────────────────────────────────

/// UTF-8 decoding across chunk boundaries, as a stream with `setEncoding("utf8")` decodes:
/// a character split between chunks is held back until it is complete, and invalid bytes
/// become U+FFFD.
#[derive(Default)]
pub(crate) struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    /// The text of `chunk`, after any bytes held back from the previous one.
    pub(crate) fn decode(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        let mut out = String::new();
        let mut rest = bytes.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    out.push_str(text);
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&rest[..valid]));
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            rest = &rest[valid + length..];
                        }
                        None => {
                            self.pending = rest[valid..].to_vec();
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// What is left when the stream ends: a replacement character for a cut-off character.
    #[cfg(test)]
    pub(crate) fn end(&mut self) -> String {
        if std::mem::take(&mut self.pending).is_empty() {
            String::new()
        } else {
            "\u{fffd}".to_string()
        }
    }
}

// ─── Worker processes ────────────────────────────────────────────────────────────────────

/// Learns whether a queued write to standard input failed.
pub(crate) type WriteCallback = Box<dyn FnOnce(Option<io::Error>) + Send>;
/// Receives each chunk read from an output stream.
pub(crate) type ChunkHandler = Box<dyn FnMut(&[u8]) + Send>;
/// One queued write to standard input.
type QueuedWrite = (Vec<u8>, Option<WriteCallback>);

/// The callbacks of a started worker, each run on a background thread.
pub(crate) struct WorkerCallbacks {
    /// Each chunk of standard output, as read.
    pub(crate) on_stdout: ChunkHandler,
    /// Standard output has ended.
    pub(crate) on_stdout_end: Box<dyn FnOnce() + Send>,
    /// Each chunk of standard error, as read.
    pub(crate) on_stderr: ChunkHandler,
    /// The process has exited and both streams have ended: its exit code, or the name of the
    /// signal that ended it.
    pub(crate) on_close: Box<dyn FnOnce(Option<i64>, Option<String>) + Send>,
}

/// A running worker process: the reference's `ChildProcess` as far as the adapters use it.
pub(crate) struct WorkerProcess {
    child: Mutex<Option<Child>>,
    pid: u32,
    killed: AtomicBool,
    exit_code: Mutex<Option<i64>>,
    stdin: Mutex<Option<Sender<QueuedWrite>>>,
}

/// The output pipes of a spawned worker, handed over once its owner is ready to listen.
pub(crate) struct WorkerPipes {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

/// Starts `program` with `args` in `cwd` with exactly the environment `env`, all three
/// streams piped. Nothing is read until [`WorkerPipes::listen`].
pub(crate) fn spawn(
    program: &str,
    args: &[String],
    cwd: PathBuf,
    env: &Env,
) -> io::Result<(Arc<WorkerProcess>, WorkerPipes)> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = start::spawn(&mut command)?;
    let pipes = WorkerPipes {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
    };
    let sender = child.stdin.take().map(|mut stdin| {
        let (sender, receiver) = mpsc::channel::<QueuedWrite>();
        // Writes happen in order on their own thread, so a worker that is slow to read
        // never blocks the caller.
        thread::spawn(move || {
            let mut broken: Option<io::ErrorKind> = None;
            for (bytes, callback) in receiver {
                let result = match broken {
                    Some(kind) => Err(io::Error::from(kind)),
                    None => stdin.write_all(&bytes).and_then(|()| stdin.flush()),
                };
                if let Err(error) = &result {
                    broken = Some(error.kind());
                }
                if let Some(callback) = callback {
                    callback(result.err());
                }
            }
        });
        sender
    });
    let process = Arc::new(WorkerProcess {
        pid: child.id(),
        child: Mutex::new(Some(child)),
        killed: AtomicBool::new(false),
        exit_code: Mutex::new(None),
        stdin: Mutex::new(sender),
    });
    Ok((process, pipes))
}

fn read_all(mut stream: impl Read, mut on_chunk: impl FnMut(&[u8])) {
    let mut buffer = vec![0u8; 65_536];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => on_chunk(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

impl WorkerPipes {
    /// Starts reading the worker's output and watching for its exit.
    pub(crate) fn listen(self, process: &Arc<WorkerProcess>, callbacks: WorkerCallbacks) {
        let WorkerCallbacks {
            mut on_stdout,
            on_stdout_end,
            mut on_stderr,
            on_close,
        } = callbacks;
        let stdout = self.stdout.map(|stdout| {
            thread::spawn(move || {
                read_all(stdout, |chunk| on_stdout(chunk));
                on_stdout_end();
            })
        });
        let stderr = self
            .stderr
            .map(|stderr| thread::spawn(move || read_all(stderr, |chunk| on_stderr(chunk))));
        let process = Arc::clone(process);
        thread::spawn(move || {
            let (code, signal) = process.wait_for_exit();
            for reader in [stdout, stderr].into_iter().flatten() {
                let _ = reader.join();
            }
            on_close(code, signal);
        });
    }
}

impl WorkerProcess {
    /// Waits for the process to exit and records how it ended. The process is reaped under
    /// the same lock [`WorkerProcess::kill`] takes, so a signal never reaches a reused id.
    fn wait_for_exit(&self) -> (Option<i64>, Option<String>) {
        loop {
            {
                let mut slot = lock(&self.child);
                let Some(child) = slot.as_mut() else {
                    return (None, None);
                };
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let code = status.code().map(i64::from);
                        let signal = exit_signal(&status);
                        *lock(&self.exit_code) = code;
                        *slot = None;
                        return (code, signal);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        *slot = None;
                        return (None, None);
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Sends `signal` to a process that has not exited: Node's `child.kill(signal)`.
    /// Returns whether it was sent; once one is, [`WorkerProcess::killed`] is true.
    pub(crate) fn kill(&self, signal: Signal) -> bool {
        let slot = lock(&self.child);
        if slot.is_none() {
            return false;
        }
        let sent = send_signal(self.pid, false, signal).is_ok();
        if sent {
            self.killed.store(true, Ordering::SeqCst);
        }
        sent
    }

    /// Whether a signal was sent: Node's `child.killed`.
    pub(crate) fn killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// The exit code once the process has exited by itself; `None` while it runs or when a
    /// signal ended it: Node's `child.exitCode`.
    pub(crate) fn exit_code(&self) -> Option<i64> {
        *lock(&self.exit_code)
    }

    /// Queues `text` for the worker's standard input. `callback`, when given, learns whether
    /// the write failed.
    pub(crate) fn write(&self, text: &str, callback: Option<WriteCallback>) {
        let sender = lock(&self.stdin);
        let Some(sender) = sender.as_ref() else {
            if let Some(callback) = callback {
                callback(Some(io::Error::from(io::ErrorKind::BrokenPipe)));
            }
            return;
        };
        if let Err(mpsc::SendError((_, Some(callback)))) =
            sender.send((text.as_bytes().to_vec(), callback))
        {
            callback(Some(io::Error::from(io::ErrorKind::BrokenPipe)));
        }
    }
}

/// The message Node gives a failed write to a pipe, such as `write EPIPE`.
pub(crate) fn write_error_message(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::BrokenPipe => "write EPIPE".to_string(),
        _ => match crate::node_error::code_and_description(error) {
            Some((code, _)) => format!("write {code}"),
            None => error.to_string(),
        },
    }
}

/// The message the reference's runtime gives a process that could not be started, such as
/// `EACCES: permission denied, posix_spawn '/opt/python'` or, for a bare name missing from
/// `PATH`, `Executable not found in $PATH: "python3"`, and the exit code its close event
/// then reports: the negated error number.
pub(crate) fn spawn_failure(error: &io::Error, program: &str) -> (String, i64) {
    // A bare name is looked up on `PATH` first, and the runtime words that failure itself.
    let message = if error.kind() == io::ErrorKind::NotFound && !program.contains('/') {
        format!("Executable not found in $PATH: \"{program}\"")
    } else {
        crate::node_error::path_error_message(error, "posix_spawn", program)
    };
    let code = error.raw_os_error().map_or(-1, |errno| -i64::from(errno));
    (message, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_characters_wait_for_their_remaining_bytes() {
        let mut decoder = Utf8Decoder::default();
        let globe = "🌍".as_bytes();
        assert_eq!(decoder.decode(&[b'a', globe[0], globe[1]]), "a");
        assert_eq!(decoder.decode(&globe[2..]), "🌍");
        assert_eq!(decoder.decode(&[0xff, b'b']), "\u{fffd}b");
        assert_eq!(decoder.decode(&[0xe2, 0x82]), "");
        assert_eq!(decoder.end(), "\u{fffd}");
        assert_eq!(decoder.end(), "");
    }

    #[test]
    fn a_settled_value_is_kept_and_later_ones_are_ignored() {
        let settle = Arc::new(Settle::new());
        let waiter = {
            let settle = Arc::clone(&settle);
            thread::spawn(move || settle.wait())
        };
        assert!(settle.settle(1));
        assert!(!settle.settle(2));
        assert_eq!(waiter.join().unwrap(), 1);
        assert_eq!(settle.wait(), 1);
    }

    #[test]
    fn a_cleared_timer_never_fires() {
        let fired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fired);
        let timer = Timer::start(30.0, move || flag.store(true, Ordering::SeqCst));
        timer.clear();
        thread::sleep(Duration::from_millis(80));
        assert!(!fired.load(Ordering::SeqCst));
        let done = Latch::new();
        let set = done.clone();
        Timer::start(1.0, move || set.set());
        assert!(done.wait_timeout(Duration::from_secs(5)));
    }

    #[test]
    fn write_failures_are_worded_as_node_words_them() {
        assert_eq!(
            write_error_message(&io::Error::from(io::ErrorKind::BrokenPipe)),
            "write EPIPE"
        );
        let (message, code) = spawn_failure(&io::Error::from_raw_os_error(2), "/missing/python");
        assert_eq!(
            message,
            "ENOENT: no such file or directory, posix_spawn '/missing/python'"
        );
        assert_eq!(code, -2);
        let (message, _) = spawn_failure(&io::Error::from_raw_os_error(2), "python3");
        assert_eq!(message, "Executable not found in $PATH: \"python3\"");
    }
}
