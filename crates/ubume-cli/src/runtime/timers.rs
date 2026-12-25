//! The application's timers: one set of deadlines the main loop sleeps on.
//!
//! Nothing here starts a thread or reads a clock. The loop asks for the next deadline, waits
//! for a message until then, and when the time comes collects the timers that are due. Tests
//! pass whatever instants they like, so every timing rule can be checked without waiting.
//!
//! The ordering rules are those of the reference's runtime, because code ported from it relies
//! on them: timers fire in deadline order, timers with the same deadline fire in the order they
//! were set, and a timer set while due timers are being handled is not handled in that same
//! round, even when its delay is zero.

use std::time::{Duration, Instant};

/// A set of named timers. `K` names what a timer is for; setting a timer under a name that
/// already has one replaces it.
#[derive(Debug, Clone)]
pub struct Timers<K> {
    entries: Vec<Entry<K>>,
    next_order: u64,
}

#[derive(Debug, Clone)]
struct Entry<K> {
    key: K,
    at: Instant,
    /// The interval of a repeating timer.
    every: Option<Duration>,
    /// When the timer was set, relative to the others.
    order: u64,
}

impl<K> Default for Timers<K> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next_order: 0,
        }
    }
}

impl<K: Clone + PartialEq> Timers<K> {
    /// No timers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets `key` to fire once at `at`, replacing any timer already set under `key`.
    pub fn set(&mut self, key: K, at: Instant) {
        self.insert(key, at, None);
    }

    /// Sets `key` to fire once `delay` after `now`.
    pub fn set_after(&mut self, key: K, now: Instant, delay: Duration) {
        self.insert(key, now + delay, None);
    }

    /// Sets `key` to fire every `every`, first at `now + every`, replacing any timer already
    /// set under `key`. After it fires at some time it is due again `every` later, so a loop
    /// that falls behind does not fire it in a burst to catch up.
    pub fn set_every(&mut self, key: K, now: Instant, every: Duration) {
        self.insert(key, now + every, Some(every));
    }

    fn insert(&mut self, key: K, at: Instant, every: Option<Duration>) {
        self.entries.retain(|entry| entry.key != key);
        self.entries.push(Entry {
            key,
            at,
            every,
            order: self.next_order,
        });
        self.next_order += 1;
    }

    /// Removes the timer under `key`. Returns whether there was one.
    pub fn cancel(&mut self, key: &K) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.key != *key);
        self.entries.len() != before
    }

    /// Removes every timer whose name `matches`.
    pub fn cancel_where(&mut self, mut matches: impl FnMut(&K) -> bool) {
        self.entries.retain(|entry| !matches(&entry.key));
    }

    /// Whether a timer is set under `key`.
    pub fn is_set(&self, key: &K) -> bool {
        self.deadline(key).is_some()
    }

    /// When the timer under `key` fires next.
    pub fn deadline(&self, key: &K) -> Option<Instant> {
        self.entries
            .iter()
            .find(|entry| entry.key == *key)
            .map(|entry| entry.at)
    }

    /// The earliest deadline: how long the loop may sleep.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.entries.iter().map(|entry| entry.at).min()
    }

    /// Whether there are no timers.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Starts a round: the timers due at `now` that are already set will fire in it, one
    /// [`pop_due`](Self::pop_due) at a time.
    pub fn begin_round(&self, now: Instant) -> Round {
        Round {
            now,
            before: self.next_order,
        }
    }

    /// Takes the next timer of `round`: the earliest deadline first, then the one set first.
    /// A one-shot timer is removed; a repeating one is set again for the round's time plus its
    /// interval. A timer cancelled since the round began does not fire, and one set since then
    /// (a replacement included) waits for a later round.
    pub fn pop_due(&mut self, round: &Round) -> Option<K> {
        let index = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.at <= round.now && entry.order < round.before)
            .min_by_key(|(_, entry)| (entry.at, entry.order))
            .map(|(index, _)| index)?;
        let entry = self.entries.remove(index);
        if let Some(every) = entry.every {
            self.entries.push(Entry {
                key: entry.key.clone(),
                at: round.now + every,
                every: Some(every),
                order: self.next_order,
            });
            self.next_order += 1;
        }
        Some(entry.key)
    }

    /// Takes every timer due at `now` as one round, in the order they fire. Use
    /// [`begin_round`](Self::begin_round) and [`pop_due`](Self::pop_due) when handling one
    /// timer may cancel another.
    pub fn take_due(&mut self, now: Instant) -> Vec<K> {
        let round = self.begin_round(now);
        std::iter::from_fn(|| self.pop_due(&round)).collect()
    }
}

/// One pass over the timers that were due at a moment. See [`Timers::begin_round`].
#[derive(Debug, Clone, Copy)]
pub struct Round {
    now: Instant,
    /// Timers set from here on belong to a later round.
    before: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    #[test]
    fn timers_fire_by_deadline_then_by_the_order_they_were_set() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set("late", start + ms(30));
        timers.set("first of two", start + ms(10));
        timers.set("second of two", start + ms(10));
        timers.set("not yet", start + ms(31));
        assert_eq!(timers.next_deadline(), Some(start + ms(10)));
        assert_eq!(timers.take_due(start + ms(9)), Vec::<&str>::new());
        assert_eq!(
            timers.take_due(start + ms(30)),
            ["first of two", "second of two", "late"]
        );
        assert_eq!(timers.next_deadline(), Some(start + ms(31)));
        assert_eq!(timers.take_due(start + ms(31)), ["not yet"]);
        assert!(timers.is_empty());
        assert_eq!(timers.next_deadline(), None);
    }

    #[test]
    fn setting_a_name_again_replaces_its_timer() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set("save", start + ms(300));
        timers.set("other", start + ms(300));
        // Typing again pushes the save back, and it now comes after the other timer.
        timers.set_after("save", start + ms(100), ms(300));
        assert_eq!(timers.deadline(&"save"), Some(start + ms(400)));
        assert_eq!(timers.take_due(start + ms(300)), ["other"]);
        assert_eq!(timers.take_due(start + ms(400)), ["save"]);
    }

    #[test]
    fn cancelled_timers_do_not_fire() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set(("run", 1), start + ms(5));
        timers.set(("run", 2), start + ms(5));
        timers.set(("exit", 0), start + ms(5));
        assert!(timers.cancel(&("run", 1)));
        assert!(!timers.cancel(&("run", 1)));
        assert!(!timers.is_set(&("run", 1)));
        timers.cancel_where(|(kind, _)| *kind == "run");
        assert_eq!(timers.take_due(start + ms(5)), [("exit", 0)]);
    }

    #[test]
    fn a_timer_set_while_handling_a_round_waits_for_the_next_round() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set("show the loading frame", start);
        let now = start;
        let mut handled = Vec::new();
        for key in timers.take_due(now) {
            handled.push(key);
            // A zero-delay follow-up, as an awaited result would schedule.
            timers.set_after("show the result", now, ms(0));
        }
        assert_eq!(handled, ["show the loading frame"]);
        assert_eq!(timers.take_due(now), ["show the result"]);
    }

    #[test]
    fn a_repeating_timer_fires_once_per_round_and_does_not_catch_up() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set_every("spinner", start, ms(80));
        assert_eq!(timers.take_due(start + ms(79)), Vec::<&str>::new());
        assert_eq!(timers.take_due(start + ms(80)), ["spinner"]);
        assert_eq!(timers.deadline(&"spinner"), Some(start + ms(160)));
        // The loop was busy for a long while: one firing, then the usual interval.
        assert_eq!(timers.take_due(start + ms(1000)), ["spinner"]);
        assert_eq!(timers.deadline(&"spinner"), Some(start + ms(1080)));
        assert!(timers.cancel(&"spinner"));
        assert!(timers.is_empty());
    }

    #[test]
    fn a_timer_cancelled_or_replaced_during_a_round_does_not_fire_in_it() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set("finish the run", start);
        timers.set("flush the last text", start);
        timers.set("autosave", start);
        let round = timers.begin_round(start);
        assert_eq!(timers.pop_due(&round), Some("finish the run"));
        // Finishing the run flushes for itself and pushes the save back.
        assert!(timers.cancel(&"flush the last text"));
        timers.set("autosave", start);
        assert_eq!(timers.pop_due(&round), None);
        assert_eq!(timers.take_due(start), ["autosave"]);
        assert!(timers.is_empty());
    }

    #[test]
    fn repeating_timers_due_together_keep_their_order() {
        let start = Instant::now();
        let mut timers = Timers::new();
        timers.set_every("a", start, ms(10));
        timers.set_every("b", start, ms(10));
        for round in 1..=3 {
            assert_eq!(timers.take_due(start + ms(10 * round)), ["a", "b"]);
        }
    }
}
