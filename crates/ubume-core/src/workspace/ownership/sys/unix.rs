//! Unix process probing and host name.

use std::io;

use super::Probe;

/// `kill(pid, 0)`: whether a process has id `pid`. Permission errors mean a process is there but
/// cannot be signalled, which is not knowledge that it is the owner, so they are unknown.
pub(crate) fn probe_process(pid: u32) -> Probe {
    let Ok(target) = libc::pid_t::try_from(pid) else {
        return Probe::Unknown;
    };
    // Zero would address the caller's own process group.
    if target <= 0 {
        return Probe::Unknown;
    }
    // SAFETY: `kill` takes plain integers and touches no memory; signal 0 delivers nothing.
    if unsafe { libc::kill(target, 0) } == 0 {
        return Probe::Alive;
    }
    if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        Probe::Gone
    } else {
        Probe::Unknown
    }
}

/// `gethostname(2)`.
pub(crate) fn host_name() -> Option<String> {
    let mut buffer = [0u8; 257];
    // SAFETY: the pointer and length describe `buffer`, which outlives the call; one byte is
    // held back so the result is always terminated.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) };
    if result != 0 {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(0);
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_an_exited_one_is_gone() {
        assert_eq!(probe_process(std::process::id()), Probe::Alive);
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert_eq!(probe_process(pid), Probe::Gone);
        assert_eq!(probe_process(0), Probe::Unknown);
        assert_eq!(probe_process(u32::MAX), Probe::Unknown);
    }

    #[test]
    fn the_host_name_is_what_the_system_reports() {
        let name = host_name().unwrap();
        assert!(!name.is_empty());
        // Compared with the `hostname` command where the machine has one.
        if let Ok(reported) = std::process::Command::new("hostname").output()
            && reported.status.success()
        {
            assert_eq!(name, String::from_utf8_lossy(&reported.stdout).trim_end());
        }
    }
}
