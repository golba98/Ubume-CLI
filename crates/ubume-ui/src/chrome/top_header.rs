//! The header of every overlay screen: the UBUME wordmark with metadata lines (brand and
//! version, sign-in state, workspace, provider) and an optional update notice.
//!
//! Pure presentation from props, theme and layout. The arrangement is chosen by
//! [`get_header_hero_layout`]:
//! - `compact`: one text line, used when no logo is shown (layout modes other than regular
//!   and expanded, compact below 72 columns, or `UBUME_NO_ASCII_LOGO=1`);
//! - `narrow`: the logo above the metadata;
//! - `medium` and `wide`: the metadata beside the logo (`wide` from 130 columns).
//!
//! [`measure_top_header_rows`] must predict the rows the header takes, because the shell
//! subtracts it from its row budget before the header is laid out; change it and [`view`]
//! together.
//!
//! Environment (read from the `Env` given): `UBUME_NO_ASCII_LOGO=1` hides the logo,
//! `UBUME_COMPACT_LOGO=1` selects the one-line logo, and `UBUME_CHANNEL` marks a development
//! build in the brand line.

use ubume_core::codex::codex_auth::{CodexAuthState, get_auth_state_label};
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::env::Env;
use ubume_core::version::channel::format_ubume_brand_label;
use ubume_core::version::update_check::{UBUME_UPDATE_COMMAND, format_version_label};
use ubume_layout::{
    AlignItems, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_text::js;

use super::update_available_card::{
    self, UPDATE_CARD_ROWS, UpdateAvailableCardProps, clamp_visual_text, themed,
};
use crate::layout::{Layout, LayoutMode};
use crate::render::logo_variants::{
    LOGO_COMPACT, LOGO_LARGE, LOGO_LARGE_MIN_COLS, LOGO_LARGE_MIN_ROWS, get_logo_width,
};
use crate::render::responsive_header::{
    HEADER_CONSTRAINTS, HeaderLogo, ResponsiveHeaderInput, compute_responsive_header,
};
use crate::render::wordmark_art::{wordmark_art, wordmark_band};
use crate::theme::{Theme, ThemeToken};

/// The block wordmark the header draws when it has room.
pub const HEADER_WORDMARK_LINES: &[&str] = LOGO_LARGE;

const HEADER_PADDING_COLUMNS: f64 = 2.0;
const SHELL_GUTTER_COLUMNS: f64 = 1.0;
/// Columns from which the side-by-side header is `wide`, leaving the update card room.
const WIDE_HEADER_MIN_COLUMNS: usize = 130;
const STACKED_METADATA_GAP_ROWS: usize = 1;
/// The gap row between the update card and the metadata lines.
const UPDATE_CARD_GAP_ROWS: usize = 1;
/// The columns the metadata needs beside the logo, after a two-column gap.
const SIDE_METADATA_MIN_COLUMNS: f64 = 24.0;

ubume_core::string_enum! {
    /// How the header is arranged; see the module documentation for the thresholds.
    pub enum HeaderHeroMode {
        /// Metadata beside the logo, from 130 columns.
        Wide = "wide",
        /// Metadata beside the logo.
        Medium = "medium",
        /// The logo above the metadata.
        Narrow = "narrow",
        /// One text line without a logo.
        Compact = "compact",
    }
}

/// The rows and columns of one header arrangement; `total_rows` is what the shell budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderHeroLayout {
    /// The arrangement.
    pub mode: HeaderHeroMode,
    /// Blank rows above the header.
    pub top_margin_rows: usize,
    /// Blank rows below the header.
    pub bottom_margin_rows: usize,
    /// Columns between the logo and the metadata beside it.
    pub metadata_gap_columns: usize,
    /// Blank rows between the logo and the metadata below it.
    pub metadata_gap_rows: usize,
    /// Rows of the logo (one for the compact line).
    pub logo_rows: usize,
    /// Metadata lines counted (zero in compact mode).
    pub metadata_rows: usize,
    /// Rows of the compact-mode size hint; never used, kept so the measurement and the
    /// drawing agree.
    pub compact_hint_rows: usize,
    /// All rows the header takes.
    pub total_rows: usize,
}

/// The update notice shown in the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAvailableInfo {
    /// The version available.
    pub latest_version: String,
    /// The running version.
    pub current_version: String,
    /// The command that installs it; [`UBUME_UPDATE_COMMAND`] when `None`.
    pub update_command: Option<String>,
}

/// What the header is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct TopHeaderProps<'a> {
    /// What is known about the Codex sign-in.
    pub auth_state: CodexAuthState,
    /// The workspace as the settings name it; shortened to fit.
    pub workspace_label: &'a str,
    /// The terminal layout the header is sized for.
    pub layout: Layout,
    /// The runtime labels; the provider line is shown only when it has a provider label.
    pub runtime_summary: Option<&'a RuntimeSummary>,
    /// Which metadata lines are shown.
    pub header_config: HeaderConfig,
    /// The update notice, if an update is available.
    pub update_available: Option<&'a UpdateAvailableInfo>,
    /// Rows the header may take (any JavaScript number); unlimited when `None`.
    pub available_rows: Option<f64>,
    /// Columns of the region the header is drawn in; the terminal's width when `None`.
    pub available_columns: Option<f64>,
}

/// `Math.min` of two numbers: NaN wins.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

/// `Math.max` of two numbers: NaN wins.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// The header's usable width: the shell's width (or the region's, when narrower) less the
/// header's own horizontal padding, at least one column.
fn header_content_width(cols: usize, available_columns: Option<f64>) -> f64 {
    js_max(
        1.0,
        js_min(
            cols as f64 - SHELL_GUTTER_COLUMNS,
            available_columns.unwrap_or(f64::INFINITY),
        ) - HEADER_PADDING_COLUMNS,
    )
}

/// The number of metadata lines enabled. The provider line counts even when there is no
/// provider label, so the measurement can exceed the lines drawn by one.
fn metadata_row_count(config: &HeaderConfig) -> usize {
    [
        config.show_brand,
        config.show_auth_status,
        config.show_workspace,
        config.show_provider,
    ]
    .into_iter()
    .filter(|shown| *shown)
    .count()
}

/// One blank row above the header, only in the decorative layout on terminals taller than
/// 24 rows: `(top, bottom)`.
fn header_vertical_margins(layout: &Layout) -> (usize, usize) {
    if !layout.mode.is_decorative() || layout.rows <= 24 {
        (0, 0)
    } else {
        (1, 0)
    }
}

/// The logo art for `layout`: none when `UBUME_NO_ASCII_LOGO=1` or there is no room (layout
/// modes other than regular and expanded, or compact below 72 columns), the one-line logo
/// when `UBUME_COMPACT_LOGO=1` or the wordmark does not fit, otherwise the block wordmark.
/// `metadata_rows` is the number of metadata lines to fit beside or below it; callers with
/// no better count pass 4.
pub fn select_header_logo(
    layout: &Layout,
    available_rows: Option<f64>,
    metadata_rows: usize,
    available_columns: Option<f64>,
    env: &Env,
) -> &'static [&'static str] {
    if env.get("UBUME_NO_ASCII_LOGO") == Some("1") {
        return &[];
    }
    let show_normal_logo = matches!(layout.mode, LayoutMode::Regular | LayoutMode::Expanded)
        || (layout.mode == LayoutMode::Compact && layout.cols >= 72);
    if !show_normal_logo {
        return &[];
    }
    if env.get("UBUME_COMPACT_LOGO") == Some("1") {
        return LOGO_COMPACT;
    }
    let constraints = HEADER_CONSTRAINTS;
    let allocation = compute_responsive_header(&ResponsiveHeaderInput {
        inner_width: header_content_width(layout.cols, available_columns),
        terminal_rows: layout.rows as f64,
        available_rows: available_rows.unwrap_or_else(|| {
            (layout.rows as f64
                - (constraints.default_composer_rows
                    + constraints.overlay_content_reserve_rows
                    + constraints.viewport_gutter_rows
                    + constraints.live_safety_rows) as f64)
                .max(0.0)
        }),
        metadata_rows: metadata_rows as f64,
        style: ubume_core::config::settings::StartupLogoStyle::Normal,
        previous: None,
        hide_logo: false,
    });
    if allocation.logo == HeaderLogo::Identity {
        return LOGO_COMPACT;
    }
    match allocation.size {
        // The normal style only ever allocates the wordmark at its native height.
        Some(size) => wordmark_art(f64::from(size.rows)).unwrap_or(&[]),
        None => &[],
    }
}

/// The header's arrangement and row budget for a layout, header settings and whether an
/// update notice is shown. Pure; the source of [`measure_top_header_rows`].
pub fn get_header_hero_layout(
    layout: &Layout,
    header_config: &HeaderConfig,
    has_update: bool,
    available_rows: Option<f64>,
    available_columns: Option<f64>,
    env: &Env,
) -> HeaderHeroLayout {
    let row_budget = match available_rows {
        None => f64::INFINITY,
        Some(rows) if rows.is_finite() => rows.floor().max(0.0),
        Some(_) => 0.0,
    };
    let (margin_top, margin_bottom) = header_vertical_margins(layout);
    let top_margin_rows = js_min(margin_top as f64, (row_budget - 1.0).max(0.0)) as usize;
    let bottom_margin_rows = margin_bottom;
    let metadata_rows = metadata_row_count(header_config);

    let logo = select_header_logo(
        layout,
        available_rows,
        metadata_rows,
        available_columns,
        env,
    );
    let content_width = header_content_width(layout.cols, available_columns);
    let logo_width = get_logo_width(logo) as f64;
    let show_normal_logo = !logo.is_empty() && logo_width <= content_width;
    let place_metadata_beside_logo =
        show_normal_logo && content_width >= logo_width + 2.0 + SIDE_METADATA_MIN_COLUMNS;

    let mode = if !show_normal_logo {
        HeaderHeroMode::Compact
    } else if place_metadata_beside_logo {
        if layout.cols >= WIDE_HEADER_MIN_COLUMNS {
            HeaderHeroMode::Wide
        } else {
            HeaderHeroMode::Medium
        }
    } else {
        HeaderHeroMode::Narrow
    };

    let compact_layout = HeaderHeroLayout {
        mode: HeaderHeroMode::Compact,
        top_margin_rows,
        bottom_margin_rows,
        metadata_gap_columns: 0,
        metadata_gap_rows: 0,
        logo_rows: js_min(1.0, row_budget) as usize,
        metadata_rows: 0,
        compact_hint_rows: 0,
        total_rows: js_min(
            row_budget,
            (top_margin_rows + 1 + bottom_margin_rows) as f64,
        ) as usize,
    };
    if mode == HeaderHeroMode::Compact {
        return compact_layout;
    }

    let logo_row_count = logo.len();
    let metadata_gap_columns = if layout.cols >= WIDE_HEADER_MIN_COLUMNS {
        4
    } else {
        2
    };
    let metadata_gap_rows = if mode == HeaderHeroMode::Narrow && metadata_rows > 0 {
        STACKED_METADATA_GAP_ROWS
    } else {
        0
    };
    let is_side_by_side = matches!(mode, HeaderHeroMode::Wide | HeaderHeroMode::Medium);
    // Side by side, the right column holds the update card, a gap and the metadata. Stacked,
    // the update notice is one more line below the metadata.
    let content_rows = if is_side_by_side {
        let update_rows = if has_update {
            UPDATE_CARD_ROWS + UPDATE_CARD_GAP_ROWS
        } else {
            0
        };
        logo_row_count.max(update_rows + metadata_rows)
    } else {
        logo_row_count
            + metadata_gap_rows
            + metadata_rows
            + if has_update {
                STACKED_METADATA_GAP_ROWS + 1
            } else {
                0
            }
    };

    let total_rows = top_margin_rows + content_rows + bottom_margin_rows;
    if total_rows as f64 > row_budget {
        return compact_layout;
    }
    HeaderHeroLayout {
        mode,
        top_margin_rows,
        bottom_margin_rows,
        metadata_gap_columns,
        metadata_gap_rows,
        logo_rows: logo_row_count,
        metadata_rows,
        compact_hint_rows: 0,
        total_rows,
    }
}

/// The rows the header takes; the shell's layout budget uses it.
pub fn measure_top_header_rows(
    layout: &Layout,
    header_config: &HeaderConfig,
    has_update: bool,
    available_rows: Option<f64>,
    available_columns: Option<f64>,
    env: &Env,
) -> usize {
    get_header_hero_layout(
        layout,
        header_config,
        has_update,
        available_rows,
        available_columns,
        env,
    )
    .total_rows
}

/// The longest end of `text` whose terminal width fits in `max_width`.
fn take_visual_suffix(text: &str, max_width: f64) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let mut output = String::new();
    for unit in ubume_text::units(text).iter().rev() {
        let candidate = format!("{}{output}", unit.text);
        if ubume_text::width(&candidate) as f64 > max_width {
            break;
        }
        output = candidate;
    }
    output
}

/// Fits a workspace path into `max_width` columns (any JavaScript number). A path that fits
/// is returned trimmed; otherwise only the end of its last segment is kept behind an
/// ellipsis (`…/leaf` or `…\leaf`, in the path's own separator style).
pub fn shorten_header_workspace_label(workspace_label: &str, max_width: f64) -> String {
    let trimmed = js::trim(workspace_label);
    if trimmed.is_empty() || max_width <= 0.0 {
        return String::new();
    }
    if ubume_text::width(trimmed) as f64 <= max_width {
        return trimmed.to_string();
    }
    if max_width <= 1.0 {
        return "…".to_string();
    }

    let normalized = trimmed.trim_end_matches(['\\', '/']);
    let last_backslash = normalized.rfind('\\');
    let last_slash = normalized.rfind('/');
    let separator = match (last_backslash, last_slash) {
        (Some(backslash), Some(slash)) if backslash >= slash => "\\",
        (Some(_), None) => "\\",
        _ => "/",
    };
    let last = last_backslash.max(last_slash);
    let (leaf, prefix) = match last {
        Some(index) => (&normalized[index + 1..], format!("…{separator}")),
        None => (normalized, "…".to_string()),
    };
    let leaf_width = js_max(1.0, max_width - ubume_text::width(&prefix) as f64);
    format!("{prefix}{}", take_visual_suffix(leaf, leaf_width))
}

fn clamp_metadata_text(text: &str, max_width: f64) -> String {
    clamp_visual_text(text, js_max(1.0, max_width))
}

/// A text in a theme color, made bold or not.
fn line_text(content: String, theme: &Theme, token: ThemeToken, bold: bool) -> TextNode {
    themed(content, theme, token).bold(bold)
}

/// One metadata line before it is cut to the column width.
struct MetadataLine {
    key: &'static str,
    text: String,
    token: ThemeToken,
    bold: bool,
}

/// The header as a layout element, or `None` when it has no rows. Draw it in the shell's
/// content column (or in a region `available_columns` wide).
pub fn view(props: &TopHeaderProps<'_>, theme: &Theme, env: &Env) -> Option<Element> {
    let layout = &props.layout;
    let config = &props.header_config;
    // The labels are already capitalized, so no further case change is needed.
    let auth_label = get_auth_state_label(props.auth_state);

    let hero = get_header_hero_layout(
        layout,
        config,
        props.update_available.is_some(),
        props.available_rows,
        props.available_columns,
        env,
    );
    let selected_logo = select_header_logo(
        layout,
        props.available_rows,
        metadata_row_count(config),
        props.available_columns,
        env,
    );
    let selected_logo_width = get_logo_width(selected_logo) as f64;

    let content_width = header_content_width(layout.cols, props.available_columns);
    let is_side_by_side = matches!(hero.mode, HeaderHeroMode::Wide | HeaderHeroMode::Medium);
    let metadata_width = if is_side_by_side {
        js_max(
            1.0,
            content_width - selected_logo_width - hero.metadata_gap_columns as f64,
        )
    } else {
        content_width
    };
    let workspace_prefix_width = ubume_text::width("Workspace: ") as f64;
    let provider_label = props
        .runtime_summary
        .map(|summary| summary.provider_label.as_str())
        .filter(|label| !label.is_empty());
    let brand_label = format_ubume_brand_label(env);

    if hero.total_rows == 0 {
        return None;
    }

    let mut outer = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .padding_x(1)
        .width(Dimension::percent(100));
    if hero.top_margin_rows > 0 {
        outer = outer.child(BoxNode::new().height(hero.top_margin_rows));
    }

    if hero.mode != HeaderHeroMode::Compact {
        let workspace_value_width = js_max(1.0, metadata_width - workspace_prefix_width);
        let workspace_display =
            shorten_header_workspace_label(props.workspace_label, workspace_value_width);
        let mut lines = Vec::new();
        if config.show_brand {
            lines.push(MetadataLine {
                key: "brand",
                text: brand_label.clone(),
                token: ThemeToken::Text,
                bold: true,
            });
        }
        if config.show_auth_status {
            lines.push(MetadataLine {
                key: "auth",
                text: format!("Auth: {auth_label}"),
                token: ThemeToken::Text,
                bold: false,
            });
        }
        if config.show_workspace {
            lines.push(MetadataLine {
                key: "workspace",
                text: format!("Workspace: {workspace_display}"),
                token: ThemeToken::TextMuted,
                bold: false,
            });
        }
        if let Some(provider) = provider_label.filter(|_| config.show_provider) {
            lines.push(MetadataLine {
                key: "provider",
                text: format!("Provider: {provider}"),
                token: ThemeToken::Text,
                bold: false,
            });
        }
        // A blank row between the version and the workspace in the wide layout, so the two
        // have room to breathe beside the logo.
        let has_metadata_gap = hero.mode == HeaderHeroMode::Wide
            && lines.len() <= 3
            && lines.iter().any(|line| line.key == "brand")
            && lines.iter().any(|line| line.key == "workspace");
        let metadata_column = BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .flex_grow(1)
            .flex_shrink(1)
            .width(metadata_width)
            .children(lines.iter().map(|line| -> Element {
                let text = line_text(
                    clamp_metadata_text(&line.text, metadata_width),
                    theme,
                    line.token,
                    line.bold,
                )
                .wrap(TextWrap::Truncate);
                if has_metadata_gap && line.key == "workspace" {
                    BoxNode::new().margin_top(1).child(text).into()
                } else {
                    text.into()
                }
            }));

        // The canonical wordmark in each theme's logo palette. Never bold: bold block and
        // box-drawing glyphs leave gaps in common terminal fonts. Each row stays on one line.
        let logo_rows = selected_logo.len();
        let logo_column = BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .flex_shrink(0)
            .children(selected_logo.iter().enumerate().map(|(index, line)| {
                let mut token = ThemeToken::LogoPrimary;
                if logo_rows >= 3 {
                    match wordmark_band(index as f64, logo_rows as f64) {
                        1 => token = ThemeToken::LogoSecondary,
                        2 => token = ThemeToken::LogoShadow,
                        _ => {}
                    }
                }
                themed(*line, theme, token).wrap(TextWrap::Truncate)
            }));

        if is_side_by_side {
            let mut right = BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .flex_grow(1)
                .padding_top(0);
            if let Some(update) = props.update_available {
                right = right
                    .child(update_available_card::view(
                        &UpdateAvailableCardProps {
                            latest_version: &update.latest_version,
                            current_version: &update.current_version,
                            update_command: update.update_command.as_deref(),
                            width: Some(metadata_width),
                        },
                        theme,
                    ))
                    .child(BoxNode::new().height(UPDATE_CARD_GAP_ROWS));
            }
            outer = outer.child(
                BoxNode::new()
                    .flex_direction(FlexDirection::Row)
                    .width(Dimension::percent(100))
                    .align_items(AlignItems::FlexStart)
                    .child(logo_column)
                    .child(
                        BoxNode::new()
                            .width(hero.metadata_gap_columns)
                            .flex_shrink(0),
                    )
                    .child(right.child(metadata_column)),
            );
        } else {
            let mut stacked = BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .width(Dimension::percent(100))
                .child(logo_column);
            if hero.metadata_gap_rows > 0 {
                stacked = stacked.child(BoxNode::new().height(hero.metadata_gap_rows));
            }
            stacked = stacked.child(metadata_column);
            if let Some(update) = props.update_available {
                stacked = stacked.child(
                    themed(
                        format!(
                            "Update available: Ubume {} — Run: {}",
                            format_version_label(&update.latest_version),
                            update
                                .update_command
                                .as_deref()
                                .unwrap_or(UBUME_UPDATE_COMMAND)
                        ),
                        theme,
                        ThemeToken::Warning,
                    )
                    .wrap(TextWrap::Truncate),
                );
            }
            outer = outer.child(stacked);
        }
    } else {
        // Compact: one line, led by a ✦ accent so it reads as a deliberate compact header
        // rather than a broken fallback.
        let compact_workspace_value_width = js_max(1.0, content_width - workspace_prefix_width);
        let compact_workspace_display =
            shorten_header_workspace_label(props.workspace_label, compact_workspace_value_width);
        let separator = || themed("  ·  ", theme, ThemeToken::TextDim);
        let mut line = TextNode::empty()
            .wrap(TextWrap::Truncate)
            .span(themed("✦ ", theme, ThemeToken::Accent).bold(true));
        if config.show_brand {
            line = line.span(themed(brand_label, theme, ThemeToken::Text).bold(true));
        }
        if config.show_auth_status {
            line = line
                .span(separator())
                .span(themed(auth_label, theme, ThemeToken::Text));
        }
        if let Some(provider) = provider_label.filter(|_| config.show_provider) {
            line = line.span(separator()).span(themed(
                format!("Provider: {provider}"),
                theme,
                ThemeToken::Text,
            ));
        }
        if config.show_workspace {
            line = line.span(separator()).span(themed(
                format!("Workspace: {compact_workspace_display}"),
                theme,
                ThemeToken::TextMuted,
            ));
        }
        outer = outer.child(
            BoxNode::new()
                .flex_direction(FlexDirection::Row)
                .width(Dimension::percent(100))
                .height(1)
                .overflow(Overflow::Hidden)
                .child(line),
        );
        if hero.compact_hint_rows > 0 {
            let hint = format!(
                "Resize to ≥{}×{} for the full Ubume header",
                js::number_to_string(LOGO_LARGE_MIN_COLS),
                js::number_to_string(LOGO_LARGE_MIN_ROWS)
            );
            outer = outer.child(
                themed(
                    clamp_metadata_text(&hint, content_width),
                    theme,
                    ThemeToken::TextDim,
                )
                .wrap(TextWrap::Truncate),
            );
        }
    }

    if hero.bottom_margin_rows > 0 {
        outer = outer.child(BoxNode::new().height(hero.bottom_margin_rows));
    }
    Some(outer.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_long_workspace_paths_to_the_leaf_segment() {
        assert_eq!(
            shorten_header_workspace_label(
                "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal",
                24.0
            ),
            "…\\13-Custom-CLI-Normal"
        );
        assert_eq!(shorten_header_workspace_label("/a/b/", 2.0), "…/b");
        assert_eq!(shorten_header_workspace_label("  ", 10.0), "");
        assert_eq!(shorten_header_workspace_label("abc", f64::NAN), "…abc");
    }

    #[test]
    fn javascript_min_and_max_keep_nan() {
        assert!(js_min(1.0, f64::NAN).is_nan());
        assert!(js_max(f64::NAN, 1.0).is_nan());
        assert_eq!(js_min(1.0, f64::INFINITY), 1.0);
        assert!(header_content_width(100, Some(f64::NAN)).is_nan());
        assert_eq!(header_content_width(100, None), 97.0);
        assert_eq!(header_content_width(100, Some(-5.0)), 1.0);
    }
}
