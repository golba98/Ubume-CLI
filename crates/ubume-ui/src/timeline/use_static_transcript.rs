//! The finished half of the transcript for one mount of the main screen: the incremental
//! cache, and the cooperative reflow that stands in for it after a width change.
//!
//! After a width change (or a fresh mount of a long conversation) re-measuring every past
//! turn would stall the screen, so the first frames show only the last 80 rows of history
//! fitted to the new width, while a [`ReflowJob`] prepares the real rows in slices. When the
//! job finishes, [`StaticTranscript::step`] reports it and the next [`StaticTranscript::render`]
//! returns the complete history built from the prepared rows. A new target or a hidden screen
//! cancels the job; an answer from a job that is no longer the latest request is discarded.
//! The shared reflow state survives the remount of the main screen; this struct does not.

use ubume_core::Millis;
use ubume_core::clock::Clock;
use ubume_core::env::Env;
use ubume_json::{Object, Value};

use super::static_transcript_cache::{StaticTranscriptBuildOptions, StaticTranscriptCache};
use super::timeline_measure::{RenderTimelineItem, TimelineMeasureCaches};
use super::transcript_reflow::{
    DEFAULT_SLICE_MS, ReflowJob, ReflowProgress, TranscriptPreparation, TranscriptReflowState,
};
use crate::rows::{Row, StaticItem, create_row, fit_spans_to_width};

/// Items beyond this many make a width change worth preparing in slices.
const REFLOW_MIN_ITEMS: usize = 8;

/// How many rows of recent history stand in while the rest is prepared.
const RECENT_ROWS: usize = 80;

/// What [`StaticTranscript::render`] gives.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StaticTranscriptResult {
    /// The finished items in order (empty while history is being prepared).
    pub static_items: Vec<StaticItem>,
    /// Rows that are not finished yet; while history is being prepared, the temporary tail.
    pub live_rows: Vec<Row>,
    /// Whether the complete history is still being prepared.
    pub pending: bool,
}

/// The clock, measurement caches and environment a render needs.
pub struct Services<'a> {
    /// The time source for preparation deadlines.
    pub clock: &'a dyn Clock,
    /// The measurement caches shared by the screen.
    pub caches: &'a mut TimelineMeasureCaches,
    /// The environment the measurement reads.
    pub env: &'a Env,
}

/// What the preparation effect was last started for.
#[derive(Debug, Clone, PartialEq)]
struct EffectDeps {
    items: Vec<RenderTimelineItem>,
    options: StaticTranscriptBuildOptions,
}

/// A running preparation and the request number it publishes under.
#[derive(Debug)]
struct RunningJob {
    request: u64,
    key: String,
    deps: EffectDeps,
    job: ReflowJob,
}

/// The state of one mount of the main screen's finished half.
#[derive(Debug, Default)]
pub struct StaticTranscript {
    cache: StaticTranscriptCache,
    revision: u64,
    running: Option<RunningJob>,
}

/// The key a preparation is for.
fn target_key(options: &StaticTranscriptBuildOptions) -> String {
    format!(
        "{}|{}|{}",
        options.total_width,
        options.verbose_mode,
        options.workspace_root.as_deref().unwrap_or("null")
    )
}

impl StaticTranscript {
    /// A fresh mount: empty cache, nothing prepared.
    pub fn new() -> StaticTranscript {
        StaticTranscript::default()
    }

    /// The incremental cache, for its counters.
    pub fn cache(&self) -> &StaticTranscriptCache {
        &self.cache
    }

    /// The finished half for `items` at `options`, with `shared` the reflow state of the
    /// conversation. `visible` is false while an overlay hides the screen: nothing is
    /// prepared then. Fails with the measurement's message.
    pub fn render(
        &mut self,
        items: &[RenderTimelineItem],
        options: &StaticTranscriptBuildOptions,
        shared: &mut TranscriptReflowState,
        visible: bool,
        services: &mut Services<'_>,
    ) -> Result<StaticTranscriptResult, String> {
        let Services { clock, caches, env } = services;
        let key = target_key(options);
        shared.target = key.clone();
        let can_prepare = shared
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.key == key && prepared.items == items);
        let pending = shared.width.is_some_and(|width| {
            (width != options.total_width
                || (self.cache.generation().is_empty() && self.revision == 0))
                && items.len() > REFLOW_MIN_ITEMS
                && !can_prepare
        });

        let result = if pending {
            // A huge last answer must not be measured just to show a temporary tail:
            // keep its styles, fit its existing rows to this width, and replace them with
            // the complete preparation when it is done.
            StaticTranscriptResult {
                static_items: Vec::new(),
                live_rows: shared
                    .recent_rows
                    .iter()
                    .map(|row| {
                        create_row(
                            row.key.clone(),
                            &fit_spans_to_width(&row.spans, options.total_width),
                            options.total_width,
                            row.frame.clone(),
                        )
                    })
                    .collect(),
                pending: true,
            }
        } else {
            shared.width = Some(options.total_width);
            let prepared = shared
                .prepared
                .as_ref()
                .filter(|prepared| prepared.key == key)
                .map(|prepared| &prepared.parts);
            let built = self.cache.build(items, options, prepared, caches, env)?;
            let mut tail: Vec<Row> = Vec::new();
            let mut count = 0;
            for item in built.static_items.iter().rev() {
                if count >= RECENT_ROWS {
                    break;
                }
                let take = (RECENT_ROWS - count).min(item.rows.len());
                tail.splice(0..0, item.rows[item.rows.len() - take..].iter().cloned());
                count += take;
            }
            shared.recent_rows = tail;
            StaticTranscriptResult {
                static_items: built.static_items,
                live_rows: built.live_rows,
                pending: false,
            }
        };

        self.run_effect(items, options, shared, pending && visible, &key, *clock);
        Ok(result)
    }

    /// The effect that starts a preparation when one is wanted, and cancels the previous
    /// one whenever what it was started for changed.
    fn run_effect(
        &mut self,
        items: &[RenderTimelineItem],
        options: &StaticTranscriptBuildOptions,
        shared: &mut TranscriptReflowState,
        wanted: bool,
        key: &str,
        clock: &dyn Clock,
    ) {
        if let Some(running) = &self.running {
            let same = wanted && running.deps.options == *options && running.deps.items == items;
            if same {
                return;
            }
        }
        if let Some(mut running) = self.running.take() {
            running.job.cancel();
        }
        if !wanted {
            return;
        }
        shared.request += 1;
        let deps = EffectDeps {
            items: items.to_vec(),
            options: options.clone(),
        };
        self.running = Some(RunningJob {
            request: shared.request,
            key: key.to_string(),
            job: ReflowJob::new(
                items.to_vec(),
                options.clone(),
                DEFAULT_SLICE_MS,
                clock.now_ms(),
            ),
            deps,
        });
    }

    /// When the next slice of the running preparation is due.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.running
            .as_ref()
            .and_then(|running| running.job.next_deadline())
    }

    /// Whether a preparation is running.
    pub fn is_preparing(&self) -> bool {
        self.running.is_some()
    }

    /// Runs the due slice of the running preparation. Returns true when it finished and the
    /// main screen must be drawn again to show the complete history.
    pub fn step(
        &mut self,
        shared: &mut TranscriptReflowState,
        clock: &dyn Clock,
        caches: &mut TimelineMeasureCaches,
        env: &Env,
    ) -> Result<bool, String> {
        let Some(running) = self.running.as_mut() else {
            return Ok(false);
        };
        match running.job.step(clock, caches, env)? {
            ReflowProgress::Idle | ReflowProgress::Measured { .. } => Ok(false),
            ReflowProgress::Ready(parts) => {
                let Some(finished) = self.running.take() else {
                    return Ok(false);
                };
                // The latest request for the latest target wins; a stale answer is dropped.
                if shared.target != finished.key || shared.request != finished.request {
                    return Ok(false);
                }
                shared.prepared = Some(TranscriptPreparation {
                    key: finished.key,
                    items: finished.deps.items,
                    parts,
                });
                ubume_core::perf::resize_trace::trace_resize("historyReady", || {
                    let mut fields = Object::new();
                    fields.insert(
                        "width".into(),
                        Value::from(finished.deps.options.total_width),
                    );
                    Some(fields)
                });
                self.revision += 1;
                Ok(true)
            }
        }
    }

    /// Cancels any running preparation (the mount is going away).
    pub fn cancel(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.job.cancel();
        }
    }
}
