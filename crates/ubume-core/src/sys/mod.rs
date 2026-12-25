//! The few things that must ask the operating system, behind one interface per platform.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{is_symlink_loop, local_offset_seconds, raise_open_files_limit};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{is_symlink_loop, local_offset_seconds, raise_open_files_limit};
