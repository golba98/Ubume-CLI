//! Chooses whether the startup logo is drawn as a terminal image and keeps that image
//! prepared: a port of the reference's `useStartupLogoGraphic` hook
//! (`src/ui/render/useStartupLogoGraphic.ts`) as a state machine.
//!
//! The caller passes the hook's inputs to [`StartupLogoGraphic::update`] on every render,
//! together with the output's [`StartupGraphicsChannel`] when one is registered. The update
//! runs the reference's effects whose inputs changed and returns their work: a capability
//! query to write, an image to prepare and the animation frames to prepare ahead. Preparing
//! is the caller's (it is slow, so it may run elsewhere); each finished image goes back
//! through [`StartupLogoGraphic::complete`], which ignores work that was superseded. The
//! image to draw is [`StartupLogoGraphic::image_id`]; `None` draws the solid text logo.

use ubume_core::config::settings::StartupLogoRendering;
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
use ubume_core::terminal::startup_graphics::{
    LogoBackend, StartupGraphicsChannel, effective_logo_renderer,
};
use ubume_text::js;

use super::startup_animation::{
    STARTUP_LOGO_FRAMES, StartupLogoAnimationFrame, final_startup_logo_frame,
};
use super::startup_logo_asset::{LogoColors, is_svg_logo_color, startup_logo_svg};
use super::startup_logo_raster::{LogoRaster, LogoRasterOptions, RasterBackend, RasterError};
use super::use_startup_graphics_capabilities::startup_graphics_capabilities;
use crate::theme::{Theme, ThemeToken};

/// One render's inputs.
#[derive(Debug, Clone, Copy)]
pub struct LogoGraphicInputs<'a> {
    /// The animation frame shown.
    pub frame: &'static StartupLogoAnimationFrame,
    /// The saved logo rendering choice.
    pub requested: StartupLogoRendering,
    /// Images may be used at all.
    pub enabled: bool,
    /// The cell region the logo fills.
    pub size: LogoCellSize,
    /// A resize is settling: nothing new is prepared until it ends.
    pub paused: bool,
    /// The active theme.
    pub theme: &'a Theme,
    /// Bits of color the output renders, `None` when it cannot tell.
    pub color_depth: Option<u32>,
}

/// An image to prepare, with [`StartupLogoRasterizer`](super::startup_logo_raster::StartupLogoRasterizer)
/// or an equivalent, and hand back to [`StartupLogoGraphic::complete`].
#[derive(Debug, Clone, PartialEq)]
pub struct LogoRasterRequest {
    /// Identifies the request when it completes.
    pub token: u64,
    /// The SVG document.
    pub svg: String,
    /// How to prepare it.
    pub options: LogoRasterOptions,
}

/// The animation frames to prepare ahead, one after another, so later frames are cached
/// before they are shown. Nothing is drawn or sent; failures are ignored. Stop once
/// [`StartupLogoGraphic::warming`] no longer reports the token.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoWarmRequest {
    /// Identifies the request while it is current.
    pub token: u64,
    /// One SVG document per animation frame, in order.
    pub svgs: Vec<String>,
    /// How to prepare them.
    pub options: LogoRasterOptions,
}

/// The work one update started.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogoGraphicUpdate {
    /// The capability query to write to the terminal.
    pub query: Option<String>,
    /// The image to prepare.
    pub raster: Option<LogoRasterRequest>,
    /// The frames to prepare ahead.
    pub warm: Option<LogoWarmRequest>,
}

/// The image staged for the latest region.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asset {
    backend: LogoBackend,
    geometry: String,
    id: u32,
}

/// What the probe effect depends on.
#[derive(Debug, Clone, PartialEq)]
struct ProbeDeps {
    channel: bool,
    enabled: bool,
    requested: StartupLogoRendering,
}

/// What the preparation options are recomputed from.
#[derive(Debug, Clone, PartialEq)]
struct OptionsDeps {
    backend: LogoBackend,
    cell_width: Option<u32>,
    cell_height: Option<u32>,
    background: Option<String>,
    theme_background: Option<String>,
    size: LogoCellSize,
}

/// What the preparation effect depends on.
#[derive(Debug, Clone, PartialEq)]
struct RasterDeps {
    channel: bool,
    graphical: bool,
    svg: String,
    options: OptionsDeps,
    geometry: String,
    paused: bool,
}

/// What the warming effect depends on.
#[derive(Debug, Clone, PartialEq)]
struct WarmDeps {
    graphical: bool,
    paused: bool,
    animating: bool,
    options: OptionsDeps,
    colors: LogoColors,
}

/// A preparation in flight.
#[derive(Debug, Clone, PartialEq)]
struct Pending {
    token: u64,
    backend: LogoBackend,
    geometry: String,
    size: LogoCellSize,
}

/// The hook's state.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupLogoGraphic {
    warm_frames: bool,
    next_token: u64,
    probe_deps: Option<ProbeDeps>,
    raster_deps: Option<RasterDeps>,
    warm_deps: Option<WarmDeps>,
    pending: Option<Pending>,
    warming: Option<u64>,
    asset: Option<Asset>,
    /// The last render's backend and geometry when it may draw an image.
    shown: Option<(LogoBackend, String)>,
    mounted: bool,
}

fn raster_backend(backend: LogoBackend) -> RasterBackend {
    match backend {
        LogoBackend::Iterm2 => RasterBackend::Iterm2,
        LogoBackend::Sixel => RasterBackend::Sixel,
        LogoBackend::Kitty | LogoBackend::Solid => RasterBackend::Kitty,
    }
}

impl StartupLogoGraphic {
    /// A mounted hook. `warm_frames` prepares the animation frames ahead; the reference does
    /// so only with its own rasterizer, whose cache keeps them.
    pub fn new(warm_frames: bool) -> StartupLogoGraphic {
        StartupLogoGraphic {
            warm_frames,
            next_token: 0,
            probe_deps: None,
            raster_deps: None,
            warm_deps: None,
            pending: None,
            warming: None,
            asset: None,
            shown: None,
            mounted: true,
        }
    }

    fn token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }

    /// Renders with `inputs` and runs the effects whose inputs changed.
    pub fn update(
        &mut self,
        inputs: &LogoGraphicInputs<'_>,
        channel: Option<&mut StartupGraphicsChannel>,
    ) -> LogoGraphicUpdate {
        let mut update = LogoGraphicUpdate::default();
        if !self.mounted {
            return update;
        }
        let view = startup_graphics_capabilities(channel.as_deref(), inputs.color_depth);
        let caps = &view.capabilities;
        let theme = inputs.theme;
        let color = |token| theme.raw(token).map(str::to_string);
        let (primary, secondary, text) = (
            color(ThemeToken::LogoPrimary),
            color(ThemeToken::LogoSecondary),
            color(ThemeToken::Text),
        );
        let colors = LogoColors {
            primary: primary.clone().unwrap_or_default(),
            secondary: secondary.clone().unwrap_or_default(),
            highlight: text.clone().unwrap_or_default(),
        };
        let svg = startup_logo_svg(inputs.frame.pose, &colors, inputs.frame.impact);
        let backend = effective_logo_renderer(inputs.requested, caps);
        let options_deps = OptionsDeps {
            backend,
            cell_width: caps.cell_width,
            cell_height: caps.cell_height,
            background: caps.background.clone(),
            theme_background: color(ThemeToken::Bg),
            size: inputs.size,
        };
        let options = LogoRasterOptions {
            backend: raster_backend(backend),
            cell_width: caps.cell_width.map_or(10.0, f64::from),
            cell_height: caps.cell_height.map_or(24.0, f64::from),
            background: caps
                .background
                .clone()
                .or_else(|| color(ThemeToken::Bg))
                .unwrap_or_default(),
            size: Some(inputs.size),
        };
        // Pixel metrics and the cell region both identify an image: one prepared for a
        // stale size must never be placed into a differently sized region.
        let geometry = format!(
            "{}x{}:{}x{}",
            js::number_to_string(options.cell_width),
            js::number_to_string(options.cell_height),
            inputs.size.columns,
            inputs.size.rows
        );
        // The image id travels as an RGB foreground; quantizing it would address a different
        // image. Reduced-color terminals keep the theme-colored solid logo.
        let graphical = inputs.enabled
            && view.true_color
            && [&primary, &secondary, &text]
                .iter()
                .all(|value| value.as_deref().is_some_and(is_svg_logo_color))
            && backend != LogoBackend::Solid;
        let has_channel = channel.is_some();
        self.shown = graphical.then(|| (backend, geometry.clone()));

        let probe_deps = ProbeDeps {
            channel: has_channel,
            enabled: inputs.enabled,
            requested: inputs.requested,
        };
        if self.probe_deps.as_ref() != Some(&probe_deps) {
            if inputs.enabled
                && inputs.requested != StartupLogoRendering::Solid
                && let Some(channel) = channel
            {
                update.query = channel.probe(false);
            }
            self.probe_deps = Some(probe_deps);
        }

        let raster_deps = RasterDeps {
            channel: has_channel,
            graphical,
            svg: svg.clone(),
            options: options_deps.clone(),
            geometry: geometry.clone(),
            paused: inputs.paused,
        };
        if self.raster_deps.as_ref() != Some(&raster_deps) {
            self.pending = None;
            if graphical && has_channel && !inputs.paused {
                let token = self.token();
                self.pending = Some(Pending {
                    token,
                    backend,
                    geometry,
                    size: inputs.size,
                });
                update.raster = Some(LogoRasterRequest {
                    token,
                    svg,
                    options: options.clone(),
                });
            }
            self.raster_deps = Some(raster_deps);
        }

        // Frames are prepared ahead only while the animation runs; afterwards a resize needs
        // just the final frame at its new size.
        let animating = inputs.frame.index != final_startup_logo_frame().index;
        let warm_deps = WarmDeps {
            graphical,
            paused: inputs.paused,
            animating,
            options: options_deps,
            colors: LogoColors {
                primary: primary.unwrap_or_default(),
                secondary: secondary.unwrap_or_default(),
                highlight: text.unwrap_or_default(),
            },
        };
        if self.warm_deps.as_ref() != Some(&warm_deps) {
            self.warming = None;
            if graphical && animating && !inputs.paused && self.warm_frames {
                let token = self.token();
                self.warming = Some(token);
                update.warm = Some(LogoWarmRequest {
                    token,
                    svgs: STARTUP_LOGO_FRAMES
                        .iter()
                        .map(|frame| startup_logo_svg(frame.pose, &colors, frame.impact))
                        .collect(),
                    options,
                });
            }
            self.warm_deps = Some(warm_deps);
        }
        update
    }

    /// Hands back a prepared image. A current result is staged on the channel and shown;
    /// a failure (or an image the channel refuses) latches the solid logo for the session,
    /// because preparing a fixed vector fails the same way every time. Returns whether the
    /// shown image may have changed, so the caller renders again.
    pub fn complete(
        &mut self,
        token: u64,
        result: Result<LogoRaster, RasterError>,
        channel: &mut StartupGraphicsChannel,
    ) -> bool {
        let Some(pending) = self
            .pending
            .as_ref()
            .filter(|pending| pending.token == token)
        else {
            return false;
        };
        if !self.mounted {
            return false;
        }
        let staged = result
            .map_err(|error| error.to_string())
            .and_then(|raster| {
                channel
                    .stage(raster.id, raster.png, raster.tiles, pending.size)
                    .map(|()| raster.id)
            });
        let asset = match staged {
            Ok(id) => Some(Asset {
                backend: pending.backend,
                geometry: pending.geometry.clone(),
                id,
            }),
            Err(_) => {
                channel.report_raster_failure();
                None
            }
        };
        self.pending = None;
        self.asset = asset;
        true
    }

    /// Whether a warming request is still wanted.
    pub fn warming(&self, token: u64) -> bool {
        self.mounted && self.warming == Some(token)
    }

    /// The image the last render draws, `None` for the solid text logo. While a new image is
    /// prepared the previous one stays, as long as it was made for the same backend and
    /// region, so recoloring never flashes the solid logo.
    pub fn image_id(&self) -> Option<u32> {
        let (backend, geometry) = self.shown.as_ref()?;
        self.asset
            .as_ref()
            .filter(|asset| asset.backend == *backend && asset.geometry == *geometry)
            .map(|asset| asset.id)
    }

    /// Unmounts: every request in flight is abandoned.
    pub fn unmount(&mut self) {
        self.mounted = false;
        self.pending = None;
        self.warming = None;
    }
}
