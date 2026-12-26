//! Noticing that the system asks the worker to stop: `SIGINT` and `SIGTERM`, and on Windows
//! Ctrl-C and Ctrl-Break.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::stop_signals;
#[cfg(windows)]
pub use windows::stop_signals;
