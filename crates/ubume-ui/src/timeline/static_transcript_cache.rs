//! Incremental cache for the finished half of the transcript.
//!
//! The terminal prints each finished item once into its scrollback, and finished timeline
//! events never change, so rebuilding every past turn's rows on each frame (every keystroke,
//! every streaming flush) would be waste that grows with the session. This cache keys rows
//! by the render item's key and revalidates by the turn's events plus its derived opacity, so
//! a frame that changes nothing in the finished half costs one lookup per item.
//!
//! Retention: only the newest [`MAX_RETAINED_STATIC_TURNS`] turns keep their rows. Older turns
//! are emitted once on a fresh cache, then appear as placeholder items without rows, so the
//! item count only ever grows: the printed index of the finished list advances by item count,
//! and a shrinking list would swallow the next newly finished turn. A turn that leaves the
//! window keeps exactly the item keys it had while retained, and those keys survive
//! generation changes so the count never drops. Their rows are already in the scrollback. A
//! resumed conversation or a width change uses a fresh cache, which prints the complete
//! transcript before evicting older rows.
//!
//! The cache is owned by whoever draws the main screen and starts empty at `/clear` and at
//! every width repaint; a generation string (width, verbose mode, workspace root) also drops
//! every entry when any of those inputs change.

use std::collections::{HashMap, HashSet};

use ubume_core::env::Env;
use ubume_core::session::types::{AssistantEvent, RunEvent, RunStatus, UserPromptEvent};

use super::measure::event_rows::StandaloneTimelineEvent;
use super::timeline_measure::{
    RenderTimelineItem, TimelineBuildOptions, TimelineMeasureCaches, build_native_transcript_parts,
};
use super::turn_group::TurnOpacity;
use crate::rows::{Row, StaticItem, TranscriptParts};

/// The number of newest turns that keep their rows in the cache.
pub const MAX_RETAINED_STATIC_TURNS: usize = 200;

/// What the cache is built for. A different value drops every cached entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticTranscriptBuildOptions {
    /// The shell width the rows are measured at.
    pub total_width: usize,
    /// Verbose mode.
    pub verbose_mode: bool,
    /// The workspace root, hidden from paths in plans.
    pub workspace_root: Option<String>,
}

impl StaticTranscriptBuildOptions {
    /// The cache generation these options select: width, verbose flag and workspace root.
    fn generation(&self) -> String {
        format!(
            "{}|{}|{}",
            self.total_width,
            if self.verbose_mode { 1 } else { 0 },
            self.workspace_root.as_deref().unwrap_or("")
        )
    }

    /// The measuring options of one item.
    fn build_options(&self) -> TimelineBuildOptions<'_> {
        TimelineBuildOptions {
            total_width: self.total_width,
            verbose_mode: self.verbose_mode,
            debug_label: Some("transcript-shell-static"),
            workspace_root: self.workspace_root.as_deref(),
        }
    }
}

#[derive(Debug, Clone)]
struct CachedTurn {
    user: Option<UserPromptEvent>,
    run: Option<RunEvent>,
    assistant: Option<AssistantEvent>,
    opacity: TurnOpacity,
    items: Vec<StaticItem>,
}

#[derive(Debug, Clone)]
enum CachedEntry {
    Turn(Box<CachedTurn>),
    Event {
        event: StandaloneTimelineEvent,
        items: Vec<StaticItem>,
    },
}

impl CachedEntry {
    fn items(&self) -> &[StaticItem] {
        match self {
            CachedEntry::Turn(turn) => &turn.items,
            CachedEntry::Event { items, .. } => items,
        }
    }
}

/// What one call of [`StaticTranscriptCache::build`] produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StaticTranscriptBuild {
    /// The finished items, in order; items of turns outside the retention window carry no rows.
    pub static_items: Vec<StaticItem>,
    /// Rows of items that are not finished yet (a running shell command).
    pub live_rows: Vec<Row>,
}

/// Mutable cache state; create with [`StaticTranscriptCache::new`].
#[derive(Debug, Clone, Default)]
pub struct StaticTranscriptCache {
    generation: String,
    entries: HashMap<String, CachedEntry>,
    /// Item keys of turns outside the retention window, kept across generations.
    placeholders: HashMap<String, Vec<String>>,
    turn_builds: usize,
}

/// Whether a cached entry still describes `item`. Finished events are immutable, so the same
/// events with the same opacity cannot have changed rows. Only the events and the opacity are
/// compared, not the question or run phase: a turn with a question is never cached.
fn is_cache_hit(cached: &CachedEntry, item: &RenderTimelineItem) -> bool {
    match (cached, item) {
        (CachedEntry::Event { event, .. }, RenderTimelineItem::Event(item)) => *event == item.event,
        (CachedEntry::Turn(turn), RenderTimelineItem::Turn(item)) => {
            turn.user == item.item.user
                && turn.run == item.item.run
                && turn.assistant == item.item.assistant
                && turn.opacity == item.render_state.opacity
        }
        _ => false,
    }
}

/// Whether the rows of `item` may be reused next time. Only fully static output is cached: a
/// running turn, a pending question, or any live rows mean the next frame may differ.
fn is_cacheable(item: &RenderTimelineItem, live_row_count: usize) -> bool {
    match item {
        RenderTimelineItem::Event(_) => true,
        RenderTimelineItem::Turn(item) => {
            item.item
                .run
                .as_ref()
                .is_none_or(|run| run.status != RunStatus::Running)
                && item.render_state.question.is_none()
                && live_row_count == 0
        }
        RenderTimelineItem::Intro(_) => false,
    }
}

impl StaticTranscriptCache {
    /// An empty cache.
    pub fn new() -> StaticTranscriptCache {
        StaticTranscriptCache::default()
    }

    /// The generation string of the entries held (empty before the first build).
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// How many items have cached rows.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Whether `key` has cached rows.
    pub fn has_entry(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// How many turns have left the retention window.
    pub fn placeholder_count(&self) -> usize {
        self.placeholders.len()
    }

    /// How many turn items this cache measured itself (not served from a cached entry or
    /// from prepared parts) since the last [`reset_turn_builds`](Self::reset_turn_builds).
    pub fn turn_builds(&self) -> usize {
        self.turn_builds
    }

    /// Sets the turn-build counter back to zero.
    pub fn reset_turn_builds(&mut self) {
        self.turn_builds = 0;
    }

    fn parts_for(
        &mut self,
        item: &RenderTimelineItem,
        options: &StaticTranscriptBuildOptions,
        prepared: Option<&HashMap<String, TranscriptParts>>,
        caches: &mut TimelineMeasureCaches,
        env: &Env,
    ) -> Result<TranscriptParts, String> {
        if let Some(parts) = prepared.and_then(|prepared| prepared.get(item.key())) {
            return Ok(parts.clone());
        }
        if matches!(item, RenderTimelineItem::Turn(_)) {
            self.turn_builds += 1;
        }
        build_native_transcript_parts(
            std::slice::from_ref(item),
            &options.build_options(),
            caches,
            env,
        )
    }

    /// Builds the native row items for `render_items`, reusing cached rows for every item
    /// whose inputs are unchanged. The output equals one batched measurement of the same
    /// items, except that turns outside the retention window carry no rows.
    ///
    /// Updates the cache: resets it when the generation changed, stores new entries and
    /// placeholders, and drops entries whose items no longer appear. The intro is measured on
    /// every call and never cached here. `prepared` holds parts measured ahead of time
    /// (see [`super::transcript_reflow`]), keyed by item key, which are used instead of
    /// measuring. Fails with the measurement's message.
    pub fn build(
        &mut self,
        render_items: &[RenderTimelineItem],
        options: &StaticTranscriptBuildOptions,
        prepared: Option<&HashMap<String, TranscriptParts>>,
        caches: &mut TimelineMeasureCaches,
        env: &Env,
    ) -> Result<StaticTranscriptBuild, String> {
        let generation = options.generation();
        if self.generation != generation {
            self.generation = generation;
            self.entries.clear();
        }

        let mut static_items: Vec<StaticItem> = Vec::new();
        let mut live_rows: Vec<Row> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let turn_count = render_items
            .iter()
            .filter(|item| matches!(item, RenderTimelineItem::Turn(_)))
            .count();
        let first_retained_turn_ordinal = turn_count.saturating_sub(MAX_RETAINED_STATIC_TURNS);
        let mut turn_ordinal = 0;

        for item in render_items {
            if matches!(item, RenderTimelineItem::Intro(_)) {
                static_items.extend(
                    self.parts_for(item, options, prepared, caches, env)?
                        .static_items,
                );
                continue;
            }

            if matches!(item, RenderTimelineItem::Turn(_)) {
                let ordinal = turn_ordinal;
                turn_ordinal += 1;
                if ordinal < first_retained_turn_ordinal {
                    let key = item.key();
                    let keys = match self.placeholders.get(key) {
                        Some(keys) => keys.clone(),
                        None => {
                            // A fresh list has printed nothing. Emit old turns once before
                            // evicting their rows, including after resume and width resize.
                            let emit = !self.entries.contains_key(key);
                            let initial = match self.entries.get(key) {
                                Some(entry) => entry.items().to_vec(),
                                None => {
                                    self.parts_for(item, options, prepared, caches, env)?
                                        .static_items
                                }
                            };
                            // Leaving the window: keep this turn's item keys so the count
                            // stays exactly what was already printed.
                            let keys: Vec<String> =
                                initial.iter().map(|entry| entry.key.clone()).collect();
                            self.placeholders.insert(key.to_string(), keys.clone());
                            self.entries.remove(key);
                            if emit {
                                static_items.extend(initial);
                                continue;
                            }
                            keys
                        }
                    };
                    for key in keys {
                        static_items.push(StaticItem {
                            key,
                            rows: Vec::new(),
                        });
                    }
                    continue;
                }
            }

            if let Some(cached) = self.entries.get(item.key())
                && is_cache_hit(cached, item)
            {
                static_items.extend(cached.items().iter().cloned());
                seen.insert(item.key().to_string());
                continue;
            }

            let parts = self.parts_for(item, options, prepared, caches, env)?;
            static_items.extend(parts.static_items.iter().cloned());
            let live_count = parts.live_rows.len();
            live_rows.extend(parts.live_rows);
            if !is_cacheable(item, live_count) {
                continue;
            }

            let entry = match item {
                RenderTimelineItem::Event(event) => CachedEntry::Event {
                    event: event.event.clone(),
                    items: parts.static_items,
                },
                RenderTimelineItem::Turn(turn) => CachedEntry::Turn(Box::new(CachedTurn {
                    user: turn.item.user.clone(),
                    run: turn.item.run.clone(),
                    assistant: turn.item.assistant.clone(),
                    opacity: turn.render_state.opacity,
                    items: parts.static_items,
                })),
                RenderTimelineItem::Intro(_) => continue,
            };
            self.entries.insert(item.key().to_string(), entry);
            seen.insert(item.key().to_string());
        }

        if self.entries.len() > seen.len() {
            self.entries.retain(|key, _| seen.contains(key));
        }

        Ok(StaticTranscriptBuild {
            static_items,
            live_rows,
        })
    }
}
