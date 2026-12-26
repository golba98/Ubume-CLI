//! Unix process specifics.

use std::ffi::CString;
use std::fs::{DirBuilder, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{ChildStderr, ChildStdout, Command, ExitStatus};

use super::Signal;

/// Starts the child as the leader of a new session, as the reference's `detached: true`
/// does: it gets a process group of its own, so the whole tree it starts can be signalled
/// together, and it has no controlling terminal, so it cannot read the keyboard from under
/// the interface or be stopped by terminal job control.
pub(crate) fn start_new_process_group(command: &mut Command) {
    // SAFETY: the closure runs in the child between fork and exec and calls only `setsid`
    // and reads `errno`, both async-signal-safe; it allocates nothing on the success path.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Reads a child's standard output (0) and standard error (1) until both close, on this thread
/// and in the order they became readable, as the reference's event loop does. A thread for each
/// would hand over text written to both at once in whichever order the threads were woken.
/// Stops early when `deliver` returns false.
pub(crate) fn read_outputs(
    stdout: ChildStdout,
    stderr: ChildStderr,
    deliver: &(dyn Fn(usize, Vec<u8>) -> bool + Sync),
) {
    let pipes = [OwnedFd::from(stdout), OwnedFd::from(stderr)].map(File::from);
    let Ok(readiness) = Readiness::new(pipes.each_ref().map(AsRawFd::as_raw_fd)) else {
        return super::read_on_threads(pipes, deliver);
    };
    let mut pipes = pipes.map(Some);
    let mut buffer = vec![0u8; 65536];
    while pipes.iter().any(Option::is_some) {
        let Ok(ready) = readiness.wait() else {
            // Waiting on two valid descriptors only fails when the system is out of memory.
            return;
        };
        for index in ready {
            let Some(pipe) = pipes[index].as_mut() else {
                continue;
            };
            match pipe.read(&mut buffer) {
                Ok(read) if read > 0 => {
                    if !deliver(index, buffer[..read].to_vec()) {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Ok(_) | Err(_) => {
                    readiness.forget(pipe.as_raw_fd());
                    pipes[index] = None;
                }
            }
        }
    }
}

/// The kernel's queue of the pipes that can be read, oldest first: `epoll` on Linux and
/// `kqueue` elsewhere.
struct Readiness(OwnedFd);

#[cfg(target_os = "linux")]
impl Readiness {
    /// Watches two descriptors, which [`Readiness::wait`] names by their position.
    fn new(descriptors: [RawFd; 2]) -> io::Result<Readiness> {
        // SAFETY: the call takes a plain flag and touches no memory.
        let queue = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if queue == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel has just returned this descriptor and nothing else owns it.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        for (index, descriptor) in descriptors.into_iter().enumerate() {
            let mut event = libc::epoll_event {
                events: libc::EPOLLIN as u32,
                u64: index as u64,
            };
            // SAFETY: `event` is a valid value that outlives the call, which only reads it.
            let added = unsafe {
                libc::epoll_ctl(
                    queue.as_raw_fd(),
                    libc::EPOLL_CTL_ADD,
                    descriptor,
                    &raw mut event,
                )
            };
            if added == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Readiness(queue))
    }

    /// Waits until something can be read and returns the positions, oldest first.
    fn wait(&self) -> io::Result<Vec<usize>> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 2];
        loop {
            // SAFETY: `events` has room for the two entries the call may write.
            let count = unsafe { libc::epoll_wait(self.0.as_raw_fd(), events.as_mut_ptr(), 2, -1) };
            if let Ok(count) = usize::try_from(count) {
                return Ok(events[..count]
                    .iter()
                    .map(|event| event.u64 as usize)
                    .collect());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// Stops watching a descriptor, before it is closed.
    fn forget(&self, descriptor: RawFd) {
        // SAFETY: deleting takes no event, for which a null pointer is allowed.
        unsafe {
            libc::epoll_ctl(
                self.0.as_raw_fd(),
                libc::EPOLL_CTL_DEL,
                descriptor,
                std::ptr::null_mut(),
            );
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Readiness {
    /// Watches two descriptors, which [`Readiness::wait`] names by their position.
    fn new(descriptors: [RawFd; 2]) -> io::Result<Readiness> {
        // SAFETY: the call takes nothing and touches no memory.
        let queue = unsafe { libc::kqueue() };
        if queue == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel has just returned this descriptor and nothing else owns it.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        let mut changes = [no_event(), no_event()];
        for (index, (change, descriptor)) in changes.iter_mut().zip(descriptors).enumerate() {
            change.ident = descriptor as libc::uintptr_t;
            change.filter = libc::EVFILT_READ;
            change.flags = libc::EV_ADD;
            change.udata = index as *mut libc::c_void;
        }
        // SAFETY: `changes` holds the two entries the call reads; it writes no events.
        let added = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                changes.as_ptr(),
                2,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if added == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Readiness(queue))
    }

    /// Waits until something can be read and returns the positions, oldest first.
    fn wait(&self) -> io::Result<Vec<usize>> {
        let mut events = [no_event(), no_event()];
        loop {
            // SAFETY: the call reads no changes, and `events` has room for the two entries it
            // may write. A null time limit waits for as long as it takes.
            let count = unsafe {
                libc::kevent(
                    self.0.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    2,
                    std::ptr::null(),
                )
            };
            if let Ok(count) = usize::try_from(count) {
                return Ok(events[..count]
                    .iter()
                    .map(|event| event.udata as usize)
                    .collect());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// Stops watching a descriptor. Closing it is enough here.
    fn forget(&self, _descriptor: RawFd) {}
}

/// An empty event, whose fields differ between the systems that have `kqueue`.
#[cfg(not(target_os = "linux"))]
fn no_event() -> libc::kevent {
    // SAFETY: the structure holds integers and a pointer, for all of which zero is valid.
    unsafe { std::mem::zeroed() }
}

/// `kill(2)`: sends `signal` to process `pid`, or to every process of group `pid` when
/// `group` is set. An error of kind `NotFound` means nothing was there to signal.
pub(crate) fn send_signal(pid: u32, group: bool, signal: Signal) -> io::Result<()> {
    let number = match signal {
        Signal::Interrupt => libc::SIGINT,
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
        Signal::Probe => 0,
    };
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    // Zero and one would address the caller's own group and every process.
    if pid <= 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let target = if group { -pid } else { pid };
    // SAFETY: `kill` takes plain integers and touches no memory.
    if unsafe { libc::kill(target, number) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Err(error)
}

/// `access(path, W_OK)`: whether the current user may write `path`.
pub(crate) fn check_write_access(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    if unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The name of the signal that ended the process, such as `SIGTERM`.
pub(crate) fn exit_signal(status: &ExitStatus) -> Option<String> {
    let number = status.signal()?;
    Some(signal_name(number).map_or_else(|| format!("SIG{number}"), str::to_string))
}

fn signal_name(number: i32) -> Option<&'static str> {
    let names: &[(i32, &str)] = &[
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGUSR1, "SIGUSR1"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGUSR2, "SIGUSR2"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGALRM, "SIGALRM"),
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGCHLD, "SIGCHLD"),
        (libc::SIGCONT, "SIGCONT"),
        (libc::SIGSTOP, "SIGSTOP"),
        (libc::SIGTSTP, "SIGTSTP"),
        (libc::SIGTTIN, "SIGTTIN"),
        (libc::SIGTTOU, "SIGTTOU"),
        (libc::SIGURG, "SIGURG"),
        (libc::SIGXCPU, "SIGXCPU"),
        (libc::SIGXFSZ, "SIGXFSZ"),
        (libc::SIGVTALRM, "SIGVTALRM"),
        (libc::SIGPROF, "SIGPROF"),
        (libc::SIGWINCH, "SIGWINCH"),
        (libc::SIGIO, "SIGIO"),
        (libc::SIGSYS, "SIGSYS"),
    ];
    names
        .iter()
        .find(|(value, _)| *value == number)
        .map(|(_, name)| *name)
}

/// `access(path, X_OK)`: whether this process may execute `path`. The owner, group or other
/// bit that applies to this user decides, and any execute bit does for the superuser. A
/// missing path, or one holding a NUL byte, is not executable.
pub(crate) fn can_execute(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call, and `access` only
    // reads it.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

/// Creates one directory readable by the user only; fails when it exists.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn pipes_are_read_in_the_order_they_were_written() {
        use std::io::Write;

        for first in [0, 1] {
            let (readers, mut writers): (Vec<_>, Vec<_>) =
                (0..2).map(|_| io::pipe().unwrap()).unzip();
            let readiness =
                Readiness::new([readers[0].as_raw_fd(), readers[1].as_raw_fd()]).unwrap();
            writers[first].write_all(b"first").unwrap();
            writers[1 - first].write_all(b"second").unwrap();
            assert_eq!(readiness.wait().unwrap(), [first, 1 - first]);
        }
    }

    #[test]
    fn text_written_to_both_outputs_at_once_arrives_in_order() {
        use std::process::Stdio;
        use std::sync::Mutex;

        for round in 0..60 {
            // The pipes have no order for what was written before they were watched.
            let (script, wanted) = if round % 2 == 0 {
                ("sleep 0.05; printf out; printf err >&2", [0, 1])
            } else {
                ("sleep 0.05; printf err >&2; printf out", [1, 0])
            };
            let mut child = Command::new("/bin/sh")
                .args(["-c", script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let read = Mutex::new(Vec::new());
            read_outputs(
                child.stdout.take().unwrap(),
                child.stderr.take().unwrap(),
                &|index, _| {
                    read.lock().unwrap().push(index);
                    true
                },
            );
            child.wait().unwrap();
            assert_eq!(read.into_inner().unwrap(), wanted, "round {round}");
        }
    }

    #[test]
    fn a_detached_child_leads_its_own_session_and_its_group_can_be_signalled() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        start_new_process_group(&mut command);
        let mut child = command.spawn().expect("the shell starts");
        let pid = child.id();
        let raw = libc::pid_t::try_from(pid).unwrap();
        // SAFETY: `getsid` and `getpgid` take plain integers and touch no memory.
        let (session, group) = unsafe { (libc::getsid(raw), libc::getpgid(raw)) };
        assert_eq!(
            (session, group),
            (raw, raw),
            "the child leads a session and a group"
        );
        // SAFETY: as above.
        assert_ne!(
            session,
            unsafe { libc::getsid(0) },
            "which is not the caller's session"
        );

        assert!(send_signal(pid, true, Signal::Probe).is_ok());
        send_signal(pid, true, Signal::Term).expect("the group takes the signal");
        let status = child.wait().expect("the shell is reaped");
        assert_eq!(exit_signal(&status).as_deref(), Some("SIGTERM"));
        // The background `sleep` was in the same group, so nothing is left of it.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match send_signal(pid, true, Signal::Probe) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                _ if Instant::now() > deadline => panic!("the group outlived its signal"),
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(
            send_signal(0, true, Signal::Kill).is_err(),
            "the caller's own group is refused"
        );
        assert!(send_signal(1, false, Signal::Kill).is_err());
    }

    #[test]
    fn write_access_follows_the_file_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(check_write_access(&file).is_ok());
        let missing = check_write_access(&dir.path().join("missing")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        // SAFETY: `geteuid` takes nothing and touches no memory.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
            let denied = check_write_access(&file).unwrap_err();
            assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn only_the_execute_bits_that_apply_to_this_user_count() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, mode: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        // SAFETY: `geteuid` takes nothing and touches no memory.
        let superuser = unsafe { libc::geteuid() == 0 };
        assert!(can_execute(&file("owner", 0o700)));
        assert!(!can_execute(&file("none", 0o644)));
        // Only the group may run this one, and the owner is not the group: the superuser
        // may execute a file when any execute bit is set.
        assert_eq!(can_execute(&file("group", 0o610)), superuser);
        assert!(can_execute(dir.path()));
        assert!(!can_execute(&dir.path().join("missing")));
        assert!(!can_execute(Path::new("bad\0path")));
    }
}
