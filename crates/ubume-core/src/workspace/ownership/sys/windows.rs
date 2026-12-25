//! Windows process probing and host name.

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};

use super::Probe;

/// Whether a process has id `pid`, decided as libuv's signal-0 check does: the process is gone
/// when it cannot be opened because no such id exists, or when it has an exit code; any other
/// failure, such as being refused access, is unknown.
pub(crate) fn probe_process(pid: u32) -> Probe {
    if pid == 0 {
        return Probe::Unknown;
    }
    // SAFETY: `OpenProcess` takes plain values and returns a handle or null.
    let handle = unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        // SAFETY: `GetLastError` reads this thread's last error and touches no memory.
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Probe::Gone
        } else {
            Probe::Unknown
        };
    }
    let mut status = 0u32;
    // SAFETY: `handle` is the open process handle from above and `status` outlives the call.
    let read = unsafe { GetExitCodeProcess(handle, &mut status) };
    // SAFETY: `handle` was opened above and is closed exactly once.
    unsafe { CloseHandle(handle) };
    if read == 0 {
        Probe::Unknown
    } else if i32::try_from(status) == Ok(STILL_ACTIVE) {
        Probe::Alive
    } else {
        Probe::Gone
    }
}

/// The host name as `os.hostname()` reports it: the DNS host name of this computer, in the case
/// it was set in. `COMPUTERNAME` would not do, since it is the upper-cased NetBIOS name and lock
/// owners are compared by exact host name with the TypeScript app's.
pub(crate) fn host_name() -> Option<String> {
    let mut size = 0u32;
    // SAFETY: a null buffer with a zero size makes the call store the size it needs in `size`
    // and write nothing else.
    unsafe { GetComputerNameExW(ComputerNameDnsHostname, std::ptr::null_mut(), &mut size) };
    let mut buffer = vec![0u16; usize::try_from(size).ok().filter(|size| *size > 0)?];
    // SAFETY: `buffer` holds `size` UTF-16 units, and both outlive the call.
    let read =
        unsafe { GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut size) };
    if read == 0 {
        return None;
    }
    // On success `size` is the length written, without the terminating zero.
    buffer.truncate(usize::try_from(size).ok()?);
    Some(String::from_utf16_lossy(&buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_name_is_read_without_a_terminating_zero() {
        let name = host_name().expect("a host name");
        assert!(!name.is_empty());
        assert!(!name.contains('\0'));
        assert_eq!(name.trim(), name);
    }

    #[test]
    fn this_process_is_alive_and_process_zero_is_unknown() {
        assert!(matches!(probe_process(std::process::id()), Probe::Alive));
        assert!(matches!(probe_process(0), Probe::Unknown));
    }
}
