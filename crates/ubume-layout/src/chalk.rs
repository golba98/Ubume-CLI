//! The styling Ink applies with chalk 5 at level 3, reproduced as the same escape strings so
//! that wrapping, truncation and cell tokenizing see exactly what Ink's do.

use ubume_term::Color;

/// An opening and closing SGR sequence pair, as one chalk style writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sgr {
    pub(crate) open: String,
    pub(crate) close: &'static str,
}

impl Sgr {
    fn new(open: impl Into<String>, close: &'static str) -> Sgr {
        Sgr {
            open: open.into(),
            close,
        }
    }

    pub(crate) fn bold() -> Sgr {
        Sgr::new("\u{1B}[1m", "\u{1B}[22m")
    }

    pub(crate) fn dim() -> Sgr {
        Sgr::new("\u{1B}[2m", "\u{1B}[22m")
    }

    pub(crate) fn italic() -> Sgr {
        Sgr::new("\u{1B}[3m", "\u{1B}[23m")
    }

    pub(crate) fn underline() -> Sgr {
        Sgr::new("\u{1B}[4m", "\u{1B}[24m")
    }

    pub(crate) fn strikethrough() -> Sgr {
        Sgr::new("\u{1B}[9m", "\u{1B}[29m")
    }

    pub(crate) fn inverse() -> Sgr {
        Sgr::new("\u{1B}[7m", "\u{1B}[27m")
    }

    /// chalk's style `apply`: reopens the style after every inner close of the same kind,
    /// closes and reopens it around line breaks, and wraps the whole text. Empty text stays
    /// empty.
    pub(crate) fn apply(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let mut text = if text.contains('\u{1B}') {
            text.replace(self.close, &format!("{}{}", self.close, self.open))
        } else {
            text.to_string()
        };
        if text.contains('\n') {
            text = encase_line_breaks(&text, self.close, &self.open);
        }
        format!("{}{}{}", self.open, text, self.close)
    }
}

/// chalk's `stringEncaseCRLFWithFirstIndex`: each `\n` (or `\r\n`) becomes
/// `close + break + open`.
fn encase_line_breaks(text: &str, close: &str, open: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut pieces = text.split('\n').peekable();
    while let Some(piece) = pieces.next() {
        if pieces.peek().is_none() {
            out.push_str(piece);
            break;
        }
        match piece.strip_suffix('\r') {
            Some(before) => {
                out.push_str(before);
                out.push_str(close);
                out.push_str("\r\n");
            }
            None => {
                out.push_str(piece);
                out.push_str(close);
                out.push('\n');
            }
        }
        out.push_str(open);
    }
    out
}

/// Whether a colour is drawn as the text or behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layer {
    Foreground,
    Background,
}

/// The chalk style Ink's `colorize` picks for a colour string, or `None` when it leaves the
/// text alone (an empty string or a spelling it does not recognise).
pub(crate) fn color_sgr(color: &str, layer: Layer) -> Option<Sgr> {
    if color.is_empty() {
        return None;
    }
    let parsed = Color::ink(color)?;
    let background = layer == Layer::Background;
    let (open, close) = match parsed {
        Color::Ansi(code) => {
            let code = if background { code + 10 } else { code };
            (format!("\u{1B}[{code}m"), close_code(background))
        }
        Color::Ansi256(index) => (
            format!("\u{1B}[{};5;{index}m", if background { 48 } else { 38 }),
            close_code(background),
        ),
        Color::Rgb(red, green, blue) => (
            format!(
                "\u{1B}[{};2;{red};{green};{blue}m",
                if background { 48 } else { 38 }
            ),
            close_code(background),
        ),
    };
    Some(Sgr::new(open, close))
}

fn close_code(background: bool) -> &'static str {
    if background {
        "\u{1B}[49m"
    } else {
        "\u{1B}[39m"
    }
}

/// Ink's `colorize(text, color, type)`.
pub(crate) fn colorize(text: &str, color: Option<&str>, layer: Layer) -> String {
    match color.and_then(|color| color_sgr(color, layer)) {
        Some(sgr) => sgr.apply(text),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_closes_reopen_the_outer_style() {
        let inner = Sgr::dim().apply("y");
        let outer = Sgr::bold().apply(&format!("x{inner}z"));
        assert_eq!(outer, "\u{1B}[1mx\u{1B}[2my\u{1B}[22m\u{1B}[1mz\u{1B}[22m");
    }

    #[test]
    fn line_breaks_close_and_reopen() {
        let styled = color_sgr("red", Layer::Foreground)
            .map(|sgr| sgr.apply("a\r\nb\nc"))
            .unwrap_or_default();
        assert_eq!(
            styled,
            "\u{1B}[31ma\u{1B}[39m\r\n\u{1B}[31mb\u{1B}[39m\n\u{1B}[31mc\u{1B}[39m"
        );
    }

    #[test]
    fn colour_spellings_follow_colorize() {
        let open = |color: &str, layer| color_sgr(color, layer).map(|sgr| sgr.open);
        assert_eq!(
            open("gray", Layer::Background).as_deref(),
            Some("\u{1B}[100m")
        );
        assert_eq!(
            open("#abc", Layer::Foreground).as_deref(),
            Some("\u{1B}[38;2;170;187;204m")
        );
        assert_eq!(
            open("ansi256(5)", Layer::Background).as_deref(),
            Some("\u{1B}[48;5;5m")
        );
        assert_eq!(open("orange", Layer::Foreground), None);
        assert_eq!(open("", Layer::Foreground), None);
        assert_eq!(colorize("", Some("red"), Layer::Foreground), "");
    }
}
