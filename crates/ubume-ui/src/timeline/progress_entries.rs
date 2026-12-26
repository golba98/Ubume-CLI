//! Plain-text body formatting for reasoning and progress blocks.
//!
//! Shared by every place that draws a thinking block, so reasoning text wraps the same
//! everywhere. Pure and uncached; callers cache the rows they build from it.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{js, normalize_line_breaks, wrap_plain};

use crate::render::terminal_answer_format::pattern;

/// Spaces and tabs at the end of a line.
static TRAILING_BLANKS: LazyLock<Regex> = LazyLock::new(|| pattern("[ \t]+\n"));

/// Sanitizes a progress block's text and wraps it into display lines of at most `width`
/// columns.
///
/// Source line breaks are kept and blank source lines become empty entries. There is always
/// at least one entry (`" "` for empty or whitespace-only text), so a block never measures
/// zero rows. Capping the number of lines is left to the caller.
pub fn format_progress_block_body_lines(text: &str, width: usize) -> Vec<String> {
    let content_width = width.max(1);
    let sanitized = sanitize_terminal_output(text);
    let normalized = TRAILING_BLANKS
        .replace_all(&normalize_line_breaks(&sanitized), "\n")
        .into_owned();

    if js::trim(&normalized).is_empty() {
        return vec![" ".to_string()];
    }

    let mut rows = Vec::new();
    for raw_line in normalized.split('\n') {
        if js::trim(raw_line).is_empty() {
            rows.push(String::new());
            continue;
        }
        let wrapped = wrap_plain(raw_line, content_width, None);
        if wrapped.is_empty() {
            rows.push(" ".to_string());
        } else {
            rows.extend(wrapped);
        }
    }
    if rows.is_empty() {
        vec![" ".to_string()]
    } else {
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::format_progress_block_body_lines;

    #[test]
    fn blank_text_still_measures_one_row() {
        assert_eq!(format_progress_block_body_lines("", 10), vec![" "]);
        assert_eq!(format_progress_block_body_lines(" \n\t\n", 10), vec![" "]);
    }

    #[test]
    fn blank_source_lines_are_kept_as_empty_rows() {
        assert_eq!(
            format_progress_block_body_lines("one  \n\ntwo three", 5),
            vec!["one", "", "two", "three"]
        );
    }
}
