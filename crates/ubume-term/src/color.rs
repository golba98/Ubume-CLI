//! Color-depth detection and SGR encoding.
//!
//! The reference decides color depth twice, with different rules. Transcript rows use
//! `measuredColorDepth` (built on the runtime's `tty.WriteStream#getColorDepth`); text drawn
//! through Ink uses chalk's level. They can disagree, for example inside tmux, so both are
//! ported and the UI applies each where the reference does.

use std::collections::{BTreeMap, HashMap};

use crate::style::{Color, Line, Style};

/// Read access to environment variables.
pub trait EnvVars {
    fn var(&self, name: &str) -> Option<&str>;

    fn has(&self, name: &str) -> bool {
        self.var(name).is_some()
    }

    /// Set and not empty: a JavaScript truthiness test on the variable.
    fn truthy(&self, name: &str) -> bool {
        self.var(name).is_some_and(|value| !value.is_empty())
    }
}

impl EnvVars for HashMap<String, String> {
    fn var(&self, name: &str) -> Option<&str> {
        self.get(name).map(String::as_str)
    }
}

impl EnvVars for BTreeMap<String, String> {
    fn var(&self, name: &str) -> Option<&str> {
        self.get(name).map(String::as_str)
    }
}

/// How many colors the terminal is assumed to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ColorDepth {
    /// No color and no text attributes.
    None,
    /// The 16 basic colors.
    Ansi16,
    /// The 256-color palette.
    Ansi256,
    /// 24-bit color.
    TrueColor,
}

impl ColorDepth {
    fn from_bits(bits: u8) -> ColorDepth {
        match bits {
            24.. => ColorDepth::TrueColor,
            8..=23 => ColorDepth::Ansi256,
            4..=7 => ColorDepth::Ansi16,
            _ => ColorDepth::None,
        }
    }

    /// chalk's level: 0 none, 1 basic, 2 256 colors, 3 truecolor.
    pub fn from_chalk_level(level: u8) -> ColorDepth {
        match level {
            0 => ColorDepth::None,
            1 => ColorDepth::Ansi16,
            2 => ColorDepth::Ansi256,
            _ => ColorDepth::TrueColor,
        }
    }
}

/// `^(9\.(0*[1-9]\d*)\.|\d{2,}\.)`: TeamCity 9.1 and later.
fn teamcity_supports_color(version: &str) -> bool {
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let leading = digits(version);
    if leading >= 2 && version[leading..].starts_with('.') {
        return true;
    }
    let Some(minor) = version.strip_prefix("9.") else {
        return false;
    };
    let length = digits(minor);
    length > 0
        && minor[..length].bytes().any(|digit| digit != b'0')
        && minor[length..].starts_with('.')
}

/// `tty.WriteStream.prototype.getColorDepth(env)`: 1, 4, 8 or 24. On Windows it goes by the
/// version of the system, as [`chalk_level`] does.
pub fn stream_color_bits(env: &impl EnvVars, windows: bool) -> u8 {
    if let Some(forced) = env.var("FORCE_COLOR") {
        return match forced {
            "" | "1" | "true" => 4,
            "2" => 8,
            "3" => 24,
            _ => 1,
        };
    }
    if env.truthy("NODE_DISABLE_COLORS")
        || env.truthy("NO_COLOR")
        || env.var("TERM") == Some("dumb")
    {
        return 1;
    }
    if windows || env.truthy("TMUX") {
        return 24;
    }
    if env.has("TF_BUILD") && env.has("AGENT_NAME") {
        return 4;
    }
    if env.has("CI") {
        const CI_SERVICES: [(&str, u8); 8] = [
            ("APPVEYOR", 8),
            ("BUILDKITE", 8),
            ("CIRCLECI", 24),
            ("DRONE", 8),
            ("GITEA_ACTIONS", 24),
            ("GITHUB_ACTIONS", 24),
            ("GITLAB_CI", 8),
            ("TRAVIS", 8),
        ];
        if let Some((_, bits)) = CI_SERVICES.iter().find(|(name, _)| env.has(name)) {
            return *bits;
        }
        return if env.var("CI_NAME") == Some("codeship") {
            8
        } else {
            1
        };
    }
    if let Some(version) = env.var("TEAMCITY_VERSION") {
        return if teamcity_supports_color(version) {
            4
        } else {
            1
        };
    }
    match env.var("TERM_PROGRAM") {
        Some("iTerm.app") => {
            let old = env.var("TERM_PROGRAM_VERSION").is_none_or(|version| {
                version.is_empty() || matches!(version.as_bytes(), [b'0'..=b'2', b'.', ..])
            });
            return if old { 8 } else { 24 };
        }
        Some("HyperTerm" | "MacTerm" | "WezTerm" | "ghostty") => return 24,
        Some("Apple_Terminal") => return 8,
        _ => {}
    }
    if matches!(env.var("COLORTERM"), Some("truecolor" | "24bit")) {
        return 24;
    }
    if let Some(term) = env.var("TERM").filter(|term| !term.is_empty()) {
        if term.starts_with("xterm-256") {
            return 8;
        }
        let term = term.to_lowercase();
        match term.as_str() {
            "eterm" | "cons25" | "console" | "cygwin" | "dtterm" | "gnome" | "hurd" | "jfbterm"
            | "konsole" | "kterm" | "mlterm" | "putty" | "st" => return 4,
            "mosh" | "rxvt-unicode-24bit" | "terminator" | "xterm-kitty" => return 24,
            _ => {}
        }
        let console = term.strip_prefix("con").is_some_and(|rest| {
            let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            matches!(rest.as_bytes(), [b'x', b'0'..=b'9', ..])
        });
        if ["ansi", "color", "linux", "direct"]
            .iter()
            .any(|part| term.contains(part))
            || ["rxvt", "screen", "xterm", "vt100", "vt220"]
                .iter()
                .any(|prefix| term.starts_with(prefix))
            || console
        {
            return 4;
        }
    }
    if env.truthy("COLORTERM") {
        return 4;
    }
    1
}

/// `measuredColorDepth(stdout, env)`: the depth transcript rows are serialized at.
/// `stream_bits` is the stream's `getColorDepth(env)` when it has one.
pub fn measured_color_depth(
    env: &impl EnvVars,
    is_tty: bool,
    stream_bits: Option<u8>,
) -> ColorDepth {
    let forced = env.var("FORCE_COLOR");
    if matches!(forced, Some("0" | "false")) {
        return ColorDepth::None;
    }
    let minimum = match forced {
        None => 0,
        Some("3") => 24,
        Some("2") => 8,
        Some(_) => 4,
    };
    let term = env.var("TERM");
    if minimum == 0 && (env.has("NO_COLOR") || !is_tty || term == Some("dumb")) {
        return ColorDepth::None;
    }
    let detected = stream_bits.unwrap_or_else(|| {
        let truecolor = env.var("COLORTERM").is_some_and(|value| {
            value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
        });
        if truecolor {
            24
        } else if term.is_some_and(|term| term.contains("256color")) {
            8
        } else if term == Some("dumb") {
            0
        } else {
            4
        }
    });
    ColorDepth::from_bits(minimum.max(detected))
}

/// A `--flag` that appears before any `--` terminator.
fn has_flag(argv: &[String], flag: &str) -> bool {
    let wanted = format!("--{flag}");
    let Some(position) = argv.iter().position(|argument| *argument == wanted) else {
        return false;
    };
    argv.iter()
        .position(|argument| argument == "--")
        .is_none_or(|terminator| position < terminator)
}

/// `Number.parseInt(text, 10)`.
fn parse_int(text: &str) -> Option<i64> {
    let text = text.trim_start_matches(ubume_text::js::is_whitespace);
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let length = digits.bytes().take_while(u8::is_ascii_digit).count();
    if length == 0 {
        return None;
    }
    let value = digits[..length].parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { -value } else { value })
}

/// chalk 5.6.2's color level for stdout (its vendored supports-color). `argv` is the process's
/// arguments after the program name.
///
/// On Windows the variables say nothing: PowerShell and Windows Terminal set none of them. chalk
/// goes by the version there, which has 24-bit color since 2016. A console before that picks the
/// nearest color it has.
pub fn chalk_level(env: &impl EnvVars, argv: &[String], is_tty: bool, windows: bool) -> u8 {
    // `None` is "not forced"; `Some(None)` is a FORCE_COLOR that parses to NaN.
    let mut force: Option<Option<i64>> = if ["no-color", "no-colors", "color=false", "color=never"]
        .iter()
        .any(|flag| has_flag(argv, flag))
    {
        Some(Some(0))
    } else if ["color", "colors", "color=true", "color=always"]
        .iter()
        .any(|flag| has_flag(argv, flag))
    {
        Some(Some(1))
    } else {
        None
    };
    if let Some(value) = env.var("FORCE_COLOR") {
        force = Some(match value {
            "true" | "" => Some(1),
            "false" => Some(0),
            _ => parse_int(value).map(|level| level.min(3)),
        });
    }
    if force == Some(Some(0)) {
        return 0;
    }
    if ["color=16m", "color=full", "color=truecolor"]
        .iter()
        .any(|flag| has_flag(argv, flag))
    {
        return 3;
    }
    if has_flag(argv, "color=256") {
        return 2;
    }
    if env.has("TF_BUILD") && env.has("AGENT_NAME") {
        return 1;
    }
    if !is_tty && force.is_none() {
        return 0;
    }
    // `forceColor || 0`: NaN and an unset value both give 0.
    let minimum = force.flatten().unwrap_or(0).clamp(0, 3) as u8;
    let term = env.var("TERM");
    if term == Some("dumb") {
        return minimum;
    }
    if windows {
        return 3;
    }
    if env.has("CI") {
        if ["GITHUB_ACTIONS", "GITEA_ACTIONS", "CIRCLECI"]
            .iter()
            .any(|name| env.has(name))
        {
            return 3;
        }
        if ["TRAVIS", "APPVEYOR", "GITLAB_CI", "BUILDKITE", "DRONE"]
            .iter()
            .any(|name| env.has(name))
            || env.var("CI_NAME") == Some("codeship")
        {
            return 1;
        }
        return minimum;
    }
    if let Some(version) = env.var("TEAMCITY_VERSION") {
        return u8::from(teamcity_supports_color(version));
    }
    if env.var("COLORTERM") == Some("truecolor") {
        return 3;
    }
    if matches!(term, Some("xterm-kitty" | "xterm-ghostty" | "wezterm")) {
        return 3;
    }
    if let Some(program) = env.var("TERM_PROGRAM") {
        let major = env
            .var("TERM_PROGRAM_VERSION")
            .unwrap_or("")
            .split('.')
            .next()
            .and_then(parse_int);
        match program {
            "iTerm.app" => {
                return if major.is_some_and(|major| major >= 3) {
                    3
                } else {
                    2
                };
            }
            "Apple_Terminal" => return 2,
            _ => {}
        }
    }
    // An unset TERM is tested as the string "undefined", which matches neither pattern.
    let term = term.unwrap_or("undefined").to_ascii_lowercase();
    if term.ends_with("-256color") || term.ends_with("-256") {
        return 2;
    }
    if ["screen", "xterm", "vt100", "vt220", "rxvt"]
        .iter()
        .any(|prefix| term.starts_with(prefix))
        || ["color", "ansi", "cygwin", "linux"]
            .iter()
            .any(|part| term.contains(part))
    {
        return 1;
    }
    if env.has("COLORTERM") {
        return 1;
    }
    minimum
}

/// JavaScript `Math.round` for the non-negative values used here.
fn round(value: f64) -> u8 {
    (value + 0.5).floor() as u8
}

/// The 256-color palette index nearest an RGB color (ansi-styles `rgbToAnsi256`).
fn palette_index(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        return match r {
            0..=7 => 16,
            249..=255 => 231,
            _ => 232 + round((f64::from(r) - 8.0) / 247.0 * 24.0),
        };
    }
    let cube = |channel: u8| round(f64::from(channel) / 255.0 * 5.0);
    16 + 36 * cube(r) + 6 * cube(g) + cube(b)
}

/// The basic foreground code (30-37, 90-97) nearest a palette index (ansi-styles
/// `ansi256ToAnsi`).
fn basic_code(palette: u8) -> u8 {
    let channels: [f64; 3] = match palette {
        0..=7 => return 30 + palette,
        8..=15 => return 90 + (palette - 8),
        232.. => [(f64::from(palette - 232) * 10.0 + 8.0) / 255.0; 3],
        _ => {
            let cube = palette - 16;
            [
                f64::from(cube / 36) / 5.0,
                f64::from(cube % 36 / 6) / 5.0,
                f64::from(cube % 6) / 5.0,
            ]
        }
    };
    let maximum = channels.iter().copied().fold(0.0, f64::max);
    if maximum == 0.0 {
        return 30;
    }
    let bits = (round(channels[2]) << 2) | (round(channels[1]) << 1) | round(channels[0]);
    30 + bits + if maximum == 1.0 { 60 } else { 0 }
}

impl Color {
    /// The color a terminal of `depth` is sent in its place: a 24-bit color becomes the
    /// nearest palette entry or basic color when the terminal shows fewer. A palette index is
    /// written as it is at any depth, as chalk does. `None` when color is off.
    pub fn at_depth(self, depth: ColorDepth) -> Option<Color> {
        match (self, depth) {
            (_, ColorDepth::None) => None,
            (Color::Rgb(r, g, b), ColorDepth::Ansi256) => {
                Some(Color::Ansi256(palette_index(r, g, b)))
            }
            (Color::Rgb(r, g, b), ColorDepth::Ansi16) => {
                Some(Color::Ansi(basic_code(palette_index(r, g, b))))
            }
            _ => Some(self),
        }
    }
}

impl Style {
    /// This style as a terminal of `depth` can show it. With color off, attributes go too,
    /// as in the reference: text is written bare.
    pub fn at_depth(self, depth: ColorDepth) -> Style {
        if depth == ColorDepth::None {
            return Style::PLAIN;
        }
        Style {
            fg: self.fg.and_then(|color| color.at_depth(depth)),
            bg: self.bg.and_then(|color| color.at_depth(depth)),
            ..self
        }
    }
}

impl Line {
    /// This line as a terminal of `depth` can show it. The app applies each drawing path's
    /// own depth here; the renderer then writes colors as given.
    pub fn at_depth(&self, depth: ColorDepth) -> Line {
        Line {
            runs: self
                .runs
                .iter()
                .map(|run| crate::style::Run {
                    text: run.text.clone(),
                    style: run.style.at_depth(depth),
                })
                .collect(),
        }
    }
}

/// The two color depths the app draws with, one per drawing path of the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorProfile {
    /// For finished transcript rows.
    pub measured: ColorDepth,
    /// For everything else: the composer, status lines, panels and live rows.
    pub ink: ColorDepth,
}

impl ColorProfile {
    /// Detects both depths from the environment, the command line and the system.
    pub fn detect(
        env: &impl EnvVars,
        argv: &[String],
        stdout_is_tty: bool,
        windows: bool,
    ) -> ColorProfile {
        let stream_bits = stdout_is_tty.then(|| stream_color_bits(env, windows));
        ColorProfile {
            measured: measured_color_depth(env, stdout_is_tty, stream_bits),
            ink: ColorDepth::from_chalk_level(chalk_level(env, argv, stdout_is_tty, windows)),
        }
    }
}

/// SGR parameters selecting `color` as foreground or background at `depth`.
pub fn sgr_color(color: Color, background: bool, depth: ColorDepth) -> Option<String> {
    let offset = if background { 10 } else { 0 };
    Some(match color.at_depth(depth)? {
        Color::Ansi(code) => (code + offset).to_string(),
        Color::Ansi256(index) => format!("{};5;{index}", 38 + offset),
        Color::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", 38 + offset),
    })
}

/// SGR parameters for a whole style, in the reference's order. Empty when nothing applies.
pub fn sgr_parameters(style: &Style, depth: ColorDepth) -> String {
    if depth == ColorDepth::None {
        return String::new();
    }
    let attributes = [
        (style.bold, "1"),
        (style.dim, "2"),
        (style.italic, "3"),
        (style.underline, "4"),
        (style.inverse, "7"),
        (style.strikethrough, "9"),
    ];
    let mut codes: Vec<String> = Vec::new();
    codes.extend(style.fg.and_then(|color| sgr_color(color, false, depth)));
    codes.extend(style.bg.and_then(|color| sgr_color(color, true, depth)));
    codes.extend(
        attributes
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, code)| (*code).to_string()),
    );
    codes.join(";")
}

/// Appends a line's bytes: each styled run as `ESC[...m text ESC[0m`, as the reference's row
/// serializer writes them. With no color depth the text is written bare.
pub fn encode_line(line: &Line, depth: ColorDepth, out: &mut String) {
    for run in &line.runs {
        let parameters = sgr_parameters(&run.style, depth);
        if parameters.is_empty() {
            out.push_str(&run.text);
        } else {
            out.push_str("\u{1B}[");
            out.push_str(&parameters);
            out.push('m');
            out.push_str(&run.text);
            out.push_str("\u{1B}[0m");
        }
    }
}
