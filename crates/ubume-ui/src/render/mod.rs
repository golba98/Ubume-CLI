//! The text and output pipeline: markdown, diffs, logo and runtime display.

pub mod diff_renderer;
pub mod logo_variants;
pub mod markdown;
pub mod markdown_cache;
pub mod markdown_parser;
pub mod output_pipeline;
pub mod responsive_header;
pub mod runtime_display;
pub mod startup_animation;
pub mod startup_graphic_row;
pub mod startup_header_usage;
pub mod startup_logo_asset;
pub mod startup_logo_layout;
pub mod startup_logo_raster;
pub mod terminal_answer_format;
pub mod use_startup_graphics_capabilities;
pub mod use_startup_logo_animation;
pub mod use_startup_logo_graphic;
pub mod wordmark_art;
