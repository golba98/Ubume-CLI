//! The input broker between stdin and the key parser: it decodes raw bytes, takes out the
//! replies to Ubume's own terminal probes (kitty graphics, XTVERSION, device attributes, cell
//! size, background colour, iTerm2 capabilities) and passes everything else on unchanged.
//! A port of the reference's `terminalQueryInput.ts`.
//!
//! [`TerminalReplyFilter`] is the pure filter. [`TerminalQueryInput`] adds the decoder, the
//! deferred query and the reference's timers, as deadlines the caller polls with a clock.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js::utf16_len;

use super::string_decoder::Utf8Decoder;

const ESCAPE: char = '\u{1b}';
/// Replies that run until a terminator, so they are held while they arrive.
const STRING_PREFIXES: [&str; 5] = [
    "\u{1b}_Gi=314159;",
    "\u{1b}P>|",
    "\u{1b}]11;rgb:",
    "\u{1b}]1337;ReportCellSize=",
    "\u{1b}]1337;Capabilities=",
];
/// Every reply start, including the short CSI ones.
const PREFIXES: [&str; 7] = [
    STRING_PREFIXES[0],
    STRING_PREFIXES[1],
    STRING_PREFIXES[2],
    STRING_PREFIXES[3],
    STRING_PREFIXES[4],
    "\u{1b}[?",
    "\u{1b}[6;",
];
/// Held input reaching this many UTF-16 units is given up as not a reply.
const MAX_PENDING: usize = 512;

static REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\x1b_Gi=314159;[^\x1b]*\x1b\\",
        r"|\x1bP>\|[^\x1b]*\x1b\\",
        r"|\x1b\[\?[0-9;]+c",
        r"|\x1b\[6;[0-9]+;[0-9]+t",
        r"|\x1b\](?:11;rgb:|1337;(?:ReportCellSize=|Capabilities=))[^\x1b\x07]*(?:\x07|\x1b\\))",
    ))
    .expect("a valid terminal reply pattern")
});

/// `ESC [ ?` or `ESC [ 6 ;` followed only by digits and semicolons (at least one when
/// `need_parameter`).
fn is_csi_reply_prefix(text: &str, need_parameter: bool) -> bool {
    let Some(rest) = text
        .strip_prefix("\u{1b}[?")
        .or_else(|| text.strip_prefix("\u{1b}[6;"))
    else {
        return false;
    };
    (!need_parameter || !rest.is_empty())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b';')
}

/// Whether `text` is shorter than [`MAX_PENDING`] UTF-16 units. A UTF-16 unit takes at most
/// three UTF-8 bytes, so long text is rejected without counting.
fn is_short(text: &str) -> bool {
    text.len() < 3 * MAX_PENDING && utf16_len(text) < MAX_PENDING
}

/// What one push through the filter produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilteredInput {
    /// Input that is not a probe reply, to pass on.
    pub input: String,
    /// Complete probe replies, in arrival order.
    pub replies: Vec<String>,
}

/// Separates replies to Ubume's terminal probes from typed input, holding a possible reply
/// while it arrives in fragments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalReplyFilter {
    pending: String,
}

impl TerminalReplyFilter {
    /// A filter holding nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds decoded input. While `active` (a probe has been sent), replies are taken out and
    /// a possible reply prefix is held; otherwise everything passes through.
    pub fn push(&mut self, input: &str, active: bool) -> FilteredInput {
        let mut pending = std::mem::take(&mut self.pending);
        pending.push_str(input);
        if !active {
            return FilteredInput {
                input: pending,
                replies: Vec::new(),
            };
        }
        let mut output = String::new();
        let mut replies = Vec::new();
        let mut start = 0;
        while start < pending.len() {
            let rest = &pending[start..];
            if !rest.starts_with(ESCAPE) {
                // Text before the next Escape can neither be nor begin a reply.
                let skip = rest.find(ESCAPE).unwrap_or(rest.len());
                output.push_str(&rest[..skip]);
                start += skip;
                continue;
            }
            if let Some(found) = REPLY.find(rest) {
                replies.push(found.as_str().to_string());
                start += found.end();
                continue;
            }
            if is_short(rest)
                && (PREFIXES.iter().any(|prefix| prefix.starts_with(rest))
                    || is_csi_reply_prefix(rest, false)
                    || STRING_PREFIXES
                        .iter()
                        .any(|prefix| rest.starts_with(prefix)))
            {
                break;
            }
            output.push(ESCAPE);
            start += ESCAPE.len_utf8();
        }
        self.pending = pending[start..].to_string();
        FilteredInput {
            input: output,
            replies,
        }
    }

    /// Whether input is held.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Whether the held input is already recognisably a reply, not just `ESC` or `ESC [`.
    pub fn is_reply_prefix(&self) -> bool {
        is_csi_reply_prefix(&self.pending, true)
            || STRING_PREFIXES
                .iter()
                .any(|prefix| self.pending.starts_with(prefix))
    }

    /// Takes the held input.
    pub fn flush(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }
}

/// How long held input waits for the rest of a possible reply, in milliseconds.
pub const FLUSH_DELAY_MS: f64 = 40.0;
/// How long held input that is already recognisably a reply waits, in milliseconds.
pub const REPLY_FLUSH_DELAY_MS: f64 = 250.0;
/// How long a sent query waits for replies before its handler is dropped, in milliseconds.
pub const QUERY_TIMEOUT_MS: f64 = 750.0;

/// What the broker produced for the key parser and for the query's reply handler.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryInputOutput {
    /// Text for the key parser, one entry per write to its stream; feed each as one chunk.
    pub input: Vec<String>,
    /// Replies for the handler of the latest sent query, with the token it was sent with.
    pub replies: Vec<(u64, String)>,
}

/// The stdin broker: decoder, reply filter, deferred query and timers.
#[derive(Debug, Clone, Default)]
pub struct TerminalQueryInput {
    filter: TerminalReplyFilter,
    decoder: Utf8Decoder,
    /// A query has been sent; replies are filtered from then on.
    queried: bool,
    /// The token of the query whose handler receives replies.
    reply_to: Option<u64>,
    /// A query waiting for raw mode, with its token.
    deferred: Option<(String, u64)>,
    query_deadline: Option<f64>,
    flush_deadline: Option<f64>,
    disposed: bool,
}

impl TerminalQueryInput {
    /// A broker with no query sent.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw stdin bytes that arrived at `now_ms`.
    pub fn input(&mut self, data: &[u8], now_ms: f64) -> QueryInputOutput {
        let mut output = QueryInputOutput::default();
        if self.disposed {
            return output;
        }
        let text = self.decoder.write(data);
        let result = self.filter.push(&text, self.queried);
        if !result.input.is_empty() {
            output.input.push(result.input);
        }
        if let Some(token) = self.reply_to {
            output
                .replies
                .extend(result.replies.into_iter().map(|reply| (token, reply)));
        }
        self.flush_deadline = None;
        if self.filter.has_pending() {
            let delay = if self.filter.is_reply_prefix() {
                REPLY_FLUSH_DELAY_MS
            } else {
                FLUSH_DELAY_MS
            };
            self.flush_deadline = Some(now_ms + delay);
        }
        output
    }

    /// Sends a probe whose replies go to the handler identified by `token`. When the terminal
    /// is in raw mode (`source_is_raw`) the query is sent now and returned for the caller to
    /// write; otherwise it waits for [`set_raw_mode`](Self::set_raw_mode), replacing any
    /// query already waiting.
    pub fn query(
        &mut self,
        data: &str,
        token: u64,
        source_is_raw: bool,
        now_ms: f64,
    ) -> Option<String> {
        if self.disposed {
            return None;
        }
        if source_is_raw {
            return Some(self.send(data.to_string(), token, now_ms));
        }
        self.deferred = Some((data.to_string(), token));
        None
    }

    /// The key parser switched raw mode. Enabling it sends a waiting query, returned for the
    /// caller to write.
    pub fn set_raw_mode(&mut self, enabled: bool, now_ms: f64) -> Option<String> {
        if !enabled || self.disposed {
            return None;
        }
        let (data, token) = self.deferred.take()?;
        Some(self.send(data, token, now_ms))
    }

    fn send(&mut self, data: String, token: u64, now_ms: f64) -> String {
        self.queried = true;
        self.reply_to = Some(token);
        self.query_deadline = Some(now_ms + QUERY_TIMEOUT_MS);
        data
    }

    /// The earliest time [`poll`](Self::poll) has work to do.
    pub fn next_deadline(&self) -> Option<f64> {
        match (self.flush_deadline, self.query_deadline) {
            (Some(flush), Some(query)) => Some(flush.min(query)),
            (flush, query) => flush.or(query),
        }
    }

    /// Runs the timers that are due at `now_ms`: held input that did not become a reply is
    /// passed on, and a query that timed out stops receiving replies.
    pub fn poll(&mut self, now_ms: f64) -> QueryInputOutput {
        let mut output = QueryInputOutput::default();
        if self.disposed {
            return output;
        }
        if self.flush_deadline.is_some_and(|due| now_ms >= due) {
            self.flush_deadline = None;
            self.flush_held(&mut output);
        }
        if self.query_deadline.is_some_and(|due| now_ms >= due) {
            self.query_deadline = None;
            self.reply_to = None;
            self.flush_held(&mut output);
        }
        output
    }

    fn flush_held(&mut self, output: &mut QueryInputOutput) {
        let is_reply = self.filter.is_reply_prefix();
        let text = self.filter.flush();
        if !text.is_empty() && !is_reply {
            output.input.push(text);
        }
    }

    /// Stops the broker: timers, handler and waiting query are dropped and later input is
    /// ignored.
    pub fn dispose(&mut self) {
        self.disposed = true;
        self.flush_deadline = None;
        self.query_deadline = None;
        self.reply_to = None;
        self.deferred = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{TerminalQueryInput, TerminalReplyFilter};

    #[test]
    fn csi_prefix_needs_a_parameter_to_count_as_a_reply() {
        let mut filter = TerminalReplyFilter::new();
        assert_eq!(filter.push("\u{1b}[?", true).input, "");
        assert!(!filter.is_reply_prefix());
        assert_eq!(filter.push("6", true).input, "");
        assert!(filter.is_reply_prefix());
    }

    #[test]
    fn deferred_query_is_sent_when_raw_mode_starts() {
        let mut broker = TerminalQueryInput::new();
        assert_eq!(broker.query("Q", 1, false, 0.0), None);
        assert_eq!(broker.set_raw_mode(true, 5.0).as_deref(), Some("Q"));
        assert_eq!(broker.next_deadline(), Some(755.0));
        let output = broker.input(b"\x1b[?62;4ck", 10.0);
        assert_eq!(output.input, ["k"]);
        assert_eq!(output.replies, [(1, "\u{1b}[?62;4c".to_string())]);
    }

    #[test]
    fn held_escape_is_released_after_the_short_delay() {
        let mut broker = TerminalQueryInput::new();
        broker.query("Q", 0, true, 0.0);
        assert!(broker.input(b"\x1b", 100.0).input.is_empty());
        assert_eq!(broker.next_deadline(), Some(140.0));
        assert!(broker.poll(139.0).input.is_empty());
        assert_eq!(broker.poll(140.0).input, ["\u{1b}"]);
    }
}
