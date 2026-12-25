//! Windows console control. Compiled and linted on every build, but not yet run on a Windows
//! machine.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    HANDLE, INVALID_HANDLE_VALUE, TRUE, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_ECHO_INPUT,
    ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows_sys::core::BOOL;

use super::console_keys::{ConsoleKey, ConsoleText};
use super::{Signal, Size, Stream};

/// How often the size of the console is looked at: it does not announce a change.
const SIZE_POLL: Duration = Duration::from_millis(100);

/// How many console events are taken at once.
const EVENTS: usize = 1024;

fn handle(stream: Stream) -> HANDLE {
    let id = match stream {
        Stream::Stdin => STD_INPUT_HANDLE,
        Stream::Stdout => STD_OUTPUT_HANDLE,
        Stream::Stderr => STD_ERROR_HANDLE,
    };
    // SAFETY: asks for one of the process's standard handles, which stays owned by it.
    unsafe { GetStdHandle(id) }
}

/// The console mode of a stream, or `None` when it is not a console.
fn mode(stream: Stream) -> Option<CONSOLE_MODE> {
    let mut mode = 0;
    // SAFETY: writes one number into a local; a handle that is not a console is refused.
    let known = unsafe { GetConsoleMode(handle(stream), &mut mode) };
    (known != 0).then_some(mode)
}

fn set_mode(stream: Stream, mode: CONSOLE_MODE) -> io::Result<()> {
    // SAFETY: changes the mode of a console handle; other handles are refused.
    if unsafe { SetConsoleMode(handle(stream), mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn is_tty(stream: Stream) -> bool {
    mode(stream).is_some()
}

/// The size of the console window on stdout, or `None` when it is not a console.
pub fn terminal_size() -> Option<Size> {
    // SAFETY: the structure is plain data and the call writes only into it.
    let window = unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(handle(Stream::Stdout), &mut info) == 0 {
            return None;
        }
        info.srWindow
    };
    let length = |from: i16, to: i16| u16::try_from(i32::from(to) - i32::from(from) + 1).ok();
    let columns = length(window.Left, window.Right)?;
    let rows = length(window.Top, window.Bottom)?;
    (columns > 0 && rows > 0).then_some(Size { columns, rows })
}

/// The modes of input and output to put back, kept where a panic hook can reach them.
static ORIGINAL: Mutex<Option<(CONSOLE_MODE, Option<CONSOLE_MODE>)>> = Mutex::new(None);

/// Puts the console back as it was before raw mode. Safe to call at any time and more than
/// once; used on normal exit, on panic and on fatal signals.
pub fn restore_terminal() {
    let original = ORIGINAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some((input, output)) = original {
        let _ = set_mode(Stream::Stdin, input);
        if let Some(output) = output {
            let _ = set_mode(Stream::Stdout, output);
        }
    }
}

/// Raw input mode on the console for as long as the value lives.
pub struct RawMode(());

impl RawMode {
    /// Keys arrive one by one, unechoed and as escape sequences, Ctrl+C among them; output
    /// understands escape sequences.
    pub fn enable() -> io::Result<RawMode> {
        let input = mode(Stream::Stdin).ok_or_else(io::Error::last_os_error)?;
        let output = mode(Stream::Stdout);
        let cooked = ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT;
        set_mode(
            Stream::Stdin,
            (input & !cooked) | ENABLE_VIRTUAL_TERMINAL_INPUT,
        )?;
        ORIGINAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert((input, output));
        if let Some(output) = output {
            // An old console refuses; the application goes on as the reference does.
            let _ = set_mode(
                Stream::Stdout,
                output | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            );
        }
        Ok(RawMode(()))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        restore_terminal();
    }
}

type SignalHandler = Arc<dyn Fn(Signal) + Send + Sync>;

/// Who is told about Ctrl+C, Ctrl+Break and the window closing.
static SIGNALS: Mutex<Option<SignalHandler>> = Mutex::new(None);

/// Runs on a thread the system makes for each event.
unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    let handler = SIGNALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(handler) = handler else {
        return 0;
    };
    match event {
        CTRL_C_EVENT => handler(Signal::Interrupt),
        CTRL_BREAK_EVENT => handler(Signal::Terminate),
        _ => {
            // The window is closing or the user signs out. The system ends the process as
            // soon as this returns, so it stays until the application has saved and left.
            handler(Signal::Hangup);
            loop {
                thread::park();
            }
        }
    }
    TRUE
}

/// Delivers console events to `on_signal`, and the window's size when it changes, which the
/// console does not announce. In raw mode Ctrl+C arrives as input instead.
pub fn watch_signals(on_signal: impl Fn(Signal) + Send + 'static) -> io::Result<()> {
    let on_signal = Mutex::new(on_signal);
    let shared: SignalHandler = Arc::new(move |signal| {
        on_signal.lock().unwrap_or_else(PoisonError::into_inner)(signal);
    });
    *SIGNALS.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&shared));
    // SAFETY: registers a function that lives as long as the program and touches only
    // thread-safe state.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_event), TRUE) } == 0 {
        return Err(io::Error::last_os_error());
    }
    thread::Builder::new()
        .name("ubume-signals".into())
        .spawn(move || {
            let mut last = terminal_size();
            loop {
                thread::sleep(SIZE_POLL);
                let current = terminal_size();
                if current != last {
                    last = current;
                    shared(Signal::Resize);
                }
            }
        })?;
    Ok(())
}

/// The thread that reads the console. Dropping this leaves it running.
#[derive(Debug)]
pub struct InputReader {
    gate: Arc<Gate>,
    /// Wakes the thread from its wait for input.
    wake: Arc<OwnedHandle>,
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
    /// The thread is not touching the console: it is parked, or has ended.
    parked: bool,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, GateState>) -> MutexGuard<'a, GateState> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Called by the thread: stays here while reading is paused.
    fn pass(&self) {
        let mut state = self.lock();
        while state.paused {
            state.parked = true;
            self.changed.notify_all();
            state = self.wait(state);
        }
        state.parked = false;
    }

    /// Called by the thread when it is done for good.
    fn leave(&self) {
        self.lock().parked = true;
        self.changed.notify_all();
    }
}

impl InputReader {
    /// Stops reading, and returns once the console is left alone: from then on another program
    /// can read it without keys going missing. What was already read is delivered first.
    pub fn pause(&self) {
        let mut state = self.gate.lock();
        state.paused = true;
        // SAFETY: sets an event this value owns.
        unsafe { SetEvent(self.wake.as_raw_handle()) };
        while !state.parked {
            state = self.gate.wait(state);
        }
    }

    /// Reads again after [`pause`](Self::pause).
    pub fn resume(&self) {
        self.gate.lock().paused = false;
        self.gate.changed.notify_all();
    }
}

/// An event that resets itself when a wait sees it.
fn wake_event() -> io::Result<OwnedHandle> {
    // SAFETY: makes an unnamed event; the handle is checked and then owned here.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if event.is_null() || event == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(event))
    }
}

/// Waits until the console has events (`true`) or the thread is woken (`false`).
fn wait_for_input(wake: &OwnedHandle) -> io::Result<bool> {
    let handles = [wake.as_raw_handle(), handle(Stream::Stdin)];
    // SAFETY: waits for two handles that stay open meanwhile.
    let woken = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
    match woken {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        WAIT_OBJECT_0 => Ok(false),
        _ => Ok(true),
    }
}

/// Takes the events that wait in the console and returns the key events among them.
fn read_keys(records: &mut [INPUT_RECORD]) -> io::Result<Vec<ConsoleKey>> {
    let mut count = 0;
    // SAFETY: writes at most `records.len()` records into a buffer we own. The union is read
    // as a key event only where the record says it is one, and every bit pattern of the
    // character is a valid number.
    unsafe {
        let room = u32::try_from(records.len()).unwrap_or(u32::MAX);
        let read = ReadConsoleInputW(
            handle(Stream::Stdin),
            records.as_mut_ptr(),
            room,
            &mut count,
        );
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(records
            .iter()
            .take(count as usize)
            .filter(|record| u32::from(record.EventType) == KEY_EVENT)
            .map(|record| {
                let key = record.Event.KeyEvent;
                ConsoleKey {
                    pressed: key.bKeyDown != 0,
                    key: key.wVirtualKeyCode,
                    unit: key.uChar.UnicodeChar,
                    repeat: key.wRepeatCount,
                }
            })
            .collect())
    }
}

/// Reads the console on a dedicated thread and hands the text of each read to `on_bytes`.
/// The end of input (or losing the console) is reported once as an empty chunk. Stops then,
/// or when `on_bytes` returns `false`. Input that is not a console is read as it comes and
/// cannot be paused.
pub fn read_input(
    mut on_bytes: impl FnMut(&[u8]) -> bool + Send + 'static,
) -> io::Result<InputReader> {
    let gate = Arc::new(Gate::default());
    let wake = Arc::new(wake_event()?);
    let reader = InputReader {
        gate: Arc::clone(&gate),
        wake: Arc::clone(&wake),
    };
    let console = is_tty(Stream::Stdin);
    if !console {
        gate.leave();
    }
    thread::Builder::new()
        .name("ubume-input".into())
        .spawn(move || {
            if !console {
                read_pipe(on_bytes);
                return;
            }
            // SAFETY: the records are plain data, for which zero is a value.
            let mut records: Vec<INPUT_RECORD> = vec![unsafe { std::mem::zeroed() }; EVENTS];
            let mut text = ConsoleText::default();
            loop {
                gate.pass();
                let keys = match wait_for_input(&wake) {
                    Ok(false) => continue,
                    Ok(true) => read_keys(&mut records),
                    Err(error) => Err(error),
                };
                let Ok(keys) = keys else {
                    on_bytes(&[]);
                    break;
                };
                let bytes = text.read(&keys);
                if !bytes.is_empty() && !on_bytes(&bytes) {
                    break;
                }
            }
            gate.leave();
        })?;
    Ok(reader)
}

fn read_pipe(mut on_bytes: impl FnMut(&[u8]) -> bool) {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut stdin = io::stdin().lock();
    loop {
        match stdin.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => {
                on_bytes(&[]);
                break;
            }
            Ok(count) => {
                if !on_bytes(&buffer[..count]) {
                    break;
                }
            }
        }
    }
}

/// Standard output, which the console takes as text whatever its code page is. Flushed after
/// every frame chunk.
#[derive(Debug, Default)]
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        io::stdout().lock().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().lock().flush()
    }
}
