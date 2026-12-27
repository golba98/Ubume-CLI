//! A Codex child process seen as the reference's runtime sees one: raw output chunks in the
//! order they were read, then one close once the process has exited and both output
//! streams have ended, and signals that reach the whole process group.

use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::env::Platform;
use crate::process::command_runner::exit_code_of;
use crate::process::command_runner::sys::{self as process_sys, Signal};

/// How often the exit is polled once both output streams have ended.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// One thing a child reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChildEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// The process exited and its output ended: the exit code, absent after a signal.
    Close(Option<i64>),
}

/// Where a child's reports go; called from the thread that reads the child.
pub(crate) type ChildSink = Arc<dyn Fn(ChildEvent) + Send + Sync>;

/// The signal [`ChildProcess::kill`] sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KillSignal {
    Term,
    Kill,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A started child whose output is being read.
pub(crate) struct ChildProcess {
    pid: u32,
    child: Arc<Mutex<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    killed: Mutex<bool>,
}

impl ChildProcess {
    /// Starts reading `child`'s output into `sink`: every chunk of standard output and
    /// error in the order it was read, then one [`ChildEvent::Close`].
    pub(crate) fn watch(mut child: Child, sink: ChildSink) -> Arc<ChildProcess> {
        let outputs = child.stdout.take().zip(child.stderr.take());
        let stdin = child.stdin.take();
        let process = Arc::new(ChildProcess {
            pid: child.id(),
            child: Arc::new(Mutex::new(child)),
            stdin: Mutex::new(stdin),
            killed: Mutex::new(false),
        });
        let watched = Arc::clone(&process.child);
        let spawned = thread::Builder::new()
            .name("ubume-codex-child".into())
            .spawn(move || {
                if let Some((stdout, stderr)) = outputs {
                    process_sys::read_outputs(stdout, stderr, &|index, bytes| {
                        sink([ChildEvent::Stdout, ChildEvent::Stderr][index](bytes));
                        true
                    });
                }
                let status = loop {
                    let polled = lock(&watched).try_wait();
                    match polled {
                        Ok(Some(status)) => break Some(status),
                        Ok(None) => thread::sleep(EXIT_POLL),
                        Err(_) => break lock(&watched).wait().ok(),
                    }
                };
                sink(ChildEvent::Close(status.as_ref().and_then(exit_code_of)));
            });
        if spawned.is_err() {
            // Without a watcher nothing reports the close; stop the child rather than
            // leave it running unobserved.
            let _ = lock(&process.child).kill();
        }
        process
    }

    /// Whether a signal was delivered to the child alone, as Node's `child.killed`.
    pub(crate) fn killed(&self) -> bool {
        *lock(&self.killed)
    }

    /// Writes `text` to the child's standard input; false once it is closed or the child
    /// stopped reading.
    pub(crate) fn write_stdin(&self, text: &str) -> bool {
        match lock(&self.stdin).as_mut() {
            Some(pipe) => pipe
                .write_all(text.as_bytes())
                .and_then(|()| pipe.flush())
                .is_ok(),
            None => false,
        }
    }

    /// Writes `text` to standard input and closes it, on a thread of its own so a child that
    /// does not read cannot block the caller.
    pub(crate) fn write_stdin_and_close(self: &Arc<ChildProcess>, text: String) {
        let Some(mut pipe) = lock(&self.stdin).take() else {
            return;
        };
        let _ = thread::Builder::new()
            .name("ubume-codex-stdin".into())
            .spawn(move || {
                // A child that exits before reading closes the pipe; its exit reports that.
                let _ = pipe.write_all(text.as_bytes()).and_then(|()| pipe.flush());
            });
    }

    /// Closes standard input.
    pub(crate) fn close_stdin(&self) {
        lock(&self.stdin).take();
    }

    fn kill_child_alone(&self, signal: KillSignal) {
        let delivered = match signal {
            KillSignal::Term => process_sys::send_signal(self.pid, false, Signal::Term).is_ok(),
            KillSignal::Kill => lock(&self.child).kill().is_ok(),
        };
        if delivered {
            *lock(&self.killed) = true;
        }
    }

    /// Sends `signal` to the child's whole tree: its process group, or `taskkill /T /F` on
    /// Windows, falling back to the child alone when that fails.
    pub(crate) fn kill(&self, signal: KillSignal) {
        if Platform::current().is_windows() {
            let taskkill = Command::new("taskkill")
                .args(["/pid", &self.pid.to_string(), "/T", "/F"])
                .env("NoDefaultCurrentDirectoryInExePath", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match taskkill {
                // Reap it in the background; its outcome is not reported.
                Ok(mut taskkill) => {
                    let _ = thread::Builder::new()
                        .name("ubume-taskkill".into())
                        .spawn(move || taskkill.wait());
                }
                Err(_) => self.kill_child_alone(signal),
            }
            return;
        }
        let group_signal = match signal {
            KillSignal::Term => Signal::Term,
            KillSignal::Kill => Signal::Kill,
        };
        if process_sys::send_signal(self.pid, true, group_signal).is_err() {
            self.kill_child_alone(signal);
        }
    }

    /// Whether anything of the child's process group is alive. `refusal_means_alive` decides
    /// what a refused probe means: the provider counts only a successful probe, the command
    /// runner everything but "no such process". Always false on Windows.
    pub(crate) fn group_alive(&self, refusal_means_alive: bool) -> bool {
        if Platform::current().is_windows() {
            return false;
        }
        match process_sys::send_signal(self.pid, true, Signal::Probe) {
            Ok(()) => true,
            Err(error) => refusal_means_alive && error.kind() != std::io::ErrorKind::NotFound,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    fn spawn(script: &str) -> (Arc<ChildProcess>, mpsc::Receiver<ChildEvent>) {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        process_sys::start_new_process_group(&mut command);
        let child = command.spawn().unwrap();
        let (sender, receiver) = mpsc::channel();
        let sender = Mutex::new(sender);
        let sink: ChildSink = Arc::new(move |event| {
            let _ = lock(&sender).send(event);
        });
        (ChildProcess::watch(child, sink), receiver)
    }

    /// Whether nothing is left of the group. The system may know it for a moment longer than
    /// its last process.
    fn leaves(process: &ChildProcess) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while process.group_alive(true) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        !process.group_alive(true)
    }

    #[test]
    fn output_comes_before_the_close_and_stdin_reaches_the_child() {
        let (process, events) =
            spawn("read line; printf 'got %s' \"$line\"; printf err >&2; exit 3");
        assert!(process.write_stdin("hello\n"));
        process.close_stdin();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                ChildEvent::Stdout(bytes) => stdout.extend(bytes),
                ChildEvent::Stderr(bytes) => stderr.extend(bytes),
                ChildEvent::Close(code) => {
                    assert_eq!(code, Some(3));
                    break;
                }
            }
        }
        assert_eq!(stdout, b"got hello");
        assert_eq!(stderr, b"err");
        assert!(leaves(&process));
    }

    #[test]
    fn a_group_kill_reaches_a_child_that_ignores_term() {
        let (process, events) = spawn("trap '' TERM; while :; do sleep 0.05; done");
        thread::sleep(Duration::from_millis(100));
        process.kill(KillSignal::Term);
        assert!(
            events.recv_timeout(Duration::from_millis(300)).is_err(),
            "the polite request is ignored"
        );
        assert!(process.group_alive(false));
        process.kill(KillSignal::Kill);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(10)).unwrap(),
            ChildEvent::Close(None)
        );
        assert!(leaves(&process));
        assert!(
            !process.killed(),
            "the group signal does not count as a direct kill"
        );
    }
}
