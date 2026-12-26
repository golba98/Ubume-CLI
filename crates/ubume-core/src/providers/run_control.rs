//! When a logical run has stopped. A run may retry its subprocess; it stops only once it has
//! finished and every piece of work it owns has settled.

use std::sync::{Arc, Mutex};

use super::types::{ProviderEvent, ProviderRunControl, RunHandlers};
use crate::latch::Latch;

#[derive(Debug, Default)]
struct State {
    pending: usize,
    finished: bool,
}

/// The cleanup state of one logical run. Created at the start of a run, which reports its
/// `stopped` latch to the caller at once.
#[derive(Debug, Clone)]
pub struct RunControl {
    /// Set once the run has finished and all tracked work has settled.
    pub stopped: Latch,
    state: Arc<Mutex<State>>,
}

impl RunControl {
    /// Starts tracking a run and reports its run control through `handlers`.
    pub fn new(handlers: &dyn RunHandlers) -> RunControl {
        let control = RunControl {
            stopped: Latch::new(),
            state: Arc::new(Mutex::new(State::default())),
        };
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: control.stopped.clone(),
            steer: None,
        }));
        control
    }

    fn settle(state: &Mutex<State>, stopped: &Latch) {
        let done = {
            let state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.finished && state.pending == 0
        };
        if done {
            stopped.set();
        }
    }

    /// Registers work the run owns, such as one subprocess attempt; register it before
    /// [`RunControl::finish`]. `work` is set when the work has settled, whether it succeeded
    /// or failed: a failed attempt still counts as cleaned up. Returns `work`.
    pub fn track(&self, work: Latch) -> Latch {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pending += 1;
        let state = Arc::clone(&self.state);
        let stopped = self.stopped.clone();
        work.on_set(move || {
            {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.pending -= 1;
            }
            RunControl::settle(&state, &stopped);
        });
        work
    }

    /// Marks the run as logically complete; `stopped` is set once the tracked work has
    /// settled too.
    pub fn finish(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .finished = true;
        RunControl::settle(&self.state, &self.stopped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::types::RecordingHandlers;

    #[test]
    fn a_canceled_logical_run_waits_for_all_owned_processes_including_retries() {
        let handlers = RecordingHandlers::new();
        let control = RunControl::new(handlers.as_ref());
        let exposed = handlers
            .stopped()
            .expect("the run control is reported at once");
        let first = control.track(Latch::new());
        let retry = control.track(Latch::new());
        control.finish();
        first.set();
        assert!(!exposed.is_set());
        retry.set();
        assert!(exposed.is_set());
        assert!(control.stopped.is_set());
    }

    #[test]
    fn failed_owned_tasks_still_release_cancellation() {
        let handlers = RecordingHandlers::new();
        let control = RunControl::new(handlers.as_ref());
        // A launch that failed at once has nothing left to clean up.
        control.track(Latch::already_set());
        control.finish();
        assert!(control.stopped.is_set());
    }

    #[test]
    fn nothing_stops_before_the_run_is_finished() {
        let handlers = RecordingHandlers::new();
        let control = RunControl::new(handlers.as_ref());
        control.track(Latch::already_set());
        assert!(!control.stopped.is_set());
        control.finish();
        assert!(control.stopped.is_set());
    }
}
