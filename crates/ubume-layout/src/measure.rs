//! Text measurement as Ink's text nodes report it to the layout engine (`measureText`,
//! `wrapText` and the text node's measure function).
//!
//! During layout the width offered to a text can be fractional (a share of a flex-grown or
//! percentage width) or undefined. wrap-ansi and cli-truncate then compare whole-number
//! widths with a fractional limit, which differs from any whole-number limit, so this module
//! reproduces their row breaking for such widths. Only the resulting size is used, so the
//! style sequences wrap-ansi adds at row breaks (which take no columns) are not rebuilt.

use unicode_segmentation::UnicodeSegmentation;

use ubume_text::ansi::{self, TruncatePosition, WrapOptions};
use ubume_text::string_width;

use crate::element::TextWrap;

/// `measureText(text)`: the widest line and the number of lines; nothing for empty text.
pub(crate) fn measure_text(text: &str) -> (f64, f64) {
    if text.is_empty() {
        return (0.0, 0.0);
    }
    let width = ansi::widest_line(text) as f64;
    let height = text.split('\n').count() as f64;
    (width, height)
}

/// `wrapText(text, maxWidth, wrapType)` for a whole-number width, as rendering uses it.
pub(crate) fn wrap_text(text: &str, max_width: usize, wrap: TextWrap) -> String {
    match wrap {
        TextWrap::Wrap => ansi::wrap(text, max_width, WrapOptions::INK_WRAP),
        TextWrap::Hard => ansi::wrap(text, max_width, WrapOptions::INK_HARD),
        TextWrap::Truncate | TextWrap::TruncateEnd => {
            ansi::truncate(text, max_width, TruncatePosition::End)
        }
        TextWrap::TruncateStart => ansi::truncate(text, max_width, TruncatePosition::Start),
        TextWrap::TruncateMiddle => ansi::truncate(text, max_width, TruncatePosition::Middle),
    }
}

/// The text node's measure function (`measureTextNode` in Ink's `dom.js`) for the width the
/// layout engine offers; NaN stands for an undefined width.
pub(crate) fn measure_text_node(text: &str, wrap: TextWrap, width: f64) -> (f64, f64) {
    let dimensions = measure_text(text);
    if dimensions.0 <= width {
        return dimensions;
    }
    if dimensions.0 >= 1.0 && width > 0.0 && width < 1.0 {
        return dimensions;
    }
    if width.is_finite() && width >= 0.0 && width.fract() == 0.0 {
        return measure_text(&wrap_text(text, width as usize, wrap));
    }
    measure_text(&wrap_text_unaligned(text, width, wrap))
}

/// `wrapText` for a fractional or undefined width: a string with the same lines and line
/// widths as the one Ink's call returns.
fn wrap_text_unaligned(text: &str, columns: f64, wrap: TextWrap) -> String {
    match wrap {
        TextWrap::Wrap => wrap_unaligned(text, columns, true),
        TextWrap::Hard => wrap_unaligned(text, columns, false),
        TextWrap::Truncate | TextWrap::TruncateEnd => {
            truncate_unaligned(text, columns, TruncatePosition::End)
        }
        TextWrap::TruncateStart => truncate_unaligned(text, columns, TruncatePosition::Start),
        TextWrap::TruncateMiddle => truncate_unaligned(text, columns, TruncatePosition::Middle),
    }
}

/// A column count large enough that wrap-ansi never breaks a row, used to have it normalize
/// a line (NFC and tab expansion) without wrapping it.
const UNBOUNDED: usize = u32::MAX as usize;

fn last(rows: &mut [String]) -> &mut String {
    let index = rows.len() - 1;
    &mut rows[index]
}

/// wrap-ansi's `wrapWord` with a fractional column count.
fn wrap_word(rows: &mut Vec<String>, word: &str, columns: f64) {
    const ESC: &str = "\u{1B}";
    const CSI: &str = "\u{9B}";
    const LINK: &str = "]8;;";
    let characters: Vec<&str> = word.graphemes(true).collect();
    let mut inside_escape = false;
    let mut inside_link = false;
    let mut visible = string_width(&ansi::strip(last(rows))) as f64;

    for (index, character) in characters.iter().copied().enumerate() {
        let character_width = string_width(character) as f64;
        if visible + character_width <= columns {
            last(rows).push_str(character);
        } else {
            rows.push(character.to_string());
            visible = 0.0;
        }

        let string_terminator =
            inside_link && character == ESC && characters.get(index + 1) == Some(&"\\");
        if (character == ESC || character == CSI) && !string_terminator {
            inside_escape = true;
            let candidate: String =
                characters[index + 1..(index + 1 + LINK.len()).min(characters.len())].concat();
            inside_link = candidate == LINK;
        }

        if inside_escape {
            if inside_link {
                if character == "\u{07}"
                    || (character == "\\" && index > 0 && characters[index - 1] == ESC)
                {
                    inside_escape = false;
                    inside_link = false;
                }
            } else if character == "m" {
                inside_escape = false;
            }
            continue;
        }

        visible += character_width;
        if visible == columns && index + 1 < characters.len() {
            rows.push(String::new());
            visible = 0.0;
        }
    }

    if visible == 0.0
        && !last(rows).is_empty()
        && rows.len() > 1
        && let Some(tail) = rows.pop()
    {
        last(rows).push_str(&tail);
    }
}

/// wrap-ansi's `exec` with `trim: false, hard: true`, for a fractional or NaN column count,
/// without the style bookkeeping at row breaks.
fn exec_unaligned(line: &str, columns: f64, word_wrap: bool) -> String {
    let words: Vec<&str> = line.split(' ').collect();
    let lengths: Vec<f64> = words.iter().map(|word| string_width(word) as f64).collect();
    let mut rows = vec![String::new()];

    for (index, word) in words.iter().copied().enumerate() {
        let mut row_length = string_width(last(&mut rows)) as f64;
        if index != 0 {
            // With `trim: false` the row is always closed when full, and the space kept.
            if row_length >= columns {
                rows.push(String::new());
                row_length = 0.0;
            }
            last(&mut rows).push(' ');
            row_length += 1.0;
        }

        let length = lengths[index];
        if word_wrap && length > columns {
            let remaining = columns - row_length;
            let breaks_starting_this_line = 1.0 + ((length - remaining - 1.0) / columns).floor();
            let breaks_starting_next_line = ((length - 1.0) / columns).floor();
            if breaks_starting_next_line < breaks_starting_this_line {
                rows.push(String::new());
            }
            wrap_word(&mut rows, word, columns);
            continue;
        }

        if row_length + length > columns && row_length > 0.0 && length > 0.0 {
            if !word_wrap && row_length < columns {
                wrap_word(&mut rows, word, columns);
                continue;
            }
            rows.push(String::new());
        }

        if row_length + length > columns && !word_wrap {
            wrap_word(&mut rows, word, columns);
            continue;
        }

        last(&mut rows).push_str(word);
    }
    rows.join("\n")
}

/// `wrapAnsi(text, columns, {trim: false, hard: true, wordWrap})` for a fractional or NaN
/// column count.
fn wrap_unaligned(text: &str, columns: f64, word_wrap: bool) -> String {
    let options = if word_wrap {
        WrapOptions::INK_WRAP
    } else {
        WrapOptions::INK_HARD
    };
    text.replace("\r\n", "\n")
        .split('\n')
        .map(|line| {
            // Normalizes and expands tabs; with this many columns nothing else changes.
            let line = ansi::wrap(line, UNBOUNDED, options);
            exec_unaligned(&line, columns, word_wrap)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `cliTruncate(text, columns, {position})` for a fractional or NaN column count.
fn truncate_unaligned(text: &str, columns: f64, position: TruncatePosition) -> String {
    const ELLIPSIS: &str = "…";
    if columns < 1.0 {
        return String::new();
    }
    if columns.is_nan() {
        // Every comparison with NaN fails: the end and middle cuts keep the whole text and
        // add the ellipsis, the start cut keeps nothing before it.
        return match position {
            TruncatePosition::Start => ELLIPSIS.to_string(),
            TruncatePosition::Middle | TruncatePosition::End => format!("{text}{ELLIPSIS}"),
        };
    }
    let length = string_width(text) as f64;
    if length <= columns {
        return text.to_string();
    }
    // slice-ansi gives every grapheme at least one column, so a fractional cut point keeps
    // the same characters as the whole number below it; only escape codes sitting exactly on
    // the cut can differ, and they take no columns.
    ansi::truncate(text, columns.floor() as usize, position)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_without_wrapping() {
        assert_eq!(measure_text_node("hello", TextWrap::Wrap, 5.0), (5.0, 1.0));
        assert_eq!(measure_text_node("", TextWrap::Wrap, 0.0), (0.0, 0.0));
        assert_eq!(
            measure_text_node("a\nbcd", TextWrap::Wrap, f64::NAN),
            (3.0, 2.0)
        );
    }

    #[test]
    fn a_text_asked_to_fit_under_one_column_keeps_its_size() {
        assert_eq!(measure_text_node("hello", TextWrap::Wrap, 0.5), (5.0, 1.0));
    }

    #[derive(serde::Deserialize)]
    struct Golden {
        cases: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        text: String,
        wrap: String,
        /// `null` for an undefined width.
        width: Option<f64>,
        size: (f64, f64),
    }

    fn wrap_mode(name: &str) -> TextWrap {
        match name {
            "wrap" => TextWrap::Wrap,
            "hard" => TextWrap::Hard,
            "truncate" => TextWrap::Truncate,
            "truncate-end" => TextWrap::TruncateEnd,
            "truncate-middle" => TextWrap::TruncateMiddle,
            _ => TextWrap::TruncateStart,
        }
    }

    #[test]
    fn measures_like_inks_text_nodes_at_any_width() {
        let golden: Golden = ubume_testkit::load_golden("layout", "measure.json");
        let mut report = ubume_testkit::Report::default();
        for case in &golden.cases {
            let width = case.width.unwrap_or(f64::NAN);
            report.check(
                || format!("{:?} {} at {:?}", case.text, case.wrap, case.width),
                measure_text_node(&case.text, wrap_mode(&case.wrap), width),
                case.size,
            );
        }
        report.finish("measure.json");
    }

    #[test]
    fn fractional_widths_break_like_wrap_ansi() {
        // `rowLength >= 2.5` only holds from 3, so "ab cd" keeps the space on the first row.
        assert_eq!(measure_text_node("ab cd", TextWrap::Wrap, 2.5), (3.0, 2.0));
        assert_eq!(measure_text_node("ab cd", TextWrap::Wrap, 2.0), (2.0, 3.0));
    }
}
