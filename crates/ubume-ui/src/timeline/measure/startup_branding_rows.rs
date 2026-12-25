//! The compact (Minimal and Simple) startup branding rows: the developer mark beside its
//! metadata. Glyph geometry and metadata stay independent of themes. A port of
//! `src/ui/timeline/measure/startupBrandingRows.ts`.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_json::Tri;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::layout::{LayoutMode, StartupHeaderMode};
use crate::render::responsive_header::ResponsiveHeader;
use crate::render::startup_animation::{
    StartupLogoAnimationFrame, final_startup_logo_frame, startup_logo_grid,
};
use crate::render::startup_logo_layout::{
    BASE_STARTUP_LOGO_SIZE, COMPACT_STARTUP_MIN_WIDTH, MIN_METADATA_COLUMNS, StartupLogoSize,
    startup_header_rows, startup_metadata_offset, startup_metadata_top,
};
use crate::rows::{Row, Span, Tone, append_span, create_row, fit_spans_to_width};

/// The startup header's content, as the transcript's intro item carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct IntroDetails {
    /// The app version.
    pub version: String,
    /// The layout mode when the item was built.
    pub layout_mode: LayoutMode,
    /// The header size class, when one was chosen.
    pub startup_header_mode: Option<StartupHeaderMode>,
    /// The authentication label.
    pub auth_label: String,
    /// The workspace label.
    pub workspace_label: String,
    /// The provider's display label.
    pub provider_label: Tri<String>,
    /// Display label for the active model; null when none has been resolved yet.
    pub model_label: Tri<String>,
    /// What the middle metadata line shows.
    pub middle_line: Option<StartupHeaderMiddleLine>,
    /// The model label as the startup header shows it.
    pub startup_model_label: Tri<String>,
    /// The usage line.
    pub usage_label: Tri<String>,
    /// Tilde-shortened absolute workspace path, used by the compact logo styles.
    pub workspace_path: Tri<String>,
    /// Startup branding presentation; absent means the classic Normal banner.
    pub logo_style: Option<StartupLogoStyle>,
    /// Responsive compact mark size: null hides the mark, absent uses the base size (callers
    /// without terminal dimensions).
    pub logo_size: Tri<StartupLogoSize>,
    /// Resolved allocation; absent for callers without a viewport budget.
    pub header_layout: Option<ResponsiveHeader>,
}

/// The transcript's intro item.
#[derive(Debug, Clone, PartialEq)]
pub struct IntroRenderTimelineItem {
    /// Stable key; rows are keyed `<key>-compact-<n>`.
    pub key: String,
    /// One column of padding on each side when the rows are wrapped.
    pub padded: bool,
    /// The header content.
    pub intro: IntroDetails,
}

/// Metadata column at the base (12×3) size.
pub const STARTUP_METADATA_OFFSET: usize =
    (BASE_STARTUP_LOGO_SIZE.columns + BASE_STARTUP_LOGO_SIZE.gap) as usize;

static LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new("[\r\n\u{2028}\u{2029}]").unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});

/// Metadata must stay on one terminal row even when a filename contains newlines.
fn safe_text(text: &str) -> String {
    LINE_BREAKS
        .replace_all(&sanitize_terminal_output(text), " ")
        .into_owned()
}

/// `value || fallback` for an optional label.
fn or_else<'a>(value: &'a Tri<String>, fallback: &'a str) -> &'a str {
    value
        .value()
        .map(String::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or(fallback)
}

/// The responsive size when it fits this width. Callers without a layout choice (or a
/// committed header re-flushed at a narrower width) get the base size.
fn fitted_logo_size(item: &IntroRenderTimelineItem, width: usize) -> Option<StartupLogoSize> {
    if (width as f64) < COMPACT_STARTUP_MIN_WIDTH || item.intro.logo_size.is_null() {
        return None;
    }
    let size = item
        .intro
        .logo_size
        .value()
        .copied()
        .unwrap_or(BASE_STARTUP_LOGO_SIZE);
    if startup_metadata_offset(Some(size)) + MIN_METADATA_COLUMNS as usize <= width {
        Some(size)
    } else {
        Some(BASE_STARTUP_LOGO_SIZE)
    }
}

fn span(text: impl Into<String>, tone: Option<Tone>) -> Span {
    Span {
        text: text.into(),
        tone,
        ..Span::default()
    }
}

/// The compact header rows for `width` columns at an animation frame, or `None` for the
/// Normal style, which has its own renderer.
pub fn build_compact_startup_rows(
    item: &IntroRenderTimelineItem,
    width: usize,
    frame: &StartupLogoAnimationFrame,
) -> Option<Vec<Row>> {
    if !matches!(
        item.intro.logo_style,
        Some(StartupLogoStyle::Minimal | StartupLogoStyle::Simple)
    ) {
        return None;
    }
    let intro = &item.intro;
    let safe_width = width.max(1);
    let size = fitted_logo_size(item, safe_width);
    let offset = startup_metadata_offset(size);
    let mode = intro
        .middle_line
        .unwrap_or(StartupHeaderMiddleLine::Provider);
    let provider = span(
        safe_text(or_else(&intro.provider_label, "Provider unavailable")),
        Some(Tone::Provider),
    );
    let model_label = intro
        .startup_model_label
        .value()
        .filter(|text| !text.is_empty())
        .or_else(|| intro.model_label.value().filter(|text| !text.is_empty()))
        .map_or("Model unavailable", String::as_str);
    let model = span(safe_text(model_label), Some(Tone::Model));
    let middle: Vec<Span> = match mode {
        StartupHeaderMiddleLine::Model => vec![model],
        StartupHeaderMiddleLine::ProviderModel => {
            vec![provider, span(" · ", Some(Tone::Muted)), model]
        }
        StartupHeaderMiddleLine::Usage => vec![span(
            safe_text(or_else(&intro.usage_label, "Usage unavailable")),
            Some(Tone::Text),
        )],
        StartupHeaderMiddleLine::Hidden => Vec::new(),
        StartupHeaderMiddleLine::Provider => vec![provider],
    };
    let mut all_metadata = vec![vec![
        span(
            safe_text(&format!("Ubume CLI v{}", intro.version)),
            Some(Tone::Text),
        )
        .bold(),
    ]];
    if mode != StartupHeaderMiddleLine::Hidden {
        all_metadata.push(middle);
    }
    let workspace = intro.workspace_path.value().map_or("", String::as_str);
    all_metadata.push(vec![span(safe_text(workspace), Some(Tone::Text))]);
    let keep = intro
        .header_layout
        .map_or(all_metadata.len(), |layout| layout.metadata_rows);
    all_metadata.truncate(keep);
    let metadata = all_metadata;
    // Hidden leaves two adjacent metadata rows, while the logo keeps its full region. Taller
    // marks center their metadata; the base size stays top-aligned.
    let top = startup_metadata_top(size.map(StartupLogoSize::cells), metadata.len());
    let grid = size.map(|size| startup_logo_grid(frame, size.cells()));
    let total = intro.header_layout.map_or_else(
        || startup_header_rows(size.map(StartupLogoSize::cells), metadata.len()),
        |layout| layout.total_rows,
    );
    let info_width = safe_width.saturating_sub(offset).max(1);
    let rows = (0..total)
        .map(|row| {
            let mut spans: Vec<Span> = Vec::new();
            if let (Some(grid), Some(size)) = (&grid, size) {
                for cell in grid.rows.get(row).into_iter().flatten() {
                    let tone = cell.map(|cell| if frame.impact { Tone::Text } else { cell.tone });
                    let glyph = cell.map_or(' ', |cell| cell.char);
                    append_span(&mut spans, span(glyph.to_string(), tone));
                }
                append_span(&mut spans, span(" ".repeat(size.gap as usize), None));
            }
            // Clamp spans together so provider/model colors survive truncation without
            // wrapping.
            let line = row
                .checked_sub(top)
                .and_then(|index| metadata.get(index))
                .map_or(&[][..], Vec::as_slice);
            spans.extend(fit_spans_to_width(line, info_width));
            create_row(
                format!("{}-compact-{row}", item.key),
                &spans,
                safe_width,
                None,
            )
        })
        .collect();
    Some(rows)
}

/// [`build_compact_startup_rows`] at the settled frame.
pub fn build_compact_startup_rows_settled(
    item: &IntroRenderTimelineItem,
    width: usize,
) -> Option<Vec<Row>> {
    build_compact_startup_rows(item, width, final_startup_logo_frame())
}

fn with_style(item: &IntroRenderTimelineItem, style: StartupLogoStyle) -> IntroRenderTimelineItem {
    let mut item = item.clone();
    item.intro.logo_style = Some(style);
    item
}

/// The Minimal style's rows at the settled frame.
pub fn build_minimal_startup_rows(item: &IntroRenderTimelineItem, width: usize) -> Vec<Row> {
    build_compact_startup_rows_settled(&with_style(item, StartupLogoStyle::Minimal), width)
        .unwrap_or_default()
}

/// The Simple style's rows at the settled frame.
pub fn build_simple_startup_rows(item: &IntroRenderTimelineItem, width: usize) -> Vec<Row> {
    build_compact_startup_rows_settled(&with_style(item, StartupLogoStyle::Simple), width)
        .unwrap_or_default()
}
