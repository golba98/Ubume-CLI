//! The application's one waiting place.
//!
//! Everything that happens to the application arrives here: messages from worker threads (the
//! input reader, signal watcher, providers, saves, discovery) and timers. The application's
//! thread asks for the next event, handles it with exclusive access to its state, draws, and
//! asks again. Nothing else touches the state, so there are no locks and no callbacks holding
//! stale copies of it.
//!
//! Events are handed out in the order the reference's runtime runs its callbacks, because
//! code ported from it relies on that order:
//!
//! 1. Timers that are due fire first, as one round (see [`Timers`]).
//! 2. After a round, one waiting message is handled before the next round starts, so a timer
//!    that keeps setting itself for "now" cannot shut messages out.
//! 3. Then the caller's own deadline, if it has passed (a throttled redraw, a settling resize).
//! 4. Then messages, in the order they were sent.
//!
//! The clock is passed in. With [`SystemClock`] the wait is a real one. With [`ManualClock`]
//! no time passes at all: when nothing is waiting, the clock jumps to the next deadline, so a
//! test runs hours of timers in an instant and always in the same order.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ubume_core::clock::{self, Clock as _};

use super::timers::{Round, Timers};

/// What happened next.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<M, K> {
    /// A message arrived.
    Message(M),
    /// A timer came due.
    Timer(K),
    /// The deadline the caller passed to [`Driver::next`] has come.
    Deadline,
    /// Nothing is waiting and nothing is scheduled. Only a [`ManualClock`] reports this: it
    /// is how a test learns the application has gone quiet. A real wait just continues.
    Idle,
}

/// What a wait for a message came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited<M> {
    Message(M),
    /// The deadline came first.
    TimedOut,
    /// There is no deadline and no message will ever come.
    Never,
}

/// Where the driver gets the time, and how it waits.
pub trait Clock {
    fn now(&self) -> Instant;

    /// Waits for a message until `deadline`, or without limit when there is none.
    fn wait<M>(&mut self, inbox: &Receiver<M>, deadline: Option<Instant>) -> Waited<M>;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait<M>(&mut self, inbox: &Receiver<M>, deadline: Option<Instant>) -> Waited<M> {
        match deadline {
            Some(deadline) => {
                match inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(message) => Waited::Message(message),
                    Err(RecvTimeoutError::Timeout) => Waited::TimedOut,
                    // The driver keeps a sender of its own, so this cannot happen; if it
                    // somehow does, the deadline still has to be honoured.
                    Err(RecvTimeoutError::Disconnected) => {
                        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                        Waited::TimedOut
                    }
                }
            }
            None => match inbox.recv() {
                Ok(message) => Waited::Message(message),
                Err(_) => Waited::Never,
            },
        }
    }
}

/// A clock that only moves when told to, or when the driver has nothing to do until a
/// deadline. For tests.
///
/// Work on other threads takes no time on this clock: while there is some
/// ([`set_work_under_way`](Self::set_work_under_way)), it waits for its result instead of
/// moving on to the next timer, so a test does not depend on how fast the machine is.
#[derive(Debug, Clone)]
pub struct ManualClock {
    time: clock::ManualClock,
    work_under_way: bool,
}

/// How long a test may wait for work on another thread. Real time, and only ever reached
/// when that work is stuck.
const STUCK_WORK: Duration = Duration::from_secs(60);

impl ManualClock {
    /// The loop's side of `time`, which the application reads the time of day from: both move
    /// together.
    pub fn following(time: &clock::ManualClock) -> Self {
        Self {
            time: time.clone(),
            work_under_way: false,
        }
    }

    /// Says whether another thread is working on something that will send a message.
    pub fn set_work_under_way(&mut self, under_way: bool) {
        self.work_under_way = under_way;
    }

    /// Moves the clock forward.
    pub fn advance(&mut self, by: Duration) {
        self.time.advance(by);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.time.instant()
    }

    fn wait<M>(&mut self, inbox: &Receiver<M>, deadline: Option<Instant>) -> Waited<M> {
        if self.work_under_way {
            return match inbox.recv_timeout(STUCK_WORK) {
                Ok(message) => Waited::Message(message),
                Err(_) => panic!("work on another thread does not end"),
            };
        }
        match inbox.try_recv() {
            Ok(message) => Waited::Message(message),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => match deadline {
                Some(deadline) => {
                    let wait = deadline.saturating_duration_since(self.now());
                    self.time.advance(wait);
                    Waited::TimedOut
                }
                None => Waited::Never,
            },
        }
    }
}

/// The application's inbox and timers. `M` is the application's message type and `K` names
/// its timers.
#[derive(Debug)]
pub struct Driver<M, K, C = SystemClock> {
    sender: Sender<M>,
    inbox: Receiver<M>,
    timers: Timers<K>,
    clock: C,
    /// The round of due timers being handed out.
    round: Option<Round>,
    /// Whether a message is owed its turn before the next round of timers.
    message_first: bool,
}

impl<M, K: Clone + PartialEq> Driver<M, K, SystemClock> {
    /// A driver on the real clock.
    pub fn new() -> Self {
        Self::with_clock(SystemClock)
    }
}

impl<M, K: Clone + PartialEq> Default for Driver<M, K, SystemClock> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M, K: Clone + PartialEq, C: Clock> Driver<M, K, C> {
    /// A driver on `clock`.
    pub fn with_clock(clock: C) -> Self {
        let (sender, inbox) = mpsc::channel();
        Self {
            sender,
            inbox,
            timers: Timers::new(),
            clock,
            round: None,
            message_first: false,
        }
    }

    /// A handle a worker thread sends its results through.
    pub fn sender(&self) -> Sender<M> {
        self.sender.clone()
    }

    /// The time, from the driver's clock.
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The clock itself; a test moves a [`ManualClock`] through this.
    pub fn clock_mut(&mut self) -> &mut C {
        &mut self.clock
    }

    /// The timers.
    pub fn timers(&mut self) -> &mut Timers<K> {
        &mut self.timers
    }

    /// Sets the timer `key` to fire once `delay` from now, replacing one already set.
    pub fn set_timer(&mut self, key: K, delay: Duration) {
        let now = self.clock.now();
        self.timers.set_after(key, now, delay);
    }

    /// Sets the timer `key` to fire every `every` from now on, replacing one already set.
    pub fn set_repeating_timer(&mut self, key: K, every: Duration) {
        let now = self.clock.now();
        self.timers.set_every(key, now, every);
    }

    /// Removes the timer `key`. Returns whether there was one.
    pub fn cancel_timer(&mut self, key: &K) -> bool {
        self.timers.cancel(key)
    }

    /// Waits for the next event and returns it. `deadline` is a time the caller needs to be
    /// woken at for reasons of its own; pass `None` when there is none.
    pub fn next(&mut self, deadline: Option<Instant>) -> Event<M, K> {
        loop {
            if let Some(round) = self.round {
                if let Some(key) = self.timers.pop_due(&round) {
                    return Event::Timer(key);
                }
                self.round = None;
                self.message_first = true;
            }
            if std::mem::take(&mut self.message_first)
                && let Ok(message) = self.inbox.try_recv()
            {
                return Event::Message(message);
            }
            let now = self.clock.now();
            if self.timers.next_deadline().is_some_and(|at| at <= now) {
                self.round = Some(self.timers.begin_round(now));
                continue;
            }
            if deadline.is_some_and(|at| at <= now) {
                return Event::Deadline;
            }
            let until = [self.timers.next_deadline(), deadline]
                .into_iter()
                .flatten()
                .min();
            match self.clock.wait(&self.inbox, until) {
                Waited::Message(message) => return Event::Message(message),
                Waited::TimedOut => {}
                Waited::Never => return Event::Idle,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    fn driver() -> (Driver<&'static str, &'static str, ManualClock>, Instant) {
        let time = clock::ManualClock::new(0.0);
        let start = time.instant();
        (Driver::with_clock(ManualClock::following(&time)), start)
    }

    #[test]
    fn messages_arrive_in_the_order_they_were_sent_and_then_the_driver_is_idle() {
        let (mut driver, _) = driver();
        let worker = driver.sender();
        worker.send("first").unwrap();
        worker.send("second").unwrap();
        assert_eq!(driver.next(None), Event::Message("first"));
        assert_eq!(driver.next(None), Event::Message("second"));
        assert_eq!(driver.next(None), Event::Idle);
    }

    #[test]
    fn a_manual_clock_jumps_to_the_next_timer_instead_of_waiting() {
        let (mut driver, start) = driver();
        driver.set_timer("exit confirmation expires", ms(2000));
        driver.set_timer("autosave", ms(300));
        assert_eq!(driver.next(None), Event::Timer("autosave"));
        assert_eq!(driver.now(), start + ms(300));
        assert_eq!(driver.next(None), Event::Timer("exit confirmation expires"));
        assert_eq!(driver.now(), start + ms(2000));
        assert_eq!(driver.next(None), Event::Idle);
    }

    #[test]
    fn due_timers_go_before_waiting_messages() {
        let (mut driver, _) = driver();
        driver.sender().send("provider text").unwrap();
        driver.set_timer("spinner", ms(80));
        driver.clock_mut().advance(ms(80));
        assert_eq!(driver.next(None), Event::Timer("spinner"));
        assert_eq!(driver.next(None), Event::Message("provider text"));
    }

    #[test]
    fn a_message_already_waiting_is_handled_before_a_timer_that_is_not_yet_due() {
        let (mut driver, start) = driver();
        driver.sender().send("key press").unwrap();
        driver.set_timer("spinner", ms(80));
        assert_eq!(driver.next(None), Event::Message("key press"));
        assert_eq!(driver.now(), start);
        assert_eq!(driver.next(None), Event::Timer("spinner"));
    }

    #[test]
    fn a_timer_that_keeps_setting_itself_for_now_lets_messages_through() {
        let (mut driver, _) = driver();
        let worker = driver.sender();
        worker.send("one").unwrap();
        worker.send("two").unwrap();
        driver.set_timer("again", ms(0));
        let mut seen = Vec::new();
        for _ in 0..5 {
            let event = driver.next(None);
            if event == Event::Timer("again") {
                driver.set_timer("again", ms(0));
            }
            seen.push(event);
        }
        assert_eq!(
            seen,
            [
                Event::Timer("again"),
                Event::Message("one"),
                Event::Timer("again"),
                Event::Message("two"),
                Event::Timer("again"),
            ]
        );
    }

    #[test]
    fn handling_one_timer_can_cancel_another_due_in_the_same_round() {
        let (mut driver, _) = driver();
        driver.set_timer("finish the run", ms(50));
        driver.set_timer("flush the last text", ms(50));
        assert_eq!(driver.next(None), Event::Timer("finish the run"));
        assert!(driver.cancel_timer(&"flush the last text"));
        assert_eq!(driver.next(None), Event::Idle);
    }

    #[test]
    fn the_callers_deadline_comes_after_due_timers_and_before_messages() {
        let (mut driver, start) = driver();
        driver.sender().send("provider text").unwrap();
        driver.set_timer("spinner", ms(34));
        let redraw = Some(start + ms(34));
        // Nothing is due yet, so the waiting message goes first.
        assert_eq!(driver.next(redraw), Event::Message("provider text"));
        driver.sender().send("more provider text").unwrap();
        driver.clock_mut().advance(ms(34));
        assert_eq!(driver.next(redraw), Event::Timer("spinner"));
        // The message is owed its turn after a round of timers.
        assert_eq!(driver.next(redraw), Event::Message("more provider text"));
        driver.sender().send("yet more").unwrap();
        assert_eq!(driver.next(redraw), Event::Deadline);
        assert_eq!(driver.next(None), Event::Message("yet more"));
    }

    #[test]
    fn a_manual_clock_jumps_to_the_callers_deadline_too() {
        let (mut driver, start) = driver();
        driver.set_timer("autosave", ms(300));
        assert_eq!(driver.next(Some(start + ms(34))), Event::Deadline);
        assert_eq!(driver.now(), start + ms(34));
        assert_eq!(driver.next(None), Event::Timer("autosave"));
    }

    #[test]
    fn the_real_clock_waits_for_a_timer_and_wakes_for_a_message() {
        let mut driver: Driver<&str, &str> = Driver::new();
        let begun = Instant::now();
        driver.set_timer("soon", ms(20));
        assert_eq!(driver.next(None), Event::Timer("soon"));
        assert!(begun.elapsed() >= ms(20));

        let worker = driver.sender();
        let thread = std::thread::spawn(move || worker.send("from a worker").unwrap());
        driver.set_timer("far off", Duration::from_secs(60));
        assert_eq!(driver.next(None), Event::Message("from a worker"));
        thread.join().unwrap();
    }
}
