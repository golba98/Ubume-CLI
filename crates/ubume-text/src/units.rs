//! Grapheme units with source offsets and terminal widths (`getTextUnits`, `splitTextAtColumn`).

use unicode_segmentation::UnicodeSegmentation;

use crate::width::string_width;

/// One grapheme cluster. `start` and `end` are UTF-16 offsets, as in the reference, because
/// cursors and persisted drafts use them; `bytes` is the same span for slicing Rust strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextUnit<'a> {
    pub text: &'a str,
    pub start: usize,
    pub end: usize,
    pub bytes: std::ops::Range<usize>,
    pub width: usize,
}

/// `getTextUnits(text)`.
pub fn units(text: &str) -> Vec<TextUnit<'_>> {
    let mut out = Vec::new();
    let mut utf16 = 0;
    for (byte, segment) in text.grapheme_indices(true) {
        let length: usize = segment.chars().map(char::len_utf16).sum();
        out.push(TextUnit {
            text: segment,
            start: utf16,
            end: utf16 + length,
            bytes: byte..byte + segment.len(),
            width: string_width(segment),
        });
        utf16 += length;
    }
    out
}

/// The text before, at and after a visual column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSplit<'a> {
    pub before: &'a str,
    pub current: &'a str,
    pub after: &'a str,
}

/// `splitTextAtColumn(text, column)`.
pub fn split_at_column(text: &str, column: usize) -> ColumnSplit<'_> {
    let mut width = 0;
    for unit in units(text) {
        if width + unit.width > column {
            return ColumnSplit {
                before: &text[..unit.bytes.start],
                current: unit.text,
                after: &text[unit.bytes.end..],
            };
        }
        width += unit.width;
        if width > column {
            break;
        }
    }
    ColumnSplit {
        before: text,
        current: "",
        after: "",
    }
}
