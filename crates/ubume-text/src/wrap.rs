//! Wrapping, truncation and shared text normalization: the rest of the reference's
//! `src/core/shared/text.ts`.

use std::borrow::Cow;

use crate::js;
use crate::units::{TextUnit, split_at_column, units};
use crate::width::width;

/// How a wrapped row ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakType {
    /// Wrapped because the next unit did not fit.
    Soft,
    /// Ended by a line break in the source.
    Hard,
    /// The last row.
    End,
}

/// One wrapped row. `start` and `end` are UTF-16 offsets into the normalized text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedRow {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub break_type: BreakType,
}

fn is_blank(unit: &TextUnit<'_>) -> bool {
    unit.text == " " || unit.text == "\t"
}

/// The last word boundary inside `row`: where to cut and where the next row resumes.
fn find_word_boundary(row: &[TextUnit<'_>]) -> Option<(usize, usize)> {
    let mut index = row.len().checked_sub(2)?;
    loop {
        if is_blank(&row[index]) {
            let mut break_start = index;
            while break_start > 0 && is_blank(&row[break_start - 1]) {
                break_start -= 1;
            }
            let mut continuation = index + 1;
            while continuation < row.len() && is_blank(&row[continuation]) {
                continuation += 1;
            }
            if break_start > 0 && continuation < row.len() {
                return Some((break_start, continuation));
            }
            index = break_start;
        }
        index = index.checked_sub(1)?;
    }
}

fn row_text(row: &[TextUnit<'_>]) -> String {
    row.iter().map(|unit| unit.text).collect()
}

/// `wrapTextRows(text, maxWidth, firstLineWidth)`.
pub fn wrap_rows(text: &str, max_width: usize, first_line_width: Option<usize>) -> Vec<WrappedRow> {
    let normalized = normalize_line_breaks(text);
    let length = js::utf16_len(&normalized);
    let safe_width = max_width.max(1);
    let safe_first = first_line_width.unwrap_or(max_width).max(1);
    let mut rows: Vec<WrappedRow> = Vec::new();
    let mut row: Vec<TextUnit<'_>> = Vec::new();
    let mut row_width = 0;
    let mut skipping_soft_whitespace = false;

    let push = |rows: &mut Vec<WrappedRow>, row: &[TextUnit<'_>], end: usize, kind: BreakType| {
        rows.push(WrappedRow {
            text: row_text(row),
            start: row.first().map_or(end, |unit| unit.start),
            end,
            break_type: kind,
        });
    };

    for unit in units(&normalized) {
        if unit.text == "\n" {
            push(&mut rows, &row, unit.start, BreakType::Hard);
            row.clear();
            row_width = 0;
            skipping_soft_whitespace = false;
            continue;
        }
        if skipping_soft_whitespace && is_blank(&unit) {
            continue;
        }
        skipping_soft_whitespace = false;

        // Only the first emitted row honors the first-line width.
        let limit = if rows.is_empty() {
            safe_first
        } else {
            safe_width
        };
        if !row.is_empty() && row_width + unit.width > limit {
            let blank = is_blank(&unit);
            let unit_start = unit.start;
            row.push(unit);
            if let Some((break_start, continuation)) = find_word_boundary(&row) {
                let cut = row[break_start].start;
                push(&mut rows, &row[..break_start], cut, BreakType::Soft);
                row.drain(..continuation);
                row_width = row.iter().map(|unit| unit.width).sum();
            } else if blank {
                row.pop();
                push(&mut rows, &row, unit_start, BreakType::Soft);
                row.clear();
                row_width = 0;
                skipping_soft_whitespace = true;
            } else {
                let unit = row.pop().expect("the unit was just pushed");
                push(&mut rows, &row, unit_start, BreakType::Soft);
                row_width = unit.width;
                row.clear();
                row.push(unit);
            }
            continue;
        }

        row_width += unit.width;
        row.push(unit);
    }

    if row.is_empty() {
        rows.push(WrappedRow {
            text: String::new(),
            start: length,
            end: length,
            break_type: BreakType::End,
        });
    } else {
        push(&mut rows, &row, length, BreakType::End);
    }
    rows
}

/// `wrapPlainText(text, maxWidth, firstLineWidth)`.
pub fn wrap_plain(text: &str, max_width: usize, first_line_width: Option<usize>) -> Vec<String> {
    wrap_rows(text, max_width, first_line_width)
        .into_iter()
        .map(|row| row.text)
        .collect()
}

fn is_blank_run(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte == b' ' || byte == b'\t')
}

/// `text.split(/([ \t]+)/)`: alternating content and whitespace runs, empty strings included.
fn split_keeping_blank_runs(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b' ' || bytes[index] == b'\t' {
            let run_start = index;
            while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                index += 1;
            }
            tokens.push(&text[start..run_start]);
            tokens.push(&text[run_start..index]);
            start = index;
        } else {
            index += 1;
        }
    }
    tokens.push(&text[start..]);
    tokens
}

/// `wrapCommandText(text, maxWidth)`: command tokens with a two-space continuation indent.
pub fn wrap_command(text: &str, max_width: usize) -> Vec<String> {
    if max_width <= 2 {
        return Vec::new();
    }
    let normalized = normalize_line_breaks(text);
    let mut rows: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut line_width = 0;

    for token in split_keeping_blank_runs(&normalized) {
        if token.is_empty() {
            continue;
        }
        if token == "\n" {
            rows.push(std::mem::replace(&mut line, "  ".to_string()));
            line_width = 2;
            continue;
        }
        let mut token = Cow::Borrowed(token);
        let mut token_width = width(&token);
        let blank = is_blank_run(&token);

        // Skip leading whitespace on continuation lines.
        if blank && line == "  " {
            continue;
        }

        if line_width + token_width > max_width {
            if blank {
                rows.push(std::mem::replace(&mut line, "  ".to_string()));
                line_width = 2;
                continue;
            }
            if line_width > 2 {
                rows.push(std::mem::replace(&mut line, "  ".to_string()));
                line_width = 2;
            }
            // The token alone may exceed what is left after the indent.
            while token_width > max_width - line_width {
                let available = max_width - line_width;
                let split = split_at_column(&token, available);
                let rest = if split.before.is_empty() && !split.current.is_empty() {
                    // A wide grapheme may not fit after the indent. Emit it unindented so the
                    // token shrinks instead of looping forever.
                    if !js::trim(&line).is_empty() {
                        rows.push(js::trim_end(&line).to_string());
                    }
                    rows.push(split.current.to_string());
                    split.after.to_string()
                } else {
                    line.push_str(split.before);
                    rows.push(std::mem::take(&mut line));
                    format!("{}{}", split.current, split.after)
                };
                token = Cow::Owned(rest);
                token_width = width(&token);
                line = "  ".to_string();
                line_width = 2;
            }
        }
        line.push_str(&token);
        line_width += token_width;
    }

    if (!js::trim(&line).is_empty() || line == "  ") && line != "  " {
        rows.push(line);
    }
    if let Some(first) = rows.first_mut()
        && first.starts_with("  ")
        && !text.starts_with("  ")
    {
        first.drain(..2);
    }
    rows
}

/// `clampVisualText(text, maxWidth)`: truncates to a column count, ending with an ellipsis.
pub fn clamp_visual(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if width(text) <= max_width {
        return text.to_string();
    }
    let ellipsis = if max_width > 1 { "…" } else { "" };
    let suffix_width = width(ellipsis);
    let mut output = String::new();
    for unit in units(text) {
        let mut candidate = output.clone();
        candidate.push_str(unit.text);
        if width(&candidate) + suffix_width > max_width {
            break;
        }
        output = candidate;
    }
    output.push_str(ellipsis);
    output
}

/// `normalizeLineBreaks(text)`: CRLF and lone CR become LF.
pub fn normalize_line_breaks(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `formatDuration(ms)`: `850ms` below one second, otherwise `4.2s`.
pub fn format_duration(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{}ms", js::number_to_string(ms));
    }
    format!("{}s", js::to_fixed(ms / 1000.0, 1))
}

/// `stripAttachmentIds(text)`: removes the invisible ids composer chips carry
/// (U+2063, variation selectors U+FE00..U+FE09, U+2063).
pub fn strip_attachment_ids(text: &str) -> Cow<'_, str> {
    const MARK: char = '\u{2063}';
    if !text.contains(MARK) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(MARK) {
        let after = &rest[start + MARK.len_utf8()..];
        let selectors = after
            .char_indices()
            .find(|(_, scalar)| !('\u{FE00}'..='\u{FE09}').contains(scalar))
            .map_or(after.len(), |(index, _)| index);
        if selectors > 0 && after[selectors..].starts_with(MARK) {
            out.push_str(&rest[..start]);
            rest = &after[selectors + MARK.len_utf8()..];
        } else {
            out.push_str(&rest[..start + MARK.len_utf8()]);
            rest = after;
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `titleFromText(text, max)`: a single-line title, cut at `max` UTF-16 units with `...`.
pub fn title_from_text(text: &str, max: usize) -> String {
    let stripped = strip_attachment_ids(text);
    let mut collapsed = String::with_capacity(stripped.len());
    let mut in_space = false;
    for scalar in stripped.chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(scalar);
            in_space = false;
        }
    }
    let title = js::trim(&collapsed);
    if js::utf16_len(title) > max {
        let head = js::slice(title, 0, max as i64 - 3);
        format!("{}...", js::trim_end(head))
    } else {
        title.to_string()
    }
}

/// `clampText(text, max)`: keeps `max` UTF-16 units and appends the omitted count.
pub fn clamp_text(text: &str, max: usize) -> String {
    let length = js::utf16_len(text);
    if length > max {
        format!(
            "{}\n[… {} more characters]",
            js::slice(text, 0, max as i64),
            length - max
        )
    } else {
        text.to_string()
    }
}
