//! Windows system calls for diagnostics.

use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use super::CpuUsage;

/// Creates `path` and its missing parents. Windows has no permission bits to set, as Node's
/// `mkdirSync` mode is ignored there too.
pub(crate) fn create_dir_all_private(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Opens `path` for appending, creating it. Windows has no permission bits to set.
pub(crate) fn open_private_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
}

fn ticks(time: &FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// `GetProcessTimes`: user and kernel CPU time of the process, from 100-nanosecond ticks.
pub(crate) fn cpu_usage() -> Option<CpuUsage> {
    let empty = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (empty, empty, empty, empty);
    // SAFETY: the pseudo-handle of the current process needs no closing, and each pointer is
    // a `FILETIME` this function owns.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| CpuUsage {
        user_us: ticks(&user) / 10,
        system_us: ticks(&kernel) / 10,
    })
}

/// `PROCESS_MEMORY_COUNTERS`.
#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(
        process: HANDLE,
        counters: *mut ProcessMemoryCounters,
        size: u32,
    ) -> i32;
}

/// The working set of the process in bytes, which is what Windows calls resident memory.
pub(crate) fn resident_memory() -> Option<u64> {
    let size = u32::try_from(std::mem::size_of::<ProcessMemoryCounters>()).ok()?;
    let mut counters = ProcessMemoryCounters {
        cb: size,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    // SAFETY: the pointer is a counters struct this function owns and `size` is its size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.working_set_size as u64)
}

/// Windows has no `SIGUSR2`, so the memory report cannot be asked for.
pub(crate) fn on_memory_signal(_handler: Box<dyn Fn() + Send>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_reports_cpu_time_and_resident_memory() {
        assert!(cpu_usage().is_some());
        assert!(resident_memory().is_some_and(|rss| rss > 0));
        assert!(!on_memory_signal(Box::new(|| {})));
    }
}
