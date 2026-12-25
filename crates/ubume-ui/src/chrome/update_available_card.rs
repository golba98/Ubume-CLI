//! The bordered "Update available" card drawn beside the logo in the wide and medium header
//! layouts.
//!
//! Pure presentation from props and theme. [`UPDATE_CARD_ROWS`] is the number of rows the
//! card draws, so the header's row measurement matches it; keep it in step with the lines
//! below.

use ubume_core::version::update_check::{UBUME_UPDATE_COMMAND, format_version_label};
use ubume_layout::{BorderStyle, BoxNode, Element, FlexDirection, TextNode};

use crate::theme::{Theme, ThemeToken};

/// Content lines inside the border: title, available version, running version, command.
pub const UPDATE_CARD_CONTENT_ROWS: usize = 4;
/// All rows the card draws: the content lines and the top and bottom border rows.
pub const UPDATE_CARD_ROWS: usize = UPDATE_CARD_CONTENT_ROWS + 2;

/// What the card shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpdateAvailableCardProps<'a> {
    /// The version available.
    pub latest_version: &'a str,
    /// The running version.
    pub current_version: &'a str,
    /// The command that installs the update; [`UBUME_UPDATE_COMMAND`] when `None`.
    pub update_command: Option<&'a str>,
    /// The card's total width, borders included. Long lines are cut to fit inside it; without
    /// a width nothing is cut.
    pub width: Option<f64>,
}

/// Cuts `text` to `max_width` terminal columns, ending with an ellipsis when it is cut
/// (`clampVisualText`), for a width that is any JavaScript number: nothing fits in zero or
/// less, and a width that is not a number cuts nothing.
pub(crate) fn clamp_visual_text(text: &str, max_width: f64) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if ubume_text::width(text) as f64 <= max_width {
        return text.to_string();
    }
    let ellipsis = if max_width > 1.0 { "…" } else { "" };
    let suffix_width = ubume_text::width(ellipsis) as f64;
    let mut output = String::new();
    for unit in ubume_text::units(text) {
        let candidate = format!("{output}{}", unit.text);
        if ubume_text::width(&candidate) as f64 + suffix_width > max_width {
            break;
        }
        output = candidate;
    }
    output.push_str(ellipsis);
    output
}

/// A text in a theme color; a token a custom theme left without text gets no color.
pub(crate) fn themed(content: impl Into<String>, theme: &Theme, token: ThemeToken) -> TextNode {
    let node = TextNode::new(content);
    match theme.raw(token) {
        Some(color) => node.color(color),
        None => node,
    }
}

/// The card: four content lines inside a round border in the accent color, each cut to the
/// inner width (at least 8 columns) when the card has a width.
pub fn view(props: &UpdateAvailableCardProps<'_>, theme: &Theme) -> Element {
    let command = format!(
        "Run: {}",
        props.update_command.unwrap_or(UBUME_UPDATE_COMMAND)
    );
    // The inner width leaves out the left and right border columns.
    let inner_width = props.width.map(|width| {
        let inner = width - 2.0;
        // `Math.max(8, NaN)` is NaN.
        if inner.is_nan() {
            inner
        } else {
            inner.max(8.0)
        }
    });
    let clamp = |text: &str| match inner_width {
        Some(inner) => clamp_visual_text(text, inner),
        None => text.to_string(),
    };
    let mut card = BoxNode::new().border_style(BorderStyle::Round);
    if let Some(accent) = theme.raw(ThemeToken::Accent) {
        card = card.border_color(accent);
    }
    card = card.flex_direction(FlexDirection::Column);
    if let Some(width) = props.width {
        card = card.width(width);
    }
    card.flex_shrink(0)
        .child(themed(clamp("Update available"), theme, ThemeToken::Text).bold(true))
        .child(themed(
            clamp(&format!(
                "Ubume {}",
                format_version_label(props.latest_version)
            )),
            theme,
            ThemeToken::TextMuted,
        ))
        .child(themed(
            clamp(&format!(
                "Using {}",
                format_version_label(props.current_version)
            )),
            theme,
            ThemeToken::TextMuted,
        ))
        .child(themed(clamp(&command), theme, ThemeToken::TextDim))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_card_rows_equals_content_rows_plus_two_border_rows() {
        assert_eq!(UPDATE_CARD_ROWS, UPDATE_CARD_CONTENT_ROWS + 2);
        assert_eq!(UPDATE_CARD_CONTENT_ROWS, 4);
        assert_eq!(UPDATE_CARD_ROWS, 6);
    }

    #[test]
    fn clamping_follows_javascript_numbers() {
        assert_eq!(clamp_visual_text("abcdef", 0.0), "");
        assert_eq!(clamp_visual_text("abcdef", -1.0), "");
        assert_eq!(clamp_visual_text("abcdef", f64::NAN), "abcdef");
        assert_eq!(clamp_visual_text("abcdef", 1.0), "a");
        assert_eq!(clamp_visual_text("abcdef", 1.5), "…");
        assert_eq!(clamp_visual_text("abcdef", 4.0), "abc…");
        assert_eq!(clamp_visual_text("雪雪雪", 4.0), "雪…");
    }
}
