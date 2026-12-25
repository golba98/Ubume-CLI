//! A read-only view of what the terminal positively confirmed for startup images. A port of
//! the reference's `useStartupGraphicsCapabilities` hook
//! (`src/ui/render/useStartupGraphicsCapabilities.ts`) as a pure function: the reference
//! subscribes to the output stream's channel; here the caller reads it again whenever
//! [`StartupGraphicsChannel::revision`] moves.

use ubume_core::terminal::startup_graphics::{
    GraphicsCapabilities, NO_GRAPHICS, StartupGraphicsChannel,
};

/// The capabilities startup artwork may rely on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupGraphicsCapabilities {
    /// What the channel confirmed; nothing when the output has no channel.
    pub capabilities: GraphicsCapabilities,
    /// The output renders 24-bit color, which the image ids carried in placeholder
    /// foregrounds need.
    pub true_color: bool,
}

/// The capabilities for an output with `channel` (if one is registered) and `color_depth`
/// bits of color (`None` when the output cannot tell).
pub fn startup_graphics_capabilities(
    channel: Option<&StartupGraphicsChannel>,
    color_depth: Option<u32>,
) -> StartupGraphicsCapabilities {
    StartupGraphicsCapabilities {
        capabilities: channel.map_or(NO_GRAPHICS, |channel| channel.capabilities().clone()),
        true_color: color_depth.is_some_and(|depth| depth >= 24),
    }
}
