//! Unix: descriptors 3 and 4, a session of its own, and nothing else inherited.

use std::fs::DirBuilder;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ubume_core::process::start;

use super::{Spawn, Spawned};

/// How often [`Process::wait`] looks again.
const WAIT_STEP: Duration = Duration::from_millis(5);

/// The most descriptors looked at when closing what the child must not have.
const MOST_DESCRIPTORS: RawFd = 65_536;

pub(in crate::browser::engine) fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

pub(in crate::browser::engine) fn spawn(what: &Spawn<'_>) -> io::Result<Spawned> {
    // The originals stay open until the child is started: they hold the low numbers, so that
    // nothing the standard library opens for the start can land on 3 or 4.
    let (child_reads, parent_writes) = start::pipe()?;
    let (parent_reads, child_writes) = start::pipe()?;
    let source_in = duplicate_above_ten(child_reads.as_raw_fd())?;
    let source_out = duplicate_above_ten(child_writes.as_raw_fd())?;
    let (input, output) = (source_in.as_raw_fd(), source_out.as_raw_fd());
    let limit = descriptor_limit();

    let mut command = Command::new(what.program);
    command
        .args(what.args)
        .env_clear()
        .envs(what.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs between fork and exec and calls only `setsid`, `dup2` and
    // `fcntl`, which are async-signal-safe; it allocates nothing on the success path.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            // `dup2` clears close-on-exec on the copy.
            if libc::dup2(input, 3) == -1 || libc::dup2(output, 4) == -1 {
                return Err(io::Error::last_os_error());
            }
            // Marked rather than closed: the standard library reports a failed start through
            // a descriptor of its own. A number that is not open fails harmlessly.
            for descriptor in 5..limit {
                libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    let mut child = start::spawn(&mut command)?;
    let errors = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("no standard error pipe"))?;
    Ok(Spawned {
        process: Process {
            child,
            ended: false,
        },
        to_child: Box::new(parent_writes),
        from_child: Box::new(parent_reads),
        errors: Box::new(errors),
    })
}

fn duplicate_above_ten(descriptor: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: duplicating a valid descriptor touches no memory.
    let copy = unsafe { libc::fcntl(descriptor, libc::F_DUPFD_CLOEXEC, 10) };
    if copy == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel has just returned this descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

fn descriptor_limit() -> RawFd {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid value for the call to fill.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return MOST_DESCRIPTORS;
    }
    RawFd::try_from(limit.rlim_cur)
        .unwrap_or(MOST_DESCRIPTORS)
        .min(MOST_DESCRIPTORS)
}

pub(in crate::browser::engine) struct Process {
    child: Child,
    ended: bool,
}

impl Process {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Whether the process ends within `time`. It is not reaped, so its number and group stay
    /// its own until [`Process::end`].
    pub fn wait(&mut self, time: Duration) -> bool {
        let until = Instant::now() + time;
        loop {
            if self.ended || exited(self.child.id()) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(WAIT_STEP);
        }
    }

    /// Kills the whole group and waits for the process.
    pub fn end(&mut self) {
        if self.ended {
            return;
        }
        if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
            // SAFETY: the call takes two numbers. The group is the child's own: it called
            // `setsid`, and it is not yet reaped, so the number cannot belong to another.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.ended = true;
    }
}

/// Whether the child has exited, without reaping it.
fn exited(id: u32) -> bool {
    // SAFETY: an all-zero `siginfo_t` is a valid value for the call to fill.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is valid for writing; `WNOWAIT` leaves the child to be waited for.
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            id as libc::id_t,
            &raw mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    // SAFETY: `waitid` filled `info`, or left it zeroed when the child still runs.
    result != 0 || unsafe { info.si_pid() } != 0
}
