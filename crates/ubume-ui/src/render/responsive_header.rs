//! One pure allocation of the startup header, shared by startup measurement, row building and
//! graphics: which logo is shown, at what size, beside or above the metadata, and with how
//! much spacing. A port of `src/ui/render/responsiveHeader.ts`.

use serde::{Deserialize, Serialize};
use ubume_core::config::settings::StartupLogoStyle;
use ubume_text::js::round;

use super::logo_variants::{LOGO_COMPACT, get_logo_width};
use super::startup_logo_layout::{
    StartupLogoLayoutInput, StartupLogoSize, select_startup_logo_size,
};
use super::wordmark_art::{MAX_WORDMARK_ROWS, WORDMARK_COLUMNS, WORDMARK_ROWS};

/// The fixed numbers the header allocation is tuned against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderConstraints {
    /// Terminal columns at which the wordmark has its native size.
    pub reference_columns: usize,
    /// Terminal rows at which the wordmark has its native size.
    pub reference_rows: usize,
    /// Columns kept for the metadata beside the wordmark.
    pub metadata_columns: usize,
    /// Rows kept below the header for the conversation.
    pub content_reserve_rows: usize,
    /// The smallest wordmark height.
    pub minimum_wordmark_rows: usize,
    /// Rows the classic header keeps free for the conversation.
    pub classic_content_reserve_rows: usize,
    /// Rows kept free while an overlay is shown.
    pub overlay_content_reserve_rows: usize,
    /// Composer height assumed before it is measured.
    pub default_composer_rows: usize,
    /// The gutter row below the viewport.
    pub viewport_gutter_rows: usize,
    /// A safety row for the live region.
    pub live_safety_rows: usize,
}

/// The header allocation's constants.
pub const HEADER_CONSTRAINTS: HeaderConstraints = HeaderConstraints {
    reference_columns: 97,
    reference_rows: 22,
    metadata_columns: 24,
    content_reserve_rows: 1,
    minimum_wordmark_rows: WORDMARK_ROWS,
    classic_content_reserve_rows: 4,
    overlay_content_reserve_rows: 6,
    default_composer_rows: 4,
    viewport_gutter_rows: 1,
    live_safety_rows: 1,
};

/// What the header is allocated from. Values are JavaScript numbers in the reference;
/// non-finite values give a metadata-only header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResponsiveHeaderInput {
    /// Columns available to the header row.
    pub inner_width: f64,
    /// Physical terminal rows.
    pub terminal_rows: f64,
    /// Rows the live region can show.
    pub available_rows: f64,
    /// Metadata rows wanted.
    pub metadata_rows: f64,
    /// The branding style.
    pub style: StartupLogoStyle,
    /// The previous allocation's size, for hysteresis.
    pub previous: Option<StartupLogoSize>,
    /// Hide every logo and keep only the metadata.
    pub hide_logo: bool,
}

ubume_core::string_enum! {
    /// Which logo a header shows.
    pub enum HeaderLogo {
        /// The block wordmark (Normal style).
        Wordmark = "wordmark",
        /// The compact developer mark (Minimal and Simple styles).
        Developer = "developer",
        /// The one-line `✦ UBUME` identity (Normal style without room for the wordmark).
        Identity = "identity",
        /// No logo.
        None = "none",
    }
}

ubume_core::string_enum! {
    /// Where the metadata sits relative to the logo.
    pub enum HeaderArrangement {
        /// Metadata beside the logo.
        Beside = "beside",
        /// Metadata below the logo.
        Stacked = "stacked",
    }
}

/// A header allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponsiveHeader {
    /// The logo shown.
    pub logo: HeaderLogo,
    /// Its cell region, or `None` without a logo.
    pub size: Option<StartupLogoSize>,
    /// Metadata beside or below the logo.
    pub arrangement: HeaderArrangement,
    /// Metadata rows that fit.
    pub metadata_rows: usize,
    /// Columns left for the metadata.
    pub metadata_width: usize,
    /// Blank rows above.
    pub top_rows: usize,
    /// Blank rows below.
    pub bottom_rows: usize,
    /// All header rows.
    pub total_rows: usize,
}

/// `Math.min` over numbers: NaN wins.
fn js_min(values: &[f64]) -> f64 {
    values.iter().fold(f64::INFINITY, |least, value| {
        if least.is_nan() || value.is_nan() {
            f64::NAN
        } else {
            least.min(*value)
        }
    })
}

/// Allocates the startup header for a viewport and style.
pub fn compute_responsive_header(input: &ResponsiveHeaderInput) -> ResponsiveHeader {
    let valid = [
        input.inner_width,
        input.terminal_rows,
        input.available_rows,
        input.metadata_rows,
    ]
    .iter()
    .all(|value| value.is_finite())
        && input.terminal_rows > 0.0;
    let width = if valid {
        input.inner_width.floor().max(0.0)
    } else {
        0.0
    };
    let available = if valid {
        input.available_rows.floor().max(0.0)
    } else {
        0.0
    };
    let metadata_rows = if valid && width > 0.0 {
        available.min(input.metadata_rows.floor().max(0.0))
    } else {
        0.0
    };
    let normal = input.style == StartupLogoStyle::Normal;
    let mut size: Option<StartupLogoSize> = None;
    let mut arrangement = HeaderArrangement::Beside;
    if !input.hide_logo && width > 0.0 && available > 0.0 {
        if !normal {
            size = select_startup_logo_size(&StartupLogoLayoutInput {
                inner_width: input.inner_width,
                terminal_rows: input.terminal_rows,
                available_rows: input.available_rows,
                metadata_rows,
                previous: input.previous,
            });
        } else {
            let constraints = HEADER_CONSTRAINTS;
            let wordmark_rows = WORDMARK_ROWS as f64;
            let wordmark_columns = WORDMARK_COLUMNS as f64;
            let budget = wordmark_rows
                * js_min(&[
                    width / constraints.reference_columns as f64,
                    input.terminal_rows / constraints.reference_rows as f64,
                ]);
            // Reserve extra conversation space from decoration only. Identity text still
            // uses the full header allocation in very short windows.
            let decoration_rows = (available
                - (constraints.classic_content_reserve_rows - constraints.content_reserve_rows)
                    as f64)
                .max(0.0);
            let keep = input.previous.filter(|previous| {
                let rows = previous.rows as f64;
                previous.rows as usize >= constraints.minimum_wordmark_rows
                    && previous.rows as usize <= MAX_WORDMARK_ROWS
                    && previous.columns as f64 == round((wordmark_columns * rows) / wordmark_rows)
                    && (budget - rows).abs() < 0.75
            });
            let wanted = match keep {
                Some(previous) => previous.rows as f64,
                None => wordmark_rows.max(round(budget)),
            };
            let target = js_min(&[
                MAX_WORDMARK_ROWS as f64,
                wanted,
                round((wordmark_rows * input.terminal_rows) / constraints.reference_rows as f64),
                decoration_rows,
            ]);
            let mut rows = target;
            while rows >= constraints.minimum_wordmark_rows as f64 {
                let columns = round((wordmark_columns * rows) / wordmark_rows);
                let gap = round(columns / 24.0).max(2.0);
                if columns + gap + constraints.metadata_columns as f64 <= width
                    && rows >= metadata_rows
                {
                    size = Some(StartupLogoSize {
                        columns: columns as u32,
                        rows: rows as u32,
                        gap: gap as u32,
                    });
                    break;
                }
                if columns <= width && rows + metadata_rows <= decoration_rows {
                    size = Some(StartupLogoSize {
                        columns: columns as u32,
                        rows: rows as u32,
                        gap: 0,
                    });
                    arrangement = HeaderArrangement::Stacked;
                    break;
                }
                rows -= 1.0;
            }
            // Native lettering cannot be compressed without losing its counters. Use the
            // established compact identity when its real region cannot fit.
            let identity_columns = get_logo_width(LOGO_COMPACT) as f64;
            if size.is_none()
                && identity_columns + 2.0 + constraints.metadata_columns as f64 <= width
                && metadata_rows <= available
            {
                size = Some(StartupLogoSize {
                    columns: identity_columns as u32,
                    rows: 1,
                    gap: 2,
                });
            }
        }
    }
    let size_rows = size.map_or(0.0, |size| size.rows as f64);
    let body_rows = match arrangement {
        HeaderArrangement::Stacked => size_rows + metadata_rows,
        HeaderArrangement::Beside => size_rows.max(metadata_rows),
    };
    let spare = (available - body_rows).max(0.0);
    let top_rows = usize::from(
        normal && size.is_some_and(|size| size.rows as usize >= WORDMARK_ROWS) && spare >= 2.0,
    );
    let bottom_rows = usize::from(normal && size.is_some() && spare > top_rows as f64);
    let logo = match size {
        None => HeaderLogo::None,
        Some(_) if !normal => HeaderLogo::Developer,
        Some(size) if size.rows == 1 => HeaderLogo::Identity,
        Some(_) => HeaderLogo::Wordmark,
    };
    let beside_columns = match (arrangement, size) {
        (HeaderArrangement::Beside, Some(size)) => (size.columns + size.gap) as f64,
        _ => 0.0,
    };
    ResponsiveHeader {
        logo,
        size,
        arrangement,
        metadata_rows: metadata_rows as usize,
        metadata_width: (width - beside_columns).max(0.0) as usize,
        top_rows,
        bottom_rows,
        total_rows: body_rows as usize + top_rows + bottom_rows,
    }
}
