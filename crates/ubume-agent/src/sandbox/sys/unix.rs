//! Confining this process on Unix.

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

use super::ONLY_ON_WINDOWS;

#[cfg(target_os = "linux")]
pub(crate) use landlock::restrict_files;

#[cfg(not(target_os = "linux"))]
use super::NOT_ENFORCED;

/// Only Linux can confine a running process like this.
#[cfg(not(target_os = "linux"))]
pub(crate) fn restrict_files(
    _read_only: &[OsString],
    _read_write: &[OsString],
) -> Result<bool, String> {
    Err(NOT_ENFORCED.to_string())
}

/// Whether `path` is a folder a program can be started in.
pub(crate) fn can_enter(path: &str) -> bool {
    let Ok(name) = CString::new(path) else {
        return false;
    };
    // SAFETY: `name` is a valid C string that outlives the call, which only reads it.
    let allowed = unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0;
    allowed && std::path::Path::new(path).is_dir()
}

/// Turns this process into `program`, found on `PATH`, with the same standard streams,
/// environment and folder. Returns only when that fails.
pub(crate) fn replace_process(program: &OsStr, arguments: &[OsString]) -> io::Error {
    Command::new(program).args(arguments).exec()
}

/// Permissions for a made-up identity exist only on Windows.
pub(crate) fn allow_writes(_folder: &str, _sid: &str) -> Result<(), String> {
    Err(ONLY_ON_WINDOWS.to_string())
}

/// Permissions for a made-up identity exist only on Windows.
pub(crate) fn revoke_writes(_folder: &str, _sid: &str) -> Result<(), String> {
    Err(ONLY_ON_WINDOWS.to_string())
}

/// Never runs the command: it would not be restricted.
pub(crate) fn run_restricted(
    _program: &str,
    _command_line: &str,
    _writable: &[String],
    _temp: Option<&str>,
) -> Result<i32, String> {
    Err(ONLY_ON_WINDOWS.to_string())
}

/// The Landlock calls, which the C library has no functions for. Layouts and values are those of
/// the kernel's `linux/landlock.h`.
#[cfg(target_os = "linux")]
mod landlock {
    use std::fs::{File, OpenOptions};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    use super::super::NOT_ENFORCED;
    use super::{OsString, io};
    use crate::sandbox::shell::landlock::system_text;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;

    const EXECUTE: u64 = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    /// Every access of the first version: the four above, removing and making of all kinds.
    const FIRST_VERSION: u64 = (1 << 13) - 1;
    /// Moving and linking between folders, since version 2.
    const REFER: u64 = 1 << 13;
    /// Since version 3.
    const TRUNCATE: u64 = 1 << 14;
    /// Since version 5.
    const IOCTL_DEV: u64 = 1 << 15;

    /// The newest version this program knows.
    const NEWEST: i64 = 5;

    /// The accesses a kernel of version `abi` can govern.
    pub(super) const fn governed(abi: i64) -> u64 {
        let mut mask = FIRST_VERSION;
        if abi >= 2 {
            mask |= REFER;
        }
        if abi >= 3 {
            mask |= TRUNCATE;
        }
        if abi >= 5 {
            mask |= IOCTL_DEV;
        }
        mask
    }

    /// Lets this process, and everything it starts, only read and run what is below `read_only`
    /// and do everything below `read_write`. It cannot be undone. Returns whether the kernel
    /// knows all of the rules; an older one does not govern the newer accesses. Any failure is
    /// an error, and the caller must not go on as if the process were confined.
    pub(crate) fn restrict_files(
        read_only: &[OsString],
        read_write: &[OsString],
    ) -> Result<bool, String> {
        // SAFETY: with this flag the call takes no attributes: a null pointer and size 0.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        // The C library's own type for this differs between processors.
        #[allow(clippy::useless_conversion)]
        let abi = i64::from(abi);
        if abi < 0 {
            return Err(NOT_ENFORCED.to_string());
        }
        let handled = governed(abi.min(NEWEST));
        let ruleset = create_ruleset(handled).map_err(ruleset_error)?;
        for path in read_only {
            add_rule(&ruleset, path, (EXECUTE | READ_FILE | READ_DIR) & handled)?;
        }
        for path in read_write {
            add_rule(&ruleset, path, handled)?;
        }
        // SAFETY: this call only sets a flag of this thread and takes no pointers.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1u64, 0u64, 0u64, 0u64) } != 0 {
            return Err(ruleset_error(io::Error::last_os_error()));
        }
        // SAFETY: `ruleset` is an open ruleset, and the call takes no pointers.
        let restricted =
            unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) };
        if restricted != 0 {
            return Err(ruleset_error(io::Error::last_os_error()));
        }
        Ok(abi >= NEWEST)
    }

    fn ruleset_error(error: io::Error) -> String {
        format!("landlock ruleset error: {}", system_text(&error))
    }

    fn create_ruleset(handled: u64) -> io::Result<OwnedFd> {
        let attributes = RulesetAttr {
            handled_access_fs: handled,
        };
        // SAFETY: the pointer and the size describe `attributes`, which the call only reads.
        let descriptor = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attributes,
                size_of::<RulesetAttr>(),
                0u32,
            )
        };
        let descriptor = i32::try_from(descriptor).unwrap_or(-1);
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call returned a new descriptor that nothing else owns. The kernel opens it
        // close-on-exec.
        Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
    }

    /// Allows `access` below `path`. A path that cannot be opened is an error: running with
    /// fewer permissions than asked would be safe, but not what the caller was told.
    fn add_rule(ruleset: &OwnedFd, path: &OsString, access: u64) -> Result<(), String> {
        let opened: io::Result<File> = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path);
        let file = opened.map_err(|error| {
            format!(
                "cannot open rule path: {}: {}",
                String::from_utf8_lossy(path.as_bytes()),
                system_text(&error)
            )
        })?;
        // The kernel refuses the accesses that only make sense for a folder on anything else.
        let is_folder = file.metadata().map_or(true, |metadata| metadata.is_dir());
        let allowed_access = if is_folder {
            access
        } else {
            access & (EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV)
        };
        let attributes = PathBeneathAttr {
            allowed_access,
            parent_fd: file.as_raw_fd(),
        };
        // SAFETY: `ruleset` is an open ruleset, `attributes` has the layout the kernel expects
        // and is only read, and the descriptor in it stays open until after the call.
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                RULE_PATH_BENEATH,
                &raw const attributes,
                0u32,
            )
        };
        if added != 0 {
            return Err(ruleset_error(io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_that_can_be_entered_counts() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_string_lossy().into_owned();
        assert!(can_enter(&path));
        let file = folder.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(!can_enter(&file.to_string_lossy()));
        assert!(!can_enter(&format!("{path}/missing")));
        assert!(!can_enter("a\0b"));
    }

    #[test]
    fn a_program_that_does_not_exist_leaves_this_process_running() {
        let error = replace_process(OsStr::new("ubume-no-such-program"), &[]);
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn newer_kernels_govern_more() {
        assert_eq!(landlock::governed(1), 0x1fff);
        assert_eq!(landlock::governed(2), 0x3fff);
        assert_eq!(landlock::governed(3), 0x7fff);
        assert_eq!(landlock::governed(4), 0x7fff);
        assert_eq!(landlock::governed(5), 0xffff);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_system_without_landlock_never_claims_to_be_confined() {
        assert_eq!(restrict_files(&[], &[]), Err(NOT_ENFORCED.to_string()));
    }
}
