//! Splits a provider's output into JSON records, one per line. This is framing only: each
//! provider adapter decides what its records mean.

use ubume_json::{Object, Value};
use ubume_text::js;

/// The default limit on one record, in UTF-16 units: 8 MiB.
pub const DEFAULT_MAX_RECORD_CHARS: usize = 8 * 1024 * 1024;

const TOO_LARGE: &str = "Provider protocol record exceeded the 8 MiB limit.";
const MALFORMED: &str = "Provider emitted malformed JSON output.";

/// A line framer over output chunks. Records go to `on_record`; non-blank lines that do not
/// start with `{` go to `on_diagnostic`. The first malformed or oversized record stops it for
/// good, and the reason is kept in [`JsonLines::error`].
pub struct JsonLines<R, D>
where
    R: FnMut(Object),
    D: FnMut(&str),
{
    on_record: R,
    on_diagnostic: D,
    max_record_chars: usize,
    pending: String,
    error: Option<&'static str>,
    records: u64,
}

impl<R: FnMut(Object)> JsonLines<R, fn(&str)> {
    /// A framer that drops non-JSON lines, with the default record limit.
    pub fn new(on_record: R) -> JsonLines<R, fn(&str)> {
        JsonLines::with_diagnostics(on_record, |_| {}, DEFAULT_MAX_RECORD_CHARS)
    }
}

impl<R: FnMut(Object), D: FnMut(&str)> JsonLines<R, D> {
    /// A framer that reports non-JSON lines to `on_diagnostic` and stops at records longer
    /// than `max_record_chars` UTF-16 units.
    pub fn with_diagnostics(on_record: R, on_diagnostic: D, max_record_chars: usize) -> Self {
        JsonLines {
            on_record,
            on_diagnostic,
            max_record_chars,
            pending: String::new(),
            error: None,
            records: 0,
        }
    }

    /// Why framing stopped, if it did.
    pub fn error(&self) -> Option<&'static str> {
        self.error
    }

    /// How many records were delivered.
    pub fn records(&self) -> u64 {
        self.records
    }

    fn line(&mut self, value: &str) {
        let text = js::trim(value);
        if text.is_empty() || self.error.is_some() {
            return;
        }
        if js::utf16_len(text) > self.max_record_chars {
            self.error = Some(TOO_LARGE);
            return;
        }
        if !text.starts_with('{') {
            (self.on_diagnostic)(text);
            return;
        }
        match ubume_json::parse(text) {
            Err(_) => self.error = Some(MALFORMED),
            Ok(Value::Object(record)) => {
                self.records += 1;
                (self.on_record)(record);
            }
            Ok(_) => {}
        }
    }

    /// Feeds one chunk of output; complete lines are framed at once.
    pub fn push(&mut self, chunk: &str) {
        if self.error.is_some() {
            return;
        }
        let mut rest = chunk;
        while let Some(end) = rest.find('\n') {
            let mut line = std::mem::take(&mut self.pending);
            line.push_str(&rest[..end]);
            self.line(&line);
            if self.error.is_some() {
                return;
            }
            rest = &rest[end + 1..];
        }
        self.pending.push_str(rest);
        if js::utf16_len(&self.pending) > self.max_record_chars {
            self.error = Some(TOO_LARGE);
            self.pending.clear();
        }
    }

    /// Frames whatever is left after the last line break.
    pub fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.line(&pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_split_across_chunks_are_joined_and_noise_is_reported() {
        let mut records = Vec::new();
        let mut notes = Vec::new();
        let mut framer = JsonLines::with_diagnostics(
            |record| records.push(record),
            |line| notes.push(line.to_string()),
            DEFAULT_MAX_RECORD_CHARS,
        );
        framer.push("{\"a\":");
        framer.push("1}\n  warning  \n[1]\n{\"b\"");
        framer.push(":2}");
        framer.flush();
        assert_eq!(framer.records(), 2);
        assert_eq!(framer.error(), None);
        drop(framer);
        assert_eq!(records.len(), 2);
        assert_eq!(notes, ["warning", "[1]"]);
    }

    #[test]
    fn a_malformed_or_oversized_record_stops_framing() {
        let mut count = 0;
        let mut framer = JsonLines::new(|_| count += 1);
        framer.push("{bad}\n{\"a\":1}\n");
        assert_eq!(framer.error(), Some(MALFORMED));
        assert_eq!(framer.records(), 0);
        let mut small = JsonLines::with_diagnostics(|_| {}, |_| {}, 4);
        small.push("{\"a\"");
        assert_eq!(small.error(), None);
        small.push(":1");
        assert_eq!(small.error(), Some(TOO_LARGE));
    }
}
