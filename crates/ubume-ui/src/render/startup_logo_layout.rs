//! Responsive sizing for the compact (Minimal / Simple) startup mark. Pure and deterministic:
//! every renderer (solid cells, kitty placeholders, inline image tiles, rasterization) reads
//! the region chosen here, so they never disagree. A port of
//! `src/ui/render/startupLogoLayout.ts`.
//!
//! The mark keeps its base 12×3 footprint at every terminal size: three rows match the
//! metadata column beside it, and larger marks dominated the header. Solid and graphical
//! output share that footprint, so the layout never shifts when an image replaces the solid
//! fallback.

use serde::{Deserialize, Serialize};
use ubume_core::shared::startup_logo_dimensions::{
    LogoCellSize, STARTUP_LOGO_BASE_SIZE, STARTUP_LOGO_COLUMNS_PER_ROW,
};
use ubume_core::terminal::startup_graphics::KITTY_MAX_PLACEHOLDER_CELLS;

/// A mark's cell region and the blank cells between it and its metadata column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StartupLogoSize {
    /// Terminal columns of the mark.
    pub columns: u32,
    /// Terminal rows of the mark.
    pub rows: u32,
    /// Blank cells between the mark and its metadata column.
    pub gap: u32,
}

impl StartupLogoSize {
    /// The cell region alone.
    pub fn cells(self) -> LogoCellSize {
        LogoCellSize {
            columns: self.columns,
            rows: self.rows,
        }
    }
}

/// What the layout is chosen from. Values are JavaScript numbers in the reference; non-finite
/// values hide the mark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StartupLogoLayoutInput {
    /// Columns available to the header row (shell width minus its padding).
    pub inner_width: f64,
    /// Physical terminal rows: the proportional budget ignores transient composer growth.
    pub terminal_rows: f64,
    /// Rows the live region can actually show; the header must fit inside them.
    pub available_rows: f64,
    /// Metadata rows beside the mark (two when the middle line is Hidden).
    pub metadata_rows: f64,
    /// The previously selected size, for hysteresis across resize steps.
    pub previous: Option<StartupLogoSize>,
}

/// Below this inner width the mark is hidden and only metadata is shown.
pub const COMPACT_STARTUP_MIN_WIDTH: f64 = 40.0;
/// The metadata column never shrinks below this to make room for the mark.
pub const MIN_METADATA_COLUMNS: u32 = 24;
/// The smallest mark, in rows.
pub const MIN_LOGO_ROWS: u32 = STARTUP_LOGO_BASE_SIZE.rows;
/// Grown marks dwarfed their three metadata rows; the base size is also the largest.
pub const MAX_LOGO_ROWS: u32 = {
    let table = KITTY_MAX_PLACEHOLDER_CELLS / STARTUP_LOGO_COLUMNS_PER_ROW;
    if MIN_LOGO_ROWS < table {
        MIN_LOGO_ROWS
    } else {
        table
    }
};
/// Share of the terminal height the mark may occupy.
const HEIGHT_SHARE: f64 = 1.0 / 7.0;
/// Share of the header width the mark may occupy.
const WIDTH_SHARE: f64 = 0.18;
/// Hysteresis band, in logo rows: a size is kept until the proportional budget moves this far
/// beyond its own whole-row interval, so dragging a window edge across a boundary does not
/// make the mark flicker between two sizes.
const HYSTERESIS_ROWS: f64 = 0.25;
/// Gap grows with the mark so large marks do not crowd their metadata.
const GAP_COLUMNS_PER_LOGO_COLUMN: f64 = 1.0 / 8.0;
const MIN_GAP: u32 = 2;

const fn logo_size_columns(rows: u32) -> u32 {
    rows * STARTUP_LOGO_COLUMNS_PER_ROW
}

/// The mark of `rows` rows, if that size exists.
fn size_for(rows: u32) -> Option<StartupLogoSize> {
    if !(MIN_LOGO_ROWS..=MAX_LOGO_ROWS).contains(&rows) {
        return None;
    }
    let columns = logo_size_columns(rows);
    let gap = ubume_text::js::round(columns as f64 * GAP_COLUMNS_PER_LOGO_COLUMN) as u32;
    Some(StartupLogoSize {
        columns,
        rows,
        gap: gap.max(MIN_GAP),
    })
}

/// The size used when nothing else applies (preview panel, committed scrollback).
pub const BASE_STARTUP_LOGO_SIZE: StartupLogoSize = StartupLogoSize {
    columns: STARTUP_LOGO_BASE_SIZE.columns,
    rows: STARTUP_LOGO_BASE_SIZE.rows,
    gap: MIN_GAP,
};

/// Header rows occupied by the mark and its metadata together.
pub fn startup_header_rows(size: Option<LogoCellSize>, metadata_rows: usize) -> usize {
    size.map_or(0, |size| size.rows as usize).max(metadata_rows)
}

/// First metadata row: centered beside taller marks, top-aligned at the base size.
pub fn startup_metadata_top(size: Option<LogoCellSize>, metadata_rows: usize) -> usize {
    let rows = size.map_or(metadata_rows, |size| size.rows as usize);
    rows.saturating_sub(metadata_rows) / 2
}

/// Column where metadata starts.
pub fn startup_metadata_offset(size: Option<StartupLogoSize>) -> usize {
    size.map_or(0, |size| (size.columns + size.gap) as usize)
}

fn fits(size: StartupLogoSize, input: &StartupLogoLayoutInput) -> bool {
    let header_rows = (size.rows as f64).max(input.metadata_rows);
    (size.columns + size.gap + MIN_METADATA_COLUMNS) as f64 <= input.inner_width
        && header_rows <= input.available_rows
}

/// Proportional budget in (fractional) logo rows. The smaller of the height and width shares
/// wins, so neither very wide nor very tall windows overgrow it.
pub fn startup_logo_budget(inner_width: f64, terminal_rows: f64) -> f64 {
    let by_height = terminal_rows * HEIGHT_SHARE;
    let by_width = (inner_width * WIDTH_SHARE) / STARTUP_LOGO_COLUMNS_PER_ROW as f64;
    js_min(by_height, by_width)
}

/// `Math.min` of two numbers: NaN wins.
fn js_min(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else {
        left.min(right)
    }
}

/// The mark size for a terminal, or `None` when no mark fits; callers then render metadata
/// only.
pub fn select_startup_logo_size(input: &StartupLogoLayoutInput) -> Option<StartupLogoSize> {
    let finite = [
        input.inner_width,
        input.terminal_rows,
        input.available_rows,
        input.metadata_rows,
    ]
    .iter()
    .all(|value| value.is_finite());
    if !finite
        || input.inner_width < COMPACT_STARTUP_MIN_WIDTH
        || input.terminal_rows <= 0.0
        || input.available_rows <= 0.0
    {
        return None;
    }
    let budget = startup_logo_budget(input.inner_width, input.terminal_rows);
    let floored = budget.floor().min(MAX_LOGO_ROWS as f64);
    let mut target = (MIN_LOGO_ROWS as f64).max(floored) as u32;
    let kept = input.previous.and_then(|previous| size_for(previous.rows));
    if let (Some(kept), Some(previous)) = (kept, input.previous)
        && previous.columns == kept.columns
        && budget >= kept.rows as f64 - HYSTERESIS_ROWS
        && budget < kept.rows as f64 + 1.0 + HYSTERESIS_ROWS
    {
        target = kept.rows;
    }
    // Hard constraints shrink the mark; they never grow it past the budget.
    (MIN_LOGO_ROWS..=target)
        .rev()
        .filter_map(size_for)
        .find(|size| fits(*size, input))
}
