//! Port of `src/app/run/shellLineBatcher.ts`: batches shell output lines so a chatty command
//! produces one transcript update per flush interval instead of one per line.
//!
//! The batcher owns no timer. After a line is queued it names a deadline
//! ([`ShellLineBatcher::next_deadline`]); the caller arms a timer for it and calls
//! [`ShellLineBatcher::flush`] when it fires.

use std::time::{Duration, Instant};

use ubume_core::clock::Clock;

use super::prompt_run_prep::LIVE_UPDATE_FLUSH_MS;

/// Which output stream lines came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Lines collected for one flush, per stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineBatch {
    pub stdout: Vec<String>,
    pub stderr: Vec<String>,
}

/// Collects stdout and stderr lines and hands them out together at most once per
/// [`LIVE_UPDATE_FLUSH_MS`]. [`flush`](ShellLineBatcher::flush) gives them at once (and
/// nothing when nothing is pending); [`cancel`](ShellLineBatcher::cancel) drops them.
#[derive(Debug, Default)]
pub struct ShellLineBatcher {
    pending: LineBatch,
    deadline: Option<Instant>,
}

impl ShellLineBatcher {
    /// A batcher with nothing pending.
    pub fn new() -> ShellLineBatcher {
        ShellLineBatcher::default()
    }

    /// Adds lines. The first lines after a flush start the interval; later ones do not move
    /// it.
    pub fn enqueue(&mut self, stream: Stream, lines: Vec<String>, clock: &dyn Clock) {
        match stream {
            Stream::Stdout => self.pending.stdout.extend(lines),
            Stream::Stderr => self.pending.stderr.extend(lines),
        }
        if self.deadline.is_none() {
            self.deadline = Some(clock.instant() + Duration::from_millis(LIVE_UPDATE_FLUSH_MS));
        }
    }

    /// When the pending lines are due, if there are any.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The pending lines now, or `None` when there are none.
    pub fn flush(&mut self) -> Option<LineBatch> {
        self.deadline = None;
        let batch = std::mem::take(&mut self.pending);
        if batch.stdout.is_empty() && batch.stderr.is_empty() {
            return None;
        }
        Some(batch)
    }

    /// Drops the pending lines and the deadline without emitting them.
    pub fn cancel(&mut self) {
        self.deadline = None;
        self.pending = LineBatch::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::clock::ManualClock;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn batches_lines_per_stream_and_flushes_once() {
        let clock = ManualClock::new(0.0);
        let mut batcher = ShellLineBatcher::new();
        batcher.enqueue(Stream::Stdout, lines(&["a"]), &clock);
        batcher.enqueue(Stream::Stderr, lines(&["e"]), &clock);
        batcher.enqueue(Stream::Stdout, lines(&["b"]), &clock);
        assert_eq!(
            batcher.next_deadline(),
            Some(clock.instant() + Duration::from_millis(LIVE_UPDATE_FLUSH_MS))
        );
        let batch = batcher.flush().expect("something pending");
        assert_eq!(batch.stdout, lines(&["a", "b"]));
        assert_eq!(batch.stderr, lines(&["e"]));
        assert_eq!(batcher.flush(), None, "an empty flush emits nothing");
        assert_eq!(batcher.next_deadline(), None);

        batcher.enqueue(Stream::Stdout, lines(&["c"]), &clock);
        assert_eq!(batcher.flush().expect("pending").stdout, lines(&["c"]));
    }

    #[test]
    fn cancel_drops_the_pending_lines_and_the_deadline() {
        let clock = ManualClock::new(0.0);
        let mut batcher = ShellLineBatcher::new();
        batcher.enqueue(Stream::Stdout, lines(&["d"]), &clock);
        batcher.cancel();
        assert_eq!(batcher.next_deadline(), None);
        assert_eq!(batcher.flush(), None);
    }

    #[test]
    fn large_line_batches_survive_and_cancellation_releases_pending_output() {
        let clock = ManualClock::new(0.0);
        let mut batcher = ShellLineBatcher::new();
        let many: Vec<String> = (0..200_000).map(|index| index.to_string()).collect();
        batcher.enqueue(Stream::Stdout, many.clone(), &clock);
        assert_eq!(batcher.flush().expect("pending").stdout, many);
        batcher.enqueue(Stream::Stdout, lines(&["canceled"]), &clock);
        batcher.cancel();
        assert_eq!(batcher.flush(), None);
    }
}
