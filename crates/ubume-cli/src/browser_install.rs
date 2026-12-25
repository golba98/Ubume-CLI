//! `ubume browser install`: downloads the browser the local agent's tools drive. This runs it
//! on the process's own terminal; the work is in [`ubume_core::computer_use::install`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use ubume_core::computer_use::install::{Ended, Install, install_chromium};
use ubume_core::http::SystemHttp;
use ubume_core::{CancelToken, Host};
use ubume_term::sys::{Signal, Stream, is_tty, terminal_size, watch_signals};

/// Installs Chromium and returns the exit code: 0, 1, or 128 plus the number of the signal
/// that stopped it.
pub fn run(host: &Host) -> Result<u8, String> {
    let cancel = CancelToken::new();
    let stopped = Arc::new(AtomicU8::new(130));
    let (token, code) = (cancel.clone(), Arc::clone(&stopped));
    // Without the watcher a signal ends the process at once; the next run clears what is left.
    let _ = watch_signals(move |signal| {
        let status = match signal {
            Signal::Interrupt => 130,
            Signal::Terminate => 143,
            Signal::Hangup => 129,
            Signal::Resize | Signal::Continue => return,
        };
        code.store(status, Ordering::SeqCst);
        token.cancel();
    });
    let stderr_columns = is_tty(Stream::Stderr)
        .then(terminal_size)
        .flatten()
        .map(|size| usize::from(size.columns));
    let ended = install_chromium(Install {
        host,
        arch: std::env::consts::ARCH,
        http: &SystemHttp,
        cancel: &cancel,
        stdout: &mut std::io::stdout(),
        stderr: &mut std::io::stderr(),
        stdout_is_tty: is_tty(Stream::Stdout),
        stderr_columns,
        lock_wait: Duration::from_secs(1),
    });
    Ok(match ended {
        Ended::Installed => 0,
        Ended::Failed => 1,
        Ended::Cancelled => stopped.load(Ordering::SeqCst),
    })
}
