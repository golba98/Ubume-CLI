use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

/// No descriptor beyond this is looked at; a process has to have opened this many to own one.
const HIGHEST_DESCRIPTOR: libc::c_int = 1 << 16;

/// Makes `command` start a group of its own that inherits no descriptor besides the three of
/// its standard streams.
pub(in super::super) fn isolate(command: &mut Command) {
    command.process_group(0);
    // SAFETY: `getdtablesize` takes nothing and touches no memory.
    let limit = unsafe { libc::getdtablesize() }.min(HIGHEST_DESCRIPTOR);
    // SAFETY: between fork and exec only `fcntl` is called, which is async-signal-safe. A
    // descriptor is marked, not closed: the standard library's own pipe for reporting a failed
    // start stays usable, and a number that is not open just fails.
    unsafe {
        command.pre_exec(move || {
            for descriptor in 3..limit {
                libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

/// Ends the group `child` leads, and `child`. Call it before the child is waited for: until
/// then its number is its own.
pub(in super::super) fn kill(child: &mut Child) {
    if let Ok(pid) = libc::pid_t::try_from(child.id())
        && pid > 1
    {
        // SAFETY: `kill` takes two numbers and touches no memory.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::Stdio;

    use super::*;

    #[test]
    fn a_descriptor_left_open_is_not_inherited() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let number = reader.as_raw_fd();
        // SAFETY: the descriptor is open for as long as `reader` is.
        unsafe { libc::fcntl(number, libc::F_SETFD, 0) };
        let look = || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &format!("test -e /dev/fd/{number}")]);
            command
        };
        assert!(look().status().unwrap().success(), "nothing to inherit");
        let mut command = look();
        isolate(&mut command);
        assert!(!command.status().unwrap().success());
    }

    #[test]
    fn what_the_child_started_ends_with_it() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & echo; wait"])
            .stdout(Stdio::piped());
        isolate(&mut command);
        let mut child = command.spawn().unwrap();
        let mut output = child.stdout.take().unwrap();
        output.read_exact(&mut [0]).unwrap();
        kill(&mut child);
        child.wait().unwrap();
        // The sleeping process holds the pipe: it ends only when that is gone too.
        let mut rest = Vec::new();
        output.read_to_end(&mut rest).unwrap();
    }
}
