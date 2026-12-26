//! Inline markdown: code spans, emphasis, strikethrough, links and escapes, plus the table cell
//! scanner that shares its code-span rules.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js;

use super::word_chars::WORD_CHARS;
use super::{InlineKind, InlinePart, MAX_DEPTH};
use crate::render::terminal_answer_format::{
    JS_SPACE_CLASS, format_local_path_for_terminal, pattern, strip_angle_brackets,
};

/// Absolute and UNC paths, consumed verbatim so `_` or `\` inside them is not markup.
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"^(?:[A-Za-z]:[\\/]|\\\\[A-Za-z0-9_.-]|/[A-Za-z0-9_.-])[^{JS_SPACE_CLASS}`<>*|]*"
    ))
});
/// Link targets whose path-like labels are compacted for the terminal.
static LOCAL_LINK_TARGET: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:file:|[A-Za-z]:[\\/]|/(?:home|Users|workspace)/)"));

/// Characters a backslash makes literal.
fn is_escapable(byte: u8) -> bool {
    b"\\`*{}[]()#+-.!_|>~".contains(&byte)
}

/// Whether the UTF-16 unit before a `_` is a letter or number. An astral character contributes
/// a low surrogate there, which is neither.
fn is_word_unit(previous: Option<char>) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let code = previous as u32;
    if code > 0xFFFF {
        return false;
    }
    WORD_CHARS
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn char_before(text: &str, index: usize) -> Option<char> {
    text[..index].chars().next_back()
}

fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..).and_then(|rest| rest.chars().next())
}

/// Whether the character at `index` is whitespace; past the end counts as a space.
fn space_at(text: &str, index: usize) -> bool {
    char_at(text, index).is_none_or(js::is_whitespace)
}

/// End of the run of `byte` starting at `index`.
fn run_end(bytes: &[u8], index: usize, byte: u8) -> usize {
    let mut end = index;
    while bytes.get(end) == Some(&byte) {
        end += 1;
    }
    end
}

/// Start of the next backtick run of exactly `count` at or after `start`, so pipes inside
/// ``` ``a|b`` ``` are not cell delimiters.
fn code_end(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() {
        if bytes[index] != b'`' {
            index += 1;
            continue;
        }
        let end = run_end(bytes, index, b'`');
        if end - index == count {
            return Some(index);
        }
        index = end;
    }
    None
}

/// Splits a table row on unescaped `|` outside inline code, dropping the empty cells produced
/// by leading and trailing pipes. `None` when the line has no delimiter at all.
pub fn split_table_cells(line: &str) -> Option<Vec<String>> {
    let text = js::trim(line);
    let bytes = text.as_bytes();
    let mut cells: Vec<String> = Vec::new();
    let mut start = 0;
    let mut found = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                index += 2;
                continue;
            }
            b'`' => {
                let end = run_end(bytes, index, b'`');
                match code_end(bytes, end, end - index) {
                    Some(close) => index = close + (end - index),
                    None => index = end,
                }
                continue;
            }
            b'|' => {}
            _ => {
                index += 1;
                continue;
            }
        }
        cells.push(js::trim(&text[start..index]).to_string());
        start = index + 1;
        found = true;
        index += 1;
    }
    if !found {
        return None;
    }
    cells.push(js::trim(&text[start..]).to_string());
    if text.starts_with('|') {
        cells.remove(0);
    }
    if start == text.len() {
        cells.pop();
    }
    Some(cells)
}

/// Index of the closing emphasis or strike delimiter for `marker` (`*`, `**`, `***`, `__`,
/// `~~`, …) at or after `start`. Skips escapes and inline code, and ignores closers preceded by
/// whitespace.
fn delimiter_end(text: &str, marker: &[u8], start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let first = marker[0];
    let mut index = start;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b'`' {
            let end = run_end(bytes, index, b'`');
            if let Some(close) = code_end(bytes, end, end - index) {
                index = close + (end - index);
                continue;
            }
        }
        if bytes[index] != first {
            index += 1;
            continue;
        }
        let end = run_end(bytes, index, first);
        let run = end - index;
        let after_space = index == 0 || char_before(text, index).is_none_or(js::is_whitespace);
        if run < marker.len() || after_space {
            index = end;
            continue;
        }
        if marker.len() == 1 && run == 2 {
            index = end;
            continue;
        }
        // Leave the inner emphasis closer inside the outer bold delimiter.
        if marker.len() == 2 && run == 3 {
            let inner = bytes[start..index]
                .iter()
                .filter(|&&byte| byte == first)
                .count();
            if inner % 2 == 1 {
                return Some(index + 1);
            }
        }
        if marker.len() == 1 && run == 3 {
            return Some(index + 2);
        }
        return Some(index);
    }
    None
}

/// The emphasis, strike and link state a nested inline parse inherits.
#[derive(Debug, Clone, Default)]
pub(super) struct InlineStyle {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    underline: bool,
    target: Option<String>,
}

impl InlineStyle {
    fn part(&self, kind: InlineKind, text: String) -> InlinePart {
        InlinePart {
            kind,
            text,
            bold: self.bold,
            italic: self.italic,
            strikethrough: self.strikethrough,
            underline: self.underline,
            target: self.target.clone(),
        }
    }
}

/// Recursive inline parser; `style` accumulates nested emphasis. Recursion is capped at
/// [`MAX_DEPTH`] so adversarial nesting degrades to plain text.
pub(super) fn parse_inline_inner(text: &str, depth: usize, style: &InlineStyle) -> Vec<InlinePart> {
    if depth >= MAX_DEPTH {
        return vec![style.part(InlineKind::Text, text.to_string())];
    }
    let bytes = text.as_bytes();
    let mut parts: Vec<InlinePart> = Vec::new();
    let mut buffer = String::new();
    let flush = |buffer: &mut String, parts: &mut Vec<InlinePart>| {
        if !buffer.is_empty() {
            let kind = if style.bold {
                InlineKind::Bold
            } else {
                InlineKind::Text
            };
            parts.push(style.part(kind, std::mem::take(buffer)));
        }
    };
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let next = bytes.get(index + 1).copied();
        if (byte == b'/' || (byte == b'\\' && next == Some(b'\\')) || next == Some(b':'))
            && let Some(path) = PATH.find(&text[index..])
        {
            buffer.push_str(path.as_str());
            index += path.end();
            continue;
        }
        if byte == b'\\' && next.is_some_and(is_escapable) {
            buffer.push(char::from(bytes[index + 1]));
            index += 2;
            continue;
        }
        if byte == b'`' {
            let end = run_end(bytes, index, b'`');
            if let Some(close) = code_end(bytes, end, end - index) {
                flush(&mut buffer, &mut parts);
                parts.push(style.part(InlineKind::Code, text[end..close].to_string()));
                index = close + (end - index);
                continue;
            }
            buffer.push_str(&text[index..end]);
            index = end;
            continue;
        }
        if byte == b'[' && (index == 0 || bytes[index - 1] != b'!') {
            let mut label_end = index + 1;
            let mut brackets = 1;
            while label_end < bytes.len() {
                match bytes[label_end] {
                    b'\\' => {
                        label_end += 2;
                        continue;
                    }
                    b'[' => brackets += 1,
                    b']' => {
                        brackets -= 1;
                        if brackets == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                label_end += 1;
            }
            if brackets != 0 {
                buffer.push_str(&text[index..]);
                break;
            }
            if bytes.get(label_end + 1) == Some(&b'(') {
                let mut target_end = label_end + 2;
                let mut parentheses = 1;
                while target_end < bytes.len() {
                    match bytes[target_end] {
                        b'\\' => {
                            target_end += 2;
                            continue;
                        }
                        b'(' => parentheses += 1,
                        b')' => {
                            parentheses -= 1;
                            if parentheses == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    target_end += 1;
                }
                if parentheses == 0 {
                    flush(&mut buffer, &mut parts);
                    let target = strip_angle_brackets(&text[label_end + 2..target_end]).to_string();
                    let mut label = text[index + 1..label_end].to_string();
                    if LOCAL_LINK_TARGET.is_match(&target) && label.contains(['\\', '/']) {
                        label = format_local_path_for_terminal(&label);
                    }
                    let link_style = InlineStyle {
                        underline: true,
                        target: Some(target.clone()),
                        ..style.clone()
                    };
                    parts.extend(parse_inline_inner(&label, depth + 1, &link_style));
                    parts.push(InlinePart {
                        kind: InlineKind::Text,
                        text: format!(" ({target})"),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        underline: false,
                        target: Some(target),
                    });
                    index = target_end + 1;
                    continue;
                }
            }
        }
        if byte == b'*' || byte == b'_' || byte == b'~' {
            let run = run_end(bytes, index, byte) - index;
            let marker_len = if byte == b'~' { 2 } else { run.min(3) };
            let marker = vec![byte; marker_len];
            let in_word = byte == b'_' && is_word_unit(char_before(text, index));
            if !in_word
                && (byte != b'~' || run >= 2)
                && !space_at(text, index + marker_len)
                && let Some(close) = delimiter_end(text, &marker, index + marker_len)
            {
                flush(&mut buffer, &mut parts);
                let mut inner = style.clone();
                if byte == b'~' {
                    inner.strikethrough = true;
                } else {
                    if marker_len >= 2 {
                        inner.bold = true;
                    }
                    if marker_len % 2 == 1 {
                        inner.italic = true;
                    }
                }
                parts.extend(parse_inline_inner(
                    &text[index + marker_len..close],
                    depth + 1,
                    &inner,
                ));
                index = close + marker_len;
                continue;
            }
            buffer.push_str(&text[index..index + run]);
            index += run;
            continue;
        }
        let Some(character) = char_at(text, index) else {
            break;
        };
        buffer.push(character);
        index += character.len_utf8();
    }
    flush(&mut buffer, &mut parts);
    if parts.is_empty() {
        return vec![style.part(InlineKind::Text, String::new())];
    }
    parts
}
