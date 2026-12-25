//! The sanitize and normalize stages of the subprocess-output render pipeline (sanitize →
//! normalize → classify → measure).
//!
//! The later stages live elsewhere: classification is the markdown parser and measurement is
//! the timeline row builders. The parser and the row builders sanitize text themselves, so
//! these two helpers are not on the transcript's hot path; they are standalone, pure string
//! transforms.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::providers::codex_transcript::is_noise_line;
use ubume_text::normalize_line_breaks;
use ubume_text::sanitize::sanitize_terminal_output;

use super::terminal_answer_format::pattern;

/// Four or more line feeds in a row.
static BLANK_RUN: LazyLock<Regex> = LazyLock::new(|| pattern("\n{4,}"));

/// Strips escape sequences and non-printable control characters, turns every line ending
/// into a line feed and replaces each tab with two spaces.
///
/// Diff colours are applied at render time from theme tones, never from escape sequences in
/// the text, so stripping every escape sequence here loses nothing.
pub fn sanitize_output(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    sanitize_terminal_output(raw)
}

/// Turns line endings into line feeds, collapses four or more line feeds into three so blank
/// stretches cannot stretch the layout, and drops whole lines that are Codex transcript
/// noise.
pub fn normalize_output(clean: &str) -> String {
    let normalized = normalize_line_breaks(clean);
    let collapsed = BLANK_RUN.replace_all(&normalized, "\n\n\n");
    collapsed
        .split('\n')
        .filter(|line| !is_noise_line(line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_escapes_and_expands_tabs() {
        assert_eq!(sanitize_output(""), "");
        assert_eq!(sanitize_output("\u{1b}[31mred\u{1b}[0m\tx"), "red  x");
    }

    #[test]
    fn normalize_collapses_blank_runs_and_drops_noise() {
        assert_eq!(normalize_output("a\r\n\n\n\n\nb"), "a\n\n\nb");
        assert_eq!(normalize_output("tokens used\nanswer\n----"), "answer");
    }
}
