//! Splitting raw stdin chunks into input events, as Ink does: `input-parser.js` plus the stdin
//! handling of Ink's `App` component (UTF-8 decoding, the chunk loop and the 20 ms timer that
//! turns an Escape nobody completed into a lone Escape key).
//!
//! The parser does no I/O and reads no clock. The caller feeds every chunk it reads with the
//! time it arrived, and calls [`InputParser::flush_due`] once [`InputParser::flush_deadline`]
//! has passed without another chunk, exactly where Ink's timer would fire.

use super::string_decoder::Utf8Decoder;

const ESCAPE: char = '\u{1b}';
const PASTE_START: &str = "\u{1b}[200~";
const PASTE_END: &str = "\u{1b}[201~";

/// How long an incomplete escape sequence waits for the rest of its bytes before it is
/// delivered as typed, in milliseconds.
pub const PENDING_ESCAPE_FLUSH_MS: f64 = 20.0;

/// One event the parser emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// One key sequence or a run of text, to be parsed with
    /// [`parse_keypress`](super::keypress::parse_keypress).
    Key(String),
    /// The text between bracketed-paste markers.
    Paste(String),
}

impl InputEvent {
    /// The string Ink hands to `useInput` handlers for this event. With no `usePaste`
    /// listener (Ubume registers none), Ink emits a paste's text as ordinary input.
    pub fn text(&self) -> &str {
        match self {
            InputEvent::Key(text) | InputEvent::Paste(text) => text,
        }
    }
}

enum Parsed {
    Pending,
    Invalid,
    Sequence { end: usize },
}

fn is_csi_parameter(byte: u8) -> bool {
    (0x30..=0x3f).contains(&byte)
}

fn is_csi_intermediate(byte: u8) -> bool {
    (0x20..=0x2f).contains(&byte)
}

fn is_csi_final(byte: u8) -> bool {
    (0x40..=0x7e).contains(&byte)
}

/// Offsets are byte offsets into valid UTF-8. Every boundary the parser cuts at is an ASCII
/// byte, so they match the reference's UTF-16 offsets one for one.
fn parse_csi(input: &[u8], start: usize, prefix: usize) -> Parsed {
    let payload = start + prefix + 1;
    for (index, &byte) in input.iter().enumerate().skip(payload) {
        if is_csi_parameter(byte) || is_csi_intermediate(byte) {
            continue;
        }
        // Legacy function keys such as ESC [ [ A and ESC [ [ 5 ~.
        if byte == b'[' && index == payload {
            continue;
        }
        if is_csi_final(byte) {
            return Parsed::Sequence { end: index + 1 };
        }
        return Parsed::Invalid;
    }
    Parsed::Pending
}

fn parse_ss3(input: &[u8], start: usize, prefix: usize) -> Parsed {
    let end = start + prefix + 2;
    match input.get(end - 1) {
        None => Parsed::Pending,
        Some(&byte) if is_csi_final(byte) => Parsed::Sequence { end },
        Some(_) => Parsed::Invalid,
    }
}

fn parse_control(input: &[u8], start: usize, prefix: usize) -> Parsed {
    match input.get(start + prefix) {
        None => Parsed::Pending,
        Some(b'[') => parse_csi(input, start, prefix),
        Some(b'O') => parse_ss3(input, start, prefix),
        Some(_) => Parsed::Invalid,
    }
}

/// Parses the sequence starting at the Escape at `escape`; never returns `Invalid`.
fn parse_escape(input: &str, escape: usize) -> Parsed {
    let bytes = input.as_bytes();
    if escape == bytes.len() - 1 {
        return Parsed::Pending;
    }
    if bytes[escape + 1] == 0x1b {
        if escape + 2 >= bytes.len() {
            return Parsed::Pending;
        }
        return match parse_control(bytes, escape, 2) {
            Parsed::Invalid => Parsed::Sequence { end: escape + 2 },
            other => other,
        };
    }
    match parse_control(bytes, escape, 1) {
        Parsed::Invalid => {
            // Escape plus the whole next character (Alt+key).
            let next = input[escape + 1..].chars().next().map_or(1, char::len_utf8);
            Parsed::Sequence {
                end: escape + 1 + next,
            }
        }
        other => other,
    }
}

/// Text without Escapes, split so each backspace byte (`0x7F`, `0x08`) is its own event:
/// a held Backspace arrives as a run of them in one chunk. Other control characters stay in
/// the text, since they can legitimately appear in pasted text.
fn split_backspace_bytes(text: &str, events: &mut Vec<InputEvent>) {
    let mut segment_start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == 0x7f || byte == 0x08 {
            if index > segment_start {
                events.push(InputEvent::Key(text[segment_start..index].to_string()));
            }
            events.push(InputEvent::Key(text[index..=index].to_string()));
            segment_start = index + 1;
        }
    }
    if segment_start < text.len() {
        events.push(InputEvent::Key(text[segment_start..].to_string()));
    }
}

/// Splits `input` into events; returns them with the unfinished tail to keep for the next
/// chunk (empty, or starting with an Escape).
fn parse_keypresses(input: &str) -> (Vec<InputEvent>, String) {
    let mut events = Vec::new();
    let mut index = 0;
    while index < input.len() {
        let Some(offset) = input[index..].find(ESCAPE) else {
            split_backspace_bytes(&input[index..], &mut events);
            return (events, String::new());
        };
        let escape = index + offset;
        if escape > index {
            split_backspace_bytes(&input[index..escape], &mut events);
        }
        let end = match parse_escape(input, escape) {
            Parsed::Pending | Parsed::Invalid => return (events, input[escape..].to_string()),
            Parsed::Sequence { end } => end,
        };
        if &input[escape..end] == PASTE_START {
            let Some(found) = input[end..].find(PASTE_END) else {
                return (events, input[escape..].to_string());
            };
            let paste_end = end + found;
            events.push(InputEvent::Paste(input[end..paste_end].to_string()));
            index = paste_end + PASTE_END.len();
            continue;
        }
        events.push(InputEvent::Key(input[escape..end].to_string()));
        index = end;
    }
    (events, String::new())
}

/// Turns raw stdin chunks into input events with Ink's exact chunking and timing rules.
#[derive(Debug, Clone, Default)]
pub struct InputParser {
    decoder: Utf8Decoder,
    pending: String,
    flush_deadline: Option<f64>,
}

impl InputParser {
    /// A parser with nothing pending.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk of raw stdin bytes that arrived at `now_ms`, decoding it as UTF-8 the
    /// way Ink's `stdin.setEncoding("utf8")` does. A chunk that completes no character is held
    /// by the decoder and, like in Ink, leaves the pending-Escape timer untouched.
    pub fn push(&mut self, bytes: &[u8], now_ms: f64) -> Vec<InputEvent> {
        let text = self.decoder.write(bytes);
        self.push_text(&text, now_ms)
    }

    /// Feeds one chunk of already-decoded text that arrived at `now_ms` (for example the text
    /// [`TerminalQueryInput`](super::terminal_query_input::TerminalQueryInput) passes on).
    /// Empty text is ignored: Ink never sees an empty read.
    pub fn push_text(&mut self, text: &str, now_ms: f64) -> Vec<InputEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        self.flush_deadline = None;
        let mut input = std::mem::take(&mut self.pending);
        input.push_str(text);
        let (events, pending) = parse_keypresses(&input);
        self.pending = pending;
        if self.has_pending_escape() {
            self.flush_deadline = Some(now_ms + PENDING_ESCAPE_FLUSH_MS);
        }
        events
    }

    /// When the pending Escape must be delivered if no chunk arrives first, if one waits.
    pub fn flush_deadline(&self) -> Option<f64> {
        self.flush_deadline
    }

    /// Delivers the pending Escape once its deadline has passed, as Ink's timer does; `None`
    /// before the deadline or when nothing waits.
    pub fn flush_due(&mut self, now_ms: f64) -> Option<InputEvent> {
        match self.flush_deadline {
            Some(deadline) if now_ms >= deadline => {}
            _ => return None,
        }
        self.flush_deadline = None;
        self.flush_pending_escape().map(InputEvent::Key)
    }

    /// Whether an incomplete escape sequence (not a bracketed paste being assembled) waits for
    /// more bytes.
    pub fn has_pending_escape(&self) -> bool {
        self.pending.starts_with(ESCAPE)
            && !self.pending.starts_with(PASTE_START)
            && self.pending != "\u{1b}[200"
    }

    /// Takes whatever starts with an Escape and waits for more bytes, including an unfinished
    /// paste.
    pub fn flush_pending_escape(&mut self) -> Option<String> {
        if !self.pending.starts_with(ESCAPE) {
            return None;
        }
        Some(std::mem::take(&mut self.pending))
    }

    /// The unfinished input carried over to the next chunk.
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// Drops the pending input and the timer, as Ink does when it stops reading stdin. Bytes
    /// held by the UTF-8 decoder are kept, as Ink's stream keeps them.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.flush_deadline = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{InputEvent, InputParser};

    fn keys(events: &[InputEvent]) -> Vec<&str> {
        events.iter().map(InputEvent::text).collect()
    }

    #[test]
    fn splits_sequences_text_and_backspaces() {
        let mut parser = InputParser::new();
        let events = parser.push(b"ab\x1b[A\x7f\x7fc\x1b[1;5Cd", 0.0);
        assert_eq!(
            keys(&events),
            [
                "ab",
                "\u{1b}[A",
                "\u{7f}",
                "\u{7f}",
                "c",
                "\u{1b}[1;5C",
                "d"
            ]
        );
    }

    #[test]
    fn lone_escape_waits_for_its_deadline() {
        let mut parser = InputParser::new();
        assert!(parser.push(b"\x1b", 100.0).is_empty());
        assert_eq!(parser.flush_deadline(), Some(120.0));
        assert_eq!(parser.flush_due(119.0), None);
        assert_eq!(
            parser.flush_due(120.0),
            Some(InputEvent::Key("\u{1b}".into()))
        );
        assert_eq!(parser.flush_deadline(), None);
    }

    #[test]
    fn split_sequence_completes_on_the_next_chunk() {
        let mut parser = InputParser::new();
        assert!(parser.push(b"\x1b[", 0.0).is_empty());
        assert_eq!(keys(&parser.push(b"B", 5.0)), ["\u{1b}[B"]);
        assert_eq!(parser.flush_deadline(), None);
    }

    #[test]
    fn bracketed_paste_is_one_event_and_never_times_out() {
        let mut parser = InputParser::new();
        assert!(parser.push(b"\x1b[200~hello\n", 0.0).is_empty());
        assert!(!parser.has_pending_escape());
        assert_eq!(parser.flush_deadline(), None);
        let events = parser.push(b"world\x1b[201~x", 50.0);
        assert_eq!(
            events,
            [
                InputEvent::Paste("hello\nworld".into()),
                InputEvent::Key("x".into())
            ]
        );
    }
}
