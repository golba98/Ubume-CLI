//! Time as an injected value, so reducers, timers and tests never read the system clock.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A JavaScript time value: milliseconds since the Unix epoch, or a length of time in
/// milliseconds. A double, as in the files the reference writes.
pub type Millis = f64;

/// A source of wall-clock and monotonic time.
pub trait Clock: Send + Sync {
    /// Whole milliseconds since the Unix epoch: `Date.now()`.
    fn now_ms(&self) -> Millis;

    /// A monotonic reading, for deadlines and elapsed time.
    fn instant(&self) -> Instant;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> Millis {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that moves only when told to. Clones share one time.
#[derive(Debug, Clone)]
pub struct ManualClock {
    start: Instant,
    state: Arc<Mutex<(Millis, Duration)>>,
}

impl ManualClock {
    /// A clock reading `now_ms` on the wall.
    pub fn new(now_ms: Millis) -> ManualClock {
        ManualClock {
            start: Instant::now(),
            state: Arc::new(Mutex::new((now_ms, Duration::ZERO))),
        }
    }

    /// Moves both readings forward.
    pub fn advance(&self, by: Duration) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.0 += by.as_secs_f64() * 1000.0;
        state.1 += by;
    }

    /// Sets the wall reading without moving the monotonic one, like a system clock change.
    pub fn set_now_ms(&self, now_ms: Millis) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0 = now_ms;
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> Millis {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .floor()
    }

    fn instant(&self) -> Instant {
        self.start
            + self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_clock_moves_only_when_advanced() {
        let clock = ManualClock::new(1_000.0);
        let shared = clock.clone();
        let before = clock.instant();
        assert_eq!(clock.now_ms(), 1_000.0);
        shared.advance(Duration::from_micros(2_500));
        assert_eq!(clock.now_ms(), 1_002.0);
        assert_eq!(clock.instant() - before, Duration::from_micros(2_500));
        clock.set_now_ms(5.0);
        assert_eq!(shared.now_ms(), 5.0);
        assert_eq!(clock.instant() - before, Duration::from_micros(2_500));
    }
}
