//! The operating-system side of the terminal: raw mode, size, signals and raw input bytes.
//! Platform code lives only in this module's children; everything above it is portable.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    InputReader, RawMode, Stdout, is_tty, read_input, restore_terminal, terminal_size,
    watch_signals,
};

#[cfg(any(windows, test))]
mod console_keys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    InputReader, RawMode, Stdout, is_tty, read_input, restore_terminal, terminal_size,
    watch_signals,
};

/// The terminal's size in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

/// A process-level event the app reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// The terminal was resized.
    Resize,
    /// SIGINT from outside the terminal (in raw mode Ctrl+C arrives as input instead).
    Interrupt,
    Terminate,
    Hangup,
    /// The process was resumed after being stopped; terminal modes must be set again.
    Continue,
}

/// Which standard stream to ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdin,
    Stdout,
    Stderr,
}
