//! Terminal output for Ubume: styled lines, color-depth detection, escape sequences and the
//! line-oriented renderer that owns the screen.

mod capability;
pub mod chunk;
pub mod color;
mod render;
mod resize;
pub mod seq;
mod style;
pub mod sys;

pub use capability::{Capability, CapabilityReason, terminal_capability};
pub use color::{ColorDepth, ColorProfile, EnvVars, stream_color_bits};
pub use render::{Clear, Frame, LIVE_THROTTLE, RenderOptions, Renderer};
pub use resize::{RESIZE_INTERVAL, ResizeCoalescer};
pub use style::{Color, Line, Run, Style};
pub mod input;
