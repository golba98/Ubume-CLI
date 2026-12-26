//! What diagnostics must ask the operating system: the process's CPU time and resident memory,
//! a way to hear the memory-report signal, and private creation of log files and folders.

/// CPU time the process has used since it started, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuUsage {
    pub(crate) user_us: u64,
    pub(crate) system_us: u64,
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{
    cpu_usage, create_dir_all_private, on_memory_signal, open_private_append, resident_memory,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    cpu_usage, create_dir_all_private, on_memory_signal, open_private_append, resident_memory,
};
