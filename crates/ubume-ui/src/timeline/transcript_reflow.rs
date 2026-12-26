//! Cooperative preparation of finished rows after a width change.
//!
//! Measuring a long conversation takes longer than a frame, so the rows are prepared in
//! slices between other work. [`ReflowJob`] is a plain state machine: the application loop
//! asks [`ReflowJob::next_deadline`] when the next slice is due, calls [`ReflowJob::step`]
//! then, and re-draws when a step reports [`ReflowProgress::Ready`]. Nothing owns a thread or
//! a timer. Dropping or [`cancel`](ReflowJob::cancel)ing a job discards what it prepared.
//! Provider and session state are never touched.

use std::collections::HashMap;

use ubume_core::Millis;
use ubume_core::clock::Clock;
use ubume_core::env::Env;
use ubume_json::{Object, Value};

use super::static_transcript_cache::StaticTranscriptBuildOptions;
use super::timeline_measure::{
    RenderTimelineItem, TimelineMeasureCaches, build_native_transcript_parts,
};
use crate::rows::{Row, TranscriptParts};

/// How long one slice may keep measuring, in milliseconds.
pub const DEFAULT_SLICE_MS: f64 = 4.0;

/// The delay between slices: a zero-millisecond timer of the reference runtime fires after at
/// least one millisecond.
const TIMER_DELAY_MS: f64 = 1.0;

/// Rows prepared ahead for a key, ready to replace the temporary tail.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptPreparation {
    /// The `width|verbose|workspace` key the parts were measured for.
    pub key: String,
    /// The items the parts were measured from.
    pub items: Vec<RenderTimelineItem>,
    /// The measured parts of every item, by item key.
    pub parts: HashMap<String, TranscriptParts>,
}

/// Reflow state shared across the remounts of one conversation. It survives a width change
/// (that is its point) and starts again at `/clear`.
#[derive(Debug, Clone, Default)]
pub struct TranscriptReflowState {
    /// The width the transcript was last measured at; `None` before the first measurement.
    pub width: Option<usize>,
    /// The key the transcript is currently wanted at.
    pub target: String,
    /// The number of the latest preparation request; an older one may not publish.
    pub request: u64,
    /// The last rows of finished history, shown fitted to the new width meanwhile.
    pub recent_rows: Vec<Row>,
    /// The finished preparation, once there is one.
    pub prepared: Option<TranscriptPreparation>,
}

impl TranscriptReflowState {
    /// An empty state.
    pub fn new() -> TranscriptReflowState {
        TranscriptReflowState::default()
    }
}

/// What one [`ReflowJob::step`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum ReflowProgress {
    /// The job was cancelled or already finished; nothing happened.
    Idle,
    /// One slice was measured; the next one is due at [`ReflowJob::next_deadline`].
    Measured {
        /// How many items are measured so far.
        items: usize,
    },
    /// Every item is measured; the parts by item key.
    Ready(HashMap<String, TranscriptParts>),
}

/// One preparation of every item's rows at one width. Each item is atomic: a slice measures
/// whole items until its time budget is used up, then yields.
#[derive(Debug)]
pub struct ReflowJob {
    items: Vec<RenderTimelineItem>,
    options: StaticTranscriptBuildOptions,
    slice_ms: f64,
    index: usize,
    parts: HashMap<String, TranscriptParts>,
    due_at: Option<Millis>,
}

impl ReflowJob {
    /// Starts a job at wall-clock reading `now`; the first slice is due almost immediately.
    pub fn new(
        items: Vec<RenderTimelineItem>,
        options: StaticTranscriptBuildOptions,
        slice_ms: f64,
        now: Millis,
    ) -> ReflowJob {
        ReflowJob {
            items,
            options,
            slice_ms,
            index: 0,
            parts: HashMap::new(),
            due_at: Some(now + TIMER_DELAY_MS),
        }
    }

    /// The items being prepared.
    pub fn items(&self) -> &[RenderTimelineItem] {
        &self.items
    }

    /// The options the items are measured with.
    pub fn options(&self) -> &StaticTranscriptBuildOptions {
        &self.options
    }

    /// When the next slice is due, or `None` once the job is finished or cancelled.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.due_at
    }

    /// Stops the job and drops everything it prepared.
    pub fn cancel(&mut self) {
        self.due_at = None;
        self.parts.clear();
    }

    /// Measures one slice with `build`, which turns one item into its parts.
    pub fn step_with(
        &mut self,
        clock: &dyn Clock,
        mut build: impl FnMut(&RenderTimelineItem) -> Result<TranscriptParts, String>,
    ) -> Result<ReflowProgress, String> {
        if self.due_at.is_none() {
            return Ok(ReflowProgress::Idle);
        }
        self.due_at = None;
        let started = clock.instant();
        while let Some(item) = self.items.get(self.index) {
            self.index += 1;
            let result = build(item)?;
            self.parts.insert(item.key().to_string(), result);
            let elapsed = clock.instant().saturating_duration_since(started);
            if self.index >= self.items.len() || elapsed.as_secs_f64() * 1000.0 >= self.slice_ms {
                break;
            }
        }
        let duration_ms = clock
            .instant()
            .saturating_duration_since(started)
            .as_secs_f64()
            * 1000.0;
        let (items, width) = (self.index, self.options.total_width);
        ubume_core::perf::resize_trace::trace_resize("historySlice", || {
            let mut fields = Object::new();
            fields.insert("durationMs".into(), Value::from(duration_ms));
            fields.insert("items".into(), Value::from(items));
            fields.insert("width".into(), Value::from(width));
            Some(fields)
        });
        if self.index < self.items.len() {
            self.due_at = Some(clock.now_ms() + TIMER_DELAY_MS);
            Ok(ReflowProgress::Measured { items: self.index })
        } else {
            Ok(ReflowProgress::Ready(std::mem::take(&mut self.parts)))
        }
    }

    /// [`step_with`](Self::step_with) measuring each item the way the transcript does.
    pub fn step(
        &mut self,
        clock: &dyn Clock,
        caches: &mut TimelineMeasureCaches,
        env: &Env,
    ) -> Result<ReflowProgress, String> {
        let options = self.options.clone();
        self.step_with(clock, |item| {
            build_native_transcript_parts(
                std::slice::from_ref(item),
                &super::timeline_measure::TimelineBuildOptions {
                    total_width: options.total_width,
                    verbose_mode: options.verbose_mode,
                    debug_label: None,
                    workspace_root: options.workspace_root.as_deref(),
                },
                caches,
                env,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::measure::event_rows::{EventRenderTimelineItem, StandaloneTimelineEvent};
    use ubume_core::clock::ManualClock;
    use ubume_core::session::types::SystemEvent;

    fn options() -> StaticTranscriptBuildOptions {
        StaticTranscriptBuildOptions {
            total_width: 100,
            verbose_mode: false,
            workspace_root: None,
        }
    }

    fn items(count: usize) -> Vec<RenderTimelineItem> {
        (0..count)
            .map(|index| {
                RenderTimelineItem::Event(EventRenderTimelineItem {
                    key: index.to_string(),
                    padded: false,
                    event: StandaloneTimelineEvent::System(SystemEvent {
                        id: index as i64,
                        created_at: 0.0,
                        title: "t".into(),
                        content: "c".into(),
                    }),
                })
            })
            .collect()
    }

    fn empty_parts(_: &RenderTimelineItem) -> Result<TranscriptParts, String> {
        Ok(TranscriptParts::default())
    }

    #[test]
    fn historical_reflow_yields_to_input_and_preserves_every_prepared_item() {
        let clock = ManualClock::new(1000.0);
        let list = items(30);
        let mut job = ReflowJob::new(list.clone(), options(), 0.0, clock.now_ms());
        let mut yielded = 0;
        let parts = loop {
            // The loop between steps is where input and provider reads are served.
            assert!(job.next_deadline().is_some());
            match job.step_with(&clock, empty_parts).expect("step") {
                ReflowProgress::Measured { .. } => yielded += 1,
                ReflowProgress::Ready(parts) => break parts,
                ReflowProgress::Idle => panic!("idle before ready"),
            }
        };
        assert_eq!(yielded, 29, "a zero budget measures one item per slice");
        let mut keys: Vec<&String> = parts.keys().collect();
        keys.sort_by_key(|key| key.parse::<usize>().unwrap_or(0));
        let want: Vec<String> = list.iter().map(|item| item.key().to_string()).collect();
        assert_eq!(keys, want.iter().collect::<Vec<_>>());
        assert_eq!(job.next_deadline(), None);
    }

    #[test]
    fn a_generous_budget_measures_everything_in_one_slice() {
        let clock = ManualClock::new(0.0);
        let mut job = ReflowJob::new(items(30), options(), DEFAULT_SLICE_MS, 0.0);
        let progress = job.step_with(&clock, empty_parts).expect("step");
        assert!(matches!(progress, ReflowProgress::Ready(parts) if parts.len() == 30));
    }

    #[test]
    fn canceled_historical_preparation_cannot_publish_or_retain_stale_parts() {
        let clock = ManualClock::new(0.0);
        let mut job = ReflowJob::new(items(1), options(), DEFAULT_SLICE_MS, 0.0);
        job.cancel();
        let mut built = 0;
        let progress = job
            .step_with(&clock, |item| {
                built += 1;
                empty_parts(item)
            })
            .expect("step");
        assert_eq!(progress, ReflowProgress::Idle);
        assert_eq!(built, 0);
        assert_eq!(job.next_deadline(), None);
    }

    #[test]
    fn a_failed_build_reports_its_message_and_stops_publishing() {
        let clock = ManualClock::new(0.0);
        let mut job = ReflowJob::new(items(3), options(), DEFAULT_SLICE_MS, 0.0);
        let error = job
            .step_with(&clock, |_| Err("boom".to_string()))
            .expect_err("error");
        assert_eq!(error, "boom");
    }
}
