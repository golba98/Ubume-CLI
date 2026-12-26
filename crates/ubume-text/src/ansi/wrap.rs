//! A port of wrap-ansi 10.0.0.

use icu::normalizer::ComposingNormalizerBorrowed;
use unicode_segmentation::UnicodeSegmentation;

use super::{as_code, strip, style_close_code};
use crate::js;
use crate::width::string_width;

const ESC: &str = "\u{1B}";
const CSI: &str = "\u{9B}";
const BEL: &str = "\u{07}";
const LINK: &str = "]8;;";
const TAB_SIZE: usize = 8;

/// wrap-ansi's options. The defaults are the library's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapOptions {
    /// Trim whitespace at row edges.
    pub trim: bool,
    /// Never let a row exceed the column count; long words are broken.
    pub hard: bool,
    /// Break at spaces. When false, rows are filled and broken mid-word.
    pub word_wrap: bool,
}

impl Default for WrapOptions {
    fn default() -> Self {
        Self {
            trim: true,
            hard: false,
            word_wrap: true,
        }
    }
}

impl WrapOptions {
    /// Ink's `wrap="wrap"`.
    pub const INK_WRAP: Self = Self {
        trim: false,
        hard: true,
        word_wrap: true,
    };
    /// Ink's `wrap="hard"`.
    pub const INK_HARD: Self = Self {
        trim: false,
        hard: true,
        word_wrap: false,
    };
}

#[derive(Debug, Clone, PartialEq)]
enum Family {
    Foreground,
    Background,
    UnderlineColor,
    Modifier(u32),
}

#[derive(Debug, Clone)]
struct ActiveStyle {
    family: Family,
    open: String,
    close: u32,
}

/// SGR parameters grouped into tokens: one code, or an extended colour with its arguments.
fn sgr_tokens(parameters: &str) -> Vec<Vec<f64>> {
    let codes: Vec<f64> = parameters
        .split(';')
        .map(|parameter| {
            if parameter.is_empty() {
                0.0
            } else {
                parameter.parse().unwrap_or(f64::NAN)
            }
        })
        .collect();
    let finite = |index: usize| codes.get(index).copied().filter(|code| code.is_finite());
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < codes.len() {
        let code = codes[index];
        if !code.is_finite() {
            index += 1;
            continue;
        }
        if code == 38.0 || code == 48.0 || code == 58.0 {
            if index + 1 >= codes.len() {
                break;
            }
            let mode = codes[index + 1];
            if mode == 5.0
                && let Some(color) = finite(index + 2)
            {
                tokens.push(vec![code, mode, color]);
                index += 3;
                continue;
            }
            if mode == 2.0
                && let (Some(red), Some(green), Some(blue)) =
                    (finite(index + 2), finite(index + 3), finite(index + 4))
            {
                tokens.push(vec![code, mode, red, green, blue]);
                index += 5;
                continue;
            }
            break;
        }
        tokens.push(vec![code]);
        index += 1;
    }
    tokens
}

fn join_token(token: &[f64]) -> String {
    token
        .iter()
        .map(|value| js::number_to_string(*value))
        .collect::<Vec<_>>()
        .join(";")
}

fn remove_family(styles: &mut Vec<ActiveStyle>, family: &Family) {
    if let Some(index) = styles.iter().position(|style| &style.family == family) {
        styles.remove(index);
    }
}

fn upsert(styles: &mut Vec<ActiveStyle>, style: ActiveStyle) {
    remove_family(styles, &style.family);
    styles.push(style);
}

/// Applies `code` if it resets something. Returns whether it was a reset code.
fn apply_reset_code(code: f64, styles: &mut Vec<ActiveStyle>) -> bool {
    let Some(code) = as_code(code) else {
        return false;
    };
    match code {
        0 => styles.clear(),
        39 => remove_family(styles, &Family::Foreground),
        49 => remove_family(styles, &Family::Background),
        59 => remove_family(styles, &Family::UnderlineColor),
        22 | 23 | 24 | 55 | 27 | 28 | 29 => {
            styles.retain(|style| {
                !(matches!(style.family, Family::Modifier(_)) && style.close == code)
            });
        }
        _ => return false,
    }
    true
}

fn color_family(code: u32, extended: bool) -> Option<(Family, u32)> {
    match code {
        30..=37 | 90..=97 => Some((Family::Foreground, 39)),
        38 if extended => Some((Family::Foreground, 39)),
        40..=47 | 100..=107 => Some((Family::Background, 49)),
        48 if extended => Some((Family::Background, 49)),
        58 if extended => Some((Family::UnderlineColor, 59)),
        _ => None,
    }
}

fn apply_token(token: &[f64], styles: &mut Vec<ActiveStyle>) {
    let code = token[0];
    if apply_reset_code(code, styles) {
        return;
    }
    let Some(code) = as_code(code) else {
        return;
    };
    if let Some((family, close)) = color_family(code, token.len() > 1) {
        upsert(
            styles,
            ActiveStyle {
                family,
                open: join_token(token),
                close,
            },
        );
        return;
    }
    if let Some(close) = style_close_code(code)
        && close != 0
    {
        upsert(
            styles,
            ActiveStyle {
                family: Family::Modifier(code),
                open: join_token(token),
                close,
            },
        );
    }
}

fn apply_parameters(parameters: &str, styles: &mut Vec<ActiveStyle>) {
    for token in sgr_tokens(parameters) {
        apply_token(&token, styles);
    }
}

fn apply_resets(parameters: &str, styles: &mut Vec<ActiveStyle>) {
    for token in sgr_tokens(parameters) {
        apply_reset_code(token[0], styles);
    }
}

enum Escape<'a> {
    Sgr(&'a str),
    Link(&'a str),
}

fn sgr_parameters(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == ';'))
        .unwrap_or(text.len());
    text[end..].starts_with('m').then(|| &text[..end])
}

/// `^\x1B(?:\[(?<sgr>[0-9;]*)m|]8;;(?<uri>[^\x07\x1B]*)(?:\x07|\x1B\\))`: the escape and its length.
fn match_escape(text: &str) -> Option<(Escape<'_>, usize)> {
    let rest = text.strip_prefix(ESC)?;
    if let Some(body) = rest.strip_prefix('[') {
        let parameters = sgr_parameters(body)?;
        return Some((Escape::Sgr(parameters), 2 + parameters.len() + 1));
    }
    let body = rest.strip_prefix(LINK)?;
    let end = body.find(['\u{07}', '\u{1B}']).unwrap_or(body.len());
    let terminator = if body[end..].starts_with(BEL) {
        1
    } else if body[end..].starts_with("\u{1B}\\") {
        2
    } else {
        return None;
    };
    Some((
        Escape::Link(&body[..end]),
        1 + LINK.len() + end + terminator,
    ))
}

/// `^\x9B(?<sgr>[0-9;]*)m`: the parameters and the sequence's length.
fn match_csi(text: &str) -> Option<(&str, usize)> {
    let body = text.strip_prefix(CSI)?;
    let parameters = sgr_parameters(body)?;
    Some((parameters, CSI.len() + parameters.len() + 1))
}

/// Applies the resets in the SGR sequences a row starts with, so styles it immediately
/// closes are not reopened on it.
fn apply_leading_resets(text: &str, styles: &mut Vec<ActiveStyle>) {
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with(ESC) && !rest[1..].starts_with('\\') {
            let Some((escape, length)) = match_escape(rest) else {
                break;
            };
            if let Escape::Sgr(parameters) = escape {
                apply_resets(parameters, styles);
            }
            rest = &rest[length..];
            continue;
        }
        if rest.starts_with(CSI) {
            let Some((parameters, length)) = match_csi(rest) else {
                break;
            };
            apply_resets(parameters, styles);
            rest = &rest[length..];
            continue;
        }
        break;
    }
}

fn last(rows: &mut [String]) -> &mut String {
    rows.last_mut().expect("rows is never empty")
}

/// Wraps a word that is longer than a row. ANSI escapes do not count toward width.
fn wrap_word(rows: &mut Vec<String>, word: &str, columns: usize) {
    let characters: Vec<&str> = word.graphemes(true).collect();
    let mut inside_escape = false;
    let mut inside_link = false;
    let mut visible = string_width(&strip(last(rows)));

    for (index, character) in characters.iter().copied().enumerate() {
        let character_width = string_width(character);
        if visible + character_width <= columns {
            last(rows).push_str(character);
        } else {
            rows.push(character.to_string());
            visible = 0;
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
                if character == BEL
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
            visible = 0;
        }
    }

    // The last row may hold only escapes; it belongs to the row before.
    if visible == 0 && !last(rows).is_empty() && rows.len() > 1 {
        let tail = rows.pop().expect("rows has at least two entries");
        last(rows).push_str(&tail);
    }
}

/// Trims trailing spaces, looking through invisible sequences.
fn trim_visible_spaces_right(row: &str) -> String {
    let words: Vec<&str> = row.split(' ').collect();
    let mut kept = words.len();
    while kept > 0 && string_width(words[kept - 1]) == 0 {
        kept -= 1;
    }
    if kept == words.len() {
        return row.to_string();
    }
    format!("{}{}", words[..kept].join(" "), words[kept..].concat())
}

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let segments: Vec<&str> = line.split('\t').collect();
    let mut visible = 0;
    let mut expanded = String::new();
    for (index, segment) in segments.iter().enumerate() {
        expanded.push_str(segment);
        visible += string_width(segment);
        if index + 1 < segments.len() {
            let spaces = TAB_SIZE - visible % TAB_SIZE;
            expanded.push_str(&" ".repeat(spaces));
            visible += spaces;
        }
    }
    expanded
}

fn sgr(code: impl std::fmt::Display) -> String {
    format!("\u{1B}[{code}m")
}

fn hyperlink(url: &str) -> String {
    format!("\u{1B}{LINK}{url}{BEL}")
}

fn wrap_line(line: &str, columns: usize, options: WrapOptions) -> String {
    if options.trim && js::trim(line).is_empty() {
        return String::new();
    }

    let words: Vec<&str> = line.split(' ').collect();
    let lengths: Vec<usize> = words.iter().map(|word| string_width(word)).collect();
    let mut rows = vec![String::new()];

    for (index, word) in words.iter().copied().enumerate() {
        if options.trim {
            let trimmed = js::trim_start(last(&mut rows)).to_string();
            *last(&mut rows) = trimmed;
        }
        let mut row_length = string_width(last(&mut rows));

        if index != 0 {
            if row_length >= columns && (!options.word_wrap || !options.trim) {
                // A new word starts but the row is already full.
                rows.push(String::new());
                row_length = 0;
            }
            if row_length > 0 || !options.trim {
                last(&mut rows).push(' ');
                row_length += 1;
            }
        }

        let length = lengths[index];
        // In hard mode a row never extends past `columns`.
        if options.hard && options.word_wrap && length > columns {
            // JavaScript number arithmetic, so a zero column count divides as it does there.
            let (length, columns_f) = (length as f64, columns as f64);
            let remaining = columns_f - row_length as f64;
            let breaks_starting_this_line = 1.0 + ((length - remaining - 1.0) / columns_f).floor();
            let breaks_starting_next_line = ((length - 1.0) / columns_f).floor();
            if breaks_starting_next_line < breaks_starting_this_line {
                rows.push(String::new());
            }
            wrap_word(&mut rows, word, columns);
            continue;
        }

        if row_length + length > columns && row_length > 0 && length > 0 {
            if !options.word_wrap && row_length < columns {
                wrap_word(&mut rows, word, columns);
                continue;
            }
            rows.push(String::new());
        }

        if row_length + length > columns && !options.word_wrap {
            wrap_word(&mut rows, word, columns);
            continue;
        }

        last(&mut rows).push_str(word);
    }

    if options.trim {
        rows = rows
            .iter()
            .map(|row| trim_visible_spaces_right(row))
            .collect();
    }

    // Close the active styles and hyperlink before each row break and reopen them after it.
    let joined = rows.join("\n");
    let graphemes: Vec<(usize, &str)> = joined.grapheme_indices(true).collect();
    let mut out = String::with_capacity(joined.len());
    let mut styles: Vec<ActiveStyle> = Vec::new();
    let mut url: Option<String> = None;

    for (index, (offset, character)) in graphemes.iter().copied().enumerate() {
        out.push_str(character);
        let next = graphemes.get(index + 1).map(|(_, next)| *next);

        if character == ESC && next != Some("\\") {
            match match_escape(&joined[offset..]) {
                Some((Escape::Sgr(parameters), _)) => apply_parameters(parameters, &mut styles),
                Some((Escape::Link(uri), _)) => url = (!uri.is_empty()).then(|| uri.to_string()),
                None => {}
            }
        } else if character == CSI
            && let Some((parameters, _)) = match_csi(&joined[offset..])
        {
            apply_parameters(parameters, &mut styles);
        }

        if next == Some("\n") {
            if url.is_some() {
                out.push_str(&hyperlink(""));
            }
            for style in styles.iter().rev() {
                out.push_str(&sgr(style.close));
            }
        } else if character == "\n" {
            let mut opening = styles.clone();
            apply_leading_resets(&joined[offset + 1..], &mut opening);
            for style in &opening {
                out.push_str(&sgr(&style.open));
            }
            if let Some(url) = &url {
                out.push_str(&hyperlink(url));
            }
        }
    }

    out
}

/// `wrapAnsi(text, columns, options)`: wraps to a column count, keeping ANSI styles and
/// hyperlinks intact across row breaks. Each source line is wrapped separately.
pub fn wrap(text: &str, columns: usize, options: WrapOptions) -> String {
    let normalized = ComposingNormalizerBorrowed::new_nfc().normalize(text);
    normalized
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| wrap_line(&expand_tabs(line), columns, options))
        .collect::<Vec<_>>()
        .join("\n")
}
