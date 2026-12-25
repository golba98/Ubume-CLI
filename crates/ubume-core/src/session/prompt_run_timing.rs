//! When a prompt was submitted, on the wall clock (for display and saving) and on the
//! monotonic clock (for elapsed times that a wall-clock change cannot disturb). The app takes
//! one per submission and keeps the latest with the active run.

use std::time::Instant;

use crate::clock::{Clock, Millis};

/// The instant a prompt was submitted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PromptRunTiming {
    /// Milliseconds since the Unix epoch.
    pub submit_epoch_ms: Millis,
    /// The monotonic reading at submission.
    pub submit_instant: Instant,
}

impl PromptRunTiming {
    /// Milliseconds from submission to `now`, a monotonic reading; zero when `now` is earlier.
    pub fn elapsed_ms(&self, now: Instant) -> Millis {
        now.saturating_duration_since(self.submit_instant)
            .as_secs_f64()
            * 1000.0
    }
}

/// Reads `clock` as the timing of a prompt submitted now.
pub fn create_prompt_run_timing(clock: &dyn Clock) -> PromptRunTiming {
    PromptRunTiming {
        submit_epoch_ms: clock.now_ms(),
        submit_instant: clock.instant(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clock::ManualClock;

    #[test]
    fn a_timing_records_both_clocks_and_measures_elapsed_time() {
        let clock = ManualClock::new(1_700_000_000_000.0);
        let timing = create_prompt_run_timing(&clock);
        assert_eq!(timing.submit_epoch_ms, 1_700_000_000_000.0);
        clock.advance(Duration::from_millis(1_250));
        // A wall-clock change does not move elapsed time.
        clock.set_now_ms(5.0);
        assert_eq!(timing.elapsed_ms(clock.instant()), 1_250.0);
        assert_eq!(timing.elapsed_ms(timing.submit_instant), 0.0);
    }
}
