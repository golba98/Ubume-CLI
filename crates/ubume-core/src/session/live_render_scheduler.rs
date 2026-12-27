//! Batching for streaming updates.
//!
//! Provider streams can emit hundreds of updates a second; drawing each one would thrash the
//! screen. [`LiveRenderScheduler`] coalesces them into flushes: consecutive reply or plan
//! deltas merge into one pending chunk, and same-id progress, tool and file updates replace
//! their pending predecessor, so a flush applies the latest state without losing order.
//! Reply text flushes sooner than progress-only batches to keep typing responsive.
//!
//! The scheduler owns no timer. After an update is queued it names a deadline
//! ([`LiveRenderScheduler::next_deadline`]); the caller polls it with a clock and applies the
//! batch it returns.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use ubume_text::js;

use crate::clock::Clock;
use crate::perf::render_debug;
use crate::providers::types::BackendProgressUpdate;
use crate::session::chat_lifecycle::{fields, spread_tool_activity};
use crate::session::types::RunToolActivity;
use crate::workspace::types::RunFileActivity;

/// One streamed change to the running turn, as queued for the next flush.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum LiveRenderUpdate {
    /// Reply text.
    Assistant { chunk: String },
    /// Plan text.
    Plan { chunk: String },
    /// The latest full text of one progress item.
    Progress { update: BackendProgressUpdate },
    /// File changes seen in the workspace.
    Activity { activity: Vec<RunFileActivity> },
    /// A tool starting, changing or finishing.
    Tool { activity: RunToolActivity },
}

impl LiveRenderUpdate {
    /// The reference's `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            LiveRenderUpdate::Assistant { .. } => "assistant",
            LiveRenderUpdate::Plan { .. } => "plan",
            LiveRenderUpdate::Progress { .. } => "progress",
            LiveRenderUpdate::Activity { .. } => "activity",
            LiveRenderUpdate::Tool { .. } => "tool",
        }
    }
}

/// Counters for diagnostics: how many updates arrived and how evenly they were flushed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveRenderSchedulerStats {
    /// Updates queued so far.
    pub provider_events: u64,
    /// Batches handed out so far.
    pub flushes: u64,
    /// Rounded mean time between consecutive flushes, in milliseconds.
    pub average_flush_interval_ms: f64,
    /// Longest time between consecutive flushes, in milliseconds.
    pub max_flush_interval_ms: f64,
}

/// Merges `update` into the pending batch. Returns whether it was reply or plan text.
fn merge_live_render_update(updates: &mut Vec<LiveRenderUpdate>, update: LiveRenderUpdate) -> bool {
    match update {
        LiveRenderUpdate::Assistant { chunk } => {
            match updates.last_mut() {
                Some(LiveRenderUpdate::Assistant { chunk: previous }) => previous.push_str(&chunk),
                _ => updates.push(LiveRenderUpdate::Assistant { chunk }),
            }
            true
        }
        LiveRenderUpdate::Plan { chunk } => {
            match updates.last_mut() {
                Some(LiveRenderUpdate::Plan { chunk: previous }) => previous.push_str(&chunk),
                _ => updates.push(LiveRenderUpdate::Plan { chunk }),
            }
            true
        }
        LiveRenderUpdate::Progress { update } => {
            let index = updates.iter().rposition(|pending| {
                matches!(pending, LiveRenderUpdate::Progress { update: previous } if previous.id == update.id)
            });
            match index {
                Some(index) => updates[index] = LiveRenderUpdate::Progress { update },
                None => updates.push(LiveRenderUpdate::Progress { update }),
            }
            false
        }
        LiveRenderUpdate::Tool { activity } => {
            let found =
                updates
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(index, pending)| match pending {
                        LiveRenderUpdate::Tool { activity: previous }
                            if previous.id == activity.id =>
                        {
                            Some((index, spread_tool_activity(previous, &activity)))
                        }
                        _ => None,
                    });
            match found {
                Some((index, merged)) => {
                    updates[index] = LiveRenderUpdate::Tool { activity: merged }
                }
                None => updates.push(LiveRenderUpdate::Tool { activity }),
            }
            false
        }
        LiveRenderUpdate::Activity { activity } => {
            let pending = updates.iter_mut().rev().find_map(|pending| match pending {
                LiveRenderUpdate::Activity { activity } => Some(activity),
                _ => None,
            });
            match pending {
                Some(pending) => pending.extend(activity),
                None => updates.push(LiveRenderUpdate::Activity { activity }),
            }
            false
        }
    }
}

/// Coalesces streaming updates into timed flushes.
#[derive(Debug, Clone)]
pub struct LiveRenderScheduler {
    assistant_flush: Duration,
    progress_only_flush: Duration,
    pending: Vec<LiveRenderUpdate>,
    has_pending_assistant_delta: bool,
    deadline: Option<Instant>,
    provider_events: u64,
    flushes: u64,
    total_flush_interval_ms: f64,
    max_flush_interval_ms: f64,
    last_flush: Option<Instant>,
}

impl LiveRenderScheduler {
    /// A scheduler that flushes `assistant_flush_ms` after the first queued update when the
    /// batch holds reply or plan text by then, and `progress_only_flush_ms` after it
    /// otherwise.
    pub fn new(assistant_flush_ms: u64, progress_only_flush_ms: u64) -> LiveRenderScheduler {
        LiveRenderScheduler {
            assistant_flush: Duration::from_millis(assistant_flush_ms),
            progress_only_flush: Duration::from_millis(progress_only_flush_ms),
            pending: Vec::new(),
            has_pending_assistant_delta: false,
            deadline: None,
            provider_events: 0,
            flushes: 0,
            total_flush_interval_ms: 0.0,
            max_flush_interval_ms: 0.0,
            last_flush: None,
        }
    }

    /// Queues an update. The first update after a flush sets the deadline: its kind picks
    /// the delay, and later updates do not move it.
    pub fn enqueue(&mut self, update: LiveRenderUpdate, clock: &dyn Clock) {
        self.provider_events += 1;
        let added_assistant = merge_live_render_update(&mut self.pending, update);
        self.has_pending_assistant_delta |= added_assistant;
        if self.deadline.is_none() {
            let delay = if self.has_pending_assistant_delta {
                self.assistant_flush
            } else {
                self.progress_only_flush
            };
            self.deadline = Some(clock.instant() + delay);
        }
    }

    /// When the pending batch is due, if anything is pending.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The pending batch once its deadline has passed; `None` before that.
    pub fn poll(&mut self, clock: &dyn Clock) -> Option<Vec<LiveRenderUpdate>> {
        match self.deadline {
            Some(deadline) if clock.instant() >= deadline => self.flush_now(clock),
            _ => None,
        }
    }

    /// The pending batch now, whatever the deadline, for example before a run is finalized.
    /// `None` when nothing is pending. The deadline is cleared either way.
    pub fn flush_now(&mut self, clock: &dyn Clock) -> Option<Vec<LiveRenderUpdate>> {
        self.deadline = None;
        self.has_pending_assistant_delta = false;
        if self.pending.is_empty() {
            return None;
        }
        let updates = std::mem::take(&mut self.pending);
        let started_at = clock.instant();
        self.flushes += 1;
        if let Some(last) = self.last_flush {
            let elapsed = started_at.saturating_duration_since(last).as_secs_f64() * 1000.0;
            let interval = js::round(elapsed).max(0.0);
            self.total_flush_interval_ms += interval;
            self.max_flush_interval_ms = self.max_flush_interval_ms.max(interval);
        }
        self.last_flush = Some(started_at);
        render_debug::trace_scheduler_flush(|| {
            let count = |name: &str| {
                updates
                    .iter()
                    .filter(|update| update.type_name() == name)
                    .count()
            };
            let streaming = count("assistant") + count("plan") > 0;
            // The batch is applied by the caller after this returns, so the time spent
            // applying it is not part of this record.
            fields(serde_json::json!({
                "reason": if streaming { "stream" } else { "progress" },
                "updates": updates.len(),
                "assistantChunks": count("assistant"),
                "progressUpdates": count("progress"),
                "toolUpdates": count("tool"),
                "activityUpdates": count("activity"),
                "durationMs": 0,
            }))
        });
        Some(updates)
    }

    /// Drops everything pending and the deadline.
    pub fn cancel(&mut self) {
        self.deadline = None;
        self.pending.clear();
        self.has_pending_assistant_delta = false;
    }

    /// Whether any update is waiting for a flush.
    pub fn has_pending_updates(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The diagnostic counters so far.
    pub fn stats(&self) -> LiveRenderSchedulerStats {
        let interval_count = self.flushes.saturating_sub(1);
        LiveRenderSchedulerStats {
            provider_events: self.provider_events,
            flushes: self.flushes,
            average_flush_interval_ms: if interval_count > 0 {
                js::round(self.total_flush_interval_ms / interval_count as f64)
            } else {
                0.0
            },
            max_flush_interval_ms: self.max_flush_interval_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::types::{RunProgressSource, ToolStatus};
    use ubume_json::Tri;

    fn progress(id: &str, text: &str) -> LiveRenderUpdate {
        LiveRenderUpdate::Progress {
            update: BackendProgressUpdate {
                id: id.into(),
                source: RunProgressSource::Reasoning,
                text: text.into(),
            },
        }
    }

    fn tool(id: &str, completed: bool) -> LiveRenderUpdate {
        LiveRenderUpdate::Tool {
            activity: RunToolActivity {
                authorization: None,
                id: id.into(),
                command: "Get-Content README.md".into(),
                status: if completed {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Running
                },
                started_at: 1.0,
                completed_at: if completed {
                    Tri::Value(2.0)
                } else {
                    Tri::Absent
                },
                summary: Tri::Absent,
                output: None,
                output_truncated: None,
                stream_seq: None,
                details: Default::default(),
            },
        }
    }

    fn assistant(chunk: &str) -> LiveRenderUpdate {
        LiveRenderUpdate::Assistant {
            chunk: chunk.into(),
        }
    }

    fn types(updates: &[LiveRenderUpdate]) -> Vec<&'static str> {
        updates.iter().map(LiveRenderUpdate::type_name).collect()
    }

    fn delay(scheduler: &LiveRenderScheduler, clock: &ManualClock) -> Option<Duration> {
        scheduler
            .next_deadline()
            .map(|deadline| deadline - clock.instant())
    }

    #[test]
    fn coalesces_adjacent_assistant_chunks_at_the_cadence_flush() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 50);
        scheduler.enqueue(assistant("Hello"), &clock);
        scheduler.enqueue(assistant(", world"), &clock);

        assert_eq!(delay(&scheduler, &clock), Some(Duration::from_millis(50)));
        assert_eq!(scheduler.poll(&clock), None);
        clock.advance(Duration::from_millis(50));
        assert_eq!(
            scheduler.poll(&clock),
            Some(vec![assistant("Hello, world")])
        );
    }

    #[test]
    fn first_progress_only_update_waits_for_the_progress_cadence() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 50);
        scheduler.enqueue(tool("t1", false), &clock);

        assert_eq!(delay(&scheduler, &clock), Some(Duration::from_millis(50)));
        clock.advance(Duration::from_millis(49));
        assert_eq!(scheduler.poll(&clock), None);
        clock.advance(Duration::from_millis(1));
        let flushed = scheduler.poll(&clock).expect("due");
        assert_eq!(types(&flushed), ["tool"]);
    }

    #[test]
    fn preserves_event_order_while_keeping_only_the_latest_same_id_progress_update() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 50);
        scheduler.enqueue(progress("p1", "Thinking"), &clock);
        scheduler.enqueue(tool("t1", false), &clock);
        scheduler.enqueue(assistant("First"), &clock);
        scheduler.enqueue(assistant(" segment"), &clock);
        scheduler.enqueue(progress("p1", "Thinking harder"), &clock);
        let flushed = scheduler.flush_now(&clock).expect("pending");

        assert_eq!(types(&flushed), ["progress", "tool", "assistant"]);
        assert_eq!(flushed[2], assistant("First segment"));
        assert_eq!(flushed[0], progress("p1", "Thinking harder"));
    }

    #[test]
    fn coalesces_repeated_keyed_progress_and_tool_updates_across_a_noisy_flush_window() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 175);
        scheduler.enqueue(progress("p1", "Reading file 1"), &clock);
        scheduler.enqueue(tool("t1", false), &clock);
        scheduler.enqueue(progress("p1", "Reading file 2"), &clock);
        scheduler.enqueue(tool("t1", true), &clock);
        scheduler.enqueue(progress("p2", "Listing files"), &clock);
        let flushed = scheduler.flush_now(&clock).expect("pending");

        assert_eq!(types(&flushed), ["progress", "tool", "progress"]);
        assert_eq!(flushed[0], progress("p1", "Reading file 2"));
        let LiveRenderUpdate::Tool { activity } = &flushed[1] else {
            panic!("a tool update");
        };
        assert_eq!(activity.status, ToolStatus::Completed);
    }

    #[test]
    fn records_scheduler_flush_diagnostics() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 175);
        scheduler.enqueue(progress("p1", "Listing files"), &clock);
        assert_eq!(scheduler.stats().provider_events, 1);
        assert_eq!(delay(&scheduler, &clock), Some(Duration::from_millis(175)));
        clock.advance(Duration::from_millis(175));
        assert!(scheduler.poll(&clock).is_some());

        scheduler.enqueue(assistant("hello"), &clock);
        assert_eq!(delay(&scheduler, &clock), Some(Duration::from_millis(50)));
        clock.advance(Duration::from_millis(50));
        assert!(scheduler.poll(&clock).is_some());

        let stats = scheduler.stats();
        assert_eq!(stats.provider_events, 2);
        assert_eq!(stats.flushes, 2);
        assert_eq!(stats.max_flush_interval_ms, 50.0);
        assert_eq!(stats.average_flush_interval_ms, 50.0);
    }

    #[test]
    fn an_update_queued_while_a_batch_is_applied_goes_out_in_its_own_batch() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 50);
        scheduler.enqueue(assistant("first"), &clock);
        let first = scheduler.flush_now(&clock).expect("pending");
        scheduler.enqueue(assistant("queued during flush"), &clock);
        let second = scheduler.flush_now(&clock).expect("pending");

        assert_eq!(first, [assistant("first")]);
        assert_eq!(second, [assistant("queued during flush")]);
    }

    #[test]
    fn flush_now_drains_queued_updates_before_finalization() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 50);
        scheduler.enqueue(assistant("final chunk"), &clock);

        assert_eq!(
            scheduler.flush_now(&clock).map(|batch| batch.len()),
            Some(1)
        );
        assert!(!scheduler.has_pending_updates());
        assert_eq!(scheduler.next_deadline(), None);
        clock.advance(Duration::from_millis(50));
        assert_eq!(scheduler.poll(&clock), None);
        assert_eq!(scheduler.stats().flushes, 1);
    }

    #[test]
    fn a_later_reply_chunk_does_not_shorten_a_progress_deadline() {
        let clock = ManualClock::new(0.0);
        let mut scheduler = LiveRenderScheduler::new(50, 175);
        scheduler.enqueue(progress("p1", "x"), &clock);
        scheduler.enqueue(assistant("y"), &clock);
        assert_eq!(delay(&scheduler, &clock), Some(Duration::from_millis(175)));
        scheduler.cancel();
        assert!(!scheduler.has_pending_updates());
        assert_eq!(scheduler.next_deadline(), None);
        assert_eq!(scheduler.flush_now(&clock), None);
    }
}
