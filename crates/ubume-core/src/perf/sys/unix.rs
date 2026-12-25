//! Unix system calls for diagnostics.

use std::ffi::{c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use super::CpuUsage;

/// Creates `path` and its missing parents with permission bits `0o700` (less the umask), as
/// `mkdirSync(path, { recursive: true, mode: 0o700 })` does. Existing folders are left alone.
pub(crate) fn create_dir_all_private(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// Opens `path` for appending, creating it with permission bits `0o600` (less the umask), as
/// `appendFileSync(path, text, { mode: 0o600 })` does. An existing file keeps its bits.
pub(crate) fn open_private_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

fn micros(time: libc::timeval) -> Option<u64> {
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(u64::try_from(time.tv_usec).ok()?)
}

/// `getrusage(RUSAGE_SELF)`: user and system CPU time of the whole process.
pub(crate) fn cpu_usage() -> Option<CpuUsage> {
    // SAFETY: `rusage` is plain integers and `timeval`s, for which all zero bits are valid.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `getrusage` writes one `rusage` into the struct this function owns.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return None;
    }
    Some(CpuUsage {
        user_us: micros(usage.ru_utime)?,
        system_us: micros(usage.ru_stime)?,
    })
}

/// The resident memory of this process in bytes, from `proc_pidinfo(PROC_PIDTASKINFO)`.
#[cfg(target_os = "macos")]
pub(crate) fn resident_memory() -> Option<u64> {
    // SAFETY: `proc_taskinfo` is plain integers, for which all zero bits are valid.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    let pid = c_int::try_from(std::process::id()).ok()?;
    // SAFETY: the buffer is the `proc_taskinfo` above and `size` is its exact size, so the
    // call writes at most that many bytes into memory this function owns.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut info).cast::<c_void>(),
            size,
        )
    };
    (written == size).then_some(info.pti_resident_size)
}

/// The resident memory of this process in bytes: resident pages from `/proc/self/statm`
/// times the page size.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn resident_memory() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` only reads a system constant.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.checked_mul(u64::try_from(page).ok()?)
}

/// Other Unix systems are not asked.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
pub(crate) fn resident_memory() -> Option<u64> {
    None
}

/// The write end of the pipe the signal handler writes to; `-1` until watching starts.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

type Handler = Box<dyn Fn() + Send>;

/// What runs for each `SIGUSR2`, on the watching thread.
static HANDLERS: Mutex<Vec<Handler>> = Mutex::new(Vec::new());

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn errno_location() -> Option<*mut c_int> {
    // SAFETY: `__error` returns this thread's `errno` slot and is async-signal-safe.
    Some(unsafe { libc::__error() })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn errno_location() -> Option<*mut c_int> {
    // SAFETY: `__errno_location` returns this thread's `errno` slot and is
    // async-signal-safe.
    Some(unsafe { libc::__errno_location() })
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "linux",
    target_os = "android"
)))]
fn errno_location() -> Option<*mut c_int> {
    None
}

/// The signal handler: writes one byte to the pipe and nothing else, keeping `errno` as the
/// interrupted code left it.
extern "C" fn on_signal(_signal: c_int) {
    let fd = SIGNAL_PIPE.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let errno = errno_location();
    // SAFETY: the location is this thread's `errno`, valid for the thread's life.
    let saved = errno.map(|slot| unsafe { *slot });
    let byte = 1u8;
    // SAFETY: `write` is async-signal-safe; the descriptor stays open for the life of the
    // process and the buffer is one byte on this stack. The write end is non-blocking, so a
    // full pipe drops the byte instead of blocking the interrupted thread.
    let _ = unsafe { libc::write(fd, (&raw const byte).cast::<c_void>(), 1) };
    if let (Some(slot), Some(saved)) = (errno, saved) {
        // SAFETY: as above.
        unsafe { *slot = saved };
    }
}

fn set_flags(fd: c_int, get: c_int, set: c_int, flag: c_int) -> bool {
    // SAFETY: `fcntl` with a get or set command on a descriptor this module owns touches no
    // memory.
    let flags = unsafe { libc::fcntl(fd, get) };
    // SAFETY: as above.
    flags >= 0 && unsafe { libc::fcntl(fd, set, flags | flag) } == 0
}

fn close(fd: c_int) {
    // SAFETY: `fd` is a descriptor this module opened and no longer uses.
    unsafe { libc::close(fd) };
}

/// Opens the pipe, starts the thread that runs the handlers for each byte read from it, and
/// installs the signal handler.
fn start_watching() -> bool {
    let mut fds: [c_int; 2] = [-1, -1];
    // SAFETY: `pipe` writes two descriptors into the array this function owns.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    let [read_end, write_end] = fds;
    let ready = fds
        .iter()
        .all(|fd| set_flags(*fd, libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC))
        && set_flags(write_end, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK);
    let watcher = ready.then(|| {
        std::thread::Builder::new()
            .name("ubume-memory-signal".into())
            .spawn(move || watch(read_end))
            .ok()
    });
    if watcher.flatten().is_none() {
        close(read_end);
        close(write_end);
        return false;
    }
    SIGNAL_PIPE.store(write_end, Ordering::SeqCst);
    // SAFETY: `sigaction` is plain integers, a handler address and a signal set, for which
    // all zero bits are valid.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_signal as extern "C" fn(c_int) as libc::sighandler_t;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: `sigemptyset` initializes the set inside the struct this function owns.
    unsafe { libc::sigemptyset(&mut action.sa_mask) };
    // SAFETY: the action is fully initialized and the handler only writes to a pipe.
    unsafe { libc::sigaction(libc::SIGUSR2, &action, std::ptr::null_mut()) == 0 }
}

/// Runs every handler once per byte read, until the pipe fails.
fn watch(read_end: c_int) {
    let mut buffer = [0u8; 64];
    loop {
        // SAFETY: reads into the buffer this function owns, at most its length.
        let read =
            unsafe { libc::read(read_end, buffer.as_mut_ptr().cast::<c_void>(), buffer.len()) };
        if read > 0 {
            let handlers = HANDLERS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for _ in 0..read {
                for handler in handlers.iter() {
                    handler();
                }
            }
        } else if read < 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {
            continue;
        } else {
            return;
        }
    }
}

/// Runs `handler` on a background thread each time the process receives `SIGUSR2`. Returns
/// whether the signal could be watched.
pub(crate) fn on_memory_signal(handler: Box<dyn Fn() + Send>) -> bool {
    let mut handlers = HANDLERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if SIGNAL_PIPE.load(Ordering::SeqCst) < 0 && !start_watching() {
        return false;
    }
    handlers.push(handler);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn diagnostic_folders_and_files_are_created_private_and_existing_ones_keep_their_bits() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bits =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let nested = root.path().join("a").join("b");
        create_dir_all_private(&nested).unwrap();
        // The umask may only remove bits, so nothing beyond the owner's can be set.
        assert_eq!(bits(&nested) & 0o077, 0);
        assert_eq!(bits(&root.path().join("a")) & 0o077, 0);
        assert_eq!(bits(&nested) & 0o700, bits(&nested));

        let log = nested.join("log");
        open_private_append(&log)
            .unwrap()
            .write_all(b"x\n")
            .unwrap();
        assert_eq!(bits(&log) & 0o177, 0);

        // An existing, more open file and folder are not changed.
        let open_dir = root.path().join("open");
        std::fs::create_dir(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_dir_all_private(&open_dir).unwrap();
        assert_eq!(bits(&open_dir), 0o755);
        let open_file = root.path().join("open.log");
        std::fs::write(&open_file, "a\n").unwrap();
        std::fs::set_permissions(&open_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        open_private_append(&open_file)
            .unwrap()
            .write_all(b"b\n")
            .unwrap();
        assert_eq!(bits(&open_file), 0o644);
        assert_eq!(std::fs::read_to_string(&open_file).unwrap(), "a\nb\n");
    }

    #[test]
    fn the_process_reports_cpu_time_and_resident_memory() {
        let cpu = cpu_usage().expect("getrusage works");
        assert!(cpu.user_us + cpu.system_us > 0);
        let rss = resident_memory().expect("resident memory is known here");
        assert!(rss > 1024 * 1024, "{rss}");
    }

    #[test]
    fn each_memory_signal_runs_the_handlers() {
        let (sender, receiver) = mpsc::channel();
        assert!(on_memory_signal(Box::new(move || {
            let _ = sender.send(());
        })));
        for _ in 0..2 {
            // SAFETY: sends SIGUSR2 to this process, whose handler is installed above.
            assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGUSR2) }, 0);
            receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("the handler ran");
        }
    }
}
