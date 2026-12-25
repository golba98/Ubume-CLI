//! Small, character-budgeted presentation caches used while turning answers into rows.
//!
//! A [`MarkdownCache`] is owned by whoever renders: the markdown parser keeps two (inline parts
//! and streaming parse prefixes), and the row measurer keeps its own. Clearing them at `/clear`
//! and on conversation resume is the owner's job; no conversation state lives here.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use ubume_text::js;

/// One stored value with its budget cost and second-chance bit.
struct Entry<T> {
    value: T,
    cost: usize,
    referenced: Cell<bool>,
    /// Stamp of this entry's live slot in the eviction queue.
    stamp: u64,
}

/// A cache bounded both by entry count and by a total "character" cost, with second-chance
/// (CLOCK) eviction approximating least-recently-used.
///
/// Insertion order is the eviction order. A hit only marks its entry as referenced. Eviction
/// gives referenced entries one more pass (moving them to the back) and drops the oldest
/// unreferenced keys until both budgets hold. A value whose cost alone exceeds the character
/// budget is not stored. Costs default to the key's length in UTF-16 units.
pub struct MarkdownCache<T> {
    max_entries: usize,
    max_characters: usize,
    entries: HashMap<Arc<str>, Entry<T>>,
    /// Keys in insertion order with the stamp they were queued under; a slot whose stamp no
    /// longer matches its entry is stale and skipped.
    order: VecDeque<(Arc<str>, u64)>,
    next_stamp: u64,
    cost: usize,
}

impl<T> MarkdownCache<T> {
    /// An empty cache holding at most `max_entries` values whose costs sum to at most
    /// `max_characters`.
    pub fn new(max_entries: usize, max_characters: usize) -> MarkdownCache<T> {
        MarkdownCache {
            max_entries,
            max_characters,
            entries: HashMap::new(),
            order: VecDeque::new(),
            next_stamp: 0,
            cost: 0,
        }
    }

    /// The value stored under `key`, marking it as recently used.
    pub fn get(&self, key: &str) -> Option<&T> {
        let entry = self.entries.get(key)?;
        entry.referenced.set(true);
        Some(&entry.value)
    }

    /// Stores `value` under `key` with a cost of the key's UTF-16 length.
    pub fn set(&mut self, key: &str, value: T) {
        self.set_with_cost(key, value, js::utf16_len(key));
    }

    /// Stores `value` under `key` with budget cost `characters`. Any previous value for the key
    /// is dropped, even when the new one is too costly to keep.
    pub fn set_with_cost(&mut self, key: &str, value: T, characters: usize) {
        if let Some(previous) = self.entries.remove(key) {
            self.cost -= previous.cost;
        }
        if characters > self.max_characters {
            return;
        }
        let owned: Arc<str> = Arc::from(key);
        let stamp = self.stamp();
        self.order.push_back((owned.clone(), stamp));
        self.entries.insert(
            owned,
            Entry {
                value,
                cost: characters,
                referenced: Cell::new(false),
                stamp,
            },
        );
        self.cost += characters;
        // Terminates: each pass either evicts or clears a reference bit, and the new entry is
        // unreferenced.
        while self.entries.len() > self.max_entries || self.cost > self.max_characters {
            let Some((key, stamp)) = self.order.pop_front() else {
                break;
            };
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            if entry.stamp != stamp {
                continue;
            }
            if entry.referenced.get() {
                entry.referenced.set(false);
                let stamp = self.next_stamp;
                self.next_stamp += 1;
                entry.stamp = stamp;
                self.order.push_back((key, stamp));
                continue;
            }
            if let Some(evicted) = self.entries.remove(&key) {
                self.cost -= evicted.cost;
            }
        }
        self.compact();
    }

    /// Empties the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.cost = 0;
    }

    /// How many values are stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The stored keys from next-to-evict to most recently queued, without marking any as used.
    pub fn keys(&self) -> Vec<&str> {
        self.order
            .iter()
            .filter(|(key, stamp)| {
                self.entries
                    .get(key)
                    .is_some_and(|entry| entry.stamp == *stamp)
            })
            .map(|(key, _)| &**key)
            .collect()
    }

    fn stamp(&mut self) -> u64 {
        let stamp = self.next_stamp;
        self.next_stamp += 1;
        stamp
    }

    /// Drops stale queue slots once they outnumber the live ones.
    fn compact(&mut self) {
        if self.order.len() <= 2 * self.entries.len() + 32 {
            return;
        }
        let entries = &self.entries;
        self.order
            .retain(|(key, stamp)| entries.get(key).is_some_and(|entry| entry.stamp == *stamp));
    }
}

/// A fresh, owned copy of `text`, for callers that keep a key or value beyond the text it was
/// cut from.
pub fn detach_markdown_text(text: &str) -> String {
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::MarkdownCache;

    #[test]
    fn presentation_caches_evict_by_count_and_characters_and_clear() {
        let mut cache = MarkdownCache::new(2, 10);
        cache.set_with_cost("a", 1, 4);
        cache.set_with_cost("b", 2, 4);
        cache.set_with_cost("c", 3, 4);
        assert_eq!(cache.get("a"), None);
        assert_eq!(cache.get("c"), Some(&3));
        cache.set_with_cost("too big", 4, 11);
        assert_eq!(cache.get("too big"), None);
        cache.clear();
        assert_eq!(cache.get("c"), None);
    }

    #[test]
    fn presentation_caches_keep_recently_hit_entries_and_stay_within_both_budgets() {
        let mut cache = MarkdownCache::new(3, 100);
        cache.set("a", 1);
        cache.set("b", 2);
        cache.set("c", 3);
        assert_eq!(cache.get("a"), Some(&1), "a hit earns a second chance");
        cache.set("d", 4);
        assert_eq!(cache.get("a"), Some(&1), "the recently hit entry survives");
        assert_eq!(
            cache.get("b"),
            None,
            "the oldest unreferenced entry is evicted"
        );
        for i in 0..50 {
            cache.get("a");
            cache.set_with_cost(&format!("k{i}"), i, 30);
        }
        let mut retained = 0;
        let mut retained_cost = 0;
        let keys: Vec<String> = ["a", "c", "d"]
            .iter()
            .map(|key| key.to_string())
            .chain((0..50).map(|i| format!("k{i}")))
            .collect();
        for key in &keys {
            if cache.get(key).is_none() {
                continue;
            }
            retained += 1;
            retained_cost += if key.len() == 1 { 1 } else { 30 };
        }
        assert!(retained <= 3);
        assert!(retained_cost <= 100);
    }

    #[test]
    fn replacing_a_key_with_an_oversized_value_drops_the_old_one() {
        let mut cache = MarkdownCache::new(4, 10);
        cache.set_with_cost("a", 1, 5);
        cache.set_with_cost("a", 2, 11);
        assert_eq!(cache.get("a"), None);
        assert!(cache.is_empty());
    }
}
