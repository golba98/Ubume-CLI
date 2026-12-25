//! Being asked by the system to end.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::on_end_signal;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::on_end_signal;
