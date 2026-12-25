//! The measure stage for markdown: parsed segments become width-fitted, theme-neutral span
//! rows.
//!
//! [`build_markdown_rows`] is the single layout of response text: every surface that shows an
//! answer or a plan consumes its rows, so markdown looks and measures the same everywhere.
//! Rendered block rows are padded to the full width, while blank separator rows are left
//! unpadded for the row builder to pad. Diff and code colouring is applied here as tones (raw
//! escape sequences were stripped upstream).
//!
//! [`MarkdownRowCaches`] holds four presentation caches (display widths, wrapped table cells,
//! folded code lines, whole rendered blocks), each bounded by entry count and character
//! budget. Block keys include the whole segment and the width, so a content or width change
//! misses instead of returning stale rows; a hit always gives the rows a fresh layout gives.

use std::borrow::Borrow;

use serde::Serialize;
use ubume_text::{js, units, width as text_width_uncached};

use crate::render::diff_renderer::{DiffRenderOptions, maybe_render_diff};
use crate::render::markdown_cache::{MarkdownCache, detach_markdown_text};
use crate::render::markdown_parser::{
    Block, InlineKind, InlinePart, ListItem, Segment, TableAlignment,
};
use crate::rows::{Span, Tone, wrap_styled_spans};

/// A row of spans, not yet padded into a row.
type SpanRow = Vec<Span>;

/// The markdown row measurer's caches. Owned by the caller (normally inside the timeline
/// measurement caches) and emptied with [`MarkdownRowCaches::clear`].
pub struct MarkdownRowCaches {
    widths: MarkdownCache<usize>,
    wrapped_cells: MarkdownCache<Vec<SpanRow>>,
    code_rows: MarkdownCache<Vec<SpanRow>>,
    block_rows: MarkdownCache<Vec<SpanRow>>,
}

impl Default for MarkdownRowCaches {
    fn default() -> MarkdownRowCaches {
        MarkdownRowCaches::new()
    }
}

impl MarkdownRowCaches {
    /// Empty caches: 4,096 widths within 512,000 characters, and 1,024 wrapped cells, 1,024
    /// folded code lines and 256 rendered blocks within 1,000,000 each.
    pub fn new() -> MarkdownRowCaches {
        MarkdownRowCaches {
            widths: MarkdownCache::new(4096, 512_000),
            wrapped_cells: MarkdownCache::new(1024, 1_000_000),
            code_rows: MarkdownCache::new(1024, 1_000_000),
            block_rows: MarkdownCache::new(256, 1_000_000),
        }
    }

    /// Empties every cache.
    pub fn clear(&mut self) {
        self.widths.clear();
        self.wrapped_cells.clear();
        self.code_rows.clear();
        self.block_rows.clear();
    }

    /// How many rendered blocks are cached.
    pub fn block_count(&self) -> usize {
        self.block_rows.len()
    }

    fn text_width(&mut self, text: &str) -> usize {
        if let Some(width) = self.widths.get(text) {
            return *width;
        }
        let width = text_width_uncached(text);
        self.widths.set(text, width);
        width
    }

    fn row_width(&mut self, row: &[Span]) -> usize {
        row.iter().map(|span| self.text_width(&span.text)).sum()
    }
}

/// Options for [`build_markdown_rows`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownRowOptions {
    /// Draw level-3-and-deeper headings in the text tone instead of the muted one.
    pub bright_headings: bool,
}

fn span(text: impl Into<String>, tone: Option<Tone>) -> Span {
    Span {
        text: text.into(),
        tone,
        ..Span::default()
    }
}

/// `JSON.stringify` of a cache key, or `None` when the parts cannot be written, in which case
/// nothing is cached.
fn json_key(parts: &impl Serialize) -> Option<String> {
    ubume_json::to_string(parts).ok()
}

/// The text of all spans, in UTF-16 units, for cache budgets.
fn span_text_units(rows: &[SpanRow]) -> usize {
    rows.iter()
        .flatten()
        .map(|span| js::utf16_len(&span.text))
        .sum()
}

fn pad_markdown_row(caches: &mut MarkdownRowCaches, row: SpanRow, width: usize) -> SpanRow {
    let used = caches.row_width(&row);
    if width > used {
        let mut padded = row;
        padded.push(span(" ".repeat(width - used), None));
        padded
    } else {
        row
    }
}

/// Converts parsed inline parts to spans: inline code is drawn in the info tone, link text in
/// the muted tone and everything else in `tone`; bold, italic, underline and strikethrough
/// carry over.
pub fn inline_parts_to_spans(parts: &[InlinePart], tone: Tone) -> Vec<Span> {
    let on = |flag: bool| flag.then_some(true);
    parts
        .iter()
        .map(|part| {
            let linked = part
                .target
                .as_deref()
                .is_some_and(|target| !target.is_empty());
            Span {
                text: part.text.clone(),
                tone: Some(if part.kind == InlineKind::Code {
                    Tone::Info
                } else if linked {
                    Tone::Muted
                } else {
                    tone
                }),
                bold: on(part.kind == InlineKind::Bold || part.bold),
                italic: on(part.italic),
                underline: on(part.underline),
                strikethrough: on(part.strikethrough),
                background_tone: None,
            }
        })
        .collect()
}

fn wrap_cell(
    caches: &mut MarkdownRowCaches,
    parts: &[InlinePart],
    width: usize,
    header: bool,
) -> Vec<SpanRow> {
    let key = json_key(&(width, header, parts));
    if let Some(cached) = key.as_deref().and_then(|key| caches.wrapped_cells.get(key)) {
        return cached.clone();
    }
    let spans: Vec<Span> = inline_parts_to_spans(parts, Tone::Text)
        .into_iter()
        .map(|span| if header { span.bold() } else { span })
        .collect();
    let result = wrap_styled_spans(&spans, width);
    if let Some(key) = key {
        let cost = js::utf16_len(&key) + span_text_units(&result);
        caches
            .wrapped_cells
            .set_with_cost(&key, result.clone(), cost);
    }
    result
}

fn prefixed_rows(
    caches: &mut MarkdownRowCaches,
    parts: &[InlinePart],
    prefix: &[Span],
    width: usize,
    tone: Tone,
) -> Vec<SpanRow> {
    let prefix_width = caches.row_width(prefix);
    let body_width = width.saturating_sub(prefix_width).max(1);
    wrap_styled_spans(&inline_parts_to_spans(parts, tone), body_width)
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let mut spans = if index == 0 {
                prefix.to_vec()
            } else {
                vec![span(" ".repeat(prefix_width), None)]
            };
            spans.extend(row);
            spans
        })
        .collect()
}

fn joined_text(cell: &[InlinePart]) -> String {
    cell.iter().map(|part| part.text.as_str()).collect()
}

/// Column widths for a grid table, or `None` when even the minimum widths do not fit (the
/// caller then falls back to stacked `Header: value` records).
///
/// Natural widths are capped at 40; each column gets its minimum, then spare width is handed
/// out one column at a time to the column furthest below its natural width. While streaming,
/// only header widths are used (doubled, at least 12) so the layout does not jump as each new
/// row arrives.
fn table_column_widths(
    caches: &mut MarkdownRowCaches,
    headers: &[Vec<InlinePart>],
    rows: &[Vec<Vec<InlinePart>>],
    streaming: bool,
    width: usize,
) -> Option<Vec<usize>> {
    let header_widths: Vec<usize> = headers
        .iter()
        .map(|cell| caches.text_width(&joined_text(cell)))
        .collect();
    let mut desired: Vec<usize> = header_widths
        .iter()
        .map(|&value| {
            if streaming {
                (value * 2).max(12)
            } else {
                value
            }
        })
        .collect();
    if !streaming {
        for row in rows {
            for (index, cell) in row.iter().enumerate() {
                let cell_width = caches.text_width(&joined_text(cell));
                if let Some(slot) = desired.get_mut(index) {
                    *slot = (*slot).max(cell_width);
                }
            }
        }
    }
    let natural: Vec<i64> = desired
        .iter()
        .map(|&value| (value.min(40) as i64).max(1))
        .collect();
    let minimum: Vec<i64> = natural
        .iter()
        .zip(&header_widths)
        .map(|(&value, &header)| value.min((header.min(16) as i64).max(8)))
        .collect();
    let available = width as i64 - (headers.len() as i64 - 1) * 2;
    if minimum.iter().sum::<i64>() > available {
        return None;
    }
    let mut result = minimum;
    let mut remaining = available - result.iter().sum::<i64>();
    while remaining > 0 {
        let mut target = None;
        let mut deficit = 0;
        for (index, &value) in natural.iter().enumerate() {
            if value - result[index] > deficit {
                deficit = value - result[index];
                target = Some(index);
            }
        }
        let Some(target) = target else {
            break;
        };
        result[target] += 1;
        remaining -= 1;
    }
    Some(
        result
            .into_iter()
            .map(|value| value.max(0) as usize)
            .collect(),
    )
}

fn aligned_cell(
    caches: &mut MarkdownRowCaches,
    row: &[Span],
    width: usize,
    alignment: TableAlignment,
) -> SpanRow {
    let slack = width.saturating_sub(caches.row_width(row));
    let left = match alignment {
        TableAlignment::Right => slack,
        TableAlignment::Center => slack / 2,
        TableAlignment::Left => 0,
    };
    let mut cell = vec![span(" ".repeat(left), None)];
    cell.extend_from_slice(row);
    cell.push(span(" ".repeat(slack - left), None));
    cell
}

fn build_table_rows(
    caches: &mut MarkdownRowCaches,
    headers: &[Vec<InlinePart>],
    alignments: &[TableAlignment],
    body: &[Vec<Vec<InlinePart>>],
    streaming: bool,
    width: usize,
) -> Vec<SpanRow> {
    let mut rows: Vec<SpanRow> = Vec::new();
    let Some(column_widths) = table_column_widths(caches, headers, body, streaming, width) else {
        let empty_record: Vec<Vec<InlinePart>> = headers.iter().map(|_| Vec::new()).collect();
        let records: Vec<&Vec<Vec<InlinePart>>> = if body.is_empty() {
            vec![&empty_record]
        } else {
            body.iter().collect()
        };
        for (index, record) in records.into_iter().enumerate() {
            if index > 0 {
                rows.push(vec![span("", None)]);
            }
            for (col, header) in headers.iter().enumerate() {
                let fallback;
                let label: &[InlinePart] = if header.iter().any(|part| !part.text.is_empty()) {
                    header
                } else {
                    fallback = [InlinePart {
                        kind: InlineKind::Text,
                        text: format!("Column {}", col + 1),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        underline: false,
                        target: None,
                    }];
                    &fallback
                };
                let mut label_spans: Vec<Span> = inline_parts_to_spans(label, Tone::Text)
                    .into_iter()
                    .map(Span::bold)
                    .collect();
                label_spans.push(span(": ", Some(Tone::Dim)));
                let value: &[InlinePart] = record.get(col).map_or(&[], Vec::as_slice);
                if caches.row_width(&label_spans) <= width / 2 {
                    rows.extend(prefixed_rows(
                        caches,
                        value,
                        &label_spans,
                        width,
                        Tone::Text,
                    ));
                } else {
                    rows.extend(wrap_styled_spans(&label_spans, width));
                    rows.extend(prefixed_rows(
                        caches,
                        value,
                        &[span("  ", None)],
                        width,
                        Tone::Text,
                    ));
                }
            }
        }
        return rows;
    };

    let render_record = |caches: &mut MarkdownRowCaches,
                         rows: &mut Vec<SpanRow>,
                         cells: &[Vec<InlinePart>],
                         header: bool| {
        let wrapped: Vec<Vec<SpanRow>> = column_widths
            .iter()
            .enumerate()
            .map(|(index, &cell_width)| {
                let cell: &[InlinePart] = cells.get(index).map_or(&[], Vec::as_slice);
                wrap_cell(caches, cell, cell_width, header)
            })
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(0).max(1);
        for line in 0..height {
            let mut row: SpanRow = Vec::new();
            for (col, &cell_width) in column_widths.iter().enumerate() {
                if col > 0 {
                    row.push(span("  ", None));
                }
                let content: &[Span] = wrapped[col].get(line).map_or(&[], Vec::as_slice);
                let alignment = alignments.get(col).copied().unwrap_or(TableAlignment::Left);
                row.extend(aligned_cell(caches, content, cell_width, alignment));
            }
            rows.push(row);
        }
    };

    render_record(caches, &mut rows, headers, true);
    let mut separator: SpanRow = Vec::new();
    for (col, &cell_width) in column_widths.iter().enumerate() {
        if col > 0 {
            separator.push(span("  ", None));
        }
        separator.push(span("─".repeat(cell_width), Some(Tone::BorderSubtle)));
    }
    rows.push(separator);
    for record in body {
        render_record(caches, &mut rows, record, false);
    }
    rows
}

/// Expands tabs to two-column tab stops (code is parsed with tabs kept).
fn expand_code_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut expanded = String::new();
    for (index, part) in line.split('\t').enumerate() {
        if index > 0 {
            let stop = 2 - text_width_uncached(&expanded) % 2;
            expanded.push_str(&" ".repeat(stop));
        }
        expanded.push_str(part);
    }
    expanded
}

/// Hard visual folds that keep every source character, leading and trailing whitespace
/// included.
fn fold_code(caches: &mut MarkdownRowCaches, line: &str, width: usize) -> Vec<String> {
    if caches.text_width(line) <= width {
        return vec![line.to_string()];
    }
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for unit in units(line) {
        if !row.is_empty() && used + unit.width > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        row.push_str(unit.text);
        used += unit.width;
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The tone of one line of a diff.
fn diff_tone(line: &str) -> Tone {
    if line.starts_with('+') && !line.starts_with("+++") {
        return Tone::Success;
    }
    if line.starts_with('-') && !line.starts_with("---") {
        return Tone::Error;
    }
    if line.starts_with("@@") {
        return Tone::Accent;
    }
    if ["diff --git", "index ", "--- ", "+++ ", "\\ No newline"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
    {
        return Tone::Info;
    }
    Tone::Text
}

/// A code block: a dim language label row, then each source line hard-folded to the content
/// width behind a `│ ` gutter (`↳ ` on continuation rows). Code is never word-wrapped, so
/// whitespace is kept exactly. Diff-looking blocks (or ```` ```diff ```` fences) get per-line
/// add, remove, hunk and header tones.
fn build_code_rows(
    caches: &mut MarkdownRowCaches,
    lang: &str,
    lines: &[String],
    width: usize,
) -> Vec<SpanRow> {
    let gutter: usize = if width >= 4 { 2 } else { 0 };
    let content_width = width.saturating_sub(gutter).max(1);
    let label = InlinePart {
        kind: InlineKind::Text,
        text: if lang.is_empty() { "code" } else { lang }.to_string(),
        bold: false,
        italic: false,
        strikethrough: false,
        underline: false,
        target: None,
    };
    let mut rows = prefixed_rows(caches, &[label], &[], width, Tone::Dim);
    let diff = maybe_render_diff(
        &lines.join("\n"),
        DiffRenderOptions {
            force: lang.to_lowercase() == "diff",
        },
    )
    .is_some();
    for source in lines {
        let line = expand_code_tabs(source);
        let tone = if diff { diff_tone(&line) } else { Tone::Text };
        let key = json_key(&(content_width, gutter, tone, &line));
        if let Some(cached) = key.as_deref().and_then(|key| caches.code_rows.get(key)) {
            rows.extend(cached.iter().cloned());
            continue;
        }
        let folded: Vec<SpanRow> = fold_code(caches, &detach_markdown_text(&line), content_width)
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let mut row = Vec::with_capacity(2);
                if gutter > 0 {
                    row.push(span(if index == 0 { "│ " } else { "↳ " }, Some(Tone::Dim)));
                }
                row.push(span(text, Some(tone)));
                row
            })
            .collect();
        if let Some(key) = key {
            let cost = js::utf16_len(&key) + js::utf16_len(&line);
            caches.code_rows.set_with_cost(&key, folded.clone(), cost);
        }
        rows.extend(folded);
    }
    rows
}

fn list_rows(caches: &mut MarkdownRowCaches, items: &[ListItem], width: usize) -> Vec<SpanRow> {
    let mut rows = Vec::new();
    for item in items {
        if item.blank_before {
            rows.push(vec![span("", None)]);
        }
        let marker = match item.checked {
            Some(true) => "☑ ".to_string(),
            Some(false) => "☐ ".to_string(),
            None if item.ordered => format!("{} ", item.marker),
            None => "• ".to_string(),
        };
        let room = (width as i64 - caches.text_width(&marker) as i64 - 8).max(0);
        let indent = (item.indent as i64).min(room).max(0) as usize;
        let prefix = vec![
            span(" ".repeat(indent), None),
            span(
                marker,
                Some(if item.checked == Some(true) {
                    Tone::Success
                } else {
                    Tone::Muted
                }),
            ),
        ];
        if caches.row_width(&prefix) as i64 >= width as i64 - 1 {
            rows.extend(wrap_styled_spans(&prefix, width));
            rows.extend(prefixed_rows(caches, &item.parts, &[], width, Tone::Text));
        } else {
            rows.extend(prefixed_rows(
                caches,
                &item.parts,
                &prefix,
                width,
                Tone::Text,
            ));
        }
    }
    rows
}

fn render_segment(
    caches: &mut MarkdownRowCaches,
    segment: &Segment,
    width: usize,
    bright_headings: bool,
) -> Vec<SpanRow> {
    match &segment.block {
        Block::Table {
            headers,
            alignments,
            rows,
            streaming,
        } => build_table_rows(caches, headers, alignments, rows, *streaming, width),
        Block::Code { lang, lines, .. } => build_code_rows(caches, lang, lines, width),
        Block::Header { level, parts } => {
            let tone = if *level == 1 {
                Tone::Accent
            } else if *level == 2 || bright_headings {
                Tone::Text
            } else {
                Tone::Muted
            };
            let spans: Vec<Span> = inline_parts_to_spans(parts, tone)
                .into_iter()
                .map(|span| if *level <= 3 { span.bold() } else { span })
                .collect();
            wrap_styled_spans(&spans, width)
        }
        Block::Rule => vec![vec![span(
            "─".repeat(width.min(40)),
            Some(Tone::BorderSubtle),
        )]],
        Block::Quote { segments } => {
            let indent: usize = if width >= 4 { 2 } else { 0 };
            build_markdown_rows(
                caches,
                segments,
                width.saturating_sub(indent).max(1),
                MarkdownRowOptions { bright_headings },
            )
            .into_iter()
            .map(|row| {
                let mut quoted = Vec::with_capacity(row.len() + 1);
                if indent > 0 {
                    quoted.push(span("│ ", Some(Tone::BorderSubtle)));
                }
                quoted.extend(row);
                quoted
            })
            .collect()
        }
        // Every parsed item records whether it is numbered, so the list's own flag is not read.
        Block::List { items, .. } => list_rows(caches, items, width),
        // Source line boundaries are intentional in command-line answers. Keeping them also
        // lets append-only streaming reuse earlier rows without reflowing them.
        Block::Para { lines, .. } => lines
            .iter()
            .flat_map(|parts| wrap_styled_spans(&inline_parts_to_spans(parts, Tone::Text), width))
            .collect(),
    }
}

/// Lays out `segments` at `width` columns (at least one), separating blocks with one blank
/// row; rendered block rows are padded to the width. Every response surface consumes these
/// rows, turning each into one timeline row.
pub fn build_markdown_rows<S: Borrow<Segment>>(
    caches: &mut MarkdownRowCaches,
    segments: &[S],
    width: usize,
    options: MarkdownRowOptions,
) -> Vec<SpanRow> {
    let safe_width = width.max(1);
    let mut rows: Vec<SpanRow> = Vec::new();
    for segment in segments {
        let segment = segment.borrow();
        if !rows.is_empty() {
            rows.push(vec![span("", None)]);
        }
        let key = json_key(&(safe_width, options.bright_headings, segment));
        if let Some(cached) = key.as_deref().and_then(|key| caches.block_rows.get(key)) {
            rows.extend(cached.iter().cloned());
            continue;
        }
        let rendered: Vec<SpanRow> =
            render_segment(caches, segment, safe_width, options.bright_headings)
                .into_iter()
                .map(|row| pad_markdown_row(caches, row, safe_width))
                .collect();
        if let Some(key) = key {
            let cost = js::utf16_len(&key) + span_text_units(&rendered);
            caches
                .block_rows
                .set_with_cost(&key, rendered.clone(), cost);
        }
        rows.extend(rendered);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_tabs_expand_to_two_column_stops() {
        assert_eq!(expand_code_tabs("\tx"), "  x");
        assert_eq!(expand_code_tabs("a\tb"), "a b");
        assert_eq!(expand_code_tabs("漢\tb"), "漢  b");
        assert_eq!(expand_code_tabs("ab"), "ab");
    }

    #[test]
    fn diff_tones_follow_line_prefixes() {
        assert_eq!(diff_tone("+new"), Tone::Success);
        assert_eq!(diff_tone("+++ b/x"), Tone::Info);
        assert_eq!(diff_tone("++x"), Tone::Success);
        assert_eq!(diff_tone("-old"), Tone::Error);
        assert_eq!(diff_tone("--- a/x"), Tone::Info);
        assert_eq!(diff_tone("---"), Tone::Text);
        assert_eq!(diff_tone("@@ -1 +1 @@"), Tone::Accent);
        assert_eq!(diff_tone("\\ No newline at end of file"), Tone::Info);
        assert_eq!(diff_tone(" context"), Tone::Text);
    }
}
