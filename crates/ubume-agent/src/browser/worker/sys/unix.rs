use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    // Storing to an atomic is all a handler may safely do here.
    STOP.store(true, Ordering::SeqCst);
}

/// Catches `SIGINT` and `SIGTERM` from now on and returns the flag they set; `None` when the
/// system refuses.
pub fn stop_signals() -> Option<&'static AtomicBool> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `sigaction` is plain integers, a handler address and a signal set, for
        // which all zeroes are a valid value.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: the action is filled in and lives through the call, and the handler only
        // stores to an atomic.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return None;
        }
    }
    Some(&STOP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_signal_sets_the_flag_and_does_not_end_the_process() {
        let stop = stop_signals().unwrap();
        assert!(!stop.load(Ordering::SeqCst));
        // SAFETY: the handler installed above takes the signal.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        assert!(stop.load(Ordering::SeqCst));
    }
}
