//! Reassembles pasted text from the chunks the key decoder delivers to the composer.
//!
//! Pastes arrive in two shapes, and both must end up as one insertion so the large-paste
//! threshold sees the whole paste:
//! 1. **Bracketed paste:** the terminal wraps the paste in `ESC[200~` … `ESC[201~`, and the
//!    payload may be split across several input events. Everything between the markers is
//!    buffered and emitted once, as a paste.
//! 2. **Unbracketed bursts:** the markers may be stripped, or the terminal may not send them.
//!    Then a large paste arrives as several plain text events in quick succession. A chunk of
//!    at least [`PASTE_CHUNK_CANDIDATE_MIN`] units (or any chunk while a burst is already
//!    buffering) starts or extends the burst, which is emitted as a paste once no chunk has
//!    arrived for [`PASTE_CHUNK_SETTLE_MS`].
//!
//! Short plain chunks are ordinary typing and are emitted at once as text.
//!
//! The settle timer is a deadline the caller polls with its clock, so tests drive it by hand.

use ubume_core::clock::Millis;
use ubume_text::js;

use super::composer_keymap::{
    BRACKETED_PASTE_END, BRACKETED_PASTE_START, PASTE_CHUNK_CANDIDATE_MIN, PASTE_CHUNK_SETTLE_MS,
};
use crate::input::input_buffer::normalize_input_text;

/// Reassembled input, in the order it must be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOutput {
    /// Typed text, inserted as-is (line endings normalized).
    Text(String),
    /// A complete paste; the composer decides whether it becomes a chip.
    Paste(String),
}

/// The paste reassembly state of one composer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PasteAssembler {
    /// Text inside an open bracketed paste, or `None` when no bracket is open.
    bracket_buffer: Option<String>,
    /// An unbracketed burst waiting for the settle timer, or `None` when none is pending.
    burst_buffer: Option<String>,
    /// When the settle timer fires, or `None` when it is not armed.
    burst_deadline: Option<Millis>,
}

impl PasteAssembler {
    /// An assembler with nothing buffered.
    pub fn new() -> PasteAssembler {
        PasteAssembler::default()
    }

    /// When the pending burst should be flushed by [`PasteAssembler::poll`], if one is armed.
    pub fn deadline(&self) -> Option<Millis> {
        self.burst_deadline
    }

    /// Feeds one text chunk received at `now`. A burst whose settle time has already passed
    /// is flushed first, as its timer would have fired before this chunk arrived.
    pub fn feed(&mut self, chunk: &str, now: Millis) -> Vec<PasteOutput> {
        let mut out = self.poll(now);
        let mut remaining = chunk.to_string();

        while !remaining.is_empty() {
            if let Some(buffer) = self.bracket_buffer.as_mut() {
                let Some(end) = BRACKETED_PASTE_END.find(&remaining) else {
                    buffer.push_str(&remaining);
                    return out;
                };
                buffer.push_str(&remaining[..end.start()]);
                let pasted = normalize_input_text(buffer);
                self.bracket_buffer = None;
                out.push(PasteOutput::Paste(pasted));
                remaining = remaining[end.end()..].to_string();
                continue;
            }

            let Some(start) = BRACKETED_PASTE_START.find(&remaining) else {
                // Coalesce burst chunks before the large-paste threshold applies, so a
                // multi-kilobyte paste cannot leak into the draft as smaller raw fragments.
                if self.burst_buffer.is_some()
                    || js::utf16_len(&remaining) >= PASTE_CHUNK_CANDIDATE_MIN
                {
                    self.buffer_burst(&remaining, now);
                } else {
                    out.push(PasteOutput::Text(normalize_input_text(&remaining)));
                }
                return out;
            };

            let prefix = &remaining[..start.start()];
            if !prefix.is_empty() {
                out.push(PasteOutput::Text(normalize_input_text(prefix)));
            }
            self.bracket_buffer = Some(String::new());
            remaining = remaining[start.end()..].to_string();
        }
        out
    }

    /// Flushes the pending burst when its settle time has come.
    pub fn poll(&mut self, now: Millis) -> Vec<PasteOutput> {
        match self.burst_deadline {
            Some(deadline) if now >= deadline => self.fire(),
            _ => Vec::new(),
        }
    }

    /// Runs the settle timer now if it is armed, whatever the time.
    pub fn fire(&mut self) -> Vec<PasteOutput> {
        if self.burst_deadline.is_none() {
            return Vec::new();
        }
        self.burst_deadline = None;
        match self.burst_buffer.take() {
            Some(buffered) if !buffered.is_empty() => vec![PasteOutput::Paste(buffered)],
            _ => Vec::new(),
        }
    }

    /// Disarms the settle timer without emitting the burst (the composer is going away).
    pub fn dispose(&mut self) {
        self.burst_deadline = None;
    }

    fn buffer_burst(&mut self, text: &str, now: Millis) {
        self.burst_buffer
            .get_or_insert_with(String::new)
            .push_str(text);
        self.burst_deadline = Some(now + PASTE_CHUNK_SETTLE_MS);
    }
}
