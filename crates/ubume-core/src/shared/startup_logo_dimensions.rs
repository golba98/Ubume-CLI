//! The cell region the compact startup mark occupies, shared by the layout, the solid
//! renderer and the terminal image protocols. A port of
//! `src/core/shared/startupLogoDimensions.ts`.

use serde::{Deserialize, Serialize};

/// A cell region reserved for compact startup artwork and its image placements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LogoCellSize {
    /// Terminal columns.
    pub columns: u32,
    /// Terminal rows.
    pub rows: u32,
}

/// Terminal cells per logo row: the 120×72 artwork at a typical ~10×24 px cell.
pub const STARTUP_LOGO_COLUMNS_PER_ROW: u32 = 4;

/// The smallest region; also the fixed size of the Logo Rendering preview.
pub const STARTUP_LOGO_BASE_SIZE: LogoCellSize = LogoCellSize {
    columns: 3 * STARTUP_LOGO_COLUMNS_PER_ROW,
    rows: 3,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_size_is_twelve_by_three() {
        assert_eq!(
            STARTUP_LOGO_BASE_SIZE,
            LogoCellSize {
                columns: 12,
                rows: 3
            }
        );
    }
}
