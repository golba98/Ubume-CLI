//! The operating-system calls lease ownership needs: whether a process id is in use, and the
//! host name.

/// What probing a process id found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    /// A process has this id.
    Alive,
    /// No process has this id.
    Gone,
    /// The answer is not known, for instance because the process belongs to another user.
    Unknown,
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{host_name, probe_process};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{host_name, probe_process};
