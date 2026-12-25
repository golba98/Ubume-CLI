//! Preparing the startup logo's images on other threads and handing them to the
//! [`StartupLogoGraphic`] that asked. The transcript has one; the panel that previews logo
//! styles has its own. They share the rasterizer, which keeps what it made.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ubume_ui::render::startup_logo_raster::{LogoRaster, RasterError, StartupLogoRasterizer};
use ubume_ui::render::use_startup_logo_graphic::{
    LogoGraphicInputs, LogoGraphicUpdate, StartupLogoGraphic,
};

use super::App;
use crate::runtime::event_loop::Cx;

/// The rasterizer, shared with the threads that use it.
pub type SharedRasterizer = Arc<Mutex<StartupLogoRasterizer>>;

/// One logo that may be drawn as an image.
pub struct LogoImage {
    graphic: StartupLogoGraphic,
    /// The frames being prepared ahead, for the thread doing it; 0 stops it.
    warming: Arc<AtomicU64>,
}

impl Default for LogoImage {
    fn default() -> Self {
        LogoImage {
            graphic: StartupLogoGraphic::new(true),
            warming: Arc::default(),
        }
    }
}

impl LogoImage {
    /// The image to draw; `None` draws the logo as text.
    pub fn id(&self) -> Option<u32> {
        self.graphic.image_id()
    }

    /// Takes one drawing's inputs and starts the work they ask for. `logo` finds this logo in
    /// the application when the work is done.
    pub fn update(
        &mut self,
        inputs: &LogoGraphicInputs<'_>,
        rasterizer: &SharedRasterizer,
        cx: &mut Cx<App>,
        logo: fn(&mut App) -> &mut LogoImage,
    ) {
        let channel = cx.terminal.graphics().cloned();
        let work = match &channel {
            Some(channel) => self
                .graphic
                .update(inputs, Some(&mut *channel.borrow_mut())),
            None => self.graphic.update(inputs, None),
        };
        let warming = &self.warming;
        let graphic = &self.graphic;
        let wanted = |token| graphic.warming(token);
        start(
            work,
            rasterizer,
            warming,
            wanted,
            cx,
            move |app, cx, done| {
                let Some(channel) = cx.terminal.graphics().cloned() else {
                    return;
                };
                let graphic = &mut logo(app).graphic;
                if graphic.complete(done.token, done.image, &mut channel.borrow_mut()) {
                    app.redraw_transcript();
                }
            },
        );
    }

    /// Gives up everything under way, when the logo leaves the screen for good.
    pub fn unmount(&mut self) {
        self.graphic.unmount();
        self.warming.store(0, Ordering::Relaxed);
    }
}

/// An image that was asked for, or why there is none.
pub struct Rasterized {
    /// The request's.
    pub token: u64,
    pub image: Result<LogoRaster, RasterError>,
}

/// Starts what a logo's update asks for: the terminal query, the image and the frames ahead,
/// the last two on other threads. `warming` holds the request whose frames are being prepared
/// and `still_wanted` says whether the logo wants a request's frames still. `done` gets the
/// image.
pub fn start(
    work: LogoGraphicUpdate,
    rasterizer: &SharedRasterizer,
    warming: &Arc<AtomicU64>,
    still_wanted: impl FnOnce(u64) -> bool,
    cx: &mut Cx<App>,
    done: impl FnOnce(&mut App, &mut Cx<App>, Rasterized) + 'static,
) {
    if let Some(query) = work.query
        && cx.terminal.ask_graphics(&query, cx.now()).is_err()
    {
        return;
    }
    if let Some(request) = work.raster {
        let rasterizer = Arc::clone(rasterizer);
        let token = request.token;
        cx.spawn(
            "logo-image",
            move || {
                let mut rasterizer = rasterizer.lock().unwrap_or_else(PoisonError::into_inner);
                rasterizer.rasterize(&request.svg, &request.options)
            },
            move |app, cx, image| done(app, cx, Rasterized { token, image }),
        );
    }
    let current = warming.load(Ordering::Relaxed);
    if current != 0 && !still_wanted(current) {
        warming.store(0, Ordering::Relaxed);
    }
    if let Some(request) = work.warm {
        warming.store(request.token, Ordering::Relaxed);
        let wanted = Arc::clone(warming);
        let rasterizer = Arc::clone(rasterizer);
        cx.spawn(
            "logo-frames",
            move || {
                for svg in &request.svgs {
                    if wanted.load(Ordering::Relaxed) != request.token {
                        break;
                    }
                    let mut rasterizer = rasterizer.lock().unwrap_or_else(PoisonError::into_inner);
                    // Only fills the cache: the frame reports its own failure when shown.
                    let _ = rasterizer.rasterize(svg, &request.options);
                }
            },
            |_, _, ()| {},
        );
    }
}
