//! Atomic "chip" tokens for large pastes and attachments in the composer.
//!
//! Large pastes, images and files are not inserted into the composer text verbatim. A
//! readable label (`[Pasted Content 1,234 chars]`, `[Image: name]`, `[File: name]`) is
//! inserted instead, followed by an invisible id wrapped in U+2063 (INVISIBLE SEPARATOR) and
//! written as variation selectors U+FE00..U+FE09, one per decimal digit. The id makes two
//! identical labels distinct registry keys while rendering as just the label.
//!
//! The real content lives in registries the app owns; this module only creates, locates,
//! deletes and expands tokens. Cursor movement and deletion treat a whole token as one unit.
//! Offsets are UTF-16 code units, like every composer cursor.

use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use ubume_core::clock::Millis;
use ubume_core::provider_runtime::types::ProviderImageAttachment;
use ubume_text::js;

use super::input_buffer::{InputEdit, slice16_from, slice16_to};

/// Pastes of at least this many code points become a chip instead of inline text.
pub const LARGE_PASTE_THRESHOLD: usize = 1_000;

/// A paste chip: its label and optional invisible id.
static PASTED_CONTENT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[Pasted Content ([0-9,]+) chars\](?:\x{2063}[\x{FE00}-\x{FE09}]+\x{2063})?")
        .expect("a valid paste chip pattern")
});

/// An image chip; the whole match (label plus optional invisible id) is the registry key.
pub static IMAGE_ATTACHMENT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[Image: ([^\]\n]+)\](?:\x{2063}[\x{FE00}-\x{FE09}]+\x{2063})?")
        .expect("a valid image chip pattern")
});

/// Any chip kind (paste, image, file), for cursor and deletion atomicity and validation.
static ATOMIC_CONTENT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\[Pasted Content [0-9,]+ chars\]|\[(?:Image|File): [^\]\n]+\])(?:\x{2063}[\x{FE00}-\x{FE09}]+\x{2063})?",
    )
    .expect("a valid chip pattern")
});

/// Chip token to pasted values. A list because the same token can appear more than once (the
/// invisible id is optional, so bare labels can repeat); the Nth occurrence expands to the
/// Nth entry.
pub type PastedContentRegistry = IndexMap<String, Vec<String>>;

/// Image chip token to the attachment sent to the provider.
pub type ImageAttachmentRegistry = IndexMap<String, ProviderImageAttachment>;

/// The `[start, end)` UTF-16 span of a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentSpan {
    /// Offset of the chip's first unit.
    pub start: usize,
    /// Offset just past the chip.
    pub end: usize,
}

/// Every chip in `value` as UTF-16 spans, in text order.
fn atomic_spans(value: &str) -> impl Iterator<Item = ContentSpan> + '_ {
    let mut last_byte = 0;
    let mut last_unit = 0;
    ATOMIC_CONTENT_PATTERN.find_iter(value).map(move |found| {
        last_unit += js::utf16_len(&value[last_byte..found.start()]);
        let start = last_unit;
        let end = start + js::utf16_len(found.as_str());
        last_unit = end;
        last_byte = found.end();
        ContentSpan { start, end }
    })
}

/// Code points, not UTF-16 units, so emoji and other astral text is not over-counted.
fn count_characters(value: &str) -> usize {
    value.chars().count()
}

/// The visible label for a pasted value, e.g. `[Pasted Content 1,234 chars]` (en-US grouping).
pub fn create_pasted_content_label(value: &str) -> String {
    format!(
        "[Pasted Content {} chars]",
        js::to_locale_string_en_us(count_characters(value) as f64)
    )
}

/// True when a paste should collapse into a chip (see [`LARGE_PASTE_THRESHOLD`]).
pub fn is_large_paste(value: &str) -> bool {
    count_characters(value) >= LARGE_PASTE_THRESHOLD
}

/// Encodes each decimal digit of `value` as variation selector U+FE00 plus the digit.
fn encode_invisible_id(value: u64) -> String {
    value
        .to_string()
        .bytes()
        .filter_map(|digit| char::from_u32(0xFE00 + u32::from(digit - b'0')))
        .collect()
}

/// The source of chip ids: a counter seeded from the clock, so ids differ across runs and
/// every token made in one process is unique. The app holds one and shares it with every
/// place that makes chips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicTokenIds {
    next: u64,
}

impl AtomicTokenIds {
    /// A counter seeded from `now` (`Date.now()`), as `now * 1000`.
    pub fn new(now: Millis) -> AtomicTokenIds {
        AtomicTokenIds {
            next: (now.max(0.0).trunc() as u64).saturating_mul(1000),
        }
    }

    /// The id the next token will carry.
    pub fn peek(&self) -> u64 {
        self.next
    }

    /// Appends a fresh invisible id to `label`, producing a unique chip token.
    pub fn create_atomic_content_token(&mut self, label: &str) -> String {
        let id = encode_invisible_id(self.next);
        self.next += 1;
        format!("{label}\u{2063}{id}\u{2063}")
    }

    /// A unique chip token for a pasted value (label plus invisible id).
    pub fn create_pasted_content_token(&mut self, value: &str) -> String {
        self.create_atomic_content_token(&create_pasted_content_label(value))
    }

    /// A unique `[Image: name]` chip token for an attachment.
    pub fn create_image_attachment_token(
        &mut self,
        attachment: &ProviderImageAttachment,
    ) -> String {
        self.create_atomic_content_token(&format!("[Image: {}]", attachment.name))
    }
}

/// Replaces every paste chip in `value` with its registered content, by occurrence order per
/// token. Unregistered chips stay as their literal text; image and file chips are untouched.
pub fn expand_pasted_content(value: &str, registry: &PastedContentRegistry) -> String {
    let mut offsets: HashMap<&str, usize> = HashMap::new();
    let mut out = String::with_capacity(value.len());
    let mut last = 0;
    for found in PASTED_CONTENT_PATTERN.find_iter(value) {
        out.push_str(&value[last..found.start()]);
        let label = found.as_str();
        let offset = offsets.entry(label).or_insert(0);
        let replacement = registry
            .get(label)
            .and_then(|values| values.get(*offset))
            .map_or(label, String::as_str);
        *offset += 1;
        out.push_str(replacement);
        last = found.end();
    }
    out.push_str(&value[last..]);
    out
}

/// The span of the chip (any kind) containing `cursor`, both edges included, or `None`.
pub fn find_pasted_content_span(value: &str, cursor: usize) -> Option<ContentSpan> {
    atomic_spans(value).find(|span| cursor >= span.start && cursor <= span.end)
}

/// Which way a cursor moves across a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizontalDirection {
    /// Towards the start of the text.
    Left,
    /// Towards the end of the text.
    Right,
}

/// Which way a deletion reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteDirection {
    /// Backspace: the text before the cursor.
    Backward,
    /// Delete: the text after the cursor.
    Forward,
}

/// When the cursor is on or inside a chip, the chip edge it should jump to for a left or
/// right move; `None` means "move normally".
pub fn move_across_pasted_content(
    value: &str,
    cursor: usize,
    direction: HorizontalDirection,
) -> Option<usize> {
    let span = find_pasted_content_span(value, cursor)?;
    match direction {
        HorizontalDirection::Left if cursor > span.start => Some(span.start),
        HorizontalDirection::Right if cursor < span.end => Some(span.end),
        _ => None,
    }
}

/// Deletes a whole chip when Backspace (cursor at its end) or Delete (cursor at its start)
/// touches it, or when the cursor is strictly inside one. Returns the new value with the
/// cursor at the chip's start, or `None` when no chip is affected.
pub fn delete_adjacent_pasted_content(
    value: &str,
    cursor: usize,
    direction: DeleteDirection,
) -> Option<InputEdit> {
    let span = atomic_spans(value).find(|span| {
        let adjacent = match direction {
            DeleteDirection::Backward => cursor == span.end,
            DeleteDirection::Forward => cursor == span.start,
        };
        adjacent || (cursor > span.start && cursor < span.end)
    })?;
    Some(InputEdit {
        value: format!(
            "{}{}",
            slice16_to(value, span.start),
            slice16_from(value, span.end)
        ),
        cursor_offset: span.start,
    })
}

/// Checks chips before expansion, so literal chip-like text inside files is safe.
///
/// Fails with a message for the user when any image, file or paste chip in `value` has no
/// registered content (for example a chip restored from history after its data was lost).
/// Paste chips are checked per occurrence, as [`expand_pasted_content`] expands them.
pub fn assert_attached_content<I, F>(
    value: &str,
    pastes: &PastedContentRegistry,
    images: &IndexMap<String, I>,
    files: &IndexMap<String, F>,
) -> Result<(), String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for found in ATOMIC_CONTENT_PATTERN.find_iter(value) {
        let token = found.as_str();
        if token.starts_with("[Image:") {
            if !images.contains_key(token) {
                return Err(
                    "An image attachment is unresolved. Reattach it before sending.".to_string(),
                );
            }
        } else if token.starts_with("[File:") {
            if !files.contains_key(token) {
                return Err(
                    "A file attachment is unresolved. Reattach it before sending.".to_string(),
                );
            }
        } else {
            let count = counts.entry(token).or_insert(0);
            if pastes
                .get(token)
                .and_then(|values| values.get(*count))
                .is_none()
            {
                return Err(
                    "Pasted content is unresolved. Paste it again before sending.".to_string(),
                );
            }
            *count += 1;
        }
    }
    Ok(())
}

/// The attachments whose image chips still appear in `value`, in text order. Chips removed
/// from the composer are thereby dropped from the request.
pub fn select_image_attachments(
    value: &str,
    registry: &ImageAttachmentRegistry,
) -> Vec<ProviderImageAttachment> {
    IMAGE_ATTACHMENT_PATTERN
        .find_iter(value)
        .filter_map(|found| registry.get(found.as_str()).cloned())
        .collect()
}
