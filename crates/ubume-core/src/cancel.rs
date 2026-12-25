//! Cooperative cancellation shared between the UI thread and workers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Callback = Box<dyn FnOnce() + Send>;

/// Names one callback added with [`CancelToken::on_cancel`], for [`CancelToken::remove`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallbackId(u64);

#[derive(Default)]
struct Callbacks {
    next: u64,
    waiting: Vec<(u64, Callback)>,
}

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    callbacks: Mutex<Callbacks>,
}

/// A flag one side sets and the other polls or subscribes to: the reference's `AbortSignal`.
/// Clones share the flag.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    /// Sets the flag and runs every callback once, in the order they were added. Later calls
    /// do nothing.
    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let callbacks = std::mem::take(
            &mut self
                .inner
                .callbacks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .waiting,
        );
        for (_, callback) in callbacks {
            callback();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Runs `callback` on cancellation, from the cancelling thread; at once when the token is
    /// already cancelled. The id takes the callback back with [`CancelToken::remove`]: the
    /// reference's `removeEventListener`.
    pub fn on_cancel(&self, callback: impl FnOnce() + Send + 'static) -> CallbackId {
        let mut callbacks = self
            .inner
            .callbacks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        callbacks.next += 1;
        let id = callbacks.next;
        if self.is_cancelled() {
            drop(callbacks);
            callback();
        } else {
            callbacks.waiting.push((id, Box::new(callback)));
        }
        CallbackId(id)
    }

    /// Takes back a callback that has not run, so it never will. Returns whether it was still
    /// waiting. The callback is dropped after the token's lock is released.
    pub fn remove(&self, id: CallbackId) -> bool {
        let removed = {
            let mut callbacks = self
                .inner
                .callbacks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            callbacks
                .waiting
                .iter()
                .position(|(waiting, _)| *waiting == id.0)
                .map(|index| callbacks.waiting.remove(index))
        };
        removed.is_some()
    }

    /// How many callbacks are waiting for cancellation.
    pub fn callback_count(&self) -> usize {
        self.inner
            .callbacks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .waiting
            .len()
    }
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn callbacks_run_once_in_order_and_late_ones_run_at_once() {
        let token = CancelToken::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        for index in 0..3 {
            let order = Arc::clone(&order);
            token
                .clone()
                .on_cancel(move || order.lock().unwrap().push(index));
        }
        assert!(!token.is_cancelled());
        token.cancel();
        token.cancel();
        assert!(token.is_cancelled());
        assert_eq!(*order.lock().unwrap(), [0, 1, 2]);

        let late = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&late);
        token.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(late.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_removed_callback_never_runs_and_the_others_keep_their_order() {
        let token = CancelToken::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let ids: Vec<CallbackId> = (0..4)
            .map(|index| {
                let order = Arc::clone(&order);
                token.on_cancel(move || order.lock().unwrap().push(index))
            })
            .collect();
        assert_eq!(token.callback_count(), 4);
        assert!(token.remove(ids[1]));
        assert!(!token.remove(ids[1]), "a callback is removed once");
        assert_eq!(token.callback_count(), 3);
        token.cancel();
        assert_eq!(*order.lock().unwrap(), [0, 2, 3]);
        assert!(!token.remove(ids[0]), "a callback that ran is gone");
        assert_eq!(token.callback_count(), 0);

        // A callback added after cancellation runs at once; its id names nothing.
        let late = token.on_cancel(|| {});
        assert!(!token.remove(late));
    }

    #[test]
    fn a_removed_callback_may_itself_hold_the_token() {
        // Dropping the callback drops what it captured; that must not happen under the lock.
        let token = CancelToken::new();
        let held = token.clone();
        let id = token.on_cancel(move || held.cancel());
        assert!(token.remove(id));
        assert!(!token.is_cancelled());
    }
}
