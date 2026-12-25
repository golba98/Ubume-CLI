//! Unix terminal control through termios, ioctl and signals.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use signal_hook::consts::{SIGCONT, SIGHUP, SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use super::{Signal, Size, Stream};

fn fd(stream: Stream) -> RawFd {
    match stream {
        Stream::Stdin => libc::STDIN_FILENO,
        Stream::Stdout => libc::STDOUT_FILENO,
        Stream::Stderr => libc::STDERR_FILENO,
    }
}

pub fn is_tty(stream: Stream) -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(fd(stream)) == 1 }
}

/// The size of the terminal on stdout, or `None` when it is not a terminal or reports zero.
pub fn terminal_size() -> Option<Size> {
    // SAFETY: winsize is plain data and the ioctl writes only into it.
    let size = unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) != 0 {
            return None;
        }
        size
    };
    (size.ws_col > 0 && size.ws_row > 0).then_some(Size {
        columns: size.ws_col,
        rows: size.ws_row,
    })
}

/// The settings to put back, kept where a panic hook or signal path can reach them.
static ORIGINAL: Mutex<Option<libc::termios>> = Mutex::new(None);

/// Puts stdin's terminal settings back as they were before raw mode. Safe to call at any
/// time and more than once; used on normal exit, on panic and on fatal signals.
pub fn restore_terminal() {
    let original = ORIGINAL
        .lock()
        .map(|mut guard| guard.take())
        .unwrap_or(None);
    if let Some(original) = original {
        // SAFETY: restores settings previously read from the same descriptor.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &original);
        }
    }
}

/// Raw input mode on stdin for as long as the value lives.
pub struct RawMode(());

impl RawMode {
    /// Switches stdin to raw mode with the same flags Node's `setRawMode(true)` sets: no echo,
    /// no line buffering, no signal keys, no flow control; output processing is left on.
    pub fn enable() -> io::Result<RawMode> {
        // SAFETY: termios is plain data; both calls only read or write it.
        unsafe {
            let mut current: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut current) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = current;
            raw.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
            raw.c_oflag |= libc::ONLCR;
            raw.c_cflag |= libc::CS8;
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, &raw) != 0 {
                return Err(io::Error::last_os_error());
            }
            if let Ok(mut guard) = ORIGINAL.lock() {
                guard.get_or_insert(current);
            }
        }
        Ok(RawMode(()))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Delivers signals to `on_signal` from a dedicated thread.
pub fn watch_signals(on_signal: impl Fn(Signal) + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGWINCH, SIGINT, SIGTERM, SIGHUP, SIGCONT])?;
    thread::Builder::new()
        .name("ubume-signals".into())
        .spawn(move || {
            for signal in signals.forever() {
                on_signal(match signal {
                    SIGWINCH => Signal::Resize,
                    SIGINT => Signal::Interrupt,
                    SIGTERM => Signal::Terminate,
                    SIGHUP => Signal::Hangup,
                    _ => Signal::Continue,
                });
            }
        })?;
    Ok(())
}

/// The thread that reads stdin. Dropping this leaves it running.
#[derive(Debug)]
pub struct InputReader {
    gate: Arc<Gate>,
    /// Wakes the thread from its wait for input.
    wake: OwnedFd,
}

/// What the reading thread and its owner tell each other.
#[derive(Debug, Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    paused: bool,
    /// The thread is not touching stdin: it is parked, or has ended.
    parked: bool,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Called by the thread: stays here while reading is paused.
    fn pass(&self) {
        let mut state = self.lock();
        while state.paused {
            state.parked = true;
            self.changed.notify_all();
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.parked = false;
    }

    /// Called by the thread when it is done for good.
    fn leave(&self) {
        let mut state = self.lock();
        // Nobody is left to park, so later pauses must not wait for it.
        state.parked = true;
        self.changed.notify_all();
    }
}

impl InputReader {
    /// Stops reading, and returns once stdin is left alone: from then on another program can
    /// read the terminal without keys going missing. What was already read is delivered first.
    pub fn pause(&self) {
        let mut state = self.gate.lock();
        state.paused = true;
        // SAFETY: writes one byte from a static buffer to a pipe we own. A full pipe would
        // mean a wake-up is already waiting there.
        unsafe { libc::write(self.wake.as_raw_fd(), b"w".as_ptr().cast(), 1) };
        while !state.parked {
            state = self
                .gate
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Reads again after [`pause`](Self::pause).
    pub fn resume(&self) {
        self.gate.lock().paused = false;
        self.gate.changed.notify_all();
    }
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0; 2];
    // SAFETY: pipe fills in two descriptors, which are then owned here; the flags keep them
    // out of child processes and keep the writing end from ever blocking.
    unsafe {
        if libc::pipe(ends.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        for end in ends {
            libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(end, libc::F_SETFL, libc::O_NONBLOCK);
        }
        Ok((OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])))
    }
}

/// Waits until stdin has input (`true`) or the pipe has a wake-up, which it takes (`false`).
/// Uses `select` because macOS's `poll` does not work on terminal devices.
fn wait_for_input(wake: &OwnedFd) -> io::Result<bool> {
    let wake = wake.as_raw_fd();
    // SAFETY: the set is plain data used only here, both descriptors are open and below
    // FD_SETSIZE (they are made at start-up), and the read goes into a local buffer.
    unsafe {
        let mut readable: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut readable);
        libc::FD_SET(libc::STDIN_FILENO, &mut readable);
        libc::FD_SET(wake, &mut readable);
        let count = libc::select(
            wake + 1,
            &mut readable,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::FD_ISSET(wake, &readable) {
            let mut bytes = [0u8; 16];
            libc::read(wake, bytes.as_mut_ptr().cast(), bytes.len());
            return Ok(false);
        }
        Ok(true)
    }
}

/// Reads stdin on a dedicated thread and hands each chunk to `on_bytes` exactly as the
/// terminal delivered it. Chunk boundaries matter: paste and escape-key detection depend on
/// them. The end of input (or losing the terminal) is reported once as an empty chunk.
/// Stops then, or when `on_bytes` returns `false`.
pub fn read_input(
    mut on_bytes: impl FnMut(&[u8]) -> bool + Send + 'static,
) -> io::Result<InputReader> {
    let gate = Arc::new(Gate::default());
    let (woken, wake) = pipe()?;
    let reader = InputReader {
        gate: Arc::clone(&gate),
        wake,
    };
    thread::Builder::new()
        .name("ubume-input".into())
        .spawn(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            let interrupted = |error: &io::Error| error.kind() == io::ErrorKind::Interrupted;
            loop {
                gate.pass();
                match wait_for_input(&woken) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) if interrupted(&error) => continue,
                    Err(_) => {
                        on_bytes(&[]);
                        break;
                    }
                }
                // SAFETY: reads at most `buffer.len()` bytes into a buffer we own.
                let count = unsafe {
                    libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len())
                };
                if count > 0 {
                    if !on_bytes(&buffer[..count as usize]) {
                        break;
                    }
                } else if count == 0 || !interrupted(&io::Error::last_os_error()) {
                    // End of input, or the terminal went away.
                    on_bytes(&[]);
                    break;
                }
            }
            gate.leave();
        })?;
    Ok(reader)
}

/// Standard output without a buffer in between: each frame chunk is a single `write`, so a
/// frame cannot be interleaved with itself or flushed in halves.
#[derive(Debug, Default)]
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: writes at most `bytes.len()` bytes from a buffer we borrow.
            let written =
                unsafe { libc::write(libc::STDOUT_FILENO, bytes.as_ptr().cast(), bytes.len()) };
            if written >= 0 {
                return Ok(written as usize);
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => {}
                // A child process may have left the shared terminal non-blocking.
                io::ErrorKind::WouldBlock => {
                    let mut ready = libc::pollfd {
                        fd: libc::STDOUT_FILENO,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    // SAFETY: polls one descriptor described by a local value.
                    unsafe {
                        libc::poll(&mut ready, 1, 1_000);
                    }
                }
                _ => return Err(error),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
