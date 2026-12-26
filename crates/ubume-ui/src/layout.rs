//! Terminal geometry for the whole UI: layout modes, shell and content widths, and the
//! header / transcript / composer row budget. A port of the pure part of the reference's
//! `src/ui/layout.ts`; resize handling lives in the app loop.
//!
//! Modes: `compact` at 24 rows or fewer, or 100 columns or fewer; `expanded` from 140 columns
//! and 30 rows; `regular` otherwise. Below [`MIN_TERMINAL_COLS`] by [`MIN_TERMINAL_ROWS`] the
//! shell shows a placeholder instead of the UI.
//!
//! A terminal dimension is `Option<u16>`: `None` and `Some(0)` are the sizes terminals report
//! while restoring or minimised, and fall back to the last usable or default size.

use ubume_text::js;

pub const MIN_TERMINAL_COLS: usize = 8;
pub const MIN_TERMINAL_ROWS: usize = 3;
pub const MIN_VIEWPORT_COLS: usize = 1;
pub const MIN_VIEWPORT_ROWS: usize = 1;
/// Two columns for a card's border and two for the prompt prefix.
pub const TRANSCRIPT_CONTENT_INDENT: usize = 4;

const STARTUP_TINY_MIN_COLS: usize = 40;
const STARTUP_TINY_MIN_ROWS: usize = 14;
/// The width from which the large logo is used.
const STARTUP_FULL_MIN_COLS: usize = 100;
const STARTUP_FULL_MIN_BODY_ROWS: usize = 4;
const STARTUP_FULL_SAFE_PADDING_ROWS: usize = 1;
const DEFAULT_COLUMNS: usize = 120;
const DEFAULT_ROWS: usize = 24;
/// Wide terminals keep a gutter beside the content: a share of the width past a threshold.
const CONTENT_GUTTER_STARTS_AFTER: usize = 99;
const CONTENT_GUTTER_SHARE: f64 = 0.08;
const CONTENT_GUTTER_MAXIMUM: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayoutMode {
    Compact,
    Regular,
    Expanded,
}

impl LayoutMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LayoutMode::Compact => "compact",
            LayoutMode::Regular => "regular",
            LayoutMode::Expanded => "expanded",
        }
    }

    /// Only the widest layout draws decorative extras.
    pub fn is_decorative(self) -> bool {
        self == LayoutMode::Expanded
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupHeaderMode {
    Large,
    Compact,
    Tiny,
}

impl StartupHeaderMode {
    pub fn as_str(self) -> &'static str {
        match self {
            StartupHeaderMode::Large => "large",
            StartupHeaderMode::Compact => "compact",
            StartupHeaderMode::Tiny => "tiny",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub cols: usize,
    pub rows: usize,
    pub mode: LayoutMode,
}

/// The room an overlay panel has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelLayout {
    pub mode: LayoutMode,
    pub available_rows: usize,
    pub available_cols: usize,
}

/// The measured box of the panel on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivePanelLayout {
    pub width: usize,
    pub height: usize,
    pub available_rows: usize,
    pub available_cols: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BottomChromeBudget {
    pub runtime_metadata_rows: usize,
    pub composer_rows: usize,
    pub transient_status_rows: usize,
    pub bottom_padding_rows: usize,
    pub total_rows: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppLayoutBudget {
    pub mode: LayoutMode,
    pub rows: usize,
    pub cols: usize,
    pub header_rows: usize,
    pub header_gap_rows: usize,
    pub panel_stage_padding_y: usize,
    /// Rows inside a panel's border, title and column header.
    pub active_panel_rows: usize,
    pub active_panel_cols: usize,
    pub bottom_chrome_budget: BottomChromeBudget,
    pub composer_rows: usize,
    pub show_normal_logo: bool,
    pub show_compact_header: bool,
    pub place_metadata_beside_logo: bool,
    pub place_metadata_below_logo: bool,
    pub transcript_rows: usize,
    pub panel_rows: usize,
    pub show_panel_column_headers: bool,
}

/// The terminal as the UI lays itself out for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalViewport {
    pub cols: usize,
    pub rows: usize,
    pub mode: LayoutMode,
    /// The size the terminal reported, usable or not.
    pub raw_cols: Option<u16>,
    pub raw_rows: Option<u16>,
    pub content_width: usize,
    pub is_cramped: bool,
    /// The reported size was unusable and the previous layout is being kept.
    pub unstable: bool,
    /// Counts recoveries from an unusable size.
    pub layout_epoch: u64,
    pub is_resizing: bool,
}

impl TerminalViewport {
    pub fn layout(&self) -> Layout {
        Layout {
            cols: self.cols,
            rows: self.rows,
            mode: self.mode,
        }
    }
}

fn normalize_dimension(value: Option<u16>, fallback: usize) -> usize {
    match value {
        Some(value) if value >= 1 => usize::from(value),
        // If even the fallback is unusable, use an absolute floor.
        _ if fallback >= 1 => fallback,
        _ => 10,
    }
}

/// An optional measurement clamped into `0..=limit`.
fn clamp_allocation(value: Option<usize>, fallback: usize, limit: usize) -> usize {
    value.unwrap_or(fallback).min(limit)
}

fn is_renderable_viewport(cols: Option<u16>, rows: Option<u16>) -> bool {
    cols.is_some_and(|cols| usize::from(cols) >= MIN_VIEWPORT_COLS)
        && rows.is_some_and(|rows| usize::from(rows) >= MIN_VIEWPORT_ROWS)
}

/// Below the smallest size the full UI supports.
fn is_cramped(cols: usize, rows: usize) -> bool {
    cols < MIN_TERMINAL_COLS || rows < MIN_TERMINAL_ROWS
}

/// The width the UI draws in: one column short of the terminal, so box borders never land on
/// the right edge (which makes some Windows hosts show a horizontal scrollbar).
pub fn shell_width(cols: Option<u16>) -> usize {
    normalize_dimension(cols, DEFAULT_COLUMNS)
        .saturating_sub(1)
        .max(1)
}

/// The width of the main content area. Wide terminals keep a small gutter but the content
/// keeps growing with the terminal.
pub fn content_width(cols: Option<u16>) -> usize {
    let shell = shell_width(cols);
    let past = shell.saturating_sub(CONTENT_GUTTER_STARTS_AFTER) as f64;
    let gutter = (js::round(past * CONTENT_GUTTER_SHARE) as usize).min(CONTENT_GUTTER_MAXIMUM);
    shell - gutter
}

/// The shell width less `reserved` columns, never below one.
pub fn usable_shell_width(cols: Option<u16>, reserved: usize) -> usize {
    let shell = shell_width(cols);
    (shell - reserved.min(shell)).max(1)
}

/// The height the UI draws in: one row short of the terminal, so a frame never lands on the
/// bottom edge (which makes some hosts drift the viewport).
pub fn shell_height(rows: Option<u16>) -> usize {
    normalize_dimension(rows, DEFAULT_ROWS)
        .saturating_sub(1)
        .max(1)
}

/// Which startup header fits: the large logo needs width and room for a few body rows.
pub fn resolve_startup_header_mode(
    cols: Option<u16>,
    rows: Option<u16>,
    intro_rows: usize,
    composer_rows: usize,
) -> StartupHeaderMode {
    let cols = normalize_dimension(cols, DEFAULT_COLUMNS);
    let rows = normalize_dimension(rows, DEFAULT_ROWS);
    if cols < STARTUP_TINY_MIN_COLS || rows < STARTUP_TINY_MIN_ROWS {
        return StartupHeaderMode::Tiny;
    }
    let full_startup_rows =
        intro_rows + composer_rows + STARTUP_FULL_MIN_BODY_ROWS + STARTUP_FULL_SAFE_PADDING_ROWS;
    if cols >= STARTUP_FULL_MIN_COLS && rows.saturating_sub(1).max(1) >= full_startup_rows {
        return StartupHeaderMode::Large;
    }
    StartupHeaderMode::Compact
}

pub fn compute_mode(cols: usize, rows: usize) -> LayoutMode {
    if rows <= 24 || cols <= 100 {
        LayoutMode::Compact
    } else if cols >= 140 && rows >= 30 {
        LayoutMode::Expanded
    } else {
        LayoutMode::Regular
    }
}

/// Inputs to [`compute_app_layout_budget`]. Unset measurements use per-mode defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppLayoutBudgetParams {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    /// Measured rows of the bottom chrome, including its footer and bottom padding.
    pub composer_rows: Option<usize>,
    pub panel_hint_rows: usize,
    pub header_rows: Option<usize>,
    pub header_gap_rows: Option<usize>,
    /// `UBUME_NO_ASCII_LOGO=1`: never show the block-letter logo.
    pub no_ascii_logo: bool,
}

/// Divides the shell's rows between header, panel or transcript, and bottom chrome.
pub fn compute_app_layout_budget(params: AppLayoutBudgetParams) -> AppLayoutBudget {
    let cols = normalize_dimension(params.cols, DEFAULT_COLUMNS);
    let rows = normalize_dimension(params.rows, DEFAULT_ROWS);
    let mode = compute_mode(cols, rows);
    let shell_height = rows.saturating_sub(1).max(1);
    let compact = mode == LayoutMode::Compact;

    let show_normal_logo = !params.no_ascii_logo && (!compact || cols >= 72);
    let place_metadata_beside_logo = show_normal_logo && cols >= 95;

    let measured_bottom_rows = clamp_allocation(
        params.composer_rows,
        if compact { 4 } else { 6 },
        shell_height,
    );
    let runtime_metadata_rows = usize::from(measured_bottom_rows > 0);
    let transient_status_rows = 0;
    let bottom_padding_rows = usize::from(!(compact || measured_bottom_rows <= 1));
    let composer_rows =
        measured_bottom_rows.saturating_sub(runtime_metadata_rows + bottom_padding_rows);
    let after_composer = shell_height - measured_bottom_rows;
    let header_rows = clamp_allocation(
        params.header_rows,
        if show_normal_logo { 6 } else { 1 },
        after_composer.saturating_sub(1),
    );
    let hint_rows = params
        .panel_hint_rows
        .min((after_composer - header_rows).saturating_sub(1));
    let remaining = after_composer - header_rows - hint_rows;
    let header_gap_rows = clamp_allocation(
        params.header_gap_rows,
        usize::from(!compact),
        remaining.saturating_sub(1),
    );
    let panel_stage_padding_y = usize::from(!(compact || remaining - header_gap_rows < 4));
    let bottom_chrome_budget = BottomChromeBudget {
        runtime_metadata_rows,
        composer_rows,
        transient_status_rows,
        bottom_padding_rows,
        total_rows: runtime_metadata_rows
            + composer_rows
            + transient_status_rows
            + bottom_padding_rows,
    };
    let reserved = header_rows
        + header_gap_rows
        + panel_stage_padding_y * 2
        + bottom_chrome_budget.total_rows
        + hint_rows;
    let panel_rows = shell_height.saturating_sub(reserved);

    // Inside a panel: two border rows, a title row and, when not compact, a column header.
    let panel_chrome_rows = 2 + 1 + usize::from(!compact);
    let inner_rows = panel_rows.saturating_sub(panel_chrome_rows).max(1);
    // Two border columns and a column of padding on each side.
    let inner_cols = content_width(u16::try_from(cols).ok())
        .saturating_sub(4)
        .max(1);

    AppLayoutBudget {
        mode,
        rows,
        cols,
        header_rows,
        header_gap_rows,
        panel_stage_padding_y,
        active_panel_rows: inner_rows,
        active_panel_cols: inner_cols,
        bottom_chrome_budget,
        composer_rows,
        show_normal_logo,
        show_compact_header: !show_normal_logo,
        place_metadata_beside_logo,
        place_metadata_below_logo: show_normal_logo && !place_metadata_beside_logo,
        transcript_rows: panel_rows,
        panel_rows: inner_rows,
        show_panel_column_headers: mode == LayoutMode::Expanded,
    }
}

const DEFAULT_LAYOUT: Layout = Layout {
    cols: DEFAULT_COLUMNS,
    rows: DEFAULT_ROWS,
    mode: LayoutMode::Compact,
};

/// A viewport for a size taken at face value, with unusable dimensions replaced from
/// `fallback` (a 120 by 24 terminal when there is none).
pub fn create_layout_snapshot(
    cols: Option<u16>,
    rows: Option<u16>,
    fallback: Option<Layout>,
) -> TerminalViewport {
    let fallback = fallback.unwrap_or(DEFAULT_LAYOUT);
    let cols = normalize_dimension(cols, fallback.cols);
    let rows = normalize_dimension(rows, fallback.rows);
    TerminalViewport {
        cols,
        rows,
        mode: compute_mode(cols, rows),
        raw_cols: None,
        raw_rows: None,
        content_width: content_width(u16::try_from(cols).ok()),
        is_cramped: is_cramped(cols, rows),
        unstable: false,
        layout_epoch: 0,
        is_resizing: false,
    }
}

/// The viewport for a reported size. An unusable size keeps the previous layout and marks the
/// viewport unstable.
pub fn create_terminal_viewport(
    cols: Option<u16>,
    rows: Option<u16>,
    fallback: Option<&TerminalViewport>,
    is_resizing: bool,
) -> TerminalViewport {
    let fallback_layout = fallback.map(TerminalViewport::layout);
    let unstable = !is_renderable_viewport(cols, rows);
    let layout = match fallback_layout {
        Some(layout) if unstable => layout,
        _ => create_layout_snapshot(cols, rows, fallback_layout).layout(),
    };
    TerminalViewport {
        cols: layout.cols,
        rows: layout.rows,
        mode: layout.mode,
        raw_cols: cols,
        raw_rows: rows,
        content_width: content_width(u16::try_from(layout.cols).ok()),
        is_cramped: is_cramped(layout.cols, layout.rows),
        unstable,
        layout_epoch: fallback.map_or(0, |fallback| fallback.layout_epoch),
        is_resizing,
    }
}

/// The next viewport after a resize notification. Recovering from an unusable size starts a
/// new layout epoch.
pub fn advance_terminal_viewport(
    current: &TerminalViewport,
    cols: Option<u16>,
    rows: Option<u16>,
    is_resizing: bool,
) -> TerminalViewport {
    let mut next = create_terminal_viewport(cols, rows, Some(current), is_resizing);
    next.layout_epoch = current.layout_epoch + u64::from(!next.unstable && current.unstable);
    next
}

/// The rows a panel may use: the explicit budget when given, else the layout's panel rows.
pub fn available_rows_for_panel(
    layout: Layout,
    passed: Option<usize>,
    no_ascii_logo: bool,
) -> usize {
    passed.unwrap_or_else(|| {
        compute_app_layout_budget(AppLayoutBudgetParams {
            cols: u16::try_from(layout.cols).ok(),
            rows: u16::try_from(layout.rows).ok(),
            no_ascii_logo,
            ..AppLayoutBudgetParams::default()
        })
        .panel_rows
    })
}

/// Inputs to [`resolve_picker_panel_geometry`]; every layout source is optional.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PickerPanelGeometryInput {
    /// Terminal layout; a 120 by 24 regular terminal is assumed without one.
    pub layout: Option<Layout>,
    /// The layout's content width, when the caller has a full viewport.
    pub content_width: Option<usize>,
    /// An explicit panel layout, which wins over everything else.
    pub panel_layout: Option<PanelLayout>,
    /// The panel layout the shell provides.
    pub context_panel_layout: Option<PanelLayout>,
    /// The measured panel box.
    pub active_panel_layout: Option<ActivePanelLayout>,
    /// An explicit row budget.
    pub available_rows: Option<usize>,
    /// Smallest outer panel width when it is derived from the terminal width.
    pub min_panel_width: usize,
    /// Smallest usable column count when it is derived from the terminal width.
    pub min_available_cols: usize,
    pub no_ascii_logo: bool,
}

/// The resolved size of a picker panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerPanelGeometry {
    pub shell_width: usize,
    pub panel_layout: PanelLayout,
    /// Outer width of the bordered panel.
    pub panel_width: usize,
    /// Usable text width inside the panel's border and padding.
    pub inner_width: usize,
}

/// Works out how much room a picker panel has. The panel layout comes from the explicit
/// one, else the shell's, else the measured panel box, else the terminal size; the last two
/// keep a picker usable when it is drawn on its own.
pub fn resolve_picker_panel_geometry(input: PickerPanelGeometryInput) -> PickerPanelGeometry {
    let layout = input.layout.unwrap_or(Layout {
        cols: 120,
        rows: DEFAULT_ROWS,
        mode: LayoutMode::Regular,
    });
    let active = input.active_panel_layout;
    let shell = shell_width(u16::try_from(layout.cols).ok());

    let mut panel_layout = input
        .panel_layout
        .or(input.context_panel_layout)
        .unwrap_or_else(|| PanelLayout {
            mode: layout.mode,
            available_rows: active.map_or_else(
                || available_rows_for_panel(layout, input.available_rows, input.no_ascii_logo),
                |active| active.available_rows,
            ),
            available_cols: active.map_or_else(
                || input.min_available_cols.max(shell.saturating_sub(4)),
                |active| active.available_cols,
            ),
        });

    let desired_panel_width = active.map_or_else(
        || {
            input.min_panel_width.max(
                input
                    .content_width
                    .unwrap_or(shell)
                    .min(shell.saturating_sub(2)),
            )
        },
        |active| active.width,
    );
    // Four columns: the round border and a column of padding on each side. Kept even when a
    // very short terminal makes a picker drop its border.
    let panel_width = desired_panel_width.min(shell).max(1);
    let inner_limit = panel_width.saturating_sub(4).max(1);
    let inner_width = panel_layout.available_cols.min(inner_limit).max(1);
    panel_layout.available_cols = inner_width;

    PickerPanelGeometry {
        shell_width: shell,
        panel_layout,
        panel_width,
        inner_width,
    }
}
