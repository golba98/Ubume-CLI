//! The public face of transcript measurement.
//!
//! Measurement is the last stage of the render pipeline: session events become render items
//! ([`super::timeline_items`]), which become measured rows (this module's re-exports), which
//! the transcript draws. Every row is exactly one terminal line at the requested width, so a
//! row count is a height; the live-row window and the terminal's scrollback rely on that.
//!
//! The caches the measurement uses live in [`TimelineMeasureCaches`], which the caller owns;
//! [`TimelineMeasureCaches::reset`] is the reset the app calls at `/clear` and when a
//! conversation is resumed.

pub use super::measure::caches::{StaticRowDetails, TimelineMeasureCaches};
pub use super::measure::cards::build_frame_elision_row;
pub use super::measure::native_transcript::build_native_transcript_parts;
pub use super::measure::stable_snapshot::{
    RenderTimelineItem, SnapshotItem, TimelineBuildOptions, build_timeline_snapshot,
};
pub use super::measure::startup_branding_rows::{
    build_compact_startup_rows, build_minimal_startup_rows, build_simple_startup_rows,
};
pub use super::measure::stream_rows::{
    StreamEvent, build_action_event_rows, compact_action_bursts,
};
pub use crate::rows::{Row, Snapshot, StaticItem, TranscriptParts};
