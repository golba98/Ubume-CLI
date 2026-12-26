//! Unix system calls.

use std::mem::MaybeUninit;

/// Seconds east of UTC of the system time zone at `epoch_seconds`, honoring `TZ`. Zero when
/// the system cannot say.
pub fn local_offset_seconds(epoch_seconds: i64) -> i32 {
    // `libc::time_t`, whose name is deprecated for musl while its size changes.
    let time = epoch_seconds as _;
    let mut broken_down = MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `localtime_r` writes a complete `tm` into the buffer it is given and keeps no
    // pointer to it; `time` outlives the call.
    let filled = unsafe { !libc::localtime_r(&time, broken_down.as_mut_ptr()).is_null() };
    if !filled {
        return 0;
    }
    // SAFETY: `localtime_r` returned non-null, so the buffer is initialized.
    let broken_down = unsafe { broken_down.assume_init() };
    i32::try_from(broken_down.tm_gmtoff).unwrap_or(0)
}

/// Whether `error` is the system refusing to follow a chain of symbolic links (`ELOOP`).
pub fn is_symlink_loop(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

/// Raises the limit on open files as far as the system lets this process, as Node does when it
/// starts. What this process starts inherits it. macOS allows only 256 otherwise.
pub fn raise_open_files_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes one `rlimit` into the buffer it is given.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0
        || limit.rlim_cur == limit.rlim_max
    {
        return;
    }
    // Without an upper bound the highest accepted number is searched for.
    let (mut low, mut high) = if limit.rlim_max == libc::RLIM_INFINITY {
        (limit.rlim_cur, 1 << 20)
    } else {
        (limit.rlim_max, limit.rlim_max)
    };
    loop {
        limit.rlim_cur = low + high.saturating_sub(low) / 2;
        // SAFETY: `setrlimit` only reads the `rlimit` it is given.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } == 0 {
            low = limit.rlim_cur;
        } else {
            high = limit.rlim_cur;
        }
        if low + 1 >= high {
            return;
        }
    }
}
