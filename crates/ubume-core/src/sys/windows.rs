//! Windows system calls.

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};

/// 100-nanosecond intervals between 1601-01-01 and 1970-01-01.
const EPOCH_DIFFERENCE: i64 = 116_444_736_000_000_000;

fn file_time(value: i64) -> FILETIME {
    FILETIME {
        dwLowDateTime: value as u32,
        dwHighDateTime: (value >> 32) as u32,
    }
}

fn ticks(time: &FILETIME) -> i64 {
    (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime)
}

/// Seconds east of UTC of the system time zone at `epoch_seconds`. Zero when the system
/// cannot say.
pub fn local_offset_seconds(epoch_seconds: i64) -> i32 {
    let Some(utc_ticks) = epoch_seconds
        .checked_mul(10_000_000)
        .and_then(|value| value.checked_add(EPOCH_DIFFERENCE))
    else {
        return 0;
    };
    if utc_ticks < 0 {
        return 0;
    }
    let utc_file = file_time(utc_ticks);
    let empty = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut utc = empty;
    let mut local = empty;
    let mut local_file = file_time(0);
    // SAFETY: every pointer is to a live, properly sized local; a null time zone means the
    // system's current one.
    let converted = unsafe {
        FileTimeToSystemTime(&utc_file, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut local_file) != 0
    };
    if !converted {
        return 0;
    }
    i32::try_from((ticks(&local_file) - utc_ticks) / 10_000_000).unwrap_or(0)
}

/// Whether `error` is the system refusing to follow a chain of links: Windows reports
/// `ERROR_CANT_RESOLVE_FILENAME`.
pub fn is_symlink_loop(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(1921)
}

/// Windows has no such limit to raise.
pub fn raise_open_files_limit() {}
