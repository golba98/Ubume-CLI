//! Styled text as the renderer consumes it: lines of runs, each with one style.

use ubume_text::width;

/// A color as it is written to the terminal: 24-bit, a 256-color palette index, or a basic
/// color held as its SGR foreground code (30-37, 90-97).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    Rgb(u8, u8, u8),
    Ansi256(u8),
    Ansi(u8),
}

/// The basic color names Ink accepts, with their foreground codes.
const NAMED: [(&str, u8); 18] = [
    ("black", 30),
    ("red", 31),
    ("green", 32),
    ("yellow", 33),
    ("blue", 34),
    ("magenta", 35),
    ("cyan", 36),
    ("white", 37),
    ("blackBright", 90),
    ("gray", 90),
    ("grey", 90),
    ("redBright", 91),
    ("greenBright", 92),
    ("yellowBright", 93),
    ("blueBright", 94),
    ("magentaBright", 95),
    ("cyanBright", 96),
    ("whiteBright", 97),
];

/// Matches `\s?(\d+)` at the start of `text` and returns the number and the rest. Numbers
/// above 255 are refused.
fn component(text: &str) -> Option<(u8, &str)> {
    let text = match text.chars().next() {
        Some(first) if ubume_text::js::is_whitespace(first) => &text[first.len_utf8()..],
        _ => text,
    };
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let value = text[..digits]
        .parse::<u32>()
        .ok()
        .filter(|value| *value <= 255)?;
    Some((value as u8, &text[digits..]))
}

/// Matches an optional single whitespace character and then `)` at the end of the text.
fn closes(text: &str) -> bool {
    let text = match text.chars().next() {
        Some(first) if ubume_text::js::is_whitespace(first) => &text[first.len_utf8()..],
        _ => text,
    };
    text == ")"
}

impl Color {
    pub const RED: Color = Color::Ansi(31);
    pub const YELLOW: Color = Color::Ansi(33);
    pub const GRAY: Color = Color::Ansi(90);

    /// Parses `#rrggbb` and nothing else: the rule for transcript rows, whose serializer in
    /// the reference ignores any other spelling.
    pub fn hex(text: &str) -> Option<Color> {
        let digits = text.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        Some(Color::Rgb(
            (value >> 16) as u8,
            (value >> 8) as u8,
            value as u8,
        ))
    }

    /// Parses a color the way Ink's text does: a basic color name, `#` followed by anything
    /// (the first run of six or three hex digits counts; none means black), `ansi256(n)` or
    /// `rgb(r, g, b)`. Used for everything drawn outside transcript rows.
    pub fn ink(text: &str) -> Option<Color> {
        if let Some((_, code)) = NAMED.iter().find(|(name, _)| *name == text) {
            return Some(Color::Ansi(*code));
        }
        if text.starts_with('#') {
            return Some(Color::loose_hex(text));
        }
        if let Some(rest) = text.strip_prefix("ansi256(") {
            let (index, rest) = component(rest)?;
            return closes(rest).then_some(Color::Ansi256(index));
        }
        if let Some(rest) = text.strip_prefix("rgb(") {
            let (red, rest) = component(rest)?;
            let (green, rest) = component(rest.strip_prefix(',')?)?;
            let (blue, rest) = component(rest.strip_prefix(',')?)?;
            return closes(rest).then_some(Color::Rgb(red, green, blue));
        }
        None
    }

    /// chalk's hex reading: the first run of six hex digits, or failing that three (each
    /// doubled), anywhere in the text; black when there is none.
    fn loose_hex(text: &str) -> Color {
        let bytes = text.as_bytes();
        let run = |start: usize, length: usize| {
            bytes
                .get(start..start + length)
                .filter(|run| run.iter().all(u8::is_ascii_hexdigit))
        };
        let nibble = |byte: u8| (byte as char).to_digit(16).unwrap_or(0) as u8;
        for start in 0..bytes.len() {
            if let Some(run) = run(start, 6) {
                let channel = |index: usize| nibble(run[index]) << 4 | nibble(run[index + 1]);
                return Color::Rgb(channel(0), channel(2), channel(4));
            }
            if let Some(run) = run(start, 3) {
                let channel = |index: usize| nibble(run[index]) * 17;
                return Color::Rgb(channel(0), channel(1), channel(2));
            }
        }
        Color::Rgb(0, 0, 0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
}

impl Style {
    pub const PLAIN: Style = Style {
        fg: None,
        bg: None,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        strikethrough: false,
        inverse: false,
    };

    pub fn fg(color: Color) -> Style {
        Style {
            fg: Some(color),
            ..Style::PLAIN
        }
    }

    pub fn is_plain(&self) -> bool {
        *self == Style::PLAIN
    }
}

/// Text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

/// One terminal line. It must not contain line breaks or escape sequences.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub runs: Vec<Run>,
}

impl Line {
    pub fn new() -> Line {
        Line::default()
    }

    pub fn plain(text: impl Into<String>) -> Line {
        Line {
            runs: vec![Run {
                text: text.into(),
                style: Style::PLAIN,
            }],
        }
    }

    /// Appends text, merging it into the previous run when the style is unchanged.
    pub fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        match self.runs.last_mut() {
            Some(last) if last.style == style => last.text.push_str(text),
            _ => self.runs.push(Run {
                text: text.to_string(),
                style,
            }),
        }
    }

    /// Columns the line occupies.
    pub fn width(&self) -> usize {
        self.runs.iter().map(|run| width(&run.text)).sum()
    }

    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}
