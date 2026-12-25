//! How much of a child process's output a caller keeps after streaming it. Streaming
//! callbacks always see every chunk; this only bounds what is retained.
//!
//! Lengths are counted in UTF-16 code units, as the reference counts string lengths, and a
//! cut never splits a surrogate pair.

use std::collections::VecDeque;

use ubume_text::js::utf16_len;

/// What a run keeps of its output.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum OutputCapture {
    /// Everything, for callers that parse or persist the complete output.
    #[default]
    Full,
    /// The first and last `max_chars / 2` characters, with the amount dropped recorded, for
    /// callers that only inspect diagnostics. `max_chars` must be a whole number of at least
    /// two (a JavaScript safe integer).
    Bounded { max_chars: f64 },
}

/// The marker a bounded buffer places where it dropped output.
pub fn omission_marker(omitted_chars: u64) -> String {
    format!("\n[… {omitted_chars} characters of output omitted …]\n")
}

/// The byte offset of UTF-16 offset `units`, moved back to the start of a surrogate pair it
/// would split.
fn cut_before(text: &str, units: usize) -> usize {
    let mut seen = 0;
    for (index, scalar) in text.char_indices() {
        let next = seen + scalar.len_utf16();
        if next > units {
            return index;
        }
        seen = next;
    }
    text.len()
}

/// The byte offset of UTF-16 offset `units`, moved forward past a surrogate pair it would
/// split, with the UTF-16 offset actually used.
fn cut_after(text: &str, units: usize) -> (usize, usize) {
    let mut seen = 0;
    for (index, scalar) in text.char_indices() {
        if seen >= units {
            return (index, seen);
        }
        seen += scalar.len_utf16();
    }
    (text.len(), seen)
}

#[derive(Debug, Clone)]
struct Bounded {
    half: usize,
    head: String,
    head_length: usize,
    head_closed: bool,
    /// Kept as separate chunks, each with its UTF-16 length, so dropping the oldest data
    /// is cheap.
    tail: VecDeque<(String, usize)>,
    tail_length: usize,
    omitted: u64,
}

impl Bounded {
    fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut rest = text;
        if !self.head_closed {
            let room = self.half - self.head_length;
            let cut = if utf16_len(rest) <= room {
                rest.len()
            } else {
                cut_before(rest, room)
            };
            self.head.push_str(&rest[..cut]);
            self.head_length += utf16_len(&rest[..cut]);
            rest = &rest[cut..];
            if rest.is_empty() {
                return;
            }
            self.head_closed = true;
        }
        let length = utf16_len(rest);
        self.tail.push_back((rest.to_string(), length));
        self.tail_length += length;
        self.trim_tail();
    }

    fn trim_tail(&mut self) {
        while self.tail_length > self.half {
            let excess = self.tail_length - self.half;
            let Some((first, first_length)) = self.tail.front_mut() else {
                break;
            };
            if *first_length <= excess {
                let dropped = *first_length;
                self.tail.pop_front();
                self.tail_length -= dropped;
                self.omitted += dropped as u64;
                continue;
            }
            let (byte_cut, unit_cut) = cut_after(first, excess);
            first.drain(..byte_cut);
            *first_length -= unit_cut;
            self.tail_length -= unit_cut;
            self.omitted += unit_cut as u64;
        }
    }

    fn text(&self) -> String {
        let mut text = self.head.clone();
        if self.omitted > 0 {
            text.push_str(&omission_marker(self.omitted));
        }
        for (chunk, _) in &self.tail {
            text.push_str(chunk);
        }
        text
    }
}

#[derive(Debug, Clone)]
enum Storage {
    Full(String),
    Bounded(Bounded),
}

/// Output retained under an [`OutputCapture`] policy.
#[derive(Debug, Clone)]
pub struct OutputBuffer {
    storage: Storage,
}

impl OutputBuffer {
    /// A buffer for `capture`. A bounded budget that is not a whole number of at least two
    /// is refused rather than retaining unbounded output.
    pub fn new(capture: OutputCapture) -> Result<OutputBuffer, String> {
        let storage = match capture {
            OutputCapture::Full => Storage::Full(String::new()),
            OutputCapture::Bounded { max_chars } => {
                if !is_safe_integer(max_chars) || max_chars < 2.0 {
                    return Err("maxChars must be a safe integer of at least 2.".to_string());
                }
                Storage::Bounded(Bounded {
                    half: (max_chars / 2.0).floor() as usize,
                    head: String::new(),
                    head_length: 0,
                    head_closed: false,
                    tail: VecDeque::new(),
                    tail_length: 0,
                    omitted: 0,
                })
            }
        };
        Ok(OutputBuffer { storage })
    }

    /// Adds a chunk of output.
    pub fn append(&mut self, text: &str) {
        match &mut self.storage {
            Storage::Full(value) => value.push_str(text),
            Storage::Bounded(bounded) => bounded.append(text),
        }
    }

    /// The retained text; a bounded buffer marks where it dropped characters.
    pub fn text(&self) -> String {
        match &self.storage {
            Storage::Full(value) => value.clone(),
            Storage::Bounded(bounded) => bounded.text(),
        }
    }

    /// UTF-16 characters dropped from the middle; always zero for full capture.
    pub fn omitted_chars(&self) -> u64 {
        match &self.storage {
            Storage::Full(_) => 0,
            Storage::Bounded(bounded) => bounded.omitted,
        }
    }
}

/// `Number.isSafeInteger(value)`.
fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// A buffer for `capture`, refusing an invalid bounded budget.
pub fn create_output_buffer(capture: OutputCapture) -> Result<OutputBuffer, String> {
    OutputBuffer::new(capture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounded(max_chars: f64) -> OutputBuffer {
        create_output_buffer(OutputCapture::Bounded { max_chars }).unwrap()
    }

    #[test]
    fn full_capture_keeps_every_character() {
        let mut buffer = create_output_buffer(OutputCapture::Full).unwrap();
        let mut expected = String::new();
        for index in 0..100 {
            let line = format!("line {index}\n");
            buffer.append(&line);
            expected.push_str(&line);
        }
        assert_eq!(buffer.text(), expected);
        assert_eq!(buffer.omitted_chars(), 0);
    }

    #[test]
    fn bounded_capture_keeps_head_and_tail_with_an_explicit_omission_marker() {
        let mut buffer = bounded(10.0);
        buffer.append("0123456789");
        buffer.append("abcdefghij");
        assert_eq!(buffer.omitted_chars(), 10);
        assert_eq!(buffer.text(), format!("01234{}fghij", omission_marker(10)));
    }

    #[test]
    fn bounded_capture_below_its_limit_is_unchanged() {
        let mut buffer = bounded(64.0);
        buffer.append("short");
        buffer.append(" output");
        assert_eq!(buffer.text(), "short output");
        assert_eq!(buffer.omitted_chars(), 0);
    }

    #[test]
    fn bounded_capture_never_splits_a_surrogate_pair() {
        let mut buffer = bounded(6.0);
        for _ in 0..50 {
            buffer.append("a👩b");
        }
        // A Rust string cannot hold a lone surrogate, so what matters is that the cuts moved
        // to whole pairs: the head keeps `a👩` (three units) and the tail `👩b`.
        assert_eq!(
            buffer.text(),
            format!("a👩{}👩b", omission_marker(50 * 4 - 6))
        );
    }

    #[test]
    fn bounded_capture_memory_stays_bounded_for_large_streams() {
        let mut buffer = bounded(1024.0);
        let chunk = "x".repeat(4096);
        for _ in 0..2048 {
            buffer.append(&chunk);
        }
        assert_eq!(buffer.omitted_chars(), 2048 * 4096 - 1024);
        assert!(utf16_len(&buffer.text()) < 1200);
    }

    #[test]
    fn bounded_capture_rejects_invalid_budgets_instead_of_retaining_unbounded_output() {
        for max_chars in [f64::NAN, f64::INFINITY, -1.0, 0.0, 1.0, 2.5] {
            assert_eq!(
                create_output_buffer(OutputCapture::Bounded { max_chars }).unwrap_err(),
                "maxChars must be a safe integer of at least 2."
            );
        }
    }
}
