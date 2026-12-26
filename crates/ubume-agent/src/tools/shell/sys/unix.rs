use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, PoisonError};

use super::super::process::Ending;

/// Starts `command` in a session of its own, so that it leads a process group and has no
/// terminal to ask anything on.
pub(in super::super) fn spawn(command: &mut Command) -> io::Result<Child> {
    // One command at a time: not every system can make a pipe that another command started at
    // the same moment does not inherit.
    static SPAWNING: Mutex<()> = Mutex::new(());
    // SAFETY: between fork and exec only `setsid` is called, which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _one = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// Sends `signal` to `target` as `kill` reads it, and gives the error number.
fn kill(target: libc::pid_t, signal: libc::c_int) -> Result<(), Option<i32>> {
    // SAFETY: `kill` takes two numbers and touches no memory.
    if unsafe { libc::kill(target, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().raw_os_error())
    }
}

/// Signals the group that `pid` leads: SIGKILL when `force`, else SIGTERM. `exited` says that
/// the leader has been waited for, after which its own number is not used.
pub(in super::super) fn end_group(pid: u32, exited: bool, force: bool) {
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // Zero and one would mean far more than one group.
    if pid > 1 && kill(-pid, signal).is_err() && !exited {
        let _ = kill(pid, signal);
    }
}

/// Whether anything of the group that `pid` leads is left. `zombies` asks to look past
/// processes that only wait to be collected, which Linux keeps in their group.
pub(in super::super) fn group_alive(pid: u32, exited: bool, zombies: bool) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    match kill(-pid, 0) {
        Ok(()) => !zombies || has_live_members(pid) != Some(false),
        Err(Some(libc::ESRCH)) => false,
        Err(Some(libc::EPERM)) => true,
        Err(_) => !exited,
    }
}

/// Whether a process of the group still runs, as `/proc` tells it. None when it cannot.
fn has_live_members(group: libc::pid_t) -> Option<bool> {
    let mut found = false;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // The name, in brackets, may hold anything; the fields follow its last bracket.
        let Some((_, fields)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = fields.split_ascii_whitespace();
        let (Some(state), Some(its_group)) = (fields.next(), fields.nth(1)) else {
            continue;
        };
        if its_group.parse() != Ok(group) {
            continue;
        }
        found = true;
        if !matches!(state, "Z" | "X" | "x") {
            return Some(true);
        }
    }
    found.then_some(false)
}

/// The exit code, or the name Node has for the signal.
pub(in super::super) fn ending(status: ExitStatus) -> Ending {
    Ending {
        exit_code: status.code().map(i64::from),
        signal: status.signal().map(signal_name),
    }
}

fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGCONT => "SIGCONT",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGURG => "SIGURG",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGVTALRM => "SIGVTALRM",
        libc::SIGPROF => "SIGPROF",
        libc::SIGWINCH => "SIGWINCH",
        libc::SIGIO => "SIGIO",
        libc::SIGSYS => "SIGSYS",
        #[cfg(target_os = "macos")]
        libc::SIGINFO => "SIGINFO",
        #[cfg(target_os = "linux")]
        libc::SIGSTKFLT => "SIGSTKFLT",
        #[cfg(target_os = "linux")]
        libc::SIGPWR => "SIGPWR",
        // Node has no name for the rest.
        _ => "",
    }
}

/// The pipes of a started command.
pub(in super::super) trait Pipe: AsFd {}
impl<P: AsFd> Pipe for P {}

/// Tells the readers to give up: they see the other end of this pipe close.
pub(in super::super) type Stop = Arc<PipeReader>;
pub(in super::super) type Stopper = PipeWriter;

pub(in super::super) fn stop_pair() -> io::Result<(Stop, Stopper)> {
    let (stop, stopper) = io::pipe()?;
    Ok((Arc::new(stop), stopper))
}

/// The next piece of `pipe`. None at its end, on a failure, or once stopped.
pub(in super::super) fn read_unless_stopped<P: Read + Pipe>(
    pipe: &mut P,
    stop: &Stop,
    piece: &mut [u8],
) -> Option<usize> {
    let watch = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut watched = [watch(stop.as_raw_fd()), watch(pipe.as_fd().as_raw_fd())];
    loop {
        // SAFETY: the two entries outlive the call, their count is given, and both files are
        // open for as long as the borrows of them are.
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if watched[0].revents != 0 {
            return None;
        }
        match pipe.read(piece) {
            Ok(0) => return None,
            Ok(length) => return Some(length),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// A new folder only this user can open.
pub(in super::super) fn create_private_dir(path: &str) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

/// A new file only this user can read. Fails when something is already there.
pub(in super::super) fn create_private_file(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_command_leads_a_group_that_can_be_ended() {
        let mut command = Command::new("sleep");
        command.arg("30").stdout(Stdio::null());
        let mut child = spawn(&mut command).unwrap();
        let pid = child.id();
        assert!(group_alive(pid, false, false));
        end_group(pid, false, false);
        let ending = ending(child.wait().unwrap());
        assert_eq!((ending.exit_code, ending.signal), (None, Some("SIGTERM")));
        // For an instant macOS answers EPERM for a group that has just become empty.
        let ended = Instant::now();
        while group_alive(pid, true, false) {
            assert!(
                ended.elapsed() < Duration::from_secs(1),
                "the group is left"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_read_is_given_up_when_stopped() {
        let (mut pipe, mut writer) = io::pipe().unwrap();
        let (stop, stopper) = stop_pair().unwrap();
        let mut piece = [0; 8];
        io::Write::write_all(&mut writer, b"ab").unwrap();
        assert_eq!(read_unless_stopped(&mut pipe, &stop, &mut piece), Some(2));
        // The pipe stays open: only the stop can end the next read.
        drop(stopper);
        assert_eq!(read_unless_stopped(&mut pipe, &stop, &mut piece), None);
    }
}
