//! The canonical wordmark at its native cell size; font glyphs are never resampled. A port of
//! `src/ui/render/wordmarkArt.ts`.

use super::logo_variants::LOGO_LARGE;

/// Columns of the native wordmark: the display width of its widest row.
pub const WORDMARK_COLUMNS: usize = 45;
/// Rows of the native wordmark.
pub const WORDMARK_ROWS: usize = LOGO_LARGE.len();
/// Enlarged lettering dominated large windows and stepped its strokes, so the native size is
/// also the largest.
pub const MAX_WORDMARK_ROWS: usize = WORDMARK_ROWS;

/// The wordmark rows for a height; only the native height exists. Fails with the reference's
/// `RangeError` message for any other value.
pub fn wordmark_art(rows: f64) -> Result<&'static [&'static str], String> {
    if rows.fract() != 0.0
        || !rows.is_finite()
        || rows < WORDMARK_ROWS as f64
        || rows > MAX_WORDMARK_ROWS as f64
    {
        return Err(format!(
            "Invalid wordmark height {}",
            ubume_text::js::number_to_string(rows)
        ));
    }
    Ok(LOGO_LARGE)
}

/// The theme band (0 primary, 1 secondary, 2 shadow) of wordmark row `row` out of `rows`,
/// split at the same rounded boundaries as the lettering.
pub fn wordmark_band(row: f64, rows: f64) -> u8 {
    if row < ubume_text::js::round(rows / 3.0) {
        0
    } else if row < ubume_text::js::round((rows * 2.0) / 3.0) {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::logo_variants::get_logo_width;

    #[test]
    fn wordmark_columns_is_the_width_of_the_large_logo() {
        assert_eq!(WORDMARK_COLUMNS, get_logo_width(LOGO_LARGE));
    }
}
