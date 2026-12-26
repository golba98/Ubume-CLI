use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::core::BOOL;

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
        STOP.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

/// Catches Ctrl-C and Ctrl-Break from now on and returns the flag they set; `None` when the
/// system refuses.
pub fn stop_signals() -> Option<&'static AtomicBool> {
    // SAFETY: the handler lives as long as the program and only stores to an atomic.
    let added = unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
    (added != 0).then_some(&STOP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handler_takes_ctrl_c_and_leaves_other_events() {
        let stop = stop_signals().unwrap();
        // SAFETY: the handler reads only its argument.
        assert_eq!(unsafe { on_console_event(u32::MAX) }, 0);
        assert!(!stop.load(Ordering::SeqCst));
        // SAFETY: as above.
        assert_eq!(unsafe { on_console_event(CTRL_C_EVENT) }, 1);
        assert!(stop.load(Ordering::SeqCst));
    }
}
