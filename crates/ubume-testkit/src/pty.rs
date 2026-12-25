//! Running a program inside a pseudo-terminal and watching what it draws.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::Screen;

fn pty_size(columns: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols: columns,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// A program running in a pseudo-terminal, with its output applied to an emulated screen.
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    output: Receiver<Vec<u8>>,
    screen: Screen,
    /// Bytes received since the last [`PtySession::take_output`].
    unread: Vec<u8>,
}

impl PtySession {
    /// Starts `program` with a cleared environment plus `env`, so the host's settings cannot
    /// leak into a test.
    pub fn spawn(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        columns: u16,
        rows: u16,
    ) -> Self {
        Self::spawn_in(program, args, env, None, columns, rows)
    }

    /// Like [`PtySession::spawn`], started in `cwd`.
    pub fn spawn_in(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        cwd: Option<&Path>,
        columns: u16,
        rows: u16,
    ) -> Self {
        let pair = native_pty_system()
            .openpty(pty_size(columns, rows))
            .expect("a pseudo-terminal opens");
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.env_clear();
        for (name, value) in env {
            command.env(name, value);
        }
        if let Some(cwd) = cwd {
            command.cwd(cwd);
        }
        let child = pair
            .slave
            .spawn_command(command)
            .expect("the program starts");
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .expect("the terminal can be read");
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 16 * 1024];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        let writer = pair
            .master
            .take_writer()
            .expect("the terminal can be written");
        Self {
            master: pair.master,
            writer,
            child,
            output,
            screen: Screen::new(columns, rows),
            unread: Vec::new(),
        }
    }

    fn absorb(&mut self, bytes: Vec<u8>) {
        self.screen.feed(&bytes);
        self.unread.extend(bytes);
    }

    /// Types `bytes` into the program.
    pub fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).expect("input is accepted");
        self.writer.flush().expect("input is flushed");
    }

    /// Resizes the terminal, which signals the program.
    pub fn resize(&mut self, columns: u16, rows: u16) {
        self.master
            .resize(pty_size(columns, rows))
            .expect("the terminal resizes");
        self.screen.resize(columns, rows);
    }

    /// Reads output until `done` holds for the screen. Panics with the screen's contents if it
    /// does not within `timeout`.
    pub fn wait_for(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&mut Screen) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            if done(&mut self.screen) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self
                .output
                .recv_timeout(remaining.max(Duration::from_millis(1)))
            {
                Ok(bytes) => self.absorb(bytes),
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                    if done(&mut self.screen) {
                        return;
                    }
                    if Instant::now() >= deadline
                        || matches!(
                            self.output.try_recv(),
                            Err(mpsc::TryRecvError::Disconnected)
                        )
                    {
                        panic!(
                            "timed out waiting for {what}; screen:\n{}",
                            self.screen.describe()
                        );
                    }
                }
            }
        }
    }

    /// Reads output until none has arrived for `quiet`.
    pub fn settle(&mut self, quiet: Duration) {
        while let Ok(bytes) = self.output.recv_timeout(quiet) {
            self.absorb(bytes);
        }
    }

    /// Reads on while two programs that were sent the same keys show different screens, for
    /// `limit` at most: on a busy computer either may still be working on the key. What they
    /// show then is for the caller to compare, so a difference that stays is still found.
    pub fn settle_alike(&mut self, other: &mut PtySession, limit: Duration) {
        let deadline = Instant::now() + limit;
        let differ = |one: &mut Self, other: &mut Self| {
            !one.screen()
                .grid()
                .differences(&other.screen().grid(), 1)
                .is_empty()
        };
        while differ(self, other) && Instant::now() < deadline {
            self.settle(Duration::from_millis(400));
            other.settle(Duration::from_millis(400));
        }
    }

    /// The program's process id.
    pub fn process_id(&self) -> u32 {
        self.child
            .process_id()
            .expect("a running program has a process id")
    }

    /// The raw bytes received since the last call.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.unread)
    }

    pub fn screen(&mut self) -> &mut Screen {
        &mut self.screen
    }

    /// Waits for the program to exit and returns its exit code. Remaining output is applied
    /// to the screen first.
    pub fn wait_exit(&mut self, timeout: Duration) -> u32 {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("the program can be polled") {
                self.settle(Duration::from_millis(50));
                return status.exit_code();
            }
            assert!(
                Instant::now() < deadline,
                "the program did not exit; screen:\n{}",
                self.screen.describe()
            );
            if let Ok(bytes) = self.output.recv_timeout(Duration::from_millis(20)) {
                self.absorb(bytes);
            }
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> PtySession {
        let args = ["-c", script];
        PtySession::spawn_in(std::path::Path::new("/bin/sh"), &args, &[], None, 20, 3)
    }

    #[test]
    fn a_late_program_is_waited_for_and_a_lasting_difference_is_kept() {
        let mut early = sh("printf same; sleep 20");
        let mut late = sh("sleep 1; printf same; sleep 20");
        early.wait_for("its text", Duration::from_secs(10), |screen| {
            screen.viewport()[0] == "same"
        });
        early.settle_alike(&mut late, Duration::from_secs(10));
        assert_eq!(late.screen().grid().text()[0], "same");
        late.screen()
            .grid()
            .assert_looks_like(&early.screen().grid(), "after the wait");

        let mut other = sh("printf some; sleep 20");
        other.wait_for("its text", Duration::from_secs(10), |screen| {
            screen.viewport()[0] == "some"
        });
        let started = Instant::now();
        early.settle_alike(&mut other, Duration::from_secs(1));
        assert!(started.elapsed() >= Duration::from_secs(1));
        let shown = other.screen().grid();
        assert_eq!(shown.differences(&early.screen().grid(), 9).len(), 1);
    }
}
