//! The caches of timeline measurement, as one value the caller owns.
//!
//! Every cache is keyed by transcript item keys and width (plus content tokens where content
//! can change), so a resize or a content change simply misses instead of serving stale rows.
//! Two caches are bounded with least-recently-used eviction (streaming blocks, 200 entries;
//! frozen row groups, 1,200); the others grow until [`TimelineMeasureCaches::reset`], which
//! the app calls at `/clear` and on conversation resume, because the keys name transcript
//! items that no longer exist after those points. The markdown parser's and the markdown row
//! measurer's caches live here too and are emptied by the same reset.
//!
//! Cached rows are always the rows a fresh build gives, with one deliberate exception that
//! callers rely on: static rows of completed turns are keyed without content tokens, so a
//! completed turn keeps its rows for as long as its key stays the same.
//!
//! Rows are plain values compared by content, so nothing here interns them:
//! [`crate::rows::create_row`], [`crate::rows::create_blank_row`] and
//! [`crate::rows::wrap_rows`] are pure functions of their inputs and need no cache to give
//! the same row for the same content.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::Arc;

use serde::Serialize;
use ubume_core::perf::render_debug;
use ubume_core::session::types::ToolStatus;
use ubume_json::{Object, Value};

use super::markdown_rows::MarkdownRowCaches;
use crate::render::markdown_parser::MarkdownParser;
use crate::rows::{Row, Tone};

/// Rows of streaming blocks (thinking, response, running action).
const STREAMING_BLOCK_ROW_CACHE_LIMIT: usize = 200;
/// Row groups of the stable snapshot and action-summary cards.
const FROZEN_ROW_GROUP_CACHE_LIMIT: usize = 1200;

/// Everything that affects how one action (tool call) row looks. Its serialized form is the
/// action row cache key, so any new visible input belongs here.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDisplayDescriptor {
    /// The tool's id.
    pub id: String,
    /// Whether the tool is running, completed or failed.
    pub status: ToolStatus,
    /// The friendly label, when the command has one.
    pub label: Option<String>,
    /// The command as displayed.
    pub command: String,
    /// The elapsed time as displayed.
    pub duration: String,
    /// The result summary as displayed.
    pub summary: String,
    /// The status icon.
    pub icon: String,
    /// The icon's tone.
    pub icon_tone: Tone,
    /// Whether a live cursor follows the row.
    pub show_live_cursor: bool,
    /// The card border's tone.
    pub border_tone: Tone,
    /// The width the row is built at.
    pub width: usize,
    /// Whether verbose mode is on.
    pub verbose: bool,
}

/// What a static-row lookup reports to the render diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticRowDetails {
    /// The item's key.
    pub item_key: String,
    /// The item's type: `intro`, `event` or `turn`.
    pub item_type: String,
    /// The width the item is built at.
    pub inner_width: usize,
    /// The turn's run phase, for turns.
    pub run_phase: Option<String>,
    /// The turn's opacity, for turns.
    pub opacity: Option<String>,
}

/// A map that remembers insertion order and evicts the oldest entry first. Reading through
/// [`Lru::touch`] makes an entry the newest again.
#[derive(Debug, Clone)]
struct Lru<V> {
    entries: HashMap<String, (V, u64)>,
    order: BTreeMap<u64, String>,
    next_stamp: u64,
}

impl<V> Lru<V> {
    fn new() -> Lru<V> {
        Lru {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            next_stamp: 0,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// The entry under `key`, made the newest.
    fn touch(&mut self, key: &str) -> Option<&V> {
        let stamp = self.next_stamp;
        let entry = self.entries.get_mut(key)?;
        self.next_stamp += 1;
        let previous = std::mem::replace(&mut entry.1, stamp);
        if let Some(owned) = self.order.remove(&previous) {
            self.order.insert(stamp, owned);
        }
        Some(&entry.0)
    }

    /// Stores `value` under `key`: a new key becomes the newest entry, an existing key keeps
    /// its place and only its value changes (as a JavaScript `Map` does).
    fn insert(&mut self, key: &str, value: V) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.0 = value;
            return;
        }
        let stamp = self.next_stamp;
        self.next_stamp += 1;
        self.order.insert(stamp, key.to_string());
        self.entries.insert(key.to_string(), (value, stamp));
    }

    /// Drops the oldest entry.
    fn evict_oldest(&mut self) {
        if let Some((_, key)) = self.order.pop_first() {
            self.entries.remove(&key);
        }
    }

    /// Drops the oldest entries until at most `limit` remain.
    fn evict_to(&mut self, limit: usize) {
        while self.entries.len() > limit {
            let before = self.entries.len();
            self.evict_oldest();
            if self.entries.len() == before {
                break;
            }
        }
    }

    /// The keys from oldest to newest.
    fn keys(&self) -> Vec<&str> {
        self.order.values().map(String::as_str).collect()
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// djb2-xor over UTF-16 units, in base 36. Not cryptographic; only used inside cache keys.
fn hash_string(value: &str) -> String {
    let mut hash: i32 = 5381;
    for unit in value.encode_utf16() {
        hash = hash.wrapping_shl(5).wrapping_add(hash) ^ i32::from(unit);
    }
    to_base36(hash as u32)
}

fn to_base36(mut value: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

/// A compact fingerprint (`length:hash`, the length in UTF-16 units) for putting arbitrarily
/// long text into a cache key without storing the text. Absent text is the empty string.
/// Collisions need equal length and equal hash.
pub fn text_cache_token(value: &str) -> String {
    format!(
        "{}:{}",
        ubume_text::js::utf16_len(value),
        hash_string(value)
    )
}

/// Joins key parts into one cache key, as a JSON array so part boundaries are unambiguous.
pub fn row_cache_key(parts: &[Value]) -> String {
    ubume_json::stringify(&Value::Array(parts.to_vec()))
}

/// The timeline measurement caches. Create one per transcript and pass it to the builders
/// that cache; call [`TimelineMeasureCaches::reset`] at `/clear` and on conversation resume.
pub struct TimelineMeasureCaches {
    /// The markdown parser and its inline and streaming caches.
    pub parser: MarkdownParser,
    /// The markdown row measurer's caches.
    pub markdown: MarkdownRowCaches,
    static_rows: HashMap<String, Arc<[Row]>>,
    streaming_block_rows: Lru<Arc<[Row]>>,
    completed_action_rows: HashMap<String, Arc<[Row]>>,
    completed_action_token_by_id: HashMap<String, String>,
    frozen_row_groups: Lru<Arc<[Row]>>,
    action_display: HashMap<String, ActionDisplayDescriptor>,
}

impl Default for TimelineMeasureCaches {
    fn default() -> TimelineMeasureCaches {
        TimelineMeasureCaches::new()
    }
}

impl TimelineMeasureCaches {
    /// Empty caches.
    pub fn new() -> TimelineMeasureCaches {
        TimelineMeasureCaches {
            parser: MarkdownParser::new(),
            markdown: MarkdownRowCaches::new(),
            static_rows: HashMap::new(),
            streaming_block_rows: Lru::new(),
            completed_action_rows: HashMap::new(),
            completed_action_token_by_id: HashMap::new(),
            frozen_row_groups: Lru::new(),
            action_display: HashMap::new(),
        }
    }

    /// Drops every cached row, the markdown caches and the parser's caches. Called at the
    /// `/clear` and conversation-resume boundaries: the caches are keyed by transcript item
    /// keys and would otherwise keep rows for turns that no longer exist.
    pub fn reset(&mut self) {
        self.parser.reset();
        self.markdown.clear();
        self.static_rows.clear();
        self.streaming_block_rows.clear();
        self.completed_action_rows.clear();
        self.completed_action_token_by_id.clear();
        self.frozen_row_groups.clear();
        self.action_display.clear();
    }

    /// Rows of a streaming block (thinking, response, running action) by a key that carries
    /// content tokens, building them on a miss. Keeps the 200 most recently used.
    pub fn get_cached_streaming_block_rows(
        &mut self,
        cache_key: &str,
        build: impl FnOnce(&mut TimelineMeasureCaches) -> Vec<Row>,
    ) -> Arc<[Row]> {
        if let Some(cached) = self.streaming_block_rows.touch(cache_key) {
            return Arc::clone(cached);
        }
        let rows: Arc<[Row]> = build(self).into();
        self.streaming_block_rows
            .insert(cache_key, Arc::clone(&rows));
        self.streaming_block_rows
            .evict_to(STREAMING_BLOCK_ROW_CACHE_LIMIT);
        rows
    }

    /// A row group of the stable snapshot or an action-summary card by a key that carries
    /// content tokens, building it on a miss. Keeps the 1,200 most recently used.
    pub fn get_cached_frozen_rows(
        &mut self,
        cache_key: &str,
        build: impl FnOnce(&mut TimelineMeasureCaches) -> Vec<Row>,
    ) -> Arc<[Row]> {
        match self
            .try_get_cached_frozen_rows(cache_key, |caches| Ok::<_, Infallible>(build(caches)))
        {
            Ok(rows) => rows,
            Err(never) => match never {},
        }
    }

    /// [`TimelineMeasureCaches::get_cached_frozen_rows`] for a build that can fail; a
    /// failed build stores nothing.
    pub fn try_get_cached_frozen_rows<E>(
        &mut self,
        cache_key: &str,
        build: impl FnOnce(&mut TimelineMeasureCaches) -> Result<Vec<Row>, E>,
    ) -> Result<Arc<[Row]>, E> {
        if let Some(cached) = self.frozen_row_groups.touch(cache_key) {
            return Ok(Arc::clone(cached));
        }
        let rows: Arc<[Row]> = build(self)?.into();
        self.frozen_row_groups.insert(cache_key, Arc::clone(&rows));
        self.frozen_row_groups
            .evict_to(FROZEN_ROW_GROUP_CACHE_LIMIT);
        Ok(rows)
    }

    /// Rows of a completed timeline entry, building them on a miss. Never evicts: completed
    /// entries are treated as immutable, so the rows stay valid for the same key until
    /// [`TimelineMeasureCaches::reset`]. `details` only feeds the render diagnostics.
    pub fn get_static_rows(
        &mut self,
        cache_key: &str,
        build: impl FnOnce(&mut TimelineMeasureCaches) -> Vec<Row>,
        details: &StaticRowDetails,
    ) -> Arc<[Row]> {
        match self.try_get_static_rows(
            cache_key,
            |caches| Ok::<_, Infallible>(build(caches)),
            details,
        ) {
            Ok(rows) => rows,
            Err(never) => match never {},
        }
    }

    /// [`TimelineMeasureCaches::get_static_rows`] for a build that can fail; a failed build
    /// stores nothing.
    pub fn try_get_static_rows<E>(
        &mut self,
        cache_key: &str,
        build: impl FnOnce(&mut TimelineMeasureCaches) -> Result<Vec<Row>, E>,
        details: &StaticRowDetails,
    ) -> Result<Arc<[Row]>, E> {
        let cached = self.static_rows.get(cache_key).cloned();
        let hit = cached.is_some();
        render_debug::trace_event("timeline", "rowGeneration", || {
            let mut fields = Object::new();
            fields.insert("itemKey".into(), Value::from(details.item_key.as_str()));
            fields.insert("itemType".into(), Value::from(details.item_type.as_str()));
            fields.insert("innerWidth".into(), Value::from(details.inner_width));
            if let Some(run_phase) = &details.run_phase {
                fields.insert("runPhase".into(), Value::from(run_phase.as_str()));
            }
            if let Some(opacity) = &details.opacity {
                fields.insert("opacity".into(), Value::from(opacity.as_str()));
            }
            fields.insert(
                "cache".into(),
                Value::from(if hit { "hit" } else { "miss" }),
            );
            fields
        });
        let event = if hit {
            "staticCacheHit"
        } else {
            "staticCacheMiss"
        };
        render_debug::trace_event("timeline", event, || {
            let mut fields = Object::new();
            fields.insert("cacheKey".into(), Value::from(cache_key));
            fields.insert("itemType".into(), Value::from(details.item_type.as_str()));
            if let Some(run_phase) = &details.run_phase {
                fields.insert("runPhase".into(), Value::from(run_phase.as_str()));
            }
            if let Some(opacity) = &details.opacity {
                fields.insert("opacity".into(), Value::from(opacity.as_str()));
            }
            fields
        });
        if let Some(rows) = cached {
            return Ok(rows);
        }
        let rows: Arc<[Row]> = build(self)?.into();
        self.static_rows
            .insert(cache_key.to_string(), Arc::clone(&rows));
        Ok(rows)
    }

    /// Whether a streaming block's rows are cached under `cache_key`, without making them the
    /// most recently used; only feeds the render diagnostics.
    pub fn has_streaming_block_rows(&self, cache_key: &str) -> bool {
        self.streaming_block_rows.contains(cache_key)
    }

    /// The rows of a finished action, by its display token.
    pub fn completed_action_rows(&self, cache_key: &str) -> Option<Arc<[Row]>> {
        self.completed_action_rows.get(cache_key).cloned()
    }

    /// Remembers the rows of a finished action under its display token.
    pub fn set_completed_action_rows(&mut self, cache_key: &str, rows: Arc<[Row]>) {
        self.completed_action_rows
            .insert(cache_key.to_string(), rows);
    }

    /// The last display token of an action, by `<key prefix>:<tool id>`; only used to trace
    /// invalidations of finished action rows.
    pub fn completed_action_token(&self, key: &str) -> Option<&str> {
        self.completed_action_token_by_id
            .get(key)
            .map(String::as_str)
    }

    /// Remembers the last display token of an action.
    pub fn set_completed_action_token(&mut self, key: &str, token: &str) {
        self.completed_action_token_by_id
            .insert(key.to_string(), token.to_string());
    }

    /// The last display descriptor of an action, by `<key prefix>:<tool id>`.
    pub fn action_display(&self, key: &str) -> Option<&ActionDisplayDescriptor> {
        self.action_display.get(key)
    }

    /// Remembers the last display descriptor of an action.
    pub fn set_action_display(&mut self, key: &str, descriptor: ActionDisplayDescriptor) {
        self.action_display.insert(key.to_string(), descriptor);
    }

    /// How many streaming-block row lists are cached.
    pub fn streaming_block_row_cache_size(&self) -> usize {
        self.streaming_block_rows.len()
    }

    /// How many static row lists are cached.
    pub fn static_row_cache_size(&self) -> usize {
        self.static_rows.len()
    }

    /// How many frozen row groups are cached.
    pub fn frozen_row_group_cache_size(&self) -> usize {
        self.frozen_row_groups.len()
    }

    /// The streaming-block keys from least to most recently used.
    pub fn streaming_block_keys(&self) -> Vec<&str> {
        self.streaming_block_rows.keys()
    }

    /// The frozen row group keys from least to most recently used.
    pub fn frozen_row_group_keys(&self) -> Vec<&str> {
        self.frozen_row_groups.keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_tokens_hash_utf16_units() {
        assert_eq!(text_cache_token(""), "0:45h");
        assert_eq!(to_base36(0), "0");
        assert_eq!(to_base36(u32::MAX), "1z141z3");
    }

    #[test]
    fn lru_touch_moves_an_entry_to_the_end() {
        let mut lru = Lru::new();
        lru.insert("a", 1);
        lru.insert("b", 2);
        lru.insert("c", 3);
        assert_eq!(lru.touch("a"), Some(&1));
        assert_eq!(lru.keys(), vec!["b", "c", "a"]);
        lru.evict_to(2);
        assert_eq!(lru.keys(), vec!["c", "a"]);
        lru.insert("c", 4);
        assert_eq!(lru.keys(), vec!["c", "a"]);
        assert_eq!(lru.touch("c"), Some(&4));
        assert_eq!(lru.keys(), vec!["a", "c"]);
        assert_eq!(lru.touch("missing"), None);
    }
}
