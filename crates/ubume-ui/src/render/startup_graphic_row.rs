//! One header row with the graphical logo: kitty placeholders are ordinary cells, colored to
//! name the image, and the frame writer supplies the image. A port of
//! `src/ui/render/StartupGraphicRow.tsx`.

use ubume_core::terminal::startup_graphics::kitty_placeholder_row;
use ubume_layout::{BoxNode, Dimension, Element, Overflow, TextNode};

use super::startup_logo_layout::{StartupLogoSize, startup_metadata_offset};
use crate::rows::Row;
use crate::theme::Theme;

/// The foreground color that names image `id`: `#rrggbb` in lowercase.
pub fn image_color(id: u32) -> String {
    format!("#{id:06x}")
}

/// Builds the row: `padding` spaces, logo row `index` of image `image_id` as placeholders,
/// the gap, then the metadata spans of the measured `row` (everything after its padding and
/// logo region). Fails when `index` or the size is outside the placeholder table.
pub fn startup_graphic_row(
    row: &Row,
    image_id: u32,
    index: u32,
    padding: usize,
    size: StartupLogoSize,
    theme: &Theme,
) -> Result<Element, String> {
    // Wrapped compact rows add one pad cell before the shared logo/metadata region.
    let mut skip = padding + startup_metadata_offset(Some(size));
    let mut text = TextNode::empty()
        .text(" ".repeat(padding))
        .span(
            TextNode::new(kitty_placeholder_row(image_id, index, size.columns)?)
                .color(image_color(image_id)),
        )
        .text(" ".repeat(size.gap as usize));
    for span in &row.spans {
        let length = ubume_text::js::utf16_len(&span.text);
        let count = skip.min(length);
        skip -= count;
        if length <= count {
            continue;
        }
        let rest = ubume_text::js::slice(&span.text, count as i64, i64::MAX);
        let mut node = TextNode::new(rest).bold(span.bold == Some(true));
        if let Some(color) = span.tone.and_then(|tone| theme.raw(tone.theme_token())) {
            node = node.color(color);
        }
        text = text.span(node);
    }
    Ok(BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(text)
        .into())
}
