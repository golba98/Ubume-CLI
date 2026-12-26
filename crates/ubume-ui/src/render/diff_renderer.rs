//! Unified-diff detection and per-line classification.
//!
//! The row measurer asks [`maybe_render_diff`] whether a fenced code block gets diff tones and
//! applies its own per-line tone mapping. Input is sanitized (escape sequences stripped, tabs
//! turned into two spaces, line endings normalized) first, so colors always come from theme
//! tones, never from upstream escape codes.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js;
use ubume_text::sanitize::{SanitizeOptions, sanitize_terminal_output_with};

use super::terminal_answer_format::{JS_SPACE_CLASS, pattern};

ubume_core::string_enum! {
    /// What one line of a unified diff is.
    pub enum DiffRenderLineType {
        /// `diff --git`, `---` or `+++` file header.
        File = "file",
        /// `@@ … @@` hunk header.
        Hunk = "hunk",
        /// An added line.
        Add = "add",
        /// A removed line.
        Remove = "remove",
        /// An unchanged line.
        Context = "context",
        /// `index …` or `\ No newline at end of file`.
        Meta = "meta",
    }
}

/// One classified diff line.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiffRenderLine {
    /// The line's classification.
    #[serde(rename = "type")]
    pub kind: DiffRenderLineType,
    /// The sanitized line with trailing whitespace removed.
    pub text: String,
}

/// How strictly text must look like a diff.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffRenderOptions {
    /// Accept text with either a header signal or a change line, as for an explicit ```` ```diff ````
    /// fence; otherwise both are required.
    pub force: bool,
}

static DIFF_GIT_HEADER: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^diff --git[{JS_SPACE_CLASS}]+")));
static HUNK_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        "^@@[{s}]+-[0-9]+(?:,[0-9]+)?[{s}]+\\+[0-9]+(?:,[0-9]+)?[{s}]*@@",
        s = JS_SPACE_CLASS
    ))
});
static INDEX_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        "^index[{s}]+[^{s}]+\\.\\.[^{s}]+",
        s = JS_SPACE_CLASS
    ))
});
static OLD_FILE_HEADER: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^---[{s}]+[^{s}]+", s = JS_SPACE_CLASS)));
static NEW_FILE_HEADER: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^\\+\\+\\+[{s}]+[^{s}]+", s = JS_SPACE_CLASS)));

fn is_add_line(line: &str) -> bool {
    line.starts_with('+') && !line.starts_with("+++")
}

fn is_remove_line(line: &str) -> bool {
    line.starts_with('-') && !line.starts_with("---")
}

fn diff_lines(text: &str) -> Vec<String> {
    let normalized = sanitize_terminal_output_with(
        text,
        SanitizeOptions {
            preserve_tabs: false,
            tab_size: 2,
        },
    );
    normalized
        .split('\n')
        .map(|line| js::trim_end(line).to_string())
        .collect()
}

fn trim_blank_edges(lines: &[String]) -> &[String] {
    let mut start = 0;
    let mut end = lines.len();
    while start < end && js::trim(&lines[start]).is_empty() {
        start += 1;
    }
    while end > start && js::trim(&lines[end - 1]).is_empty() {
        end -= 1;
    }
    &lines[start..end]
}

fn has_paired_file_headers(lines: &[String]) -> bool {
    lines.iter().any(|line| OLD_FILE_HEADER.is_match(line))
        && lines.iter().any(|line| NEW_FILE_HEADER.is_match(line))
}

fn has_strong_diff_signal(lines: &[String]) -> bool {
    lines.iter().any(|line| {
        DIFF_GIT_HEADER.is_match(line) || HUNK_HEADER.is_match(line) || INDEX_HEADER.is_match(line)
    }) || has_paired_file_headers(lines)
}

fn has_real_change_line(lines: &[String]) -> bool {
    lines
        .iter()
        .any(|line| is_add_line(line) || is_remove_line(line))
}

/// Whether `lines` should be treated as a diff. Normally requires both a strong header signal
/// (`diff --git`, `@@` hunk, `index`, or paired `---`/`+++`) and at least one real `+`/`-`
/// change line, so ordinary text with leading dashes is not misclassified.
fn should_render_unified_diff(lines: &[String], options: DiffRenderOptions) -> bool {
    if lines.len() < 2 {
        return false;
    }
    if options.force {
        return has_strong_diff_signal(lines) || has_real_change_line(lines);
    }
    has_strong_diff_signal(lines) && has_real_change_line(lines)
}

fn classify_diff_line(line: &str) -> DiffRenderLineType {
    if DIFF_GIT_HEADER.is_match(line)
        || OLD_FILE_HEADER.is_match(line)
        || NEW_FILE_HEADER.is_match(line)
    {
        return DiffRenderLineType::File;
    }
    if HUNK_HEADER.is_match(line) || line.starts_with("@@") {
        return DiffRenderLineType::Hunk;
    }
    if is_add_line(line) {
        return DiffRenderLineType::Add;
    }
    if is_remove_line(line) {
        return DiffRenderLineType::Remove;
    }
    if INDEX_HEADER.is_match(line) || line.starts_with("\\ No newline") {
        return DiffRenderLineType::Meta;
    }
    DiffRenderLineType::Context
}

/// Whether `text` (blank edge lines ignored) qualifies as a unified diff.
pub fn is_unified_diff(text: &str, options: DiffRenderOptions) -> bool {
    should_render_unified_diff(trim_blank_edges(&diff_lines(text)), options)
}

/// Classifies each line of `text` as file, hunk, add, remove, context or meta. Empty when the
/// text does not qualify as a diff.
pub fn render_unified_diff(text: &str, options: DiffRenderOptions) -> Vec<DiffRenderLine> {
    let all = diff_lines(text);
    let lines = trim_blank_edges(&all);
    if lines.is_empty() || !should_render_unified_diff(lines, options) {
        return Vec::new();
    }
    lines
        .iter()
        .map(|line| DiffRenderLine {
            kind: classify_diff_line(line),
            text: line.clone(),
        })
        .collect()
}

/// Like [`render_unified_diff`], but `None` instead of an empty list for non-diff text.
pub fn maybe_render_diff(text: &str, options: DiffRenderOptions) -> Option<Vec<DiffRenderLine>> {
    let rendered = render_unified_diff(text, options);
    (!rendered.is_empty()).then_some(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIT_DIFF: &str = "diff --git a/src/example.ts b/src/example.ts\nindex 1111111..2222222 100644\n--- a/src/example.ts\n+++ b/src/example.ts\n@@ -1,3 +1,4 @@\n const name = \"Ubume\";\n-console.log(\"old\");\n+console.log(\"new\");\n+console.log(\"added\");\n export default name;";

    fn plain() -> DiffRenderOptions {
        DiffRenderOptions::default()
    }

    #[test]
    fn detects_a_git_unified_diff() {
        assert!(is_unified_diff(GIT_DIFF, plain()));
    }

    #[test]
    fn detects_a_simple_file_header_and_hunk_diff() {
        let diff = "--- old.txt\n+++ new.txt\n@@ -1 +1 @@\n-old\n+new";
        assert!(is_unified_diff(diff, plain()));
    }

    #[test]
    fn classifies_file_hunk_added_removed_context_and_meta_lines() {
        let kinds: Vec<&str> = render_unified_diff(GIT_DIFF, plain())
            .iter()
            .map(|line| line.kind.id())
            .collect();
        assert_eq!(
            kinds,
            [
                "file", "meta", "file", "file", "hunk", "context", "remove", "add", "add",
                "context"
            ]
        );
    }

    #[test]
    fn handles_malformed_diff_like_text_without_throwing() {
        assert!(render_unified_diff("diff --git a/a b/a\nnot enough here", plain()).is_empty());
        assert_eq!(
            maybe_render_diff("diff --git a/a b/a\nnot enough here", plain()),
            None
        );
    }

    #[test]
    fn does_not_classify_normal_text_as_a_diff() {
        let text = "Here are options:\n- use --help\n+ consider reading docs";
        assert!(!is_unified_diff(text, plain()));
        assert_eq!(maybe_render_diff(text, plain()), None);
    }

    #[test]
    fn keeps_windows_paths_readable_in_file_headers() {
        let diff = "--- a\\src\\example.ts\n+++ b\\src\\example.ts\n@@ -1 +1 @@\n-old\n+new";
        let rendered = render_unified_diff(diff, plain());
        assert_eq!(rendered[0].text, "--- a\\src\\example.ts");
        assert_eq!(rendered[1].text, "+++ b\\src\\example.ts");
    }

    #[test]
    fn strips_ansi_and_unsafe_controls_before_classification() {
        let diff = "\u{1b}[31m--- a/file.ts\u{1b}[0m\n\u{1b}[32m+++ b/file.ts\u{1b}[0m\n@@ -1 +1 @@\n\u{1b}[31m-old\u{1b}[0m\n\u{1b}[32m+new\u{1b}[0m\u{7}";
        let texts: Vec<String> = render_unified_diff(diff, plain())
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert_eq!(
            texts,
            [
                "--- a/file.ts",
                "+++ b/file.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new"
            ]
        );
    }

    #[test]
    fn forced_rendering_accepts_explicit_diff_fences_with_change_lines() {
        assert!(is_unified_diff(
            "-old\n+new",
            DiffRenderOptions { force: true }
        ));
        assert!(!is_unified_diff("-old\n+new", plain()));
    }
}
