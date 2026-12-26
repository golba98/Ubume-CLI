//! A command's process group: started, read, ended. Reference: `spawnSubprocess` of
//! `dsh-subprocess-local`.
//!
//! Each command has a thread for each of its outputs and one that waits for it. Ending it is
//! a signal to the group, a grace period and then a signal it cannot ignore.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::Platform;

use super::output::{Collector, SpillDir};
use super::sys::{self, Stop};

/// How often the group of a command that is being ended is looked at.
const POLL: Duration = Duration::from_millis(15);

/// The most time between two looks at what an ended command left running. A number is given to
/// a new process only after all the others were, which takes far longer.
const LONGEST_POLL: Duration = Duration::from_millis(500);

/// What is kept of a command's output, and how long it is given to end.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    pub max_output_bytes: usize,
    pub max_spill_bytes: u64,
    pub grace: Duration,
}

/// How a command's own process ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Ending {
    pub exit_code: Option<i64>,
    pub signal: Option<&'static str>,
}

pub(super) struct State {
    pub stdout: Collector,
    pub stderr: Collector,
    open_pipes: u8,
    exited: bool,
    /// Set once the command has ended and its outputs are complete.
    pub ending: Option<Ending>,
    terminating: bool,
    /// Set once no process of the group is left. It is never signalled after that: its
    /// number may belong to someone else.
    gone: bool,
}

struct Shared {
    pid: u32,
    platform: Platform,
    grace: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether anything of the group is left.
    fn alive(&self, state: &State) -> bool {
        sys::group_alive(
            self.pid,
            state.exited,
            state.ending.is_some() && self.platform == Platform::Linux,
        )
    }
}

/// A command that was started. Clones are the same one.
#[derive(Clone)]
pub(super) struct Process(Arc<Shared>);

impl Process {
    /// Starts `command` as the leader of a group of its own, with nothing on its input.
    /// `ended` is called once, from another thread, when the command and its outputs ended.
    pub(super) fn spawn(
        mut command: Command,
        platform: Platform,
        bounds: Bounds,
        spill: &Arc<SpillDir>,
        ended: impl FnOnce(&Process, &Ending) + Send + 'static,
    ) -> io::Result<Process> {
        let (stop, stopper) = sys::stop_pair()?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let collector = |label| {
            Collector::new(
                bounds.max_output_bytes,
                bounds.max_spill_bytes,
                label,
                Arc::clone(spill),
            )
        };
        let (stdout, stderr) = (collector("stdout"), collector("stderr"));
        let (sender, started) = mpsc::channel();
        // The thread that waits for the command is also the one that starts it: `bwrap` is
        // told to die with its parent, which Linux takes to be the thread that started it.
        thread::spawn(move || {
            let mut child = match sys::spawn(&mut command) {
                Ok(child) => child,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };
            let process = Process(Arc::new(Shared {
                pid: child.id(),
                platform,
                grace: bounds.grace,
                state: Mutex::new(State {
                    stdout,
                    stderr,
                    open_pipes: 2,
                    exited: false,
                    ending: None,
                    terminating: false,
                    gone: false,
                }),
                changed: Condvar::new(),
            }));
            if let Some(pipe) = child.stdout.take() {
                process.read(pipe, stop.clone(), |state| &mut state.stdout);
            }
            if let Some(pipe) = child.stderr.take() {
                process.read(pipe, stop, |state| &mut state.stderr);
            }
            let _ = sender.send(Ok(process.clone()));
            let ending = process.supervise(child, stopper);
            ended(&process, &ending);
            process.watch_leftovers();
        });
        started
            .recv()
            .unwrap_or_else(|_| Err(io::Error::other("the command could not be started")))
    }

    fn read<P>(&self, mut pipe: P, stop: Stop, into: fn(&mut State) -> &mut Collector)
    where
        P: Read + sys::Pipe + Send + 'static,
    {
        let shared = Arc::clone(&self.0);
        thread::spawn(move || {
            let mut piece = vec![0; 64 * 1024];
            while let Some(length) = sys::read_unless_stopped(&mut pipe, &stop, &mut piece) {
                let mut state = shared.lock();
                // After the end nothing is added, even where a read cannot be stopped.
                if state.ending.is_some() {
                    break;
                }
                into(&mut state).push(&piece[..length]);
            }
            drop(pipe);
            shared.lock().open_pipes -= 1;
            shared.changed.notify_all();
        });
    }

    /// Waits for the command and then, for no longer than the grace, for its outputs: a
    /// program it left behind may hold them open for ever.
    fn supervise(&self, mut child: Child, stopper: sys::Stopper) -> Ending {
        let shared = &self.0;
        let ending = child.wait().map(sys::ending).unwrap_or_default();
        let deadline = Instant::now() + shared.grace;
        let mut state = shared.lock();
        state.exited = true;
        while state.open_pipes > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state.stdout.seal();
        state.stderr.seal();
        state.ending = Some(ending.clone());
        state.gone = state.gone || !shared.alive(&state);
        drop(state);
        drop(stopper);
        shared.changed.notify_all();
        ending
    }

    /// Follows what the ended command left running until it is gone too. Were that noticed
    /// late, the group's number could belong to someone else by the time it is signalled.
    fn watch_leftovers(&self) {
        let mut pause = POLL;
        while !self.finished() {
            thread::sleep(pause);
            pause = (pause * 2).min(LONGEST_POLL);
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock()
    }

    /// Asks the group to end, and makes it after the grace. Returns at once.
    pub(super) fn terminate(&self) {
        let shared = &self.0;
        let mut state = shared.lock();
        if state.gone || state.terminating {
            return;
        }
        if !shared.alive(&state) {
            state.gone = true;
            return;
        }
        state.terminating = true;
        sys::end_group(shared.pid, state.exited, false);
        drop(state);
        let shared = Arc::clone(shared);
        thread::spawn(move || {
            let deadline = Instant::now() + shared.grace;
            let mut forced = false;
            loop {
                thread::sleep(POLL);
                let mut state = shared.lock();
                if state.gone || !shared.alive(&state) {
                    state.gone = true;
                    break;
                }
                if !forced && Instant::now() >= deadline {
                    sys::end_group(shared.pid, state.exited, true);
                    forced = true;
                }
            }
            shared.changed.notify_all();
        });
    }

    /// Wakes whoever waits in [`Process::wait`], to look again at why it waits.
    pub(super) fn wake(&self) {
        let _state = self.lock();
        self.0.changed.notify_all();
    }

    /// Waits for the end of the command. None when `deadline` passes or `interrupted` first.
    pub(super) fn wait(
        &self,
        deadline: Option<Instant>,
        interrupted: impl Fn() -> bool,
    ) -> Option<Ending> {
        let shared = &self.0;
        let mut state = shared.lock();
        loop {
            if state.ending.is_some() {
                return state.ending.clone();
            }
            if interrupted() {
                return None;
            }
            state = match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return None;
                    }
                    let waited = shared.changed.wait_timeout(state, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                None => {
                    let waited = shared.changed.wait(state);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
    }

    /// Whether the command ended and nothing of its group is left.
    pub(super) fn finished(&self) -> bool {
        let mut state = self.lock();
        if state.ending.is_some() && !state.gone && !self.0.alive(&state) {
            state.gone = true;
        }
        state.ending.is_some() && state.gone
    }

    /// Ends what is left of each group and waits until nothing is.
    pub(super) fn end_all(processes: &[Process]) {
        for process in processes {
            process.terminate();
        }
        for process in processes {
            while !process.finished() {
                thread::sleep(POLL);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use ubume_core::path::Flavor;

    use super::*;

    #[test]
    fn the_end_of_what_a_command_left_running_is_noticed() {
        let temp = tempfile::tempdir().unwrap();
        let spill = SpillDir::new(temp.path().display().to_string(), Flavor::Posix);
        let bounds = Bounds {
            max_output_bytes: 100,
            max_spill_bytes: 100,
            grace: Duration::from_secs(3),
        };
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 1 >/dev/null 2>&1 &"]);
        let platform = Platform::current();
        let process =
            Process::spawn(command, platform, bounds, &Arc::new(spill), |_, _| {}).unwrap();
        assert!(process.wait(None, || false).is_some());
        // `finished` would look for itself, so only what is already known is asked here.
        assert!(!process.lock().gone);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !process.lock().gone {
            assert!(Instant::now() < deadline, "the end was not noticed");
            thread::sleep(POLL);
        }
    }
}
