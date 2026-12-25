//! Terminal text measurement, wrapping and JavaScript-compatible formatting for Ubume.
//!
//! Everything here mirrors the reference's `src/core/shared/text.ts` and the libraries it
//! relies on. Offsets named `start`/`end` are UTF-16 code units, as in the reference.

pub mod ansi;
pub mod js;
pub mod sanitize;
mod tables;
mod units;
mod width;
mod wrap;

pub use units::{ColumnSplit, TextUnit, split_at_column, units};
pub use width::{string_width, width};
pub use wrap::{
    BreakType, WrappedRow, clamp_text, clamp_visual, format_duration, normalize_line_breaks,
    strip_attachment_ids, title_from_text, wrap_command, wrap_plain, wrap_rows,
};
