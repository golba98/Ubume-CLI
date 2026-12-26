//! A child process started in a session of its own, whose exit can be waited for and
//! observed, and whose whole tree can be signalled.

use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::env::{Env, Platform};
use crate::latch::Latch;
pub(crate) use crate::process::command_runner::sys::Signal;
use crate::process::command_runner::sys::{self, exit_signal};
use crate::process::command_runner::{exit_code_of, spawn_child};

/// How a child ended: its exit code, or the signal that ended it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ChildExit {
    pub(crate) code: Option<i64>,
    pub(crate) signal: Option<String>,
}

impl ChildExit {
    /// `exitCode ?? signalCode`, as text.
    pub(crate) fn describe(&self) -> Option<String> {
        self.code
            .map(|code| code.to_string())
            .or_else(|| self.signal.clone())
    }
}

/// A child process the harness runtime supervises. The real one is a [`ProgramChild`]; tests
/// stand in for it.
pub(crate) trait HarnessChild: Send + Sync {
    /// The process id, when the child started.
    fn pid(&self) -> Option<u32>;
    /// How the child ended, once it has.
    fn exit_status(&self) -> Option<ChildExit>;
    /// Sends `signal` to the child's tree unless it has already exited.
    fn kill(&self, signal: Signal);
    /// Waits up to `limit` for the child to exit; true when it has.
    fn wait_exit(&self, limit: Duration) -> bool;
    /// Waits for the child to exit, however long that takes.
    fn wait(&self);
}

/// The pipes of a started child.
pub(crate) struct ChildPipes {
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) stderr: ChildStderr,
}

/// A running (or finished) process.
pub(crate) struct ProgramChild {
    pid: Option<u32>,
    exit: Mutex<Option<ChildExit>>,
    exited: Latch,
}

impl ProgramChild {
    /// Starts `executable` with `args` in `cwd` with exactly `env`, in a new session so its
    /// whole tree can be stopped together. A launch failure is returned with the runtime's
    /// message, before anything runs.
    pub(crate) fn spawn(
        executable: &str,
        args: &[String],
        cwd: &str,
        env: &Env,
        host_env: &Env,
    ) -> Result<(Arc<ProgramChild>, ChildPipes), String> {
        let mut child = spawn_child(executable, args, cwd, env, host_env, Stdio::piped(), true)
            .map_err(|failure| failure.message)?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The child process has no standard streams.".to_string());
        };
        let started = Arc::new(ProgramChild {
            pid: Some(child.id()),
            exit: Mutex::new(None),
            exited: Latch::new(),
        });
        let watcher = Arc::clone(&started);
        thread::spawn(move || {
            let exit = child.wait().map_or_else(
                |_| ChildExit::default(),
                |status| ChildExit {
                    code: exit_code_of(&status),
                    signal: exit_signal(&status),
                },
            );
            *watcher.exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(exit);
            watcher.exited.set();
        });
        Ok((
            started,
            ChildPipes {
                stdin,
                stdout,
                stderr,
            },
        ))
    }

    /// Runs `callback` with how the child ended, on a thread of its own once it exits, so it
    /// never runs inside the caller's locks.
    pub(crate) fn on_exit(self: &Arc<Self>, callback: impl FnOnce(ChildExit) + Send + 'static) {
        let child = Arc::clone(self);
        self.exited.on_set(move || {
            thread::spawn(move || callback(child.exit_status().unwrap_or_default()));
        });
    }
}

impl HarnessChild for ProgramChild {
    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn exit_status(&self) -> Option<ChildExit> {
        self.exit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn kill(&self, signal: Signal) {
        if self.exited.is_set() {
            return;
        }
        if let Some(pid) = self.pid {
            signal_tree(pid, signal, Platform::current());
        }
    }

    fn wait_exit(&self, limit: Duration) -> bool {
        self.exited.wait_timeout(limit)
    }

    fn wait(&self) {
        self.exited.wait();
    }
}

/// Signals the process group `pid` leads, or `pid` alone when there is no such group. On
/// Windows, where there are no signals, the tree is ended with `taskkill /T /F`.
pub(crate) fn signal_tree(pid: u32, signal: Signal, platform: Platform) {
    if platform.is_windows() {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        return;
    }
    if sys::send_signal(pid, true, signal).is_err() {
        let _ = sys::send_signal(pid, false, signal);
    }
}
