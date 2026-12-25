//! The browser behind the `browser_*` tools, in a process of its own that Ubume starts and
//! ends. References: `bin/ubume-browser-{worker,backend,proxy}.js`, and Playwright for what it
//! does with Chromium.
//!
//! - [`worker`] answers Ubume over standard input and output.
//! - [`manager`] keeps one Chromium per session and carries out the tools.
//! - [`proxy`] is the only way out of Chromium: every request of a page goes through it.
//! - [`page`] is the script that looks into a page.

pub mod engine;
pub mod manager;
pub mod page;
pub mod proxy;
pub mod worker;

use std::process::ExitCode;
use std::sync::Arc;

use ubume_core::Host;
use ubume_core::attachments::{ImageLimits, save_image};
use ubume_core::provider_runtime::types::ImageMediaType;

/// What a screenshot may be, before and after it is made smaller.
fn screenshot_limits() -> ImageLimits {
    ImageLimits {
        max_image_bytes: 4 * 1024 * 1024,
        normalized_max_pixels: 2048 * 2048,
        normalized_max_dimension: 2048,
        normalized_max_bytes: 4 * 1024 * 1024,
        ..ImageLimits::default()
    }
}

/// Runs the browser worker on standard input and output until Ubume ends it.
pub fn run_worker() -> ExitCode {
    let save = |folder: &str, picture: &[u8]| {
        let (kind, name) = (ImageMediaType::Png, Some("browser-screenshot.png"));
        save_image(folder, picture, kind, name, &screenshot_limits())
    };
    worker::run(manager::make(Host::current(), Arc::new(save)))
}
