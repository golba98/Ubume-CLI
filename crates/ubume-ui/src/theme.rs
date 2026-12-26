//! Color themes: the eight built-in palettes and the user's custom overrides. A port of the
//! palettes and `resolveThemeByName` in the reference's `src/ui/theme.tsx`.
//!
//! A theme value is the color string exactly as configured. The reference reads it with two
//! different rules, so both are kept: [`Theme::measured`] for finished transcript rows (only
//! `#rrggbb` counts) and [`Theme::ink`] for everything else (names, `#hex`, `ansi256()`,
//! `rgb()`).

use std::sync::LazyLock;

use ubume_json::{Object, Value};
use ubume_term::Color;

/// A named color role in a theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeToken {
    Bg,
    Surface,
    SurfaceMuted,
    Border,
    BorderFocused,
    Accent,
    AccentMuted,
    Text,
    TextMuted,
    TextDim,
    Success,
    Warning,
    Error,
    Info,
    Command,
    Prompt,
    Model,
    Provider,
    Context,
    LogoPrimary,
    LogoSecondary,
    LogoShadow,
}

impl ThemeToken {
    pub const ALL: [ThemeToken; 22] = [
        ThemeToken::Bg,
        ThemeToken::Surface,
        ThemeToken::SurfaceMuted,
        ThemeToken::Border,
        ThemeToken::BorderFocused,
        ThemeToken::Accent,
        ThemeToken::AccentMuted,
        ThemeToken::Text,
        ThemeToken::TextMuted,
        ThemeToken::TextDim,
        ThemeToken::Success,
        ThemeToken::Warning,
        ThemeToken::Error,
        ThemeToken::Info,
        ThemeToken::Command,
        ThemeToken::Prompt,
        ThemeToken::Model,
        ThemeToken::Provider,
        ThemeToken::Context,
        ThemeToken::LogoPrimary,
        ThemeToken::LogoSecondary,
        ThemeToken::LogoShadow,
    ];

    /// The token's key in settings files.
    pub fn key(self) -> &'static str {
        match self {
            ThemeToken::Bg => "bg",
            ThemeToken::Surface => "surface",
            ThemeToken::SurfaceMuted => "surfaceMuted",
            ThemeToken::Border => "border",
            ThemeToken::BorderFocused => "borderFocused",
            ThemeToken::Accent => "accent",
            ThemeToken::AccentMuted => "accentMuted",
            ThemeToken::Text => "text",
            ThemeToken::TextMuted => "textMuted",
            ThemeToken::TextDim => "textDim",
            ThemeToken::Success => "success",
            ThemeToken::Warning => "warning",
            ThemeToken::Error => "error",
            ThemeToken::Info => "info",
            ThemeToken::Command => "command",
            ThemeToken::Prompt => "prompt",
            ThemeToken::Model => "model",
            ThemeToken::Provider => "provider",
            ThemeToken::Context => "context",
            ThemeToken::LogoPrimary => "logoPrimary",
            ThemeToken::LogoSecondary => "logoSecondary",
            ThemeToken::LogoShadow => "logoShadow",
        }
    }

    pub fn from_key(key: &str) -> Option<ThemeToken> {
        ThemeToken::ALL.into_iter().find(|token| token.key() == key)
    }
}

/// One palette. Values are in [`ThemeToken::ALL`] order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// The configured strings; `None` where a custom theme set something that is not text.
    raw: [Option<String>; 22],
    measured: [Option<Color>; 22],
    ink: [Option<Color>; 22],
}

impl Theme {
    fn from_raw(raw: [Option<String>; 22]) -> Theme {
        let measured = std::array::from_fn(|index| raw[index].as_deref().and_then(Color::hex));
        let ink = std::array::from_fn(|index| raw[index].as_deref().and_then(Color::ink));
        Theme { raw, measured, ink }
    }

    fn from_values(values: [&str; 22]) -> Theme {
        Theme::from_raw(values.map(|value| Some(value.to_string())))
    }

    /// The default palette; also the fallback for unknown names and the base for `custom`.
    pub fn dark() -> &'static Theme {
        &BUILT_IN[0].1
    }

    /// A built-in palette by its persisted name.
    pub fn built_in(name: &str) -> Option<&'static Theme> {
        BUILT_IN
            .iter()
            .find(|(id, _)| *id == name)
            .map(|(_, theme)| theme)
    }

    /// The names of the built-in palettes, in the reference's order.
    pub fn built_in_names() -> impl Iterator<Item = &'static str> {
        BUILT_IN.iter().map(|(id, _)| *id)
    }

    /// The palette for a persisted theme name. `custom` layers the user's overrides over the
    /// dark palette; unknown names fall back to dark.
    pub fn resolve(name: &str, custom: Option<&Object>) -> Theme {
        if name != "custom" {
            return Theme::built_in(name).unwrap_or(Theme::dark()).clone();
        }
        let mut raw = Theme::dark().raw.clone();
        for (key, value) in custom.into_iter().flatten() {
            if let Some(token) = ThemeToken::from_key(key) {
                raw[token as usize] = match value {
                    Value::String(text) => Some(text.clone()),
                    _ => None,
                };
            }
        }
        Theme::from_raw(raw)
    }

    /// The configured string for a token.
    pub fn raw(&self, token: ThemeToken) -> Option<&str> {
        self.raw[token as usize].as_deref()
    }

    /// The token's color in a finished transcript row.
    pub fn measured(&self, token: ThemeToken) -> Option<Color> {
        self.measured[token as usize]
    }

    /// The token's color anywhere else.
    pub fn ink(&self, token: ThemeToken) -> Option<Color> {
        self.ink[token as usize]
    }
}

static BUILT_IN: LazyLock<[(&str, Theme); 8]> = LazyLock::new(|| {
    [
        (
            "dark",
            Theme::from_values([
                "#0E0E10", "#18181B", "#111113", "#27272A", "#2DD4BF", "#10B981", "#059669",
                "#F4F4F5", "#A1A1AA", "#52525B", "#22C55E", "#F59E0B", "#EF4444", "#06B6D4",
                "#34D399", "#10B981", "#60A5FA", "#6EE7B7", "#67E8F9", "#34D399", "#10B981",
                "#064E3B",
            ]),
        ),
        (
            "purple",
            Theme::from_values([
                "#12101C", "#1B162E", "#151224", "#3B2C66", "#BB9AF7", "#BB9AF7", "#9D78E3",
                "#E2D9FA", "#9AA5CE", "#565F89", "#9ECE6A", "#E0AF68", "#F7768E", "#7AA2F7",
                "#BB9AF7", "#7DCFFF", "#89DDFF", "#B4F9F8", "#89DDFF", "#BB9AF7", "#7AA2F7",
                "#3B2C66",
            ]),
        ),
        (
            "mono",
            Theme::from_values([
                "#0F0F0F", "#1A1A1A", "#141414", "#333333", "#FAFAFA", "#FAFAFA", "#A3A3A3",
                "#F5F5F5", "#A3A3A3", "#525252", "#D4D4D4", "#A3A3A3", "#E5E5E5", "#8A8A8A",
                "#E5E5E5", "#D4D4D4", "#E5E5E5", "#A3A3A3", "#A3A3A3", "#FAFAFA", "#D4D4D4",
                "#525252",
            ]),
        ),
        (
            "black",
            Theme::from_values([
                "#000000", "#0D0D10", "#060608", "#242427", "#FAFAFA", "#F4F4F5", "#A1A1AA",
                "#FAFAFA", "#A1A1AA", "#52525B", "#10B981", "#F59E0B", "#EF4444", "#3B82F6",
                "#FAFAFA", "#D4D4D8", "#60A5FA", "#A7F3D0", "#67E8F9", "#FAFAFA", "#A1A1AA",
                "#52525B",
            ]),
        ),
        (
            "nordic",
            Theme::from_values([
                "#1E222A", "#2E3440", "#242933", "#3B4252", "#88C0D0", "#8FBCBB", "#81A1C1",
                "#ECEFF4", "#D8DEE9", "#4C566A", "#A3BE8C", "#EBCB8B", "#BF616A", "#5E81AC",
                "#88C0D0", "#88C0D0", "#81A1C1", "#8FBCBB", "#88C0D0", "#88C0D0", "#81A1C1",
                "#434C5E",
            ]),
        ),
        (
            "dracula",
            Theme::from_values([
                "#1E1F29", "#282A36", "#21222C", "#44475A", "#BD93F9", "#FF79C6", "#BF93F9",
                "#F8F8F2", "#BFBFBF", "#6272A4", "#50FA7B", "#F1FA8C", "#FF5555", "#8BE9FD",
                "#FF79C6", "#8BE9FD", "#BD93F9", "#8BE9FD", "#8BE9FD", "#BD93F9", "#FF79C6",
                "#44475A",
            ]),
        ),
        (
            "gruvbox",
            Theme::from_values([
                "#1D2021", "#282828", "#242424", "#3C3836", "#FABD2F", "#FABD2F", "#D79921",
                "#EBDBB2", "#A89984", "#665C54", "#B8BB26", "#FE8019", "#FB4934", "#83A598",
                "#FABD2F", "#83A598", "#83A598", "#8EC07C", "#83A598", "#FABD2F", "#B8BB26",
                "#504945",
            ]),
        ),
        (
            "ocean",
            Theme::from_values([
                "#030712", "#0F172A", "#0A0F1D", "#1E293B", "#38BDF8", "#0EA5E9", "#0284C7",
                "#F0F9FF", "#7DD3FC", "#0369A1", "#10B981", "#F59E0B", "#F43F5E", "#0EA5E9",
                "#0EA5E9", "#38BDF8", "#7DD3FC", "#38BDF8", "#38BDF8", "#0EA5E9", "#38BDF8",
                "#1E3A70",
            ]),
        ),
    ]
});

/// The theme in use and, while the theme picker is open, the one it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSelection {
    pub committed_theme: String,
    /// Shown instead of the committed theme, and never saved.
    pub preview_theme: Option<String>,
}

impl ThemeSelection {
    /// `theme` in use, with no preview.
    pub fn committed(theme: impl Into<String>) -> ThemeSelection {
        ThemeSelection {
            committed_theme: theme.into(),
            preview_theme: None,
        }
    }

    /// The theme to draw with now.
    pub fn displayed(&self) -> &str {
        self.preview_theme
            .as_deref()
            .unwrap_or(&self.committed_theme)
    }

    /// The same selection showing `theme` for the time being.
    pub fn previewing(&self, theme: impl Into<String>) -> ThemeSelection {
        ThemeSelection {
            committed_theme: self.committed_theme.clone(),
            preview_theme: Some(theme.into()),
        }
    }

    /// The selection without its preview.
    pub fn cancelled(&self) -> ThemeSelection {
        ThemeSelection::committed(self.committed_theme.clone())
    }
}
