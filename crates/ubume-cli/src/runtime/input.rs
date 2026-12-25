//! From the bytes read off the terminal to the keys the application handles.
//!
//! This joins the input stages ported in `ubume_term::input` in the order the reference runs
//! them, and turns their millisecond deadlines into [`Instant`]s for the
//! [`Driver`](super::driver::Driver):
//!
//! 1. the terminal-query broker takes replies to the app's own probes out of the stream;
//! 2. what is left reaches the raw watchers as one chunk of text;
//! 3. the key parser splits the chunk into keys, runs of text and pastes;
//! 4. each of those becomes the `(input, key)` pair that key handlers receive.
//!
//! # One read is one batch
//!
//! Everything a single read produces comes back from [`InputPump::feed`] as one list, and the
//! application must handle that whole list before it lets any state change show. The
//! reference does: when two keys arrive in one read, every handler runs for both keys against
//! the state as it was last drawn, and the screen is rebuilt once afterwards. A handler that
//! computes "the selection plus one" from that state therefore moves the selection once for
//! two arrow keys in one read, and so must the port. A timer that comes due is its own batch
//! ([`InputPump::poll`] fires one timer per call).
//!
//! Within a batch the order is the reference's: replies to probes first (their handlers run
//! as the bytes arrive), then the chunk for the raw watchers, then its keys.

use std::time::{Duration, Instant};

use ubume_term::input::terminal_query_input::QueryInputOutput;
use ubume_term::input::{InputParser, KeyInput, TerminalQueryInput, parse_input};

/// One thing for the application to handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// A reply to the probe that was sent with `token`.
    Reply { token: u64, text: String },
    /// A chunk of input text before it is split into keys: what the reference's listeners on
    /// the input stream's `data` event receive (the raw shortcut and mouse watchers).
    Chunk(String),
    /// One key, run of text or paste, as key handlers receive it. `text` is the string the
    /// key parser emitted; the focus manager compares it with Tab, Shift+Tab and Escape.
    Input { text: String, key: KeyInput },
}

/// What [`InputPump::resume`] hands back.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resumed {
    /// A probe that was waiting for the terminal to be read again: write it to the terminal.
    pub write: Option<String>,
    /// Input that came loose while nothing was reading, as one batch.
    pub batch: Vec<Delivery>,
}

/// The input stages and their timers.
#[derive(Debug, Clone)]
pub struct InputPump {
    query: TerminalQueryInput,
    parser: InputParser,
    /// Where the stages' millisecond clock starts.
    origin: Instant,
    /// The application is reading keys. While it is not, text the broker lets go is kept.
    reading: bool,
    held: String,
}

impl InputPump {
    /// A pump that is not reading yet; `origin` is any instant not after the first read.
    pub fn new(origin: Instant) -> Self {
        Self {
            query: TerminalQueryInput::new(),
            parser: InputParser::new(),
            origin,
            reading: false,
            held: String::new(),
        }
    }

    fn ms(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.origin).as_secs_f64() * 1000.0
    }

    fn instant(&self, ms: f64) -> Instant {
        self.origin + Duration::from_secs_f64(ms.max(0.0) / 1000.0)
    }

    /// Whether the application is reading keys.
    pub fn is_reading(&self) -> bool {
        self.reading
    }

    /// The application starts reading keys again (the terminal is in raw mode).
    pub fn resume(&mut self, now: Instant) -> Resumed {
        let at = self.ms(now);
        self.reading = true;
        let write = self.query.set_raw_mode(true, at);
        let held = std::mem::take(&mut self.held);
        let mut batch = Vec::new();
        self.chunk(held, at, &mut batch);
        Resumed { write, batch }
    }

    /// The application stops reading keys (the terminal is handed to another program). An
    /// unfinished key sequence is dropped, as the reference drops it.
    pub fn pause(&mut self) {
        self.reading = false;
        self.parser.reset();
    }

    /// Sends a probe whose replies come back as [`Delivery::Reply`] with `token`. Returns the
    /// text to write to the terminal now; while nothing is reading, the probe waits for
    /// [`resume`](Self::resume) instead, replacing any probe already waiting.
    pub fn query(&mut self, data: &str, token: u64, now: Instant) -> Option<String> {
        let at = self.ms(now);
        self.query.query(data, token, self.reading, at)
    }

    /// Feeds the bytes of one read. The result is one batch.
    pub fn feed(&mut self, bytes: &[u8], now: Instant) -> Vec<Delivery> {
        let at = self.ms(now);
        let output = self.query.input(bytes, at);
        self.deliver(output, at)
    }

    /// When [`poll`](Self::poll) next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let query = self.query.next_deadline();
        let parser = self.parser.flush_deadline();
        let earliest = match (query, parser) {
            (Some(query), Some(parser)) => Some(query.min(parser)),
            (query, parser) => query.or(parser),
        };
        earliest.map(|ms| self.instant(ms))
    }

    /// Fires the one timer that is due first, and returns its batch (which may be empty).
    /// `None` when no timer is due. Call it again until it returns `None`: each timer is a
    /// batch of its own.
    pub fn poll(&mut self, now: Instant) -> Option<Vec<Delivery>> {
        let at = self.ms(now);
        let due = |deadline: Option<f64>| deadline.filter(|ms| now >= self.instant(*ms));
        let query = due(self.query.next_deadline());
        let parser = due(self.parser.flush_deadline());
        match (query, parser) {
            (None, None) => None,
            // The broker's timer was set first when the two fall together.
            (Some(query), Some(parser)) if parser < query => Some(self.flush_key(at.max(parser))),
            (Some(query), _) => {
                let at = at.max(query);
                let output = self.query.poll(at);
                Some(self.deliver(output, at))
            }
            (None, Some(parser)) => Some(self.flush_key(at.max(parser))),
        }
    }

    /// Stops the pump for good: timers and a waiting probe are dropped, later input ignored.
    pub fn dispose(&mut self) {
        self.query.dispose();
        self.parser.reset();
        self.reading = false;
        self.held.clear();
    }

    /// An Escape that waited for the rest of a sequence is delivered as typed.
    fn flush_key(&mut self, at: f64) -> Vec<Delivery> {
        self.parser
            .flush_due(at)
            .map(|event| input(event.text()))
            .into_iter()
            .collect()
    }

    fn deliver(&mut self, output: QueryInputOutput, at: f64) -> Vec<Delivery> {
        let mut batch: Vec<Delivery> = output
            .replies
            .into_iter()
            .map(|(token, text)| Delivery::Reply { token, text })
            .collect();
        for text in output.input {
            self.chunk(text, at, &mut batch);
        }
        batch
    }

    fn chunk(&mut self, text: String, at: f64, batch: &mut Vec<Delivery>) {
        if text.is_empty() {
            return;
        }
        if !self.reading {
            self.held.push_str(&text);
            return;
        }
        let events = self.parser.push_text(&text, at);
        batch.push(Delivery::Chunk(text));
        batch.extend(events.iter().map(|event| input(event.text())));
    }
}

fn input(text: &str) -> Delivery {
    Delivery::Input {
        text: text.to_string(),
        key: parse_input(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump() -> (InputPump, Instant) {
        let origin = Instant::now();
        let mut pump = InputPump::new(origin);
        assert_eq!(pump.resume(origin), Resumed::default());
        (pump, origin)
    }

    fn after(origin: Instant, ms: u64) -> Instant {
        origin + Duration::from_millis(ms)
    }

    /// The batch as short text: `chunk:…`, `key:…` (the handler's input, or the key's name)
    /// and `reply#token:…`.
    fn show(batch: &[Delivery]) -> Vec<String> {
        batch
            .iter()
            .map(|delivery| match delivery {
                Delivery::Reply { token, text } => format!("reply#{token}:{text:?}"),
                Delivery::Chunk(text) => format!("chunk:{text:?}"),
                Delivery::Input { key, .. } if key.key.up_arrow => "key:up".to_string(),
                Delivery::Input { key, .. } if key.key.escape => "key:escape".to_string(),
                Delivery::Input { key, .. } if key.key.return_key => "key:return".to_string(),
                Delivery::Input { key, .. } => format!("key:{:?}", key.input),
            })
            .collect()
    }

    #[test]
    fn everything_in_one_read_is_one_batch_with_the_chunk_before_its_keys() {
        let (mut pump, origin) = pump();
        // Text that arrives together with a line break is one run of text, not text and Enter.
        assert_eq!(
            show(&pump.feed(b"\x1b[A\x1b[Aab\r", origin)),
            [
                "chunk:\"\\u{1b}[A\\u{1b}[Aab\\r\"",
                "key:up",
                "key:up",
                "key:\"ab\\r\""
            ]
        );
        assert_eq!(
            show(&pump.feed(b"\r", after(origin, 5))),
            ["chunk:\"\\r\"", "key:return"]
        );
        assert_eq!(pump.next_deadline(), None);
        assert_eq!(pump.poll(after(origin, 1000)), None);
    }

    #[test]
    fn a_lone_escape_waits_twenty_milliseconds_for_the_rest_of_a_sequence() {
        let (mut pump, origin) = pump();
        assert_eq!(show(&pump.feed(b"\x1b", origin)), ["chunk:\"\\u{1b}\""]);
        let deadline = pump.next_deadline().expect("the Escape is waiting");
        assert_eq!(deadline, after(origin, 20));
        assert_eq!(pump.poll(after(origin, 19)), None);
        assert_eq!(
            show(&pump.poll(deadline).expect("the timer is due")),
            ["key:escape"]
        );
        assert_eq!(pump.next_deadline(), None);
        assert_eq!(pump.poll(after(origin, 500)), None);

        // The rest arriving in time makes one key of the two reads.
        assert_eq!(
            show(&pump.feed(b"\x1b", after(origin, 600))),
            ["chunk:\"\\u{1b}\""]
        );
        assert_eq!(
            show(&pump.feed(b"[A", after(origin, 610))),
            ["chunk:\"[A\"", "key:up"]
        );
        assert_eq!(pump.next_deadline(), None);
    }

    #[test]
    fn a_character_split_across_two_reads_is_one_key() {
        let (mut pump, origin) = pump();
        let bytes = "é".as_bytes();
        assert_eq!(show(&pump.feed(&bytes[..1], origin)), Vec::<String>::new());
        assert_eq!(
            show(&pump.feed(&bytes[1..], after(origin, 1))),
            ["chunk:\"é\"", "key:\"é\""]
        );
    }

    #[test]
    fn replies_to_a_probe_leave_the_stream_and_come_before_the_keys_of_their_read() {
        let (mut pump, origin) = pump();
        assert_eq!(
            pump.query("\x1b[c", 7, origin).as_deref(),
            Some("\x1b[c"),
            "the terminal is being read, so the probe goes out at once"
        );
        assert_eq!(
            show(&pump.feed(b"x\x1b[?62;4cy", after(origin, 5))),
            ["reply#7:\"\\u{1b}[?62;4c\"", "chunk:\"xy\"", "key:\"xy\""]
        );
        // After 750 ms the probe stops listening; a later reply is still kept from the keys.
        let deadline = pump.next_deadline().expect("the probe's time limit");
        assert_eq!(deadline, after(origin, 750));
        assert_eq!(
            pump.poll(deadline).as_deref(),
            Some(&[][..]),
            "the limit passes with nothing to deliver"
        );
        assert_eq!(pump.next_deadline(), None);
        assert_eq!(
            show(&pump.feed(b"\x1b[?62;4c", after(origin, 800))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_probe_waits_until_the_terminal_is_read() {
        let origin = Instant::now();
        let mut pump = InputPump::new(origin);
        assert!(!pump.is_reading());
        assert_eq!(pump.query("\x1b[c", 1, origin), None);
        assert_eq!(pump.query("\x1b[>q", 2, origin), None, "replaces the first");
        let resumed = pump.resume(after(origin, 3));
        assert_eq!(resumed.write.as_deref(), Some("\x1b[>q"));
        assert_eq!(resumed.batch, Vec::new());
        assert_eq!(pump.next_deadline(), Some(after(origin, 753)));
        assert_eq!(
            show(&pump.feed(b"\x1b[?62;4c", after(origin, 9))),
            ["reply#2:\"\\u{1b}[?62;4c\""]
        );
    }

    #[test]
    fn a_pause_drops_half_a_key_sequence() {
        let (mut pump, origin) = pump();
        // Half an arrow key is waiting when the terminal is handed to another program.
        assert_eq!(
            show(&pump.feed(b"\x1b[", after(origin, 10))),
            ["chunk:\"\\u{1b}[\""]
        );
        assert!(pump.next_deadline().is_some());
        pump.pause();
        assert_eq!(pump.next_deadline(), None);
        assert_eq!(pump.resume(after(origin, 5000)), Resumed::default());
        assert_eq!(
            show(&pump.feed(b"A", after(origin, 5001))),
            ["chunk:\"A\"", "key:\"A\""],
            "the half sequence is gone, so this is a plain letter"
        );
    }

    #[test]
    fn input_the_broker_was_holding_is_a_batch_of_its_own_when_its_timer_fires() {
        let (mut pump, origin) = pump();
        assert!(pump.query("\x1b[c", 9, origin).is_some());
        // While a probe is out, an Escape might be the start of its reply: the broker holds it.
        assert_eq!(
            show(&pump.feed(b"\x1b", after(origin, 100))),
            Vec::<String>::new()
        );
        let held_until = pump.next_deadline().expect("the broker's hold");
        assert_eq!(held_until, after(origin, 140));
        assert_eq!(pump.poll(after(origin, 139)), None);
        // The hold ends: the Escape reaches the key parser, which waits for a sequence.
        assert_eq!(
            show(&pump.poll(held_until).expect("the hold ended")),
            ["chunk:\"\\u{1b}\""]
        );
        assert_eq!(pump.poll(held_until), None, "one timer for each call");
        let escape_at = pump.next_deadline().expect("the parser's wait");
        assert_eq!(escape_at, after(origin, 160));
        assert_eq!(
            show(&pump.poll(escape_at).expect("the wait ended")),
            ["key:escape"]
        );
        // What is left is the probe's own time limit.
        assert_eq!(pump.next_deadline(), Some(after(origin, 750)));
    }
}
