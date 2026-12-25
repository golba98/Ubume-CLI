//! What starting the engine's process asks the operating system: a process group of its own,
//! nothing open but its three pipes, and ending all of it.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{isolate, kill};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{isolate, kill};
