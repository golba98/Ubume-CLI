//! Which image protocol draws the startup logo. A choice never authorizes a terminal
//! capability that was not confirmed by a positive reply. A port of
//! `src/core/terminal/logoRenderer.ts`.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::config::settings::StartupLogoRendering;

crate::string_enum! {
    /// The protocol that actually draws the logo.
    pub enum LogoBackend {
        Kitty = "kitty",
        Iterm2 = "iterm2",
        Sixel = "sixel",
        Solid = "solid",
    }
}

/// What the terminal confirmed it can do, from its replies to the startup queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphicsCapabilities {
    /// The kitty graphics protocol answered a query.
    pub kitty: bool,
    /// Kitty is new enough (0.28 or later) for Unicode placeholder placements.
    pub unicode_placement: bool,
    /// The iTerm2 inline image protocol is available.
    pub iterm2: bool,
    /// The terminal reported sixel support in its device attributes.
    pub sixel: bool,
    /// Pixel width of one cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_width: Option<u32>,
    /// Pixel height of one cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_height: Option<u32>,
    /// The terminal's background as `#rrggbb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// The terminal's XTVERSION identity, such as `kitty(0.47.1)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// Output passes through a multiplexer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplexed: Option<bool>,
    /// Set after an image could not be prepared; images stay off for the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster_failed: Option<bool>,
}

/// Capabilities before any reply: nothing confirmed.
pub const NO_GRAPHICS: GraphicsCapabilities = GraphicsCapabilities {
    kitty: false,
    unicode_placement: false,
    iterm2: false,
    sixel: false,
    cell_width: None,
    cell_height: None,
    background: None,
    identity: None,
    multiplexed: None,
    raster_failed: None,
};

/// Terminals whose image erasure was verified for row placements.
static ROW_PLACEMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?i-u:WezTerm|iTerm2)(?:[ (]|$)")
        .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});

/// The backend that draws the logo for a saved choice and the confirmed capabilities.
pub fn effective_logo_renderer(
    requested: StartupLogoRendering,
    caps: &GraphicsCapabilities,
) -> LogoBackend {
    if requested == StartupLogoRendering::Solid || caps.raster_failed == Some(true) {
        return LogoBackend::Solid;
    }
    let sized = caps.cell_width.is_some_and(|width| width != 0)
        && caps.cell_height.is_some_and(|height| height != 0);
    // Protocol support alone does not establish that text erasure removes images.
    // WezTerm was exercised end-to-end; iTerm2 uses its native inline-cell contract.
    // Unknown hosts stay safe.
    let row_placement = ROW_PLACEMENT.is_match(caps.identity.as_deref().unwrap_or(""));
    let multiplexed = caps.multiplexed == Some(true);
    let has_background = caps
        .background
        .as_deref()
        .is_some_and(|background| !background.is_empty());
    let kitty = caps.kitty && caps.unicode_placement;
    let iterm2 = caps.iterm2 && row_placement && sized && !multiplexed;
    let sixel = caps.sixel && row_placement && sized && has_background && !multiplexed;
    let available = |backend: LogoBackend| match backend {
        LogoBackend::Kitty => kitty,
        LogoBackend::Iterm2 => iterm2,
        LogoBackend::Sixel => sixel,
        LogoBackend::Solid => false,
    };
    let as_backend = match requested {
        StartupLogoRendering::Kitty => Some(LogoBackend::Kitty),
        StartupLogoRendering::Iterm2 => Some(LogoBackend::Iterm2),
        StartupLogoRendering::Sixel => Some(LogoBackend::Sixel),
        StartupLogoRendering::Auto | StartupLogoRendering::Solid => None,
    };
    if let Some(backend) = as_backend
        && available(backend)
    {
        return backend;
    }
    [LogoBackend::Kitty, LogoBackend::Iterm2, LogoBackend::Sixel]
        .into_iter()
        .find(|backend| available(*backend))
        .unwrap_or(LogoBackend::Solid)
}

/// How the logo moves: eased for images, stepped for solid text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogoMotion {
    /// Solid half-block cells.
    Stepped,
    /// A graphical protocol.
    Eased,
}

/// The renderer decision with the reason a requested choice was not honoured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResolvedLogoRenderer {
    /// The saved choice.
    pub requested: StartupLogoRendering,
    /// What draws the logo.
    pub backend: LogoBackend,
    /// How it moves.
    pub motion: LogoMotion,
    /// Why the result differs from the choice, if it does.
    pub reason: Option<&'static str>,
}

/// The renderer for a choice, capabilities and color depth, with the reason for any fallback.
pub fn resolve_logo_renderer(
    requested: StartupLogoRendering,
    caps: &GraphicsCapabilities,
    true_color: bool,
) -> ResolvedLogoRenderer {
    // Ink's RGB marker identifies the asset; color quantization changes its identity.
    let backend = if true_color {
        effective_logo_renderer(requested, caps)
    } else {
        LogoBackend::Solid
    };
    let fallback = requested != StartupLogoRendering::Auto && requested.id() != backend.id();
    let not_solid = requested != StartupLogoRendering::Solid;
    let reason = if !true_color && not_solid {
        Some("Reduced colors")
    } else if caps.raster_failed == Some(true) && not_solid {
        Some("Image rendering failed")
    } else if fallback {
        Some("Selected protocol unavailable")
    } else if backend == LogoBackend::Solid && not_solid {
        Some("Graphics unconfirmed")
    } else {
        None
    };
    ResolvedLogoRenderer {
        requested,
        backend,
        motion: if backend == LogoBackend::Solid {
            LogoMotion::Stepped
        } else {
            LogoMotion::Eased
        },
        reason,
    }
}

/// The line the Logo Rendering panel shows: the backend's name and any fallback reason.
pub fn logo_renderer_status(
    requested: StartupLogoRendering,
    caps: &GraphicsCapabilities,
    true_color: bool,
) -> String {
    let result = resolve_logo_renderer(requested, caps, true_color);
    let label = match result.backend {
        LogoBackend::Kitty => "Kitty Graphics",
        LogoBackend::Iterm2 => "iTerm2 Images",
        LogoBackend::Sixel => "Sixel",
        LogoBackend::Solid => "Solid Text",
    };
    match result.reason {
        Some(reason) => format!("{label} — {reason}"),
        None => label.to_string(),
    }
}
