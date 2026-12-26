//! Styled characters as Ink's output buffer keeps them (@alcalzone/ansi-tokenize 0.3.0), the
//! escape strings Ink builds from them, and the terminal reading of those strings that turns
//! them into styled runs.

use unicode_segmentation::UnicodeSegmentation;

use ubume_term::{Color, Line, Style};

const ESC: char = '\u{1B}';
const RESET: &str = "\u{1B}[0m";
const LINK_PREFIX: &str = "\u{1B}]8;";

/// One active style: the code that opened it and the code that ends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Code {
    pub(crate) code: String,
    pub(crate) end: String,
}

/// A grapheme with the styles active where it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StyledChar {
    pub(crate) value: String,
    pub(crate) styles: Vec<Code>,
}

/// ansi-styles' `codes` table: the SGR number that ends each opening one.
fn close_of(code: u32) -> Option<u32> {
    Some(match code {
        0 => 0,
        1 | 2 => 22,
        3 => 23,
        4 => 24,
        53 => 55,
        7 => 27,
        8 => 28,
        9 => 29,
        30..=37 | 90..=97 => 39,
        40..=47 | 100..=107 => 49,
        _ => return None,
    })
}

fn sgr(code: u32) -> String {
    format!("\u{1B}[{code}m")
}

fn is_end_code(code: &str) -> bool {
    [0u32, 22, 23, 24, 55, 27, 28, 29, 39, 49]
        .iter()
        .any(|end| code == sgr(*end))
}

/// JavaScript `parseInt(text, 10)` for the leading digits, `None` for NaN.
fn parse_int_prefix(text: &str) -> Option<u64> {
    let text = text.trim_start_matches(|c: char| ubume_text::js::is_whitespace(c));
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1i8, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let count = digits.bytes().take_while(u8::is_ascii_digit).count();
    if count == 0 {
        return None;
    }
    let value: u64 = digits[..count].parse().unwrap_or(u64::MAX);
    // Negative codes never appear in the table; treat them as unknown.
    if sign < 0 && value != 0 {
        return Some(u64::MAX);
    }
    Some(value)
}

/// `getEndCode(code)`.
fn end_code(code: &str) -> String {
    if is_end_code(code) {
        return code.to_string();
    }
    if let Some(rest) = code.strip_prefix("\u{1B}[")
        && let Some(number) = rest.strip_suffix('m')
        && let Ok(value) = number.parse::<u32>()
        && number.bytes().all(|b| b.is_ascii_digit())
        && let Some(end) = close_of(value)
    {
        return sgr(end);
    }
    if code.starts_with(LINK_PREFIX) {
        if code.ends_with("\u{1B}\\") {
            return "\u{1B}]8;;\u{1B}\\".to_string();
        }
        if code.ends_with('\u{9C}') {
            return "\u{1B}]8;;\u{9C}".to_string();
        }
        return "\u{1B}]8;;\u{07}".to_string();
    }
    let rest: String = code.chars().skip(2).collect();
    if rest.starts_with("38") {
        return sgr(39);
    }
    if rest.starts_with("48") {
        return sgr(49);
    }
    match parse_int_prefix(&rest).and_then(|value| u32::try_from(value).ok()) {
        Some(value) => match close_of(value) {
            Some(end) => sgr(end),
            None => RESET.to_string(),
        },
        None => RESET.to_string(),
    }
}

fn is_intensity(code: &Code) -> bool {
    code.code == "\u{1B}[1m" || code.code == "\u{1B}[2m"
}

/// `reduceAnsiCodesIncremental(codes, newCodes)`.
fn reduce_incremental(codes: &[Code], new_codes: &[Code]) -> Vec<Code> {
    let mut out = codes.to_vec();
    for code in new_codes {
        if code.code == RESET {
            out.clear();
        } else if is_end_code(&code.code) {
            out.retain(|existing| existing.end != code.code);
        } else if is_intensity(code) {
            if !out
                .iter()
                .any(|existing| existing.code == code.code && existing.end == code.end)
            {
                out.push(code.clone());
            }
        } else {
            out.retain(|existing| existing.end != code.end);
            out.push(code.clone());
        }
    }
    out
}

/// `undoAnsiCodes(codes)`.
fn undo(codes: &[Code]) -> Vec<Code> {
    reduce_incremental(&[], codes)
        .into_iter()
        .rev()
        .map(|code| Code {
            code: code.end.clone(),
            end: code.end,
        })
        .collect()
}

/// `diffAnsiCodes(from, to)`.
fn diff(from: &[Code], to: &[Code]) -> Vec<Code> {
    let removed: Vec<Code> = from
        .iter()
        .filter(|code| {
            if is_intensity(code) {
                !to.iter().any(|other| other.code == code.code)
            } else {
                !to.iter().any(|other| other.end == code.end)
            }
        })
        .cloned()
        .collect();
    let mut out = undo(&removed);
    out.extend(
        to.iter()
            .filter(|code| !from.iter().any(|other| other.code == code.code))
            .cloned(),
    );
    out
}

/// `ansiCodesToString(codes)`: the codes, each distinct string once, in first-seen order.
fn codes_to_string(codes: &[Code], out: &mut String) {
    let mut seen: Vec<&str> = Vec::new();
    for code in codes {
        if !seen.contains(&code.code.as_str()) {
            seen.push(&code.code);
            out.push_str(&code.code);
        }
    }
}

/// `styledCharsToString(chars)`.
pub(crate) fn styled_chars_to_string(chars: &[&StyledChar]) -> String {
    let mut out = String::new();
    for (index, current) in chars.iter().enumerate() {
        if index == 0 {
            codes_to_string(&current.styles, &mut out);
        } else {
            codes_to_string(&diff(&chars[index - 1].styles, &current.styles), &mut out);
        }
        out.push_str(&current.value);
        if index + 1 == chars.len() {
            codes_to_string(&diff(&current.styles, &[]), &mut out);
        }
    }
    out
}

/// The index of the last character of the first OSC terminator at or after `from`.
fn osc_terminator(text: &[char], from: usize) -> Option<usize> {
    let mut index = from;
    while index < text.len() {
        match text[index] {
            '\u{07}' | '\u{9C}' => return Some(index),
            ESC if text.get(index + 1) == Some(&'\\') => return Some(index + 1),
            _ => {}
        }
        index += 1;
    }
    None
}

/// `parseLinkCode`: the length in chars of an OSC 8 hyperlink sequence at the start.
fn link_code_length(text: &[char]) -> Option<usize> {
    let prefix: Vec<char> = LINK_PREFIX.chars().collect();
    let matches = prefix
        .iter()
        .enumerate()
        .skip(1)
        .all(|(index, expected)| text.get(index) == Some(expected));
    if !matches {
        return None;
    }
    let params_end = (prefix.len()..text.len()).find(|index| text[*index] == ';')?;
    Some(osc_terminator(text, params_end + 1)? + 1)
}

/// `findSGRSequenceEndIndex`: the length in chars of an SGR sequence at the start.
fn sgr_length(text: &[char]) -> Option<usize> {
    let mut index = 2;
    while index < text.len() {
        let c = text[index];
        if c == 'm' {
            return Some(index + 1);
        }
        if c == ';' || c.is_ascii_digit() {
            index += 1;
            continue;
        }
        break;
    }
    None
}

/// `splitCompoundSGRSequences(code)`.
fn split_compound(code: &str) -> Vec<String> {
    if !code.contains(';') {
        return vec![code.to_string()];
    }
    let inner: String = {
        let chars: Vec<char> = code.chars().collect();
        chars[2..chars.len() - 1].iter().collect()
    };
    let parts: Vec<&str> = inner.split(';').collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < parts.len() {
        let raw = parts[index];
        if raw == "38" || raw == "48" {
            if index + 2 < parts.len() && parts[index + 1] == "5" {
                out.push(parts[index..index + 3].join(";"));
                index += 3;
                continue;
            } else if index + 4 < parts.len() && parts[index + 1] == "2" {
                out.push(parts[index..index + 5].join(";"));
                index += 5;
                continue;
            }
        }
        out.push(raw.to_string());
        index += 1;
    }
    out.into_iter()
        .map(|part| format!("\u{1B}[{part}m"))
        .collect()
}

enum Token {
    Ansi(Code),
    Char(String),
}

/// `tokenize(str)`: graphemes and escape codes.
fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut code_end = 0usize;
    for (offset, segment) in text.grapheme_indices(true) {
        if offset < code_end {
            continue;
        }
        let first = segment.chars().next().unwrap_or(' ');
        if first == ESC || first == '\u{9B}' {
            let rest: Vec<char> = text[offset..].chars().collect();
            let mut consumed = None;
            match rest.get(1) {
                Some(']') => {
                    if let Some(length) = link_code_length(&rest) {
                        let code: String = rest[..length].iter().collect();
                        let end = end_code(&code);
                        tokens.push(Token::Ansi(Code { code, end }));
                        consumed = Some(length);
                    } else if let Some(end) = osc_terminator(&rest, 2) {
                        consumed = Some(end + 1);
                    }
                }
                Some('[') => {
                    if let Some(length) = sgr_length(&rest) {
                        let code: String = rest[..length].iter().collect();
                        for individual in split_compound(&code) {
                            let end = end_code(&individual);
                            tokens.push(Token::Ansi(Code {
                                code: individual,
                                end,
                            }));
                        }
                        consumed = Some(length);
                    }
                }
                _ => {}
            }
            if let Some(length) = consumed {
                code_end = offset + rest[..length].iter().map(|c| c.len_utf8()).sum::<usize>();
                continue;
            }
        }
        tokens.push(Token::Char(segment.to_string()));
    }
    tokens
}

/// `styledCharsFromTokens(tokenize(line))`.
pub(crate) fn styled_chars(line: &str) -> Vec<StyledChar> {
    let mut codes: Vec<Code> = Vec::new();
    let mut out = Vec::new();
    for token in tokenize(line) {
        match token {
            Token::Ansi(code) => codes = reduce_incremental(&codes, &[code]),
            Token::Char(value) => out.push(StyledChar {
                value,
                styles: codes.clone(),
            }),
        }
    }
    out
}

/// One SGR parameter and its colon-separated sub-parameters.
type Param = Vec<u16>;

/// A terminal's reading of an SGR sequence (the rules of the `vt100` emulator, which keeps
/// bold and dim apart as most terminals do, plus strikethrough).
fn apply_sgr(params: &[Param], style: &mut Style) {
    fn byte(value: u16) -> Option<u8> {
        u8::try_from(value).ok()
    }
    /// The next parameter when it is a single number that fits a byte.
    fn single(params: &mut std::slice::Iter<'_, Param>) -> Option<u8> {
        match params.next().map(Vec::as_slice) {
            Some(&[value]) => byte(value),
            _ => None,
        }
    }
    let mut params = params.iter();
    while let Some(param) = params.next() {
        match param.as_slice() {
            [0] => *style = Style::PLAIN,
            [1] => style.bold = true,
            [2] => style.dim = true,
            [3] => style.italic = true,
            [4] => style.underline = true,
            [7] => style.inverse = true,
            [9] => style.strikethrough = true,
            [22] => {
                style.bold = false;
                style.dim = false;
            }
            [23] => style.italic = false,
            [24] => style.underline = false,
            [27] => style.inverse = false,
            [29] => style.strikethrough = false,
            [n @ (30..=37 | 90..=97)] => style.fg = byte(*n).map(Color::Ansi),
            [39] => style.fg = None,
            [n @ (40..=47 | 100..=107)] => style.bg = byte(*n - 10).map(Color::Ansi),
            [49] => style.bg = None,
            [layer @ (38 | 48), rest @ ..] => {
                let color = match rest {
                    [2, r, g, b] => match (byte(*r), byte(*g), byte(*b)) {
                        (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r, g, b)),
                        _ => None,
                    },
                    [5, index] => byte(*index).map(Color::Ansi256),
                    [] => match params.next().map(Vec::as_slice) {
                        Some(&[2]) => match (
                            single(&mut params),
                            single(&mut params),
                            single(&mut params),
                        ) {
                            (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r, g, b)),
                            _ => None,
                        },
                        Some(&[5]) => single(&mut params).map(Color::Ansi256),
                        _ => None,
                    },
                    _ => {
                        continue;
                    }
                };
                // A malformed color ends the sequence, as in the emulator.
                let Some(color) = color else {
                    return;
                };
                if *layer == 38 {
                    style.fg = Some(color);
                } else {
                    style.bg = Some(color);
                }
            }
            _ => {}
        }
    }
}

/// The states of a terminal's escape-sequence parser (the DEC VT500 machine as `vte`
/// implements it).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parse {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    Osc,
    /// A DCS, SOS, PM or APC string: everything up to the next ESC is swallowed.
    Swallow,
}

/// Reads Ink's output the way a terminal does and returns its rows as styled text. SGR
/// sequences change the style, OSC strings (hyperlinks) are not shown, and the pieces of
/// sequences that wrapping split apart are consumed as a terminal's parser consumes them.
/// Other control characters stay in the text, where a terminal acts on them the same way.
pub(crate) fn ansi_to_lines(text: &str) -> Vec<Line> {
    const CAN: char = '\u{18}';
    const SUB: char = '\u{1A}';
    let mut lines = Vec::new();
    let mut line = Line::new();
    let mut pending = String::new();
    let mut style = Style::PLAIN;
    let mut state = Parse::Ground;
    let mut params: Vec<Param> = Vec::new();
    let mut current: Param = Vec::new();
    let mut intermediates = false;

    for c in text.chars() {
        let code = u32::from(c);
        let executes = code < 0x20 && c != ESC && c != CAN && c != SUB;
        // Characters every state but the string states treat alike.
        if !matches!(state, Parse::Ground | Parse::Osc | Parse::Swallow) && executes {
            if c == '\n' {
                line.push(&pending, style);
                pending.clear();
                lines.push(std::mem::take(&mut line));
            } else {
                pending.push(c);
            }
            continue;
        }
        if c == CAN || c == SUB {
            state = Parse::Ground;
            continue;
        }
        if c == ESC {
            if state != Parse::Escape {
                params.clear();
                current.clear();
                intermediates = false;
            }
            state = Parse::Escape;
            continue;
        }
        match state {
            Parse::Ground => {
                if c == '\n' {
                    line.push(&pending, style);
                    pending.clear();
                    lines.push(std::mem::take(&mut line));
                } else {
                    pending.push(c);
                }
            }
            Parse::Escape => match c {
                '\u{20}'..='\u{2F}' => state = Parse::EscapeIntermediate,
                '[' => state = Parse::CsiEntry,
                ']' => state = Parse::Osc,
                'P' | 'X' | '^' | '_' => state = Parse::Swallow,
                '\u{30}'..='\u{7E}' => state = Parse::Ground,
                _ => {}
            },
            Parse::EscapeIntermediate => {
                if ('\u{30}'..='\u{7E}').contains(&c) {
                    state = Parse::Ground;
                }
            }
            Parse::CsiEntry | Parse::CsiParam | Parse::CsiIntermediate | Parse::CsiIgnore => {
                match c {
                    '\u{40}'..='\u{7E}' => {
                        if state != Parse::CsiIgnore {
                            params.push(std::mem::take(&mut current));
                            if c == 'm' && !intermediates {
                                line.push(&pending, style);
                                pending.clear();
                                let filled: Vec<Param> = params
                                    .iter()
                                    .map(|param| {
                                        if param.is_empty() {
                                            vec![0]
                                        } else {
                                            param.clone()
                                        }
                                    })
                                    .collect();
                                apply_sgr(&filled, &mut style);
                            }
                        }
                        state = Parse::Ground;
                    }
                    _ if state == Parse::CsiIgnore => {}
                    '\u{20}'..='\u{2F}' => {
                        intermediates = true;
                        state = Parse::CsiIntermediate;
                    }
                    '0'..='9' if state != Parse::CsiIntermediate => {
                        let digit = u16::from(c as u8 - b'0');
                        match current.last_mut() {
                            Some(value) => *value = value.saturating_mul(10).saturating_add(digit),
                            None => current.push(digit),
                        }
                        state = Parse::CsiParam;
                    }
                    ':' if state != Parse::CsiIntermediate => {
                        if current.is_empty() {
                            current.push(0);
                        }
                        current.push(0);
                        state = Parse::CsiParam;
                    }
                    ';' if state != Parse::CsiIntermediate => {
                        params.push(std::mem::take(&mut current));
                        state = Parse::CsiParam;
                    }
                    '<'..='?' if state == Parse::CsiEntry => {
                        intermediates = true;
                        state = Parse::CsiParam;
                    }
                    '0'..='?' => state = Parse::CsiIgnore,
                    _ => {}
                }
            }
            Parse::Osc => {
                if c == '\u{07}' {
                    state = Parse::Ground;
                }
            }
            Parse::Swallow => {}
        }
    }
    line.push(&pending, style);
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compound_codes_split_and_reduce() {
        let chars = styled_chars("\u{1B}[1;38;2;1;2;3ma\u{1B}[22mb");
        assert_eq!(chars.len(), 2);
        assert_eq!(chars[0].styles.len(), 2);
        assert_eq!(chars[1].styles.len(), 1);
        assert_eq!(chars[1].styles[0].code, "\u{1B}[38;2;1;2;3m");
        assert_eq!(chars[1].styles[0].end, "\u{1B}[39m");
    }

    #[test]
    fn losing_dim_beside_bold_writes_a_reset_that_clears_bold_too() {
        let both = styled_chars("\u{1B}[1m\u{1B}[2ma");
        let bold = styled_chars("\u{1B}[1mb");
        let row = [&both[0], &bold[0]];
        let text = styled_chars_to_string(&row);
        assert_eq!(text, "\u{1B}[1m\u{1B}[2ma\u{1B}[22mb\u{1B}[22m");
        let lines = ansi_to_lines(&text);
        assert!(lines[0].runs[0].style.bold && lines[0].runs[0].style.dim);
        assert_eq!(lines[0].runs[1].text, "b");
        assert!(!lines[0].runs[1].style.bold);
    }

    #[test]
    fn unknown_codes_end_with_a_reset() {
        assert_eq!(end_code("\u{1B}[5m"), RESET);
        assert_eq!(end_code("\u{1B}[m"), RESET);
        assert_eq!(end_code("\u{1B}[48;5;3m"), "\u{1B}[49m");
        assert_eq!(end_code("\u{1B}[100m"), "\u{1B}[49m");
    }
}
