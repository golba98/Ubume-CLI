//! Regular expressions that match exactly as the reference's JavaScript expressions do.
//!
//! The reference's expressions run without the `u` flag, so they see UTF-16 code units, and
//! with `i` they compare characters by JavaScript's upper-case canonical form, under which a
//! non-ASCII character never matches an ASCII letter. Rust's engine works on scalar values
//! and folds case by Unicode rules (`ſ` matches `s` there). To match the same texts, both
//! the pattern and the text are moved into one space before matching:
//!
//! - every UTF-16 code unit becomes one character; the two halves of a character outside
//!   the Basic Multilingual Plane become two private-use characters, so `.{0,40}` counts
//!   what JavaScript counts;
//! - under `i`, every unit is replaced by its canonical form and the pattern's letters by
//!   theirs, so the match is case-sensitive and exact;
//! - `.`, `\s`, `\S`, `\d`, `\w` and `\b` are spelled out with JavaScript's meanings.
//!
//! Lookahead is not supported; the few patterns that use it are written out by hand.

use regex::Regex;

/// ECMAScript `WhiteSpace` and `LineTerminator`, as the inside of a character class.
const SPACE_CLASS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
/// What `.` matches without the `s` flag: anything but a line terminator.
const DOT: &str = r"[^\n\r\x{2028}\x{2029}]";
/// The first private-use character standing for a high surrogate.
const HIGH_BASE: u32 = 0xF0000;
/// The first private-use character standing for a low surrogate.
const LOW_BASE: u32 = 0xF0400;

/// JavaScript's `Canonicalize` for one BMP code unit under the `i` flag without `u`: the
/// upper-case form when it is a single unit, unless that would turn a non-ASCII character
/// into an ASCII one.
fn canonical_unit(scalar: char) -> char {
    let mut upper = scalar.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) if single.len_utf16() == 1 => {
            if u32::from(scalar) >= 128 && u32::from(single) < 128 {
                scalar
            } else {
                single
            }
        }
        _ => scalar,
    }
}

/// Appends `scalar` as the code units JavaScript sees, canonicalized under `ignore_case`.
fn push_units(out: &mut String, scalar: char, ignore_case: bool) {
    if scalar.len_utf16() == 2 {
        let mut units = [0u16; 2];
        scalar.encode_utf16(&mut units);
        for (unit, base, surrogate) in [(units[0], HIGH_BASE, 0xD800), (units[1], LOW_BASE, 0xDC00)]
        {
            let placeholder = char::from_u32(base + u32::from(unit) - surrogate);
            out.push(placeholder.unwrap_or('\u{FFFD}'));
        }
    } else if ignore_case {
        out.push(canonical_unit(scalar));
    } else {
        out.push(scalar);
    }
}

/// `text` moved into the matching space described in the module documentation.
pub(crate) fn prepare(text: &str, ignore_case: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for scalar in text.chars() {
        push_units(&mut out, scalar, ignore_case);
    }
    out
}

/// A literal piece of a pattern, moved into the matching space and escaped.
pub(crate) fn literal(text: &str, ignore_case: bool) -> String {
    regex::escape(&prepare(text, ignore_case))
}

/// Translates a JavaScript pattern (the subset the reference uses: groups, alternation,
/// classes, quantifiers, anchors and the common escapes) into a Rust pattern over the
/// matching space.
pub(crate) fn translate(source: &str, ignore_case: bool) -> String {
    let mut out = String::with_capacity(source.len() * 2);
    let mut in_class = false;
    let mut chars = source.chars();
    while let Some(scalar) = chars.next() {
        match scalar {
            '\\' => {
                let Some(escaped) = chars.next() else {
                    out.push_str(r"\\");
                    break;
                };
                out.push_str(&translate_escape(escaped, in_class, ignore_case));
            }
            '[' if !in_class => {
                in_class = true;
                out.push('[');
                if chars.as_str().starts_with('^') {
                    chars.next();
                    out.push('^');
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '-' if in_class => out.push('-'),
            '.' if !in_class => out.push_str(DOT),
            '(' | ')' | '|' | '?' | '*' | '+' | '{' | '}' | ',' | '^' | '$' if !in_class => {
                out.push(scalar);
            }
            _ if scalar.is_ascii_digit() => out.push(scalar),
            _ => {
                let mut units = String::new();
                push_units(&mut units, scalar, ignore_case);
                out.push_str(&regex::escape(&units));
            }
        }
    }
    out
}

fn translate_escape(escaped: char, in_class: bool, ignore_case: bool) -> String {
    let class = |inner: &str, negated: bool| {
        if in_class {
            inner.to_string()
        } else if negated {
            format!("[^{inner}]")
        } else {
            format!("[{inner}]")
        }
    };
    match escaped {
        'd' => class("0-9", false),
        'D' => class("0-9", true),
        'w' => class("0-9A-Za-z_", false),
        'W' => class("0-9A-Za-z_", true),
        's' => class(SPACE_CLASS, false),
        'S' => class(SPACE_CLASS, true),
        'b' if !in_class => r"(?-u:\b)".to_string(),
        'B' if !in_class => r"(?-u:\B)".to_string(),
        'n' => r"\n".to_string(),
        'r' => r"\r".to_string(),
        't' => r"\t".to_string(),
        'f' => r"\x0C".to_string(),
        'v' => r"\x0B".to_string(),
        '0' => r"\x00".to_string(),
        other => {
            let mut units = String::new();
            push_units(&mut units, other, ignore_case);
            regex::escape(&units)
        }
    }
}

/// A JavaScript regular expression, compiled for the matching space.
#[derive(Debug, Clone)]
pub(crate) struct JsRegex {
    regex: Regex,
    ignore_case: bool,
}

impl JsRegex {
    /// Compiles a JavaScript pattern; `ignore_case` is the `i` flag. The patterns are
    /// constants of this crate, so a pattern that does not compile is a programming error.
    pub(crate) fn new(source: &str, ignore_case: bool) -> JsRegex {
        JsRegex::from_translated(&translate(source, ignore_case), ignore_case)
    }

    /// Compiles an already translated constant pattern.
    pub(crate) fn from_translated(pattern: &str, ignore_case: bool) -> JsRegex {
        JsRegex::try_from_translated(pattern, ignore_case)
            .unwrap_or_else(|| panic!("invalid translated pattern {pattern}"))
    }

    /// Compiles an already translated pattern built from runtime text; `None` when it does
    /// not compile, for example when it exceeds the engine's size limit.
    pub(crate) fn try_from_translated(pattern: &str, ignore_case: bool) -> Option<JsRegex> {
        Regex::new(pattern)
            .ok()
            .map(|regex| JsRegex { regex, ignore_case })
    }

    /// `regex.test(text)`.
    pub(crate) fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(&prepare(text, self.ignore_case))
    }

    /// The first capture group of the first match, as matched. Only meaningful for groups
    /// that match ASCII, which the matching space leaves unchanged.
    pub(crate) fn first_group(&self, text: &str) -> Option<String> {
        let prepared = prepare(text, self.ignore_case);
        self.regex
            .captures(&prepared)
            .and_then(|captures| captures.get(1))
            .map(|group| group.as_str().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_folding_follows_javascript_not_unicode() {
        let regex = JsRegex::new("quota|kb", true);
        assert!(regex.is_match("QUOTA"));
        assert!(regex.is_match("Kb"));
        assert!(
            !regex.is_match("\u{212A}b"),
            "the Kelvin sign is not an ASCII k"
        );
        assert!(
            !JsRegex::new("s", true).is_match("\u{17F}"),
            "a long s is not an s"
        );
        assert!(JsRegex::new("é", true).is_match("É"));
    }

    #[test]
    fn counted_repeats_count_utf16_units() {
        let regex = JsRegex::new("a.{0,3}b", false);
        assert!(regex.is_match("a😀b"));
        assert!(regex.is_match("a😀xb"));
        assert!(!regex.is_match("a😀xyb"));
        assert!(!regex.is_match("a\u{2028}b"));
    }

    #[test]
    fn javascript_classes_and_boundaries() {
        assert!(JsRegex::new(r"^\s+$", false).is_match("\u{FEFF}\u{A0}"));
        assert!(!JsRegex::new(r"^\s$", false).is_match("\u{85}"));
        assert!(JsRegex::new(r"ab\b", false).is_match("ab é"));
        assert!(JsRegex::new(r"ab\b", false).is_match("abé"));
        assert!(!JsRegex::new(r"^\w$", false).is_match("é"));
        assert_eq!(
            JsRegex::new(r"HTTP (\d{3})\b", true).first_group("x http 404!"),
            Some("404".to_string())
        );
        assert!(JsRegex::new(r"[\s_\-./:]x", true).is_match("-X"));
    }
}
