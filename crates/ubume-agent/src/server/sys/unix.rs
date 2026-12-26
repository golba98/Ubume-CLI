//! SIGTERM and SIGINT, handed to a thread.

use std::io::{self, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};

use libc::{c_int, c_void};

/// Where the signal handler writes.
static PIPE: AtomicI32 = AtomicI32::new(-1);

/// Writes the number of the signal into the pipe and does nothing else. `errno` changes only
/// when the write fails, which takes thousands of signals that nobody has read.
extern "C" fn on_signal(signal: c_int) {
    let byte = signal as u8;
    // SAFETY: `write` may be called in a signal handler. The descriptor is never closed, and the
    // buffer is one byte on this stack.
    unsafe {
        libc::write(
            PIPE.load(Ordering::Relaxed),
            (&raw const byte).cast::<c_void>(),
            1,
        )
    };
}

/// Calls `handler` on a thread of its own for each SIGTERM and SIGINT, with the code the process
/// is to end with. To be called once. Programs started later get the usual handling back.
pub fn on_end_signal(mut handler: impl FnMut(u8) + Send + 'static) -> io::Result<()> {
    let (mut reader, writer) = UnixStream::pair()?;
    writer.set_nonblocking(true)?;
    std::thread::Builder::new()
        .name("end-signal".into())
        .spawn(move || {
            let mut signal = [0u8];
            while reader.read_exact(&mut signal).is_ok() {
                let interrupted = c_int::from(signal[0]) == libc::SIGINT;
                handler(if interrupted { 130 } else { 0 });
            }
        })?;
    PIPE.store(writer.into_raw_fd(), Ordering::SeqCst);
    // SAFETY: `sigaction` is plain integers, a handler address and a signal set, for which all
    // zero bits are valid.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_signal as extern "C" fn(c_int) as libc::sighandler_t;
    action.sa_flags = libc::SA_RESTART;
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the action is initialized, and its handler only writes to a socket.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn both_signals_arrive_with_their_exit_codes() {
        let (sender, receiver) = mpsc::channel();
        on_end_signal(move |code| sender.send(code).unwrap()).unwrap();
        for (signal, code) in [(libc::SIGTERM, 0), (libc::SIGINT, 130), (libc::SIGTERM, 0)] {
            // SAFETY: `raise` takes no pointers; the signal has a handler.
            assert_eq!(unsafe { libc::raise(signal) }, 0);
            assert_eq!(receiver.recv_timeout(Duration::from_secs(10)), Ok(code));
        }
    }
}
