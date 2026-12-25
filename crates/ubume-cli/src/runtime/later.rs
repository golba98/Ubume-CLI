//! Something that will be known later: the port's promise.
//!
//! The application keeps the outcome of work under way so that other code can wait for it: a
//! switch to another chat waits until the last process has stopped, two requests for the same
//! model list share one answer. [`Later::then`] is `await`: what follows runs as a batch of
//! its own, once the changes of the present one are drawn, also when the outcome was known
//! already. Continuations run in the order they were added.
//!
//! An outcome is settled once; settling it again does nothing, as with a promise. Work that
//! can fail has a `Result` as its outcome, so that nobody can forget to look.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use super::event_loop::{Application, Cx};

type Waiter<A, T> = Box<dyn FnOnce(&mut A, &mut Cx<A>, T)>;

enum Slot<A: Application, T> {
    Waiting(Vec<Waiter<A, T>>),
    Settled(T),
}

/// See the module documentation. Clones are the same outcome.
pub struct Later<A: Application, T> {
    slot: Rc<RefCell<Slot<A, T>>>,
}

impl<A: Application, T> Clone for Later<A, T> {
    fn clone(&self) -> Self {
        Self {
            slot: Rc::clone(&self.slot),
        }
    }
}

impl<A: Application, T: fmt::Debug> fmt::Debug for Later<A, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.slot.borrow() {
            Slot::Waiting(waiters) => write!(formatter, "Later(waited for by {})", waiters.len()),
            Slot::Settled(value) => write!(formatter, "Later({value:?})"),
        }
    }
}

impl<A: Application, T: Clone + 'static> Default for Later<A, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Application, T: Clone + 'static> Later<A, T> {
    /// An outcome that is not known yet.
    pub fn new() -> Self {
        Self {
            slot: Rc::new(RefCell::new(Slot::Waiting(Vec::new()))),
        }
    }

    /// An outcome that is known from the start: `Promise.resolve(value)`.
    pub fn settled(value: T) -> Self {
        Self {
            slot: Rc::new(RefCell::new(Slot::Settled(value))),
        }
    }

    /// Makes the outcome known. Only the first time counts.
    pub fn settle(&self, cx: &mut Cx<A>, value: T) {
        let mut slot = self.slot.borrow_mut();
        let Slot::Waiting(waiters) = &mut *slot else {
            return;
        };
        for waiter in std::mem::take(waiters) {
            let value = value.clone();
            cx.next_turn(move |app, cx| waiter(app, cx, value));
        }
        *slot = Slot::Settled(value);
    }

    /// Runs `next` with the outcome once it is known, as a later batch.
    pub fn then(&self, cx: &mut Cx<A>, next: impl FnOnce(&mut A, &mut Cx<A>, T) + 'static) {
        match &mut *self.slot.borrow_mut() {
            Slot::Waiting(waiters) => waiters.push(Box::new(next)),
            Slot::Settled(value) => {
                let value = value.clone();
                cx.next_turn(move |app, cx| next(app, cx, value));
            }
        }
    }

    /// The outcome of `next`, which gets this one: `promise.then(next)` used as a value.
    pub fn map<U: Clone + 'static>(
        &self,
        cx: &mut Cx<A>,
        next: impl FnOnce(&mut A, &mut Cx<A>, T) -> U + 'static,
    ) -> Later<A, U> {
        let mapped = Later::new();
        let outcome = mapped.clone();
        self.then(cx, move |app, cx, value| {
            let value = next(app, cx, value);
            outcome.settle(cx, value);
        });
        mapped
    }

    /// The outcome, if it is known.
    pub fn value(&self) -> Option<T> {
        match &*self.slot.borrow() {
            Slot::Waiting(_) => None,
            Slot::Settled(value) => Some(value.clone()),
        }
    }

    /// Whether both are the same outcome, as `===` compares promises.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.slot, &other.slot)
    }
}
