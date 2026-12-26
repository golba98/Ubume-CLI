//! ANSI-aware string operations, ported from the libraries Ink's `Text` relies on:
//! strip-ansi 7.2.0 (ansi-regex 6.2.2), wrap-ansi 10.0.0, slice-ansi 9.0.0, cli-truncate 6.0.0
//! and widest-line 6.0.0. Each function returns exactly what its original returns.

mod slice;
mod token;
mod truncate;
mod wrap;

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

pub use slice::slice;
pub use truncate::{TruncatePosition, truncate};
pub use wrap::{WrapOptions, wrap};

use crate::width::string_width;

/// ansi-regex 6.2.2: OSC sequences up to the first string terminator, or CSI and related.
/// Alternation is leftmost-first in both engines, so OSC is preferred where both could match.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    let st = r"(?:\x07|\x1B\x5C|\x{9C})";
    let osc = format!(r"(?:\x1B\](?s:.)*?{st})");
    let csi = r"[\x1B\x{9B}][\[\]()#;?]*(?:[0-9]{1,4}(?:[;:][0-9]{0,4})*)?[0-9A-PR-TZcf-nq-uy=><~]";
    Regex::new(&format!("{osc}|{csi}")).expect("the ANSI pattern is valid")
});

/// `stripAnsi(text)`.
pub fn strip(text: &str) -> Cow<'_, str> {
    if !text.contains('\u{1B}') && !text.contains('\u{9B}') {
        return Cow::Borrowed(text);
    }
    ANSI.replace_all(text, "")
}

/// `widestLine(text)`: the widest of the text's lines.
pub fn widest_line(text: &str) -> usize {
    text.split('\n').map(string_width).max().unwrap_or(0)
}

/// ansi-styles 6.2.3 `codes`: the SGR code that closes a given opening code.
pub(crate) fn style_close_code(code: u32) -> Option<u32> {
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

/// Whether `code` closes some style in ansi-styles' table (including the full reset).
pub(crate) fn is_style_close_code(code: u32) -> bool {
    matches!(code, 0 | 22 | 23 | 24 | 55 | 27 | 28 | 29 | 39 | 49)
}

/// The value of a JavaScript number that is a small non-negative integer, for table lookups.
pub(crate) fn as_code(value: f64) -> Option<u32> {
    (value >= 0.0 && value <= f64::from(u32::MAX) && value.fract() == 0.0).then_some(value as u32)
}
