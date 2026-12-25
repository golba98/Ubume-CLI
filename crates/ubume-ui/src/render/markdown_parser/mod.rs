//! Classify stage of the render pipeline: markdown text becomes typed [`Segment`]s (code,
//! header, list, paragraph, table, quote, rule) with inline styling parts.
//!
//! A small, forgiving CommonMark-ish parser tuned for command-line answers, not a spec
//! implementation: source line breaks inside paragraphs are kept, bare diffs become `diff` code
//! blocks, and local link labels are compacted. Input is sanitized (control and escape
//! sequences stripped, tabs kept) before parsing; session strings themselves are never
//! modified. The row measurer consumes the output.
//!
//! [`MarkdownParser`] owns two caches: inline parse results keyed by source text, and the last
//! parse per cache key. When new source extends a cached source, all but the last segment are
//! reused and parsing restarts at that segment, so a streaming delta re-parses only the tail.

mod blocks;
mod inline;
mod word_chars;

use std::sync::Arc;

use serde::Serialize;
use ubume_text::js;
use ubume_text::sanitize::{SanitizeOptions, sanitize_terminal_output_with};

use super::markdown_cache::MarkdownCache;
pub use inline::split_table_cells;

/// How deep inline emphasis and block quotes may nest before the rest is taken literally.
const MAX_DEPTH: usize = 24;

ubume_core::string_enum! {
    /// What an inline part is drawn as.
    pub enum InlineKind {
        /// Plain or emphasized text.
        Text = "text",
        /// Inline code.
        Code = "code",
        /// Text inside bold markup.
        Bold = "bold",
    }
}

/// A run of inline text. Link text carries `target` (and underline) and is followed by a
/// separate ` (target)` part.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InlinePart {
    /// Whether this is text, code or bold text.
    pub kind: InlineKind,
    /// The text, with markup removed.
    pub text: String,
    /// Inside bold markup.
    #[serde(skip_serializing_if = "is_false")]
    pub bold: bool,
    /// Inside italic markup.
    #[serde(skip_serializing_if = "is_false")]
    pub italic: bool,
    /// Inside `~~strike~~` markup.
    #[serde(skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    /// Link text.
    #[serde(skip_serializing_if = "is_false")]
    pub underline: bool,
    /// The link target, displayed as text and never passed through as an escape sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

ubume_core::string_enum! {
    /// How a table column is aligned.
    pub enum TableAlignment {
        /// `---` or `:---`.
        Left = "left",
        /// `:---:`.
        Center = "center",
        /// `---:`.
        Right = "right",
    }
}

/// One list item.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListItem {
    /// The written number for ordered items (which may be huge or infinite), otherwise the
    /// item's 1-based position.
    pub num: f64,
    /// The marker as written: `-`, `*`, `+`, `3.`, `7)`.
    pub marker: String,
    /// Whether the marker is a number.
    pub ordered: bool,
    /// Indentation relative to the list's first item, tabs counting two.
    pub indent: usize,
    /// For task items (`[x]`, `[ ]`), whether the box is checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// Whether a blank line separates this item from the previous one.
    pub blank_before: bool,
    /// The item text, continuation lines joined with a space.
    pub parts: Vec<InlinePart>,
}

/// What kind of block a segment is, with its content.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Block {
    /// A fenced code block, or a bare unified diff (language `diff`).
    Code {
        /// The fence's language, trimmed.
        lang: String,
        /// The code lines exactly as written.
        lines: Vec<String>,
        /// Whether a closing fence was seen.
        closed: bool,
    },
    /// An ATX (`#`) or setext (`===`/`---` underlined) heading.
    Header {
        /// 1 to 6.
        level: u8,
        /// The heading text.
        parts: Vec<InlinePart>,
    },
    /// A bulleted, numbered or task list, nested items included.
    List {
        /// Whether the first item is numbered.
        ordered: bool,
        /// The items in order.
        items: Vec<ListItem>,
    },
    /// A paragraph; each source line stays its own line.
    Para {
        /// The inline parts of each line.
        lines: Vec<Vec<InlinePart>>,
        /// Per line, whether it ended in a hard break (two spaces or a backslash).
        #[serde(rename = "hardBreaks")]
        hard_breaks: Vec<bool>,
    },
    /// A table with a header row and alignment row.
    Table {
        /// Header cells, padded with `Column N` to the widest row.
        headers: Vec<Vec<InlinePart>>,
        /// One alignment per column.
        alignments: Vec<TableAlignment>,
        /// Body rows, padded with empty cells.
        rows: Vec<Vec<Vec<InlinePart>>>,
        /// Whether the table is still the trailing block of a streaming answer.
        streaming: bool,
    },
    /// A block quote and the blocks inside it.
    Quote {
        /// The quoted blocks; their source ranges are relative to the quote's content.
        segments: Vec<Segment>,
    },
    /// A horizontal rule.
    Rule,
}

/// One parsed block with where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    /// The block and its content.
    #[serde(flatten)]
    pub block: Block,
    /// Offset in UTF-16 units of the block's first line in the sanitized source.
    #[serde(rename = "sourceStart")]
    pub source_start: usize,
    /// Offset in UTF-16 units just past the block (including its trailing line break).
    #[serde(rename = "sourceEnd")]
    pub source_end: usize,
    /// The sanitized source text of the block.
    pub raw: String,
}

/// Options for one [`MarkdownParser::parse_markdown`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownOptions<'a> {
    /// The content is still growing (marks a trailing table as streaming).
    pub streaming: bool,
    /// Stable id of the growing document (for example run plus segment id) that enables
    /// incremental re-parsing; `None` for one-off parses.
    pub cache_key: Option<&'a str>,
}

/// The fence languages that denote shell commands.
const SHELL_LANGUAGES: &[&str] = &[
    "bash",
    "sh",
    "shell",
    "zsh",
    "fish",
    "powershell",
    "pwsh",
    "cmd",
    "bat",
    "batch",
];

/// True for fence languages that denote shell commands (bash, zsh, pwsh, cmd, …).
pub fn is_shell_code_language(language: &str) -> bool {
    SHELL_LANGUAGES.contains(&js::trim(language).to_lowercase().as_str())
}

/// The last parse for one cache key.
struct StreamEntry {
    source: String,
    segments: Vec<Arc<Segment>>,
}

/// Markdown parsing with the caches that make repeated and streaming parses cheap. Clear it
/// with [`MarkdownParser::reset`] at `/clear` and on conversation resume.
pub struct MarkdownParser {
    inline: MarkdownCache<Vec<InlinePart>>,
    stream: MarkdownCache<StreamEntry>,
}

impl Default for MarkdownParser {
    fn default() -> MarkdownParser {
        MarkdownParser::new()
    }
}

impl MarkdownParser {
    /// A parser with empty caches: 2048 inline results within 512,000 units of cost, and 16
    /// streaming documents within 1,000,000.
    pub fn new() -> MarkdownParser {
        MarkdownParser {
            inline: MarkdownCache::new(2048, 512_000),
            stream: MarkdownCache::new(16, 1_000_000),
        }
    }

    /// Empties both caches.
    pub fn reset(&mut self) {
        self.inline.clear();
        self.stream.clear();
    }

    /// Parses inline markdown (code, emphasis, strike, links), cached by source text.
    pub fn parse_inline(&mut self, text: &str) -> Vec<InlinePart> {
        if let Some(cached) = self.inline.get(text) {
            return cached.clone();
        }
        let parts = inline::parse_inline_inner(text, 0, &inline::InlineStyle::default());
        self.inline
            .set_with_cost(text, parts.clone(), js::utf16_len(text) * 2);
        parts
    }

    /// The segments for `content`. Presentation only: the content itself is never changed.
    ///
    /// With a cache key, reuses the previous parse for that key when `content` only appended
    /// to it; any other change re-parses from scratch.
    pub fn parse_markdown(
        &mut self,
        content: &str,
        options: MarkdownOptions<'_>,
    ) -> Vec<Arc<Segment>> {
        let source = sanitize_terminal_output_with(
            content,
            SanitizeOptions {
                preserve_tabs: true,
                tab_size: 2,
            },
        );
        let mut segments: Vec<Arc<Segment>> = Vec::new();
        let mut restart = 0;
        if let Some(previous) = options.cache_key.and_then(|key| self.stream.get(key))
            && source.starts_with(&previous.source)
        {
            // Retain one mutable block for table promotion, list growth and unclosed fences.
            let keep = previous.segments.len().saturating_sub(1);
            segments.extend(previous.segments[..keep].iter().cloned());
            restart = previous
                .segments
                .last()
                .map_or(0, |segment| segment.source_start);
        }
        let tail = &source[js::byte_index_at_utf16(&source, restart)..];
        segments.extend(
            blocks::parse_blocks(self, tail, options.streaming, restart, 0)
                .into_iter()
                .map(Arc::new),
        );
        if let Some(key) = options.cache_key {
            let cost = js::utf16_len(&source) * 3;
            self.stream.set_with_cost(
                key,
                StreamEntry {
                    source,
                    segments: segments.clone(),
                },
                cost,
            );
        }
        segments
    }
}
