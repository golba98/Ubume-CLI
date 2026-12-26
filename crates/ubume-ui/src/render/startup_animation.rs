//! The theme-neutral developer mark at any cell size, and its entrance animation. No terminal
//! writes or color codes. A port of `src/ui/render/startupAnimation.ts`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use ubume_core::config::settings::StartupLogoStyle;
use ubume_core::env::Env;
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;

use super::startup_logo_asset::{LogoPart, LogoPose, logo_half_cell};
use crate::rows::Tone;

/// One cell of the solid mark: a half-block glyph and its theme role (`logoPrimary`,
/// `logoSecondary` or `text`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StartupLogoCell {
    /// `█`, `▀` or `▄`.
    pub char: char,
    /// The theme role it is drawn in.
    pub tone: Tone,
}

/// The solid mark as a grid of cells; `None` cells are blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupLogoGrid {
    /// Columns.
    pub width: u32,
    /// Rows.
    pub height: u32,
    /// The cells, row by row.
    pub rows: Vec<Vec<Option<StartupLogoCell>>>,
}

/// Builds the solid mark from the same vector paths as the graphical asset, at any cell
/// size. `None` offsets leave that bracket out.
pub fn build_startup_logo_grid(
    left_offset: Option<f64>,
    right_offset: Option<f64>,
    size: LogoCellSize,
) -> StartupLogoGrid {
    let mut rows = vec![vec![None; size.columns as usize]; size.rows as usize];
    for part in LogoPart::ALL {
        let offset = match part {
            LogoPart::Slash => Some(0.0),
            LogoPart::Left => left_offset,
            LogoPart::Right => right_offset,
        };
        let Some(offset) = offset else {
            continue;
        };
        let tone = match part {
            LogoPart::Slash => Tone::Text,
            LogoPart::Left => Tone::LogoPrimary,
            LogoPart::Right => Tone::LogoSecondary,
        };
        for (row, cells) in rows.iter_mut().enumerate() {
            for (column, cell) in cells.iter_mut().enumerate() {
                let (column, half) = (column as f64, row as f64 * 2.0);
                let top = logo_half_cell(part, column, half, offset, size);
                let bottom = logo_half_cell(part, column, half + 1.0, offset, size);
                if top || bottom {
                    let char = match (top, bottom) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        _ => '▄',
                    };
                    *cell = Some(StartupLogoCell { char, tone });
                }
            }
        }
    }
    StartupLogoGrid {
        width: size.columns,
        height: size.rows,
        rows,
    }
}

/// One row of the grid as text, blanks as spaces; empty for a row outside the grid.
pub fn startup_logo_row_text(grid: &StartupLogoGrid, row: usize) -> String {
    grid.rows.get(row).map_or_else(String::new, |cells| {
        cells
            .iter()
            .map(|cell| cell.map_or(' ', |cell| cell.char))
            .collect()
    })
}

/// One frame of the entrance animation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupLogoAnimationFrame {
    /// Position in [`STARTUP_LOGO_FRAMES`].
    pub index: usize,
    /// When it is shown, in milliseconds from the start.
    pub at_ms: f64,
    /// Where the brackets are.
    pub pose: LogoPose,
    /// The brackets have just landed: everything is drawn in the highlight color.
    pub impact: bool,
}

/// Length of the entrance animation in milliseconds.
pub const STARTUP_ANIMATION_DURATION: f64 = 520.0;
/// Milliseconds between frames: at most 25 updates a second.
pub const STARTUP_ANIMATION_FRAME_INTERVAL: f64 = 40.0;

fn ease_out(value: f64) -> f64 {
    let clamped = 1.0 - value.clamp(0.0, 1.0);
    // `x ** 3` as the reference's runtime evaluates a small integer power.
    1.0 - clamped * (clamped * clamped)
}

/// The pose at `at_ms`: the slash alone, then the left bracket sliding in from 80 ms and the
/// right one from 160 ms.
pub fn startup_logo_pose(at_ms: f64) -> LogoPose {
    LogoPose {
        left: (at_ms >= 80.0).then(|| 20.0 * (1.0 - ease_out((at_ms - 80.0) / 240.0))),
        right: (at_ms >= 160.0).then(|| 20.0 * (1.0 - ease_out((at_ms - 160.0) / 240.0))),
    }
}

/// Every frame, 40 ms apart, from 0 to [`STARTUP_ANIMATION_DURATION`].
pub static STARTUP_LOGO_FRAMES: LazyLock<Vec<StartupLogoAnimationFrame>> = LazyLock::new(|| {
    let count = (STARTUP_ANIMATION_DURATION / STARTUP_ANIMATION_FRAME_INTERVAL) as usize + 1;
    (0..count)
        .map(|index| {
            let at_ms = index as f64 * STARTUP_ANIMATION_FRAME_INTERVAL;
            StartupLogoAnimationFrame {
                index,
                at_ms,
                pose: startup_logo_pose(at_ms),
                impact: (400.0..480.0).contains(&at_ms),
            }
        })
        .collect()
});

/// The settled frame, shown when the animation is off or over.
pub fn final_startup_logo_frame() -> &'static StartupLogoAnimationFrame {
    &STARTUP_LOGO_FRAMES[STARTUP_LOGO_FRAMES.len() - 1]
}

/// The solid mark for a frame at a size.
pub fn startup_logo_grid(frame: &StartupLogoAnimationFrame, size: LogoCellSize) -> StartupLogoGrid {
    build_startup_logo_grid(frame.pose.left, frame.pose.right, size)
}

/// The environment variable that turns the animation off.
pub const NO_STARTUP_ANIMATION_ENV: &str = "UBUME_NO_STARTUP_ANIMATION";

/// What decides whether the entrance plays.
#[derive(Debug, Clone, Copy)]
pub struct StartupAnimationDecision<'a> {
    /// Output is a terminal.
    pub is_tty: bool,
    /// The environment.
    pub env: &'a Env,
    /// The branding style.
    pub logo_style: StartupLogoStyle,
    /// The user's animation setting.
    pub animation_enabled: bool,
    /// The responsive layout's choice; no mark means nothing to animate.
    pub logo_size: Option<LogoCellSize>,
}

/// Whether the entrance animation plays.
pub fn should_play_startup_animation(decision: &StartupAnimationDecision<'_>) -> bool {
    decision.animation_enabled
        && matches!(
            decision.logo_style,
            StartupLogoStyle::Minimal | StartupLogoStyle::Simple
        )
        && decision.env.get(NO_STARTUP_ANIMATION_ENV) != Some("1")
        && decision.is_tty
        && decision.logo_size.is_some()
}
