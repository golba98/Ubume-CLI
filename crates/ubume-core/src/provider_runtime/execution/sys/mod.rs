//! The operating-system specifics of the provider execution trace file.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::open_private_append;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::open_private_append;
