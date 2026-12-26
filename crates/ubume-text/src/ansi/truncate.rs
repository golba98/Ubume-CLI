//! A port of cli-truncate 6.0.0, for the options Ink passes (`position` only).

use super::slice;
use crate::width::string_width;

const ELLIPSIS: &str = "…";

/// Where the text is cut. Ink's `truncate` and `truncate-end` are `End`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncatePosition {
    Start,
    Middle,
    End,
}

fn is_sgr_parameter(byte: u8) -> bool {
    byte.is_ascii_digit() || byte == b';'
}

/// The byte length of the run of SGR sequences `text` starts with.
fn leading_sgr_span_end(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + 2 < bytes.len() && bytes[index] == 0x1B && bytes[index + 1] == b'[' {
        let mut cursor = index + 2;
        while cursor < bytes.len() && is_sgr_parameter(bytes[cursor]) {
            cursor += 1;
        }
        if cursor < bytes.len() && bytes[cursor] == b'm' {
            index = cursor + 1;
            continue;
        }
        break;
    }
    index
}

/// The byte offset where the run of SGR sequences `text` ends with begins.
fn trailing_sgr_span_start(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut start = bytes.len();
    while start > 1 && bytes[start - 1] == b'm' {
        // `cursor` is one past the byte being examined, so it can reach the string's start.
        let mut cursor = start - 1;
        while cursor > 0 && is_sgr_parameter(bytes[cursor - 1]) {
            cursor -= 1;
        }
        if cursor >= 2 && bytes[cursor - 2] == 0x1B && bytes[cursor - 1] == b'[' {
            start = cursor - 2;
            continue;
        }
        break;
    }
    start
}

/// Puts the ellipsis inside the styles the visible text ends with.
fn append_with_inherited_style(visible: &str, suffix: &str) -> String {
    let start = trailing_sgr_span_start(visible);
    format!("{}{suffix}{}", &visible[..start], &visible[start..])
}

/// Puts the ellipsis inside the styles the visible text starts with.
fn prepend_with_inherited_style(prefix: &str, visible: &str) -> String {
    let end = leading_sgr_span_end(visible);
    format!("{}{prefix}{}", &visible[..end], &visible[end..])
}

/// `cliTruncate(text, columns, {position})`.
pub fn truncate(text: &str, columns: usize, position: TruncatePosition) -> String {
    if columns < 1 {
        return String::new();
    }
    let length = string_width(text);
    if length <= columns {
        return text.to_string();
    }
    if columns == 1 {
        return ELLIPSIS.to_string();
    }
    let ellipsis_width = string_width(ELLIPSIS);
    match position {
        TruncatePosition::Start => {
            let right = slice(text, length - columns + ellipsis_width, Some(length));
            prepend_with_inherited_style(ELLIPSIS, &right)
        }
        TruncatePosition::Middle => {
            let half = columns / 2;
            let left = slice(text, 0, Some(half));
            let right = slice(
                text,
                length - (columns - half) + ellipsis_width,
                Some(length),
            );
            format!("{left}{ELLIPSIS}{right}")
        }
        TruncatePosition::End => {
            let left = slice(text, 0, Some(columns - ellipsis_width));
            append_with_inherited_style(&left, ELLIPSIS)
        }
    }
}
