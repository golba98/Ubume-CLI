//! The developer mark's vector geometry, shared by the SVG image and the solid half-cell
//! fallback. A port of `src/ui/render/startupLogoAsset.ts`.

use serde::{Deserialize, Serialize};
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
use ubume_text::js::number_to_string;

/// The artwork's coordinate space.
pub const LOGO_VIEWBOX_WIDTH: f64 = 120.0;
/// The artwork's coordinate space.
pub const LOGO_VIEWBOX_HEIGHT: f64 = 72.0;
/// Stroke width in viewbox units.
pub const LOGO_STROKE: f64 = 6.0;
/// Hinting radius as a share of the column pitch (4 units at the 12-column base).
const MINIMUM_COVERAGE_PER_PITCH: f64 = 0.4;

/// One of the mark's three strokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogoPart {
    /// The left bracket `<`.
    Left,
    /// The slash `/`.
    Slash,
    /// The right bracket `>`.
    Right,
}

impl LogoPart {
    /// Drawing order.
    pub const ALL: [LogoPart; 3] = [LogoPart::Left, LogoPart::Slash, LogoPart::Right];

    /// The SVG element id.
    pub fn id(self) -> &'static str {
        match self {
            LogoPart::Left => "left",
            LogoPart::Slash => "slash",
            LogoPart::Right => "right",
        }
    }

    /// The polyline's points in viewbox units.
    pub fn path(self) -> &'static [(f64, f64)] {
        match self {
            LogoPart::Left => &[(27.0, 12.0), (9.0, 36.0), (27.0, 60.0)],
            LogoPart::Slash => &[(72.0, 9.0), (48.0, 63.0)],
            LogoPart::Right => &[(93.0, 12.0), (111.0, 36.0), (93.0, 60.0)],
        }
    }

    /// Horizontal shift of the part for a pose offset: the brackets slide outwards.
    fn shift(self, offset: f64) -> f64 {
        match self {
            LogoPart::Left => -offset,
            LogoPart::Right => offset,
            LogoPart::Slash => 0.0,
        }
    }
}

/// How far each bracket is from home; `None` hides it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LogoPose {
    /// The left bracket's offset.
    pub left: Option<f64>,
    /// The right bracket's offset.
    pub right: Option<f64>,
}

/// Stroke colors, as resolved theme colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoColors {
    /// The left bracket.
    pub primary: String,
    /// The right bracket.
    pub secondary: String,
    /// The slash, and every stroke on impact.
    pub highlight: String,
}

/// Whether a color is a `#rgb` or `#rrggbb` hex color, the only colors the SVG accepts, so
/// it never interpolates arbitrary terminal input.
pub fn is_svg_logo_color(color: &str) -> bool {
    let Some(digits) = color.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn svg_color(color: &str) -> &str {
    if is_svg_logo_color(color) {
        color
    } else {
        "none"
    }
}

/// The mark as an SVG document for a pose and colors.
pub fn startup_logo_svg(pose: LogoPose, colors: &LogoColors, impact: bool) -> String {
    let mut paths = String::new();
    for part in LogoPart::ALL {
        let offset = match part {
            LogoPart::Slash => Some(0.0),
            LogoPart::Left => pose.left,
            LogoPart::Right => pose.right,
        };
        let Some(offset) = offset else {
            continue;
        };
        let dx = part.shift(offset);
        let points: Vec<String> = part
            .path()
            .iter()
            .map(|(x, y)| format!("{},{}", number_to_string(x + dx), number_to_string(*y)))
            .collect();
        let color = if impact {
            &colors.highlight
        } else {
            match part {
                LogoPart::Slash => &colors.highlight,
                LogoPart::Left => &colors.primary,
                LogoPart::Right => &colors.secondary,
            }
        };
        paths.push_str(&format!(
            "<polyline id=\"{}\" points=\"{}\" stroke=\"{}\"/>",
            part.id(),
            points.join(" "),
            svg_color(color)
        ));
    }
    let (width, height) = (
        number_to_string(LOGO_VIEWBOX_WIDTH),
        number_to_string(LOGO_VIEWBOX_HEIGHT),
    );
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><g fill=\"none\" stroke-width=\"{}\" stroke-linecap=\"square\" stroke-linejoin=\"miter\">{paths}</g></svg>",
        number_to_string(LOGO_STROKE)
    )
}

/// `Math.min`: NaN wins.
fn js_min(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else {
        left.min(right)
    }
}

/// `Math.max`: NaN wins.
fn js_max(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else {
        left.max(right)
    }
}

/// `Math.hypot(x, y)` as the reference's runtime computes it: both values scaled by the
/// larger magnitude and summed with Kahan compensation.
fn js_hypot(x: f64, y: f64) -> f64 {
    if x.is_infinite() || y.is_infinite() {
        return f64::INFINITY;
    }
    let mut max = 0.0f64;
    for value in [x, y] {
        // `std::max(fabs(value), max)`: a NaN on the left is kept.
        let magnitude = value.abs();
        max = if magnitude < max { max } else { magnitude };
    }
    if max == 0.0 {
        max = 1.0;
    }
    let mut sum = 0.0;
    let mut compensation = 0.0;
    for value in [x, y] {
        let scaled = value / max;
        let summand = scaled * scaled - compensation;
        let preliminary = summand + sum;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    sum.sqrt() * max
}

fn distance_to_segment(x: f64, y: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let t = js_max(
        0.0,
        js_min(1.0, ((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)),
    );
    js_hypot(x - a.0 - t * dx, y - a.1 - t * dy)
}

/// Snaps a vertex to its cell center, mirrored about the vertical axis so both brackets
/// hint identically at every grid size.
fn snap_x(x: f64, pitch: f64) -> f64 {
    let from_edge = |edge_distance: f64| (edge_distance / pitch).floor() * pitch + pitch / 2.0;
    if x <= LOGO_VIEWBOX_WIDTH / 2.0 {
        from_edge(x)
    } else {
        LOGO_VIEWBOX_WIDTH - from_edge(LOGO_VIEWBOX_WIDTH - x)
    }
}

/// Whether half-cell (`column`, `half_row`) of a `size` grid is inked by `part` at `offset`.
///
/// Samples half-cell centers with a small minimum coverage radius (pixel hinting): corner
/// sampling inflated diagonal strokes into adjacent cells, while center sampling keeps them
/// one cell thick at the base size and the radius keeps corners connected. Pitches and radius
/// scale with the grid, so larger marks keep the vector's proportions.
pub fn logo_half_cell(
    part: LogoPart,
    column: f64,
    half_row: f64,
    offset: f64,
    size: LogoCellSize,
) -> bool {
    let pitch_x = LOGO_VIEWBOX_WIDTH / size.columns as f64;
    let pitch_y = LOGO_VIEWBOX_HEIGHT / (size.rows as f64 * 2.0);
    let middle = LOGO_VIEWBOX_HEIGHT / 2.0;
    let points: Vec<(f64, f64)> = part
        .path()
        .iter()
        .map(|(x, y)| {
            let snapped_y = if *y < middle {
                pitch_y / 2.0
            } else if *y > middle {
                LOGO_VIEWBOX_HEIGHT - pitch_y / 2.0
            } else {
                middle
            };
            (snap_x(*x, pitch_x), snapped_y)
        })
        .collect();
    let dx = part.shift(offset);
    let minimum_coverage_radius = MINIMUM_COVERAGE_PER_PITCH * pitch_x;
    let limit = js_max(LOGO_STROKE / 2.0, minimum_coverage_radius);
    points.windows(2).any(|segment| {
        distance_to_segment(
            column * pitch_x + pitch_x / 2.0 - dx,
            half_row * pitch_y + pitch_y / 2.0,
            segment[0],
            segment[1],
        ) <= limit
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hypot_matches_simple_cases() {
        assert_eq!(js_hypot(3.0, 4.0), 5.0);
        assert_eq!(js_hypot(0.0, 0.0), 0.0);
        assert_eq!(js_hypot(-3.0, 0.0), 3.0);
        assert!(js_hypot(f64::NAN, 1.0).is_nan());
        assert_eq!(js_hypot(f64::NAN, f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn svg_colors_are_hex_only() {
        for color in ["#abc", "#ABCDEF", "#10b981"] {
            assert!(is_svg_logo_color(color));
        }
        for color in ["abc", "#abcd", "#ggg", "#abc\n", "red", "", "#", "#１２３"] {
            assert!(!is_svg_logo_color(color));
        }
    }
}
