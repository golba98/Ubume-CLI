//! Resize coalescing: act on the first notification at once, then at most once per interval
//! with the latest size. A port of the reference's `resizeScheduler.ts`, driven by deadlines
//! instead of timers.

use std::time::{Duration, Instant};

/// One frame at 60 Hz.
pub const RESIZE_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Debug)]
pub struct ResizeCoalescer {
    interval: Duration,
    /// When the current quiet interval ends.
    deadline: Option<Instant>,
    /// A notification arrived during the interval.
    pending: bool,
}

impl Default for ResizeCoalescer {
    fn default() -> Self {
        Self::new(RESIZE_INTERVAL)
    }
}

impl ResizeCoalescer {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            deadline: None,
            pending: false,
        }
    }

    /// A resize notification. Returns `true` when the caller should apply the size now.
    pub fn request(&mut self, now: Instant) -> bool {
        if self.deadline.is_some() {
            self.pending = true;
            return false;
        }
        self.deadline = Some(now + self.interval);
        true
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The interval ended. Returns `true` when a notification arrived meanwhile and the
    /// caller should apply the latest size now.
    pub fn on_deadline(&mut self, now: Instant) -> bool {
        match self.deadline {
            Some(deadline) if now >= deadline => {}
            _ => return false,
        }
        self.deadline = None;
        if !self.pending {
            return false;
        }
        self.pending = false;
        self.deadline = Some(now + self.interval);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_update_then_one_per_interval_with_the_latest() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut coalescer = ResizeCoalescer::default();

        assert!(
            coalescer.request(at(0)),
            "the first notification applies at once"
        );
        assert!(!coalescer.request(at(3)));
        assert!(!coalescer.request(at(9)));
        assert_eq!(coalescer.next_deadline(), Some(at(16)));
        assert!(!coalescer.on_deadline(at(15)), "not due yet");
        assert!(
            coalescer.on_deadline(at(16)),
            "the burst collapses into one trailing update"
        );

        // The trailing update opens a new interval; with nothing pending it just closes.
        assert_eq!(coalescer.next_deadline(), Some(at(32)));
        assert!(!coalescer.on_deadline(at(32)));
        assert_eq!(coalescer.next_deadline(), None);
        assert!(
            coalescer.request(at(40)),
            "idle again, so the next one is leading"
        );
    }
}
