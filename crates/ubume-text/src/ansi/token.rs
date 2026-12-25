//! A port of slice-ansi 9.0.0's `tokenize-ansi.js`: splits a string into SGR codes, hyperlinks,
//! other control sequences and visible characters with widths.
//!
//! Indices are byte offsets where the original uses UTF-16 offsets; every comparison the
//! original makes is against a BMP character, so the two walk the string identically.

use unicode_segmentation::UnicodeSegmentation;

use super::{as_code, is_style_close_code, style_close_code};
use crate::width::{is_emoji_presentation, is_wide_scalar};

const ESC: char = '\u{1B}';
const BEL: char = '\u{07}';
const C1_ST: char = '\u{9C}';
const ESC_ST: &str = "\u{1B}\\";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Fragment {
    Reset,
    End { end_code: String },
    Start { code: String, end_code: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hyperlink {
    pub code: String,
    pub open: bool,
    pub close_prefix: &'static str,
    pub terminator: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Token {
    Sgr {
        code: String,
        fragments: Vec<Fragment>,
    },
    Hyperlink(Hyperlink),
    Control {
        code: String,
    },
    Character {
        value: String,
        width: usize,
        continuation: bool,
    },
}

fn is_introducer(scalar: char) -> bool {
    matches!(scalar as u32, 27 | 144 | 152 | 155 | 156 | 157 | 158 | 159)
}

fn first_char(text: &str, index: usize) -> Option<char> {
    text[index..].chars().next()
}

fn control(code: &str, end: usize) -> Option<(Token, usize)> {
    Some((
        Token::Control {
            code: code.to_string(),
        },
        end,
    ))
}

fn sgr(code: impl std::fmt::Display) -> String {
    format!("\u{1B}[{code}m")
}

/// slice-ansi's own grapheme width: wide, flag or emoji-style clusters are 2, all others 1.
fn grapheme_width(grapheme: &str) -> usize {
    let mut regional_indicator = false;
    for scalar in grapheme.chars() {
        if is_wide_scalar(scalar) {
            return 2;
        }
        regional_indicator |= ('\u{1F1E6}'..='\u{1F1FF}').contains(&scalar);
    }
    let emoji_style = || {
        grapheme.chars().any(|scalar| {
            is_emoji_presentation(scalar) || scalar == '\u{FE0F}' || scalar == '\u{20E3}'
        })
    };
    if regional_indicator || emoji_style() {
        2
    } else {
        1
    }
}

/// `Number.parseInt(text, 10)` for the digit-and-colon strings SGR parameters consist of.
fn parse_int(text: Option<&&str>) -> Option<f64> {
    let text = text?;
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    text[..end].parse().ok()
}

fn sgr_fragments(code: &str) -> Vec<Fragment> {
    let (prefix, parameters) = if let Some(rest) = code.strip_prefix("\u{1B}[") {
        ("\u{1B}[", rest)
    } else if let Some(rest) = code.strip_prefix('\u{9B}') {
        ("\u{9B}", rest)
    } else {
        return Vec::new();
    };
    let parameters = &parameters[..parameters.len() - 1];
    let raw: Vec<&str> = if parameters.is_empty() {
        vec!["0"]
    } else {
        parameters.split(';').collect()
    };
    let open = |values: &[&str]| format!("{prefix}{}m", values.join(";"));

    let mut fragments = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let Some(number) = parse_int(raw.get(index)) else {
            index += 1;
            continue;
        };
        if number == 0.0 {
            fragments.push(Fragment::Reset);
            index += 1;
            continue;
        }
        if number == 38.0 || number == 48.0 {
            let end_code = sgr(if number == 38.0 { 39 } else { 49 });
            let color_type = parse_int(raw.get(index + 1));
            let length = match color_type {
                Some(5.0) if index + 2 < raw.len() => 3,
                Some(2.0) if index + 4 < raw.len() => 5,
                _ => 1,
            };
            fragments.push(Fragment::Start {
                code: open(&raw[index..index + length]),
                end_code,
            });
            index += length;
            continue;
        }
        let code_number = as_code(number);
        if let Some(code_number) = code_number
            && is_style_close_code(code_number)
        {
            fragments.push(Fragment::End {
                end_code: sgr(code_number),
            });
            index += 1;
            continue;
        }
        let end_code = code_number
            .and_then(style_close_code)
            .map_or_else(|| sgr(0), sgr);
        fragments.push(Fragment::Start {
            code: open(&raw[index..index + 1]),
            end_code,
        });
        index += 1;
    }

    if fragments.is_empty() {
        fragments.push(Fragment::Reset);
    }
    fragments
}

fn parse_csi(text: &str, index: usize) -> Option<(Token, usize)> {
    let start = match first_char(text, index)? {
        ESC if text[index + 1..].starts_with('[') => index + 2,
        '\u{9B}' => index + 2,
        _ => return None,
    };
    let mut canonical_sgr = true;
    for (offset, scalar) in text[start..].char_indices() {
        let at = start + offset;
        match scalar as u32 {
            0x40..=0x7E => {
                let code = &text[index..at + 1];
                if scalar != 'm' || !canonical_sgr {
                    return control(code, at + 1);
                }
                return Some((
                    Token::Sgr {
                        code: code.to_string(),
                        fragments: sgr_fragments(code),
                    },
                    at + 1,
                ));
            }
            0x30..=0x3F => {
                if !(scalar.is_ascii_digit() || scalar == ';' || scalar == ':') {
                    canonical_sgr = false;
                }
            }
            0x20..=0x2F => canonical_sgr = false,
            _ => return control(&text[index..at], at),
        }
    }
    control(&text[index..], text.len())
}

fn parse_hyperlink(text: &str, index: usize) -> Option<(Token, usize)> {
    let rest = &text[index..];
    let (prefix, close_prefix) = if rest.starts_with("\u{1B}]8;") {
        ("\u{1B}]8;", "\u{1B}]8;;")
    } else if rest.starts_with("\u{9D}8;") {
        ("\u{9D}8;", "\u{9D}8;;")
    } else {
        return None;
    };
    let search_from = index + prefix.len();
    let Some(uri_start) = text[search_from..]
        .find(';')
        .map(|found| found + search_from)
    else {
        return control(rest, text.len());
    };
    let first = uri_start + 1;
    for (offset, scalar) in text[first..].char_indices() {
        let at = first + offset;
        let (end, terminator) = if scalar == BEL {
            (at + 1, "\u{07}")
        } else if scalar == ESC && text[at + 1..].starts_with('\\') {
            (at + 2, ESC_ST)
        } else if scalar == C1_ST {
            (at + C1_ST.len_utf8(), "\u{9C}")
        } else {
            continue;
        };
        let link = Hyperlink {
            code: text[index..end].to_string(),
            open: at != first,
            close_prefix,
            terminator,
        };
        return Some((Token::Hyperlink(link), end));
    }
    control(rest, text.len())
}

fn parse_control_string(text: &str, index: usize) -> Option<(Token, usize)> {
    let first = first_char(text, index)?;
    let (start, bell_terminates) = match first as u32 {
        27 => match first_char(text, index + 1) {
            Some(']') => (index + 2, true),
            Some('P' | 'X' | '^' | '_') => (index + 2, false),
            Some('\\') => return control(ESC_ST, index + 2),
            _ => return None,
        },
        157 => (index + first.len_utf8(), true),
        144 | 152 | 158 | 159 => (index + first.len_utf8(), false),
        156 => return control("\u{9C}", index + first.len_utf8()),
        _ => return None,
    };
    for (offset, scalar) in text[start..].char_indices() {
        let at = start + offset;
        let end = if bell_terminates && scalar == BEL {
            at + 1
        } else if scalar == ESC && text[at + 1..].starts_with('\\') {
            at + 2
        } else if scalar == C1_ST {
            at + C1_ST.len_utf8()
        } else {
            continue;
        };
        return control(&text[index..end], end);
    }
    control(&text[index..], text.len())
}

fn parse_ansi(text: &str, index: usize) -> Option<(Token, usize)> {
    let first = first_char(text, index)?;
    if (first == ESC || first == '\u{9D}')
        && let Some(found) = parse_hyperlink(text, index)
    {
        return Some(found);
    }
    parse_control_string(text, index).or_else(|| parse_csi(text, index))
}

/// The ANSI code at `index`, if an introducer starts one there.
fn ansi_at(text: &str, index: usize) -> Option<(Token, usize)> {
    first_char(text, index)
        .filter(|scalar| is_introducer(*scalar))
        .and_then(|_| parse_ansi(text, index))
}

fn append_trailing_ansi(text: &str, mut index: usize, tokens: &mut Vec<Token>) {
    while let Some((token, end)) = ansi_at(text, index) {
        tokens.push(token);
        index = end;
    }
}

/// Whether `left` and `right` would join into one grapheme cluster if adjacent.
fn in_same_grapheme(left: &str, right: &str) -> bool {
    let pair = format!("{left}{right}");
    !pair
        .grapheme_indices(true)
        .any(|(start, _)| start == left.len())
}

/// The grapheme of the raw string that starts exactly at `index`.
fn raw_segment<'a>(text: &'a str, starts: &[usize], index: usize) -> Option<&'a str> {
    let position = starts.binary_search(&index).ok()?;
    let end = starts.get(position + 1).copied().unwrap_or(text.len());
    Some(&text[index..end])
}

fn has_ansi_split_continuation_ahead(
    text: &str,
    start: usize,
    previous: &str,
    starts: &[usize],
) -> bool {
    let mut index = start;
    let mut has_ansi = false;
    while index < text.len() {
        if let Some((_, end)) = ansi_at(text, index) {
            has_ansi = true;
            index = end;
            continue;
        }
        if !has_ansi {
            return false;
        }
        return match raw_segment(text, starts, index) {
            Some(segment) => in_same_grapheme(previous, segment),
            None => true,
        };
    }
    false
}

/// Used when an ANSI code sits inside a grapheme cluster: segments the visible characters
/// on their own and emits one token per scalar.
fn tokenize_with_visible_segmentation(text: &str, end: Option<usize>) -> Vec<Token> {
    let mut visible = String::new();
    let mut index = 0;
    while index < text.len() {
        if let Some((_, after)) = ansi_at(text, index) {
            index = after;
            continue;
        }
        let scalar = first_char(text, index).expect("index is inside the string");
        visible.push(scalar);
        index += scalar.len_utf8();
    }
    // (width, is continuation) per visible scalar.
    let mut metadata: Vec<(usize, bool)> = Vec::new();
    for grapheme in visible.graphemes(true) {
        let width = grapheme_width(grapheme);
        for (position, _) in grapheme.chars().enumerate() {
            metadata.push(if position == 0 {
                (width, false)
            } else {
                (0, true)
            });
        }
    }

    let mut tokens = Vec::new();
    let mut index = 0;
    let mut visible_index = 0;
    let mut visible_count = 0;
    while index < text.len() {
        if let Some((token, after)) = ansi_at(text, index) {
            tokens.push(token);
            index = after;
            continue;
        }
        let scalar = first_char(text, index).expect("index is inside the string");
        let (width, continuation) = metadata[visible_index];
        tokens.push(Token::Character {
            value: scalar.to_string(),
            width,
            continuation,
        });
        index += scalar.len_utf8();
        visible_index += 1;
        visible_count += width;

        if end.is_some_and(|end| visible_count >= end)
            && metadata
                .get(visible_index)
                .is_none_or(|(_, continuation)| !continuation)
        {
            append_trailing_ansi(text, index, &mut tokens);
            break;
        }
    }
    tokens
}

/// `tokenizeAnsi(text, {endCharacter: end})`. Stops once `end` visible columns are covered.
pub(super) fn tokenize(text: &str, end: Option<usize>) -> Vec<Token> {
    let starts: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(start, _)| start)
        .collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut visible_count = 0;
    let mut previous: Option<&str> = None;
    let mut ansi_since_last_visible = false;

    while index < text.len() {
        if let Some((token, after)) = ansi_at(text, index) {
            tokens.push(token);
            index = after;
            ansi_since_last_visible = true;
            continue;
        }
        let Some(segment) = raw_segment(text, &starts, index) else {
            return tokenize_with_visible_segmentation(text, end);
        };
        if ansi_since_last_visible
            && let Some(previous) = previous
            && in_same_grapheme(previous, segment)
        {
            return tokenize_with_visible_segmentation(text, end);
        }

        let width = grapheme_width(segment);
        tokens.push(Token::Character {
            value: segment.to_string(),
            width,
            continuation: false,
        });
        index += segment.len();
        visible_count += width;
        ansi_since_last_visible = false;
        previous = Some(segment);

        if end.is_some_and(|end| visible_count >= end) {
            if has_ansi_split_continuation_ahead(text, index, segment, &starts) {
                return tokenize_with_visible_segmentation(text, end);
            }
            append_trailing_ansi(text, index, &mut tokens);
            break;
        }
    }
    tokens
}
