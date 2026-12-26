//! Transcript rows: spans of styled text, exactly one terminal line per row. A port of the
//! reference's `src/ui/timeline/measure/rows.ts` and the row types beside it.
//!
//! Every row built through [`create_row`] is padded with spaces to the requested width, so
//! a row list's length is its height on screen. [`create_row`] pads but does not cut; use
//! [`fit_spans_to_width`] first where content might be too wide.
//!
//! Style flags are three-state on purpose. The reference tells an unset flag from one set to
//! `false` when it merges neighbouring spans, and span boundaries decide how an over-long
//! word wraps, so the distinction is kept and serialized the same way.

use serde::{Deserialize, Serialize};
use ubume_text::{split_at_column, width};

use crate::theme::ThemeToken;

/// A color role for a span, turned into a theme color only when the row is drawn, so rows
/// never need rebuilding on a theme change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Text,
    Dim,
    Muted,
    Accent,
    Info,
    Error,
    Warning,
    Success,
    BorderSubtle,
    BorderActive,
    Panel,
    Star,
    Provider,
    Model,
    LogoPrimary,
    LogoSecondary,
    LogoShadow,
}

impl Tone {
    pub const ALL: [Tone; 17] = [
        Tone::Text,
        Tone::Dim,
        Tone::Muted,
        Tone::Accent,
        Tone::Info,
        Tone::Error,
        Tone::Warning,
        Tone::Success,
        Tone::BorderSubtle,
        Tone::BorderActive,
        Tone::Panel,
        Tone::Star,
        Tone::Provider,
        Tone::Model,
        Tone::LogoPrimary,
        Tone::LogoSecondary,
        Tone::LogoShadow,
    ];

    /// The theme color this tone is drawn in.
    pub fn theme_token(self) -> ThemeToken {
        match self {
            Tone::Text => ThemeToken::Text,
            Tone::Dim => ThemeToken::TextDim,
            Tone::Muted => ThemeToken::TextMuted,
            Tone::Accent => ThemeToken::Accent,
            Tone::Info => ThemeToken::Info,
            Tone::Error => ThemeToken::Error,
            Tone::Warning | Tone::Star => ThemeToken::Warning,
            Tone::Success => ThemeToken::Success,
            Tone::BorderSubtle => ThemeToken::Border,
            Tone::BorderActive => ThemeToken::BorderFocused,
            Tone::Panel => ThemeToken::Surface,
            Tone::Provider => ThemeToken::Provider,
            Tone::Model => ThemeToken::Model,
            Tone::LogoPrimary => ThemeToken::LogoPrimary,
            Tone::LogoSecondary => ThemeToken::LogoSecondary,
            Tone::LogoShadow => ThemeToken::LogoShadow,
        }
    }
}

/// A run of text in one style. `text` holds no line breaks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<Tone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strikethrough: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_tone: Option<Tone>,
}

impl Span {
    /// Unstyled text.
    pub fn plain(text: impl Into<String>) -> Span {
        Span {
            text: text.into(),
            ..Span::default()
        }
    }

    /// Text in a tone.
    pub fn toned(text: impl Into<String>, tone: Tone) -> Span {
        Span {
            text: text.into(),
            tone: Some(tone),
            ..Span::default()
        }
    }

    pub fn bold(mut self) -> Span {
        self.bold = Some(true);
        self
    }

    pub fn italic(mut self) -> Span {
        self.italic = Some(true);
        self
    }

    pub fn underline(mut self) -> Span {
        self.underline = Some(true);
        self
    }

    pub fn strikethrough(mut self) -> Span {
        self.strikethrough = Some(true);
        self
    }

    pub fn on(mut self, background: Tone) -> Span {
        self.background_tone = Some(background);
        self
    }

    /// The same style with other text.
    pub fn with_text(&self, text: impl Into<String>) -> Span {
        Span {
            text: text.into(),
            ..self.clone()
        }
    }

    fn same_style(&self, other: &Span) -> bool {
        self.tone == other.tone
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikethrough == other.strikethrough
            && self.background_tone == other.background_tone
    }
}

/// Which part of a bordered card a row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FrameRole {
    Top,
    Content,
    Bottom,
}

/// Marks a row as part of one bordered card, so the live window can tell whether a cut
/// lands inside a frame. Every row of a card shares the `id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RowFrame {
    pub id: String,
    pub role: FrameRole,
}

/// Exactly one terminal line. `key` is unique within a rendered list and stable across
/// rebuilds; some keys are also searched for markers such as `-action-`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Row {
    pub key: String,
    pub spans: Vec<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<RowFrame>,
}

/// The rows of one render item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltItem {
    pub key: String,
    pub rows: Vec<Row>,
    pub row_count: usize,
}

/// Built items and their rows end to end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub items: Vec<BuiltItem>,
    pub rows: Vec<Row>,
    pub total_rows: usize,
    pub item_count: usize,
}

/// A keyed group of finished rows, written once to scrollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticItem {
    pub key: String,
    pub rows: Vec<Row>,
}

/// The transcript split for drawing: finished content as append-only items, and the running
/// turn as rows redrawn on every flush.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptParts {
    pub static_items: Vec<StaticItem>,
    pub live_rows: Vec<Row>,
}

/// Appends `span`, merging it into the previous span when their styles match. Empty spans
/// are dropped.
pub fn append_span(target: &mut Vec<Span>, span: Span) {
    if span.text.is_empty() {
        return;
    }
    match target.last_mut() {
        Some(previous) if previous.same_style(&span) => previous.text.push_str(&span.text),
        _ => target.push(span),
    }
}

/// Total display width of a span list, in terminal columns.
pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| width(&span.text)).sum()
}

/// A copy of `spans` with unstyled spaces appended up to `target` columns. Never cuts.
pub fn pad_spans_to_width(spans: &[Span], target: usize) -> Vec<Span> {
    let mut padded = spans.to_vec();
    let current = spans_width(&padded);
    if current < target {
        append_span(&mut padded, Span::plain(" ".repeat(target - current)));
    }
    padded
}

/// Cuts a span list to at most `limit` columns, on a grapheme boundary.
fn clamp_spans_to_width(spans: &[Span], limit: usize) -> Vec<Span> {
    let mut result = Vec::new();
    let mut used = 0;
    for span in spans {
        if used >= limit {
            break;
        }
        let span_width = width(&span.text);
        if used + span_width <= limit {
            result.push(span.clone());
            used += span_width;
            continue;
        }
        let fitted = split_at_column(&span.text, limit - used).before;
        if !fitted.is_empty() {
            result.push(span.with_text(fitted));
        }
        break;
    }
    result
}

/// Cuts a span list to `target` columns, then pads it back out to exactly that width.
pub fn fit_spans_to_width(spans: &[Span], target: usize) -> Vec<Span> {
    pad_spans_to_width(&clamp_spans_to_width(spans, target), target)
}

/// A row of `target` columns from `spans`, padded with spaces.
pub fn create_row(
    key: impl Into<String>,
    spans: &[Span],
    target: usize,
    frame: Option<RowFrame>,
) -> Row {
    Row {
        key: key.into(),
        spans: pad_spans_to_width(spans, target),
        frame,
    }
}

/// An all-space row, for gaps and margins.
pub fn create_blank_row(key: impl Into<String>, target: usize) -> Row {
    create_row(key, &[Span::plain(" ".repeat(target))], target, None)
}

/// A word or a run of whitespace carrying its span's style.
struct Token<'a> {
    text: &'a str,
    whitespace: bool,
    newline: bool,
    span: &'a Span,
}

fn is_break_whitespace(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n')
}

/// Splits each span's text into words and runs of spaces, tabs and line breaks.
fn tokens(spans: &[Span]) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    for span in spans {
        let mut rest = span.text.as_str();
        while let Some(first) = rest.chars().next() {
            let whitespace = is_break_whitespace(first);
            let end = rest
                .find(|character| is_break_whitespace(character) != whitespace)
                .unwrap_or(rest.len());
            let text = &rest[..end];
            tokens.push(Token {
                text,
                whitespace,
                newline: whitespace && text.contains('\n'),
                span,
            });
            rest = &rest[end..];
        }
    }
    tokens
}

/// The style a wrapped piece carries: flags that are off are left unset.
fn piece(span: &Span, text: &str) -> Span {
    let on = |flag: Option<bool>| flag.filter(|value| *value);
    Span {
        text: text.to_string(),
        tone: span.tone,
        bold: on(span.bold),
        italic: on(span.italic),
        underline: on(span.underline),
        strikethrough: on(span.strikethrough),
        background_tone: span.background_tone,
    }
}

/// Word-wraps styled spans into lines of at most `limit` columns, keeping each span's style
/// across breaks.
///
/// Breaks at whitespace; a run of whitespace holding a line break forces one break. Leading
/// whitespace on a wrapped line and whitespace that would overflow are dropped. A styled run
/// inside one word (`pre**bold**post`) counts as part of that word. Words wider than the
/// line are split by display column, keeping wide characters whole. Lines are not padded,
/// and there is always at least one.
pub fn wrap_styled_spans(spans: &[Span], limit: usize) -> Vec<Vec<Span>> {
    let limit = limit.max(1);
    let mut rows: Vec<Vec<Span>> = Vec::new();
    let mut current: Vec<Span> = Vec::new();
    let mut current_width = 0;

    fn push_row(rows: &mut Vec<Vec<Span>>, current: &mut Vec<Span>, current_width: &mut usize) {
        let row = std::mem::take(current);
        rows.push(if row.is_empty() {
            vec![Span::plain("")]
        } else {
            row
        });
        *current_width = 0;
    }

    let tokens = tokens(spans);
    for (index, token) in tokens.iter().enumerate() {
        // A style boundary inside a word is not a place to break: measure the whole word.
        let starts_word = !token.whitespace && (index == 0 || tokens[index - 1].whitespace);
        if starts_word && tokens.get(index + 1).is_some_and(|next| !next.whitespace) {
            let word_width: usize = tokens[index..]
                .iter()
                .take_while(|token| !token.whitespace)
                .map(|token| width(token.text))
                .sum();
            if word_width <= limit && current_width > 0 && current_width + word_width > limit {
                push_row(&mut rows, &mut current, &mut current_width);
            }
        }
        if token.newline {
            push_row(&mut rows, &mut current, &mut current_width);
            continue;
        }

        let token_width = width(token.text);
        if token.whitespace {
            if current_width == 0 {
                continue;
            }
            if current_width + token_width > limit {
                push_row(&mut rows, &mut current, &mut current_width);
                continue;
            }
            append_span(&mut current, piece(token.span, token.text));
            current_width += token_width;
            continue;
        }

        if current_width + token_width > limit && current_width > 0 {
            push_row(&mut rows, &mut current, &mut current_width);
        }

        // A word wider than the line is split across as many rows as it needs.
        if token_width > limit {
            let mut remaining = token.text.to_string();
            let mut remaining_width = token_width;
            while remaining_width > limit - current_width {
                let available = limit - current_width;
                let split = split_at_column(&remaining, available);
                let rest = if split.before.is_empty() && !split.current.is_empty() && available > 0
                {
                    // A wide character cannot fit a one-column line. Take it whole rather
                    // than loop forever or cut it apart.
                    append_span(&mut current, piece(token.span, split.current));
                    split.after.to_string()
                } else {
                    if !split.before.is_empty() {
                        append_span(&mut current, piece(token.span, split.before));
                    }
                    format!("{}{}", split.current, split.after)
                };
                remaining = rest;
                push_row(&mut rows, &mut current, &mut current_width);
                remaining_width = width(&remaining);
            }
            if !remaining.is_empty() {
                append_span(&mut current, piece(token.span, &remaining));
                current_width += width(&remaining);
            }
            continue;
        }

        append_span(&mut current, piece(token.span, token.text));
        current_width += token_width;
    }

    if current.is_empty() && rows.is_empty() {
        rows.push(vec![Span::plain("")]);
    } else if !current.is_empty() {
        rows.push(current);
    }
    rows
}

/// Wraps `content` beside a marker column: `marker` on the first row, `continuation` on the
/// rest. Rows are keyed `{key_prefix}-{index}` and padded to `target`.
pub fn build_prefixed_content_rows(
    key_prefix: &str,
    marker: &[Span],
    continuation: &[Span],
    content: &[Span],
    target: usize,
) -> Vec<Row> {
    let body_width = target.saturating_sub(spans_width(marker)).max(1);
    wrap_styled_spans(content, body_width)
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let mut spans = if index == 0 {
                marker.to_vec()
            } else {
                continuation.to_vec()
            };
            spans.extend(pad_spans_to_width(row, body_width));
            create_row(format!("{key_prefix}-{index}"), &spans, target, None)
        })
        .collect()
}

/// Puts `indent` spaces before each already wrapped line and pads it to `target`.
pub fn build_indented_rows(
    key_prefix: &str,
    rows: &[Vec<Span>],
    target: usize,
    indent: usize,
) -> Vec<Row> {
    let content_width = target.saturating_sub(indent).max(1);
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let mut spans = vec![Span::plain(" ".repeat(indent))];
            spans.extend(pad_spans_to_width(row, content_width));
            create_row(format!("{key_prefix}-{index}"), &spans, target, None)
        })
        .collect()
}

/// The outer pass over an item's rows: re-keys them under `key_prefix`, adds a column of
/// padding on each side when `padded`, pads to `total_width`, and can append a blank margin
/// row. When `padded`, the inner rows must have been built two columns narrower.
pub fn wrap_rows(
    rows: &[Row],
    total_width: usize,
    padded: bool,
    key_prefix: &str,
    include_margin: bool,
) -> Vec<Row> {
    let side = usize::from(padded);
    let inner_width = total_width.saturating_sub(side * 2).max(1);
    let mut wrapped: Vec<Row> = rows
        .iter()
        .map(|row| {
            let mut spans = Vec::with_capacity(row.spans.len() + 2);
            if padded {
                spans.push(Span::plain(" "));
            }
            spans.extend(pad_spans_to_width(&row.spans, inner_width));
            if padded {
                spans.push(Span::plain(" "));
            }
            // The frame survives wrapping: the live window reads it to avoid cutting a card.
            create_row(
                format!("{key_prefix}-wrapped-{}", row.key),
                &spans,
                total_width,
                row.frame.clone(),
            )
        })
        .collect();
    if include_margin {
        wrapped.push(create_blank_row(
            format!("{key_prefix}-margin"),
            total_width,
        ));
    }
    wrapped
}

/// [`wrap_rows`] with the trailing margin row.
pub fn wrap_item_rows(
    rows: &[Row],
    total_width: usize,
    padded: bool,
    key_prefix: &str,
) -> Vec<Row> {
    wrap_rows(rows, total_width, padded, key_prefix, true)
}

/// Joins built items into a snapshot.
pub fn rows_to_snapshot(items: Vec<BuiltItem>) -> Snapshot {
    let rows: Vec<Row> = items
        .iter()
        .flat_map(|item| item.rows.iter().cloned())
        .collect();
    Snapshot {
        total_rows: rows.len(),
        item_count: items.len(),
        rows,
        items,
    }
}
