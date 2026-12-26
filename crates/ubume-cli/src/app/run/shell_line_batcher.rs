//! Port of `src/app/run/shellLineBatcher.ts`: batches shell output lines so a chatty command
//! produces one transcript update per flush interval instead of one per line.
//!
//! The batcher owns no timer. After a line is queued it names a deadline
//! ([`ShellLineBatcher::next_deadline`]); the caller arms a timer for it and calls
//! [`ShellLineBatcher::flush`] when it fires.
//!
//! The threads that read a command fill it and the application empties it, so what a command
//! prints without end is thinned out here and never waits in the application's queue.

use std::time::{Duration, Instant};

use ubume_core::clock::Clock;
use ubume_core::session::shell_output::keep_last_lines;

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
    /// How many lines before these were too many to keep.
    pub earlier: u64,
}

/// Collects stdout and stderr lines, the last ones when there are too many, and hands them
/// out together at most once per [`LIVE_UPDATE_FLUSH_MS`]. [`flush`](ShellLineBatcher::flush)
/// gives them at once (and nothing when nothing is pending);
/// [`cancel`](ShellLineBatcher::cancel) drops them and all that come after.
#[derive(Debug, Default)]
pub struct ShellLineBatcher {
    pending: LineBatch,
    deadline: Option<Instant>,
    canceled: bool,
    seen: u64,
}

impl ShellLineBatcher {
    /// A batcher with nothing pending.
    pub fn new() -> ShellLineBatcher {
        ShellLineBatcher::default()
    }

    /// Adds lines. The first lines after a flush start the interval; later ones do not move
    /// it. Returns whether these did, so that somebody has to wait for the deadline.
    pub fn enqueue(&mut self, stream: Stream, lines: Vec<String>, clock: &dyn Clock) -> bool {
        if self.canceled {
            return false;
        }
        self.seen += lines.len() as u64;
        let pending = match stream {
            Stream::Stdout => &mut self.pending.stdout,
            Stream::Stderr => &mut self.pending.stderr,
        };
        pending.extend(lines);
        self.pending.earlier += keep_last_lines(pending);
        if self.deadline.is_some() {
            return false;
        }
        self.deadline = Some(clock.instant() + Duration::from_millis(LIVE_UPDATE_FLUSH_MS));
        true
    }

    /// How many lines have come in so far.
    pub fn seen(&self) -> u64 {
        self.seen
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

    /// Drops the pending lines and the deadline without emitting them, and what still comes.
    pub fn cancel(&mut self) {
        self.canceled = true;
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
        // The command may print until it has ended.
        assert!(!batcher.enqueue(Stream::Stdout, lines(&["e"]), &clock));
        assert_eq!(batcher.next_deadline(), None);
        assert_eq!(batcher.flush(), None);
    }

    #[test]
    fn only_the_first_lines_of_a_flush_need_a_timer() {
        let clock = ManualClock::new(0.0);
        let mut batcher = ShellLineBatcher::new();
        assert!(batcher.enqueue(Stream::Stdout, lines(&["a"]), &clock));
        assert!(!batcher.enqueue(Stream::Stderr, lines(&["b"]), &clock));
        batcher.flush();
        assert!(batcher.enqueue(Stream::Stdout, lines(&["c"]), &clock));
        assert_eq!(batcher.seen(), 3);
    }

    #[test]
    fn large_line_batches_keep_their_end_and_cancellation_releases_pending_output() {
        let clock = ManualClock::new(0.0);
        let mut batcher = ShellLineBatcher::new();
        let many: Vec<String> = (0..200_000).map(|index| index.to_string()).collect();
        for part in many.chunks(1000) {
            batcher.enqueue(Stream::Stdout, part.to_vec(), &clock);
        }
        let batch = batcher.flush().expect("pending");
        assert_eq!(batch.earlier, 190_000);
        assert_eq!(batch.stdout, many[190_000..]);
        batcher.enqueue(Stream::Stdout, lines(&["canceled"]), &clock);
        batcher.cancel();
        assert_eq!(batcher.flush(), None);
    }
}
