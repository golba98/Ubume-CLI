//! A one-shot signal between threads.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

type Callback = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    set: bool,
    callbacks: Vec<Callback>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    changed: Condvar,
}

/// Something that happens once and can be waited for: the reference's `Promise<void>` that
/// only ever resolves, such as "this run has released everything it held". Clones share
/// the signal.
#[derive(Clone, Default)]
pub struct Latch {
    inner: Arc<Inner>,
}

impl Latch {
    /// A latch that is not set yet.
    pub fn new() -> Latch {
        Latch::default()
    }

    /// A latch that is already set: the reference's `Promise.resolve()`.
    pub fn already_set() -> Latch {
        let latch = Latch::new();
        latch.set();
        latch
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sets the latch, wakes every waiter and runs every callback once, in the order they
    /// were added. Later calls do nothing.
    pub fn set(&self) {
        let callbacks = {
            let mut state = self.state();
            if state.set {
                return;
            }
            state.set = true;
            std::mem::take(&mut state.callbacks)
        };
        self.inner.changed.notify_all();
        for callback in callbacks {
            callback();
        }
    }

    pub fn is_set(&self) -> bool {
        self.state().set
    }

    /// Blocks until the latch is set.
    pub fn wait(&self) {
        let mut state = self.state();
        while !state.set {
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Blocks until the latch is set or `limit` passes; returns whether it is set.
    pub fn wait_timeout(&self, limit: Duration) -> bool {
        let state = self.state();
        let (state, _) = self
            .inner
            .changed
            .wait_timeout_while(state, limit, |state| !state.set)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.set
    }

    /// Runs `callback` when the latch is set, from the setting thread; at once when it
    /// already is.
    pub fn on_set(&self, callback: impl FnOnce() + Send + 'static) {
        let mut state = self.state();
        if state.set {
            drop(state);
            callback();
        } else {
            state.callbacks.push(Box::new(callback));
        }
    }

    /// A latch that is set once every one of `latches` is; set at once when there are none.
    pub fn all(latches: &[Latch]) -> Latch {
        let joined = Latch::new();
        if latches.is_empty() {
            joined.set();
            return joined;
        }
        let remaining = Arc::new(Mutex::new(latches.len()));
        for latch in latches {
            let joined = joined.clone();
            let remaining = Arc::clone(&remaining);
            latch.on_set(move || {
                let mut left = remaining
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *left -= 1;
                if *left == 0 {
                    drop(left);
                    joined.set();
                }
            });
        }
        joined
    }
}

impl std::fmt::Debug for Latch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Latch")
            .field("set", &self.is_set())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    #[test]
    fn waiters_and_callbacks_see_the_latch_once() {
        let latch = Latch::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        latch.on_set(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!latch.is_set());
        assert!(!latch.wait_timeout(Duration::from_millis(10)));

        let setter = latch.clone();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            setter.set();
            setter.set();
        });
        latch.wait();
        worker.join().unwrap();
        assert!(latch.is_set());
        assert!(latch.wait_timeout(Duration::ZERO));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let late = Arc::clone(&calls);
        latch.on_set(move || {
            late.fetch_add(10, Ordering::SeqCst);
        });
        assert_eq!(
            calls.load(Ordering::SeqCst),
            11,
            "a callback added after the set runs at once"
        );
        assert!(Latch::already_set().is_set());
    }

    #[test]
    fn a_joined_latch_waits_for_every_part() {
        assert!(Latch::all(&[]).is_set());
        let parts = [Latch::new(), Latch::already_set(), Latch::new()];
        let joined = Latch::all(&parts);
        assert!(!joined.is_set());
        parts[0].set();
        assert!(!joined.is_set());
        parts[2].set();
        assert!(joined.is_set());
    }
}
