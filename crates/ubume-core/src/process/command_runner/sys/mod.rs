//! The operating-system specifics of starting and observing child processes.

use std::io::Read;
use std::thread;

/// Reads two pipes until both close, on a thread for each. What was written to both at once may
/// arrive in either order.
fn read_on_threads(
    pipes: [impl Read + Send; 2],
    deliver: &(dyn Fn(usize, Vec<u8>) -> bool + Sync),
) {
    thread::scope(|scope| {
        for (index, mut pipe) in pipes.into_iter().enumerate() {
            scope.spawn(move || {
                let mut buffer = vec![0u8; 65536];
                loop {
                    match pipe.read(&mut buffer) {
                        Ok(read) if read > 0 => {
                            if !deliver(index, buffer[..read].to_vec()) {
                                return;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Ok(_) | Err(_) => return,
                    }
                }
            });
        }
    });
}

/// What [`send_signal`] delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signal {
    /// Interrupts the process, as Ctrl+C does (`SIGINT`).
    Interrupt,
    /// Asks the process to end (`SIGTERM`).
    Term,
    /// Ends the process (`SIGKILL`).
    Kill,
    /// Delivers nothing: only checks that something is there.
    Probe,
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{
    can_execute, check_write_access, create_private_dir, exit_signal, read_outputs, send_signal,
    start_new_process_group,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    can_execute, check_write_access, create_private_dir, exit_signal, read_outputs, send_signal,
    start_new_process_group,
};
