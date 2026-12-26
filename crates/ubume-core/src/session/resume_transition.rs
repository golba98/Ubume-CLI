//! One session switch at a time. A switch is prepared (and may be canceled while it is),
//! then committed and finished; only the switch that began can commit or finish, so a stale
//! preparation can never take over the screen.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::cancel::CancelToken;

crate::string_enum! {
    /// Where the current session switch stands.
    pub enum ResumePhase {
        Idle = "idle",
        Preparing = "preparing",
        Committing = "committing",
        Handoff = "handoff",
    }
}

struct Inner {
    generation: u64,
    token: Option<CancelToken>,
    phase: ResumePhase,
}

/// Guards session switches. Clones share one guard.
#[derive(Clone)]
pub struct ResumeTransition {
    inner: Arc<Mutex<Inner>>,
}

impl Default for ResumeTransition {
    fn default() -> ResumeTransition {
        ResumeTransition::new()
    }
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ResumeTransition {
    /// A guard with no switch in progress.
    pub fn new() -> ResumeTransition {
        ResumeTransition {
            inner: Arc::new(Mutex::new(Inner {
                generation: 0,
                token: None,
                phase: ResumePhase::Idle,
            })),
        }
    }

    /// Where the current switch stands.
    pub fn phase(&self) -> ResumePhase {
        lock(&self.inner).phase
    }

    /// Starts preparing a switch. Fails while another switch is in progress.
    pub fn begin(&self) -> Result<ResumeSwitch, String> {
        let mut inner = lock(&self.inner);
        if inner.phase != ResumePhase::Idle {
            return Err("A session switch is already in progress.".to_string());
        }
        let token = CancelToken::new();
        inner.token = Some(token.clone());
        inner.generation += 1;
        inner.phase = ResumePhase::Preparing;
        Ok(ResumeSwitch {
            inner: Arc::clone(&self.inner),
            generation: inner.generation,
            signal: token,
        })
    }

    /// Cancels the switch being prepared. Returns false, and does nothing, once the switch is
    /// committing or when there is none.
    pub fn cancel(&self) -> bool {
        let token = {
            let inner = lock(&self.inner);
            if inner.phase != ResumePhase::Preparing {
                return false;
            }
            inner.token.clone()
        };
        if let Some(token) = token {
            token.cancel();
        }
        true
    }
}

/// The switch a [`ResumeTransition::begin`] call started.
pub struct ResumeSwitch {
    inner: Arc<Mutex<Inner>>,
    generation: u64,
    signal: CancelToken,
}

impl ResumeSwitch {
    /// Canceled when the switch is canceled during preparation.
    pub fn signal(&self) -> &CancelToken {
        &self.signal
    }

    /// Whether this switch is still the current one and has not been canceled.
    pub fn is_current(&self) -> bool {
        lock(&self.inner).generation == self.generation && !self.signal.is_cancelled()
    }

    /// Moves the switch past the point where it can be canceled: to `handoff` when another
    /// part of the app finishes it, else to `committing`. Fails when the switch was canceled
    /// or replaced.
    pub fn commit(&self, handoff: bool) -> Result<(), String> {
        let mut inner = lock(&self.inner);
        if inner.generation != self.generation || self.signal.is_cancelled() {
            return Err("Session switch canceled.".to_string());
        }
        inner.phase = if handoff {
            ResumePhase::Handoff
        } else {
            ResumePhase::Committing
        };
        Ok(())
    }

    /// Ends the switch, so another can begin. Does nothing when a newer switch has begun.
    pub fn finish(&self) {
        let mut inner = lock(&self.inner);
        if inner.generation == self.generation {
            inner.token = None;
            inner.phase = ResumePhase::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_switch_runs_at_a_time() {
        let transition = ResumeTransition::new();
        assert_eq!(transition.phase(), ResumePhase::Idle);
        let switch = transition.begin().unwrap();
        assert_eq!(transition.phase(), ResumePhase::Preparing);
        assert_eq!(
            transition.begin().err().as_deref(),
            Some("A session switch is already in progress.")
        );
        assert!(switch.is_current());
        switch.commit(false).unwrap();
        assert_eq!(transition.phase(), ResumePhase::Committing);
        // Committing switches cannot be canceled.
        assert!(!transition.cancel());
        switch.finish();
        assert_eq!(transition.phase(), ResumePhase::Idle);
        assert!(!transition.cancel());
    }

    #[test]
    fn a_canceled_switch_cannot_commit_but_still_finishes() {
        let transition = ResumeTransition::new();
        let switch = transition.begin().unwrap();
        assert!(transition.cancel());
        assert!(switch.signal().is_cancelled());
        assert!(!switch.is_current());
        assert_eq!(
            switch.commit(true).err().as_deref(),
            Some("Session switch canceled.")
        );
        // The canceled switch still holds the guard until it finishes.
        assert_eq!(transition.phase(), ResumePhase::Preparing);
        assert!(transition.begin().is_err());
        switch.finish();
        let next = transition.begin().unwrap();
        next.commit(true).unwrap();
        assert_eq!(transition.phase(), ResumePhase::Handoff);
        // A stale switch neither commits nor finishes the newer one.
        assert!(!switch.is_current());
        assert!(switch.commit(false).is_err());
        switch.finish();
        assert_eq!(transition.phase(), ResumePhase::Handoff);
        next.finish();
        assert_eq!(transition.phase(), ResumePhase::Idle);
    }
}
