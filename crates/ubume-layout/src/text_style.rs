//! The styling a `<Text>` applies to its text, in the order Ink's `Text` transform applies
//! it: dim, colour, background, bold, italic, underline, strikethrough, inverse.

use crate::chalk::{Layer, Sgr, colorize};

/// A resolved text style: the background is the text's own or the one it inherits from the
/// nearest box with a background colour.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TextStyle {
    pub(crate) color: Option<String>,
    pub(crate) background: Option<String>,
    pub(crate) dim: bool,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
    pub(crate) inverse: bool,
}

impl TextStyle {
    /// The `Text` component's `transform(children)`.
    pub(crate) fn apply(&self, text: &str) -> String {
        let mut text = text.to_string();
        if self.dim {
            text = Sgr::dim().apply(&text);
        }
        if self.color.is_some() {
            text = colorize(&text, self.color.as_deref(), Layer::Foreground);
        }
        if self.background.is_some() {
            text = colorize(&text, self.background.as_deref(), Layer::Background);
        }
        if self.bold {
            text = Sgr::bold().apply(&text);
        }
        if self.italic {
            text = Sgr::italic().apply(&text);
        }
        if self.underline {
            text = Sgr::underline().apply(&text);
        }
        if self.strikethrough {
            text = Sgr::strikethrough().apply(&text);
        }
        if self.inverse {
            text = Sgr::inverse().apply(&text);
        }
        text
    }
}
