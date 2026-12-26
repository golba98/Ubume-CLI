//! Making untrusted text safe to draw: escape sequences and control characters are removed so
//! provider and shell output can never move the cursor, set the title or recolor the screen.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::js;
use crate::wrap::normalize_line_breaks;

/// How [`sanitize_terminal_output_with`] treats tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizeOptions {
    /// Keep tab characters instead of replacing each with spaces.
    pub preserve_tabs: bool,
    /// Spaces per tab when tabs are replaced; at least one is used.
    pub tab_size: usize,
}

impl Default for SanitizeOptions {
    fn default() -> SanitizeOptions {
        SanitizeOptions {
            preserve_tabs: false,
            tab_size: 2,
        }
    }
}

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a valid sanitizer pattern")
}

/// Operating system commands: titles, hyperlinks and the like.
static OSC: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1B\][^\x07\x1B]*(?:\x07|\x1B\\)"));
/// Device control strings, privacy messages and application commands. The body holds no ESC,
/// so an unterminated opener costs one scan to the next ESC, never a rescan.
static DCS_PM_APC: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1B[PX^_][^\x1B]*\x1B\\"));
/// Control sequences: cursor movement, erasing, color.
static CSI: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1B\[[0-?]*[ -/]*[@-~]"));
/// Two-character escapes such as reverse index.
static ESC_PAIR: LazyLock<Regex> = LazyLock::new(|| pattern(r"\x1B[@-Z\\-_]"));
/// C1 controls, which some terminals read as sequence openers.
static C1: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\x{80}-\x{9F}]"));
/// What is left of the non-printing characters, tab and line feed aside, and the direction
/// marks, embeddings, overrides and isolates that can reorder or disguise text.
static CONTROLS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"[\x00-\x08\x0B\x0C\x0E-\x1F\x7F\x{61C}\x{200E}\x{200F}\x{202A}-\x{202E}\x{2066}-\x{2069}]",
    )
});

/// Whether `text` holds anything the sanitizer would change: a control character other than
/// a line feed, a C1 control, or a direction control (U+061C, U+200E, U+200F, U+202A..U+202E,
/// U+2066..U+2069).
fn needs_sanitizing(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(index, &byte)| match byte {
        0x00..=0x09 | 0x0B..=0x1F | 0x7F => true,
        // U+0080..U+009F are encoded as C2 80..C2 9F.
        0xC2 => bytes
            .get(index + 1)
            .is_some_and(|next| (0x80..=0x9F).contains(next)),
        // U+061C is D8 9C.
        0xD8 => bytes.get(index + 1) == Some(&0x9C),
        // U+200E/F are E2 80 8E/8F, U+202A..E are E2 80 AA..AE, U+2066..9 are E2 81 A6..A9.
        0xE2 => match (bytes.get(index + 1), bytes.get(index + 2)) {
            (Some(0x80), Some(third)) => matches!(third, 0x8E | 0x8F | 0xAA..=0xAE),
            (Some(0x81), Some(third)) => (0xA6..=0xA9).contains(third),
            _ => false,
        },
        _ => false,
    })
}

/// Removes escape sequences and control characters, turns every line ending into a line
/// feed, and replaces each tab with two spaces.
pub fn sanitize_terminal_output(raw: &str) -> String {
    sanitize_terminal_output_with(raw, SanitizeOptions::default())
}

/// [`sanitize_terminal_output`] with a choice of tab handling.
pub fn sanitize_terminal_output_with(raw: &str, options: SanitizeOptions) -> String {
    if !needs_sanitizing(raw) {
        return raw.to_string();
    }
    let text = OSC.replace_all(raw, "");
    let text = DCS_PM_APC.replace_all(&text, "");
    let text = CSI.replace_all(&text, "");
    let text = ESC_PAIR.replace_all(&text, "");
    let text = C1.replace_all(&text, "");
    let text = normalize_line_breaks(&text);
    let text = CONTROLS.replace_all(&text, "");
    if options.preserve_tabs {
        text.into_owned()
    } else {
        text.replace('\t', &" ".repeat(options.tab_size.max(1)))
    }
}

/// The default sanitizer for a chunk of process output, borrowing the chunk when there is
/// nothing to remove.
pub fn sanitize_terminal_stream_chunk(raw: &str) -> Cow<'_, str> {
    if needs_sanitizing(raw) {
        Cow::Owned(sanitize_terminal_output(raw))
    } else {
        Cow::Borrowed(raw)
    }
}

/// Sanitizes text the user typed or pasted.
pub fn sanitize_terminal_input(raw: &str) -> String {
    sanitize_terminal_output(raw)
}

/// Sanitizes each line, removes trailing whitespace, and drops lines left empty.
pub fn sanitize_terminal_lines<S: AsRef<str>>(lines: &[S]) -> Vec<String> {
    lines
        .iter()
        .map(|line| js::trim_end(&sanitize_terminal_output(line.as_ref())).to_string())
        .filter(|line| !line.is_empty())
        .collect()
}
