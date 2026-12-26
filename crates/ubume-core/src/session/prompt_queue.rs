//! Prompts submitted while a run is active, waiting for their turn.
//!
//! The app drains the queue whenever it becomes idle again. The queue is plain state owned by
//! the app, apart from any screen update, so the same prompt can never be started twice.

use serde::{Deserialize, Serialize};

use crate::clock::{Clock, Millis};
use crate::provider_runtime::types::ProviderImageAttachment;

/// One prompt waiting in the queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrompt {
    /// A stable identity, used to remove, reorder and track the prompt.
    pub id: String,
    /// The text shown in the transcript and in the queue.
    pub display: String,
    /// The text handed to the provider.
    pub submitted: String,
    pub images: Vec<ProviderImageAttachment>,
    pub created_at: Millis,
}

/// A queued prompt with a fresh random identity, stamped with the current time.
pub fn queued_prompt(
    display: &str,
    submitted: &str,
    images: &[ProviderImageAttachment],
    clock: &dyn Clock,
) -> QueuedPrompt {
    QueuedPrompt {
        id: uuid::Uuid::new_v4().to_string(),
        display: display.to_string(),
        submitted: submitted.to_string(),
        images: images.to_vec(),
        created_at: clock.now_ms(),
    }
}

/// First-in, first-out queue of prompts waiting for the active run to finish.
///
/// Draining happens one prompt at a time and in steps, because getting ready (waiting for the
/// previous run to shut down) and starting a prompt both take time:
///
/// 1. [`PromptQueue::begin_drain`] claims the queue; a second drain is refused until this one
///    ends.
/// 2. Once ready, [`PromptQueue::next_to_start`] rechecks the pause and the order, which may
///    have changed meanwhile, and hands out the first prompt; [`PromptQueue::abort_drain`]
///    ends the drain instead when getting ready failed.
/// 3. [`PromptQueue::finish_start`] reports whether the start was accepted. An accepted
///    prompt leaves the queue; a refused or failed start pauses the queue, so the user decides
///    what runs next.
///
/// [`PromptQueue::drain`] runs all three steps at once. [`PromptQueue::restore`] also pauses
/// the queue until it is unpaused.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PromptQueue {
    /// The waiting prompts, first to run first.
    pub items: Vec<QueuedPrompt>,
    /// While set, draining starts nothing; the user decides what runs next.
    pub paused: bool,
    dispatching: bool,
    starting: Option<String>,
}

impl PromptQueue {
    /// An empty, running queue.
    pub fn new() -> PromptQueue {
        PromptQueue::default()
    }

    /// Adds a prompt at the end.
    pub fn push(&mut self, item: QueuedPrompt) {
        self.items.push(item);
    }

    /// Removes the prompt with `id`, if it is queued.
    pub fn remove(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
    }

    /// Moves the prompt with `id` by `direction` places (-1 up, +1 down). Does nothing when it
    /// is not queued or would leave the queue.
    pub fn move_by(&mut self, id: &str, direction: i64) {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return;
        };
        let next = index as i64 + direction;
        if next < 0 || next >= self.items.len() as i64 {
            return;
        }
        self.items.swap(index, next as usize);
    }

    /// Replaces the queue's contents, as when a saved snapshot is restored, and pauses it.
    pub fn restore(&mut self, items: Vec<QueuedPrompt>) {
        self.items = items;
        self.paused = true;
    }

    /// Whether a drain is in progress.
    pub fn is_draining(&self) -> bool {
        self.dispatching
    }

    /// Claims the queue for one drain. Returns false, and claims nothing, when the queue is
    /// paused, empty or already being drained.
    pub fn begin_drain(&mut self) -> bool {
        if self.paused || self.dispatching || self.items.is_empty() {
            return false;
        }
        self.dispatching = true;
        true
    }

    /// Ends a claimed drain without starting anything, as when getting ready failed.
    pub fn abort_drain(&mut self) {
        self.dispatching = false;
        self.starting = None;
    }

    /// Ends a claimed drain because getting ready or starting failed, and pauses the queue.
    pub fn fail_drain(&mut self) {
        self.paused = true;
        self.abort_drain();
    }

    /// The prompt to start now, checked again after getting ready: `None`, which also ends
    /// the drain, when the queue was paused or emptied meanwhile.
    pub fn next_to_start(&mut self) -> Option<QueuedPrompt> {
        if !self.dispatching {
            return None;
        }
        if self.paused {
            self.abort_drain();
            return None;
        }
        let Some(item) = self.items.first().cloned() else {
            self.abort_drain();
            return None;
        };
        self.starting = Some(item.id.clone());
        Some(item)
    }

    /// Ends the drain with the outcome of starting the prompt [`PromptQueue::next_to_start`]
    /// handed out: an accepted prompt leaves the queue, wherever it now is; otherwise the
    /// queue pauses. Returns `accepted`.
    pub fn finish_start(&mut self, accepted: bool) -> bool {
        let started = self.starting.take();
        self.dispatching = false;
        match started {
            Some(id) if accepted => {
                self.remove(&id);
                true
            }
            Some(_) => {
                self.paused = true;
                false
            }
            None => false,
        }
    }

    /// Starts the first queued prompt when the queue is running, in one call.
    ///
    /// `ready` is checked after the drain is claimed, so a cancel or `/clear` while waiting
    /// can still stop it. `start` returns whether it accepted the prompt. An error from either
    /// pauses the queue and is returned. Returns whether a prompt was started.
    pub fn drain<E>(
        &mut self,
        ready: Option<&mut dyn FnMut() -> Result<bool, E>>,
        start: impl FnOnce(&QueuedPrompt) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if !self.begin_drain() {
            return Ok(false);
        }
        if let Some(ready) = ready {
            match ready() {
                Ok(true) => {}
                Ok(false) => {
                    self.abort_drain();
                    return Ok(false);
                }
                Err(error) => {
                    self.fail_drain();
                    return Err(error);
                }
            }
        }
        let Some(item) = self.next_to_start() else {
            return Ok(false);
        };
        match start(&item) {
            Ok(accepted) => Ok(self.finish_start(accepted)),
            Err(error) => {
                self.fail_drain();
                Err(error)
            }
        }
    }
}
