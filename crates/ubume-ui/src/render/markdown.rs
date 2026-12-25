//! The markdown entry point other modules import: the parser's public API under one name.
//!
//! Parsed segments are laid out by
//! [`build_markdown_rows`](crate::timeline::measure::markdown_rows::build_markdown_rows),
//! which every surface that shows markdown draws from; titled panels are drawn by
//! [`build_panel_rows`](crate::timeline::measure::cards::build_panel_rows).

pub use super::markdown_parser::{
    Block, InlineKind, InlinePart, ListItem, MarkdownOptions, MarkdownParser, Segment,
    TableAlignment, is_shell_code_language,
};
