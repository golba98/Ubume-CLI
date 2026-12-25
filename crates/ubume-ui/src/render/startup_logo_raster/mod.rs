//! Prepares the developer mark for the terminal image protocols: the vector is drawn to fill
//! a cell region without stretching, then encoded as one PNG (kitty), one PNG per cell row
//! (iTerm2) or one sixel image per cell row. Encoders return bytes; nothing here writes to
//! the terminal. A port of `src/ui/render/startupLogoRaster.ts`.
//!
//! The pixels are those of the reference's renderer, computed step for step: the load scale
//! and centered placement of its image pipeline, the SVG viewport fit, a polygon stroker
//! with square caps and miter joins in 24.8 fixed point, a scan converter sampling 256×15
//! points per pixel, 8-bit compositing of opaque colors and the conversion from
//! premultiplied alpha. Sixel images use the same k-d tree palette, box color matching and
//! four-neighbor dithering as the reference's encoder, so they are byte-identical.
//!
//! Three parts are translations of other projects' code, each in a file of its own under that
//! project's notice: [`stroke`] (cairo, LGPL-2.1 or MPL-1.1), [`scan`] (glitter-paths, as
//! shipped in cairo, MIT-style) and [`sixel`] (node-sixel and UPNG.js, MIT). The rest is this
//! project's own.

mod scan;
mod sixel;
mod stroke;

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use regex::Regex;
use ubume_core::shared::startup_logo_dimensions::{LogoCellSize, STARTUP_LOGO_BASE_SIZE};
use ubume_core::terminal::startup_graphics::image_base64;
use ubume_text::js;

/// The protocol a prepared image is encoded for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RasterBackend {
    /// One PNG for the whole region.
    Kitty,
    /// One inline PNG escape per cell row.
    Iterm2,
    /// One sixel image per cell row.
    Sixel,
}

/// What to prepare.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoRasterOptions {
    /// The protocol.
    pub backend: RasterBackend,
    /// Pixel width of one terminal cell.
    pub cell_width: f64,
    /// Pixel height of one terminal cell.
    pub cell_height: f64,
    /// The color sixel images are flattened onto, such as `#1e1e2e`.
    pub background: String,
    /// The cell region to fill; `None` is the base 12×3 region.
    pub size: Option<LogoCellSize>,
}

/// A prepared image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoRaster {
    /// The image id, also the RGB foreground of its kitty placeholders.
    pub id: u32,
    /// The whole region as a PNG.
    pub png: Arc<[u8]>,
    /// One escape per cell row for the inline protocols; `None` for kitty.
    pub tiles: Option<Vec<String>>,
}

/// Why an image could not be prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RasterError {
    /// The pixel region is not a positive whole number of pixels or is implausibly large.
    InvalidRegion(String),
    /// The document, the background color or an encoder failed.
    Failed(String),
}

impl RasterError {
    /// The message.
    pub fn message(&self) -> &str {
        match self {
            RasterError::InvalidRegion(message) | RasterError::Failed(message) => message,
        }
    }
}

impl fmt::Display for RasterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for RasterError {}

/// The prepared images kept for reuse are bounded to this many bytes.
pub const MAX_LOGO_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// At most this many prepared images are kept.
const MAX_LOGO_CACHE_ENTRIES: usize = 48;
/// Rejects implausible regions (bad cell metrics) before allocating pixel buffers.
const MAX_RASTER_PIXELS: f64 = 4096.0 * 2048.0;
/// Image ids stay within the 24-bit foreground color that names them.
const ID_SPACE: u32 = 0xffffff;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    svg: String,
    backend: RasterBackend,
    cell_width: String,
    cell_height: String,
    background: String,
    size: Option<LogoCellSize>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    raster: LogoRaster,
    bytes: usize,
}

/// Prepares images and keeps the latest ones: the same document and options return the same
/// image (and id) again. Ids are assigned in sequence from a starting point, so two sessions
/// in one terminal rarely share one.
#[derive(Debug, Clone)]
pub struct StartupLogoRasterizer {
    cache: IndexMap<CacheKey, CacheEntry>,
    next_id: u32,
}

impl StartupLogoRasterizer {
    /// A rasterizer whose first image id follows `seed` (taken in `1..0xffff00`).
    pub fn new(seed: u32) -> StartupLogoRasterizer {
        StartupLogoRasterizer {
            cache: IndexMap::new(),
            next_id: seed,
        }
    }

    /// A rasterizer whose ids start at a random point.
    pub fn with_random_ids() -> StartupLogoRasterizer {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(0);
        let random = hasher.finish();
        StartupLogoRasterizer::new(1 + (random % u64::from(0xffff00u32 - 1)) as u32)
    }

    /// How many prepared images are kept.
    pub fn cached_len(&self) -> usize {
        self.cache.len()
    }

    /// The bytes the kept images hold.
    pub fn cached_bytes(&self) -> usize {
        self.cache.values().map(|entry| entry.bytes).sum()
    }

    /// The image for an SVG document produced by
    /// [`startup_logo_svg`](super::startup_logo_asset::startup_logo_svg).
    pub fn rasterize(
        &mut self,
        svg: &str,
        options: &LogoRasterOptions,
    ) -> Result<LogoRaster, RasterError> {
        let key = CacheKey {
            svg: svg.to_string(),
            backend: options.backend,
            cell_width: js::number_to_string(options.cell_width),
            cell_height: js::number_to_string(options.cell_height),
            background: options.background.clone(),
            size: options.size,
        };
        if let Some(entry) = self.cache.get(&key) {
            return Ok(entry.raster.clone());
        }
        // A new entry counts from the moment it is requested, so it pushes the oldest out
        // even when preparing it fails.
        if self.cache.len() >= MAX_LOGO_CACHE_ENTRIES {
            self.cache.shift_remove_index(0);
        }
        let raster = self.prepare(svg, options)?;
        let bytes = raster.png.len()
            + raster
                .tiles
                .as_ref()
                .map_or(0, |tiles| tiles.iter().map(String::len).sum());
        self.cache.insert(
            key,
            CacheEntry {
                raster: raster.clone(),
                bytes,
            },
        );
        while self.cached_bytes() > MAX_LOGO_CACHE_BYTES {
            if self.cache.shift_remove_index(0).is_none() {
                break;
            }
        }
        Ok(raster)
    }

    fn prepare(
        &mut self,
        svg: &str,
        options: &LogoRasterOptions,
    ) -> Result<LogoRaster, RasterError> {
        let size = options.size.unwrap_or(STARTUP_LOGO_BASE_SIZE);
        let width = options.cell_width * f64::from(size.columns);
        let height = options.cell_height * f64::from(size.rows);
        let whole = |value: f64| value.is_finite() && value.trunc() == value;
        if !whole(width)
            || !whole(height)
            || width <= 0.0
            || height <= 0.0
            || width * height > MAX_RASTER_PIXELS
        {
            return Err(RasterError::InvalidRegion(format!(
                "Invalid startup logo raster region {}x{}",
                js::number_to_string(width),
                js::number_to_string(height)
            )));
        }
        let (width, height) = (width as usize, height as usize);
        let rgba = render_startup_logo(svg, width, height)?;
        let png = encode_png(&rgba, width, height)?;
        self.next_id = (self.next_id % ID_SPACE) + 1;
        let id = self.next_id;
        if options.backend == RasterBackend::Kitty {
            return Ok(LogoRaster {
                id,
                png: png.into(),
                tiles: None,
            });
        }
        let mut tiles = Vec::new();
        for row in 0..size.rows {
            let tile_height = whole_parameter("height", options.cell_height)?;
            let top = whole_parameter("top", f64::from(row) * options.cell_height)?;
            let tile = rgba
                .get(top * width * 4..(top + tile_height) * width * 4)
                .ok_or_else(|| RasterError::Failed("extract_area: bad extract area".to_string()))?;
            if options.backend == RasterBackend::Iterm2 {
                let bytes = encode_png(tile, width, tile_height)?;
                tiles.push(format!(
                    "\x1b]1337;File=inline=1;width={};height=1;preserveAspectRatio=0;doNotMoveCursor=1:{}\x07",
                    size.columns,
                    image_base64(&bytes)
                ));
            } else {
                let mut flat = flatten(tile, parse_background(&options.background)?);
                tiles.push(sixel::image_to_sixel(&mut flat, width, tile_height, 32, 1)?);
            }
        }
        Ok(LogoRaster {
            id,
            png: png.into(),
            tiles: Some(tiles),
        })
    }
}

/// A pixel parameter of a tile extraction, which must be a whole number.
fn whole_parameter(name: &str, value: f64) -> Result<usize, RasterError> {
    if value.is_finite() && value.trunc() == value && value >= 0.0 {
        Ok(value as usize)
    } else {
        Err(RasterError::Failed(format!(
            "Expected integer for {name} but received {} of type number",
            js::number_to_string(value)
        )))
    }
}

/// Encodes straight-alpha RGBA as an 8-bit RGBA PNG.
fn encode_png(rgba: &[u8], width: usize, height: usize) -> Result<Vec<u8>, RasterError> {
    let failed = |error: png::EncodingError| RasterError::Failed(error.to_string());
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(failed)?;
    writer.write_image_data(rgba).map_err(failed)?;
    writer.finish().map_err(failed)?;
    Ok(bytes)
}

/// The background as RGB: `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, alpha ignored.
fn parse_background(color: &str) -> Result<[u8; 3], RasterError> {
    let unparsable = || RasterError::Failed(format!("Unable to parse color from string: {color}"));
    let digits = color.trim().strip_prefix('#').ok_or_else(unparsable)?;
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(unparsable());
    }
    let channel = |text: &str| u8::from_str_radix(text, 16).map_err(|_| unparsable());
    match digits.len() {
        3 | 4 => Ok([
            channel(&digits[0..1])? * 17,
            channel(&digits[1..2])? * 17,
            channel(&digits[2..3])? * 17,
        ]),
        6 | 8 => Ok([
            channel(&digits[0..2])?,
            channel(&digits[2..4])?,
            channel(&digits[4..6])?,
        ]),
        _ => Err(unparsable()),
    }
}

/// Composites straight-alpha RGBA onto an opaque background; the result is opaque.
fn flatten(rgba: &[u8], background: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u32::from(pixel[3]);
        for (&value, &behind) in pixel[..3].iter().zip(&background) {
            let mixed = (u32::from(value) * alpha + u32::from(behind) * (255 - alpha)) / 255;
            out.push(mixed as u8);
        }
        out.push(255);
    }
    out
}

/// Composites straight-alpha RGBA onto a `#rgb`/`#rrggbb` background as the sixel tiles are.
pub fn flatten_onto(rgba: &[u8], background: &str) -> Result<Vec<u8>, RasterError> {
    Ok(flatten(rgba, parse_background(background)?))
}

/// The sixel escape for opaque RGBA rows: a palette of at most 32 colors, background select
/// 1 (transparent pixels untouched).
pub fn rgba_to_sixel(rgba: &[u8], width: usize, height: usize) -> Result<String, RasterError> {
    let mut data = rgba.to_vec();
    sixel::image_to_sixel(&mut data, width, height, 32, 1)
}

// ---------------------------------------------------------------------------------------
// The document.

/// The parts of the SVG document that are drawn.
#[derive(Debug, Clone, PartialEq)]
struct LogoDocument {
    width: f64,
    height: f64,
    view_box: [f64; 4],
    stroke_width: f64,
    strokes: Vec<Stroke>,
}

#[derive(Debug, Clone, PartialEq)]
struct Stroke {
    points: Vec<(f64, f64)>,
    color: [u8; 3],
}

static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<([a-z]+)((?:\s+[a-zA-Z:-]+="[^"]*")*)\s*/?>"#)
        .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([a-zA-Z:-]+)="([^"]*)""#)
        .unwrap_or_else(|error| panic!("invalid pattern: {error}"))
});

fn unsupported(detail: &str) -> RasterError {
    RasterError::Failed(format!("Unsupported startup logo document: {detail}"))
}

fn parse_number(text: &str) -> Result<f64, RasterError> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| unsupported(&format!("number {text}")))
}

fn parse_numbers(text: &str) -> Result<Vec<f64>, RasterError> {
    text.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .map(parse_number)
        .collect()
}

/// `#rgb` or `#rrggbb`; `none` is `None`.
fn parse_stroke(color: &str) -> Result<Option<[u8; 3]>, RasterError> {
    if color == "none" {
        return Ok(None);
    }
    let invalid = || unsupported(&format!("stroke {color}"));
    let digits = color
        .strip_prefix('#')
        .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(invalid)?;
    let channel = |text: &str| u8::from_str_radix(text, 16).map_err(|_| invalid());
    match digits.len() {
        3 => Ok(Some([
            channel(&digits[0..1])? * 17,
            channel(&digits[1..2])? * 17,
            channel(&digits[2..3])? * 17,
        ])),
        6 => Ok(Some([
            channel(&digits[0..2])?,
            channel(&digits[2..4])?,
            channel(&digits[4..6])?,
        ])),
        _ => Err(invalid()),
    }
}

impl LogoDocument {
    /// Reads the document [`startup_logo_svg`](super::startup_logo_asset::startup_logo_svg)
    /// writes: an `svg` root with a size and a view box, one group setting a square-capped,
    /// miter-joined stroke and polylines with a stroke color each.
    fn parse(svg: &str) -> Result<LogoDocument, RasterError> {
        let mut document: Option<LogoDocument> = None;
        let mut grouped = false;
        for tag in TAG.captures_iter(svg) {
            let name = tag.get(1).map_or("", |found| found.as_str());
            let attributes: IndexMap<&str, &str> = ATTRIBUTE
                .captures_iter(tag.get(2).map_or("", |found| found.as_str()))
                .filter_map(|found| Some((found.get(1)?.as_str(), found.get(2)?.as_str())))
                .collect();
            let attribute = |key: &str| {
                attributes
                    .get(key)
                    .copied()
                    .ok_or_else(|| unsupported(&format!("missing {key}")))
            };
            if name == "svg" && document.is_none() {
                let view_box: [f64; 4] = parse_numbers(attribute("viewBox")?)?
                    .try_into()
                    .map_err(|_| unsupported("viewBox"))?;
                if view_box[2] <= 0.0 || view_box[3] <= 0.0 {
                    return Err(unsupported("viewBox"));
                }
                document = Some(LogoDocument {
                    width: parse_number(attribute("width")?)?,
                    height: parse_number(attribute("height")?)?,
                    view_box,
                    stroke_width: 1.0,
                    strokes: Vec::new(),
                });
                continue;
            }
            let Some(document) = document.as_mut() else {
                return Err(unsupported(&format!("element {name}")));
            };
            if name == "g" && !grouped {
                grouped = true;
                if attributes.get("stroke-linecap") != Some(&"square")
                    || attributes.get("stroke-linejoin") != Some(&"miter")
                    || attributes.get("fill") != Some(&"none")
                {
                    return Err(unsupported("stroke style"));
                }
                document.stroke_width = parse_number(attribute("stroke-width")?)?;
            } else if name == "polyline" && grouped {
                let numbers = parse_numbers(attribute("points")?)?;
                if numbers.len() % 2 != 0 {
                    return Err(unsupported("points"));
                }
                let points = numbers
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[x, y]| (x, y))
                    .collect();
                if let Some(color) = parse_stroke(attribute("stroke")?)? {
                    document.strokes.push(Stroke { points, color });
                }
            } else {
                return Err(unsupported(&format!("element {name}")));
            }
        }
        document.ok_or_else(|| unsupported("no svg element"))
    }
}

// ---------------------------------------------------------------------------------------
// Sizing and compositing.

/// Rounds a non-negative pixel size to the nearest whole pixel, halves up.
fn round_uint(value: f64) -> usize {
    (value + 0.5) as usize
}

/// Draws an SVG document from
/// [`startup_logo_svg`](super::startup_logo_asset::startup_logo_svg) to fill `width`×`height`
/// pixels without stretching, centered on transparency. Returns straight-alpha RGBA rows.
pub fn render_startup_logo(svg: &str, width: usize, height: usize) -> Result<Vec<u8>, RasterError> {
    let document = LogoDocument::parse(svg)?;
    if width == 0 || height == 0 {
        return Err(RasterError::InvalidRegion(format!(
            "Invalid startup logo raster region {width}x{height}"
        )));
    }
    // The document is loaded at 288 dpi to learn its pixel size, then loaded again at the
    // scale that contains it in the region.
    let density = 288.0;
    let load_width = round_uint(document.width * (1.0 * density / 72.0)) as f64;
    let load_height = round_uint(document.height * (1.0 * density / 72.0)) as f64;
    let (horizontal, vertical) = contain_shrink(load_width, load_height, width, height);
    let total_scale = (1.0 / horizontal.min(vertical)) * density / 72.0;
    let mut inner_width = round_uint(document.width * total_scale);
    let mut inner_height = round_uint(document.height * total_scale);
    if inner_width == 0 || inner_height == 0 {
        return Err(unsupported("scale"));
    }
    let mut inner = draw(&document, inner_width, inner_height);
    // A region one pixel wide cannot shrink the height as far as the width: the image is
    // loaded two pixels wide and then halved horizontally.
    let (horizontal, vertical) =
        contain_shrink(inner_width as f64, inner_height as f64, width, height);
    if horizontal != 1.0 || vertical != 1.0 {
        if (inner_width, inner_height, horizontal, vertical) != (2, 1, 2.0, 1.0) {
            return Err(unsupported("scale"));
        }
        inner = halve_pair(&inner);
        (inner_width, inner_height) = (1, 1);
    }
    if inner_width > width || inner_height > height {
        return Err(unsupported("scale"));
    }
    let left = (width - inner_width) / 2;
    let top = (height - inner_height) / 2;
    let mut out = vec![0u8; width * height * 4];
    for (y, source) in inner.chunks_exact(inner_width * 4).enumerate() {
        let start = ((y + top) * width + left) * 4;
        out[start..start + inner_width * 4].copy_from_slice(source);
    }
    Ok(out)
}

/// The horizontal and vertical shrink that contains a `from_width`×`from_height` image in
/// `width`×`height` without stretching; neither may shrink an axis below one pixel.
fn contain_shrink(from_width: f64, from_height: f64, width: usize, height: usize) -> (f64, f64) {
    let horizontal = from_width / width as f64;
    let vertical = from_height / height as f64;
    let shrink = if horizontal > vertical {
        horizontal
    } else {
        vertical
    };
    (shrink.min(from_width), shrink.min(from_height))
}

/// Averages a 2×1 straight-alpha image into one pixel: the colors are premultiplied in
/// single precision and truncated, each channel averaged rounding up, and the color divided
/// by the alpha again.
fn halve_pair(rgba: &[u8]) -> Vec<u8> {
    let premultiplied = |pixel: &[u8], channel: usize| {
        let factor = f32::from(pixel[3]) / 255.0;
        (factor * f32::from(pixel[channel])) as u32
    };
    let (first, second) = rgba.split_at(4);
    let alpha = (u32::from(first[3]) + u32::from(second[3]) + 1) >> 1;
    let mut out = vec![0u8; 4];
    out[3] = alpha as u8;
    if alpha != 0 {
        let factor = 255.0 / alpha as f32;
        for (channel, value) in out[..3].iter_mut().enumerate() {
            let sum = premultiplied(first, channel) + premultiplied(second, channel);
            let mean = ((sum + 1) >> 1) as f32;
            *value = (factor * mean).min(255.0) as u8;
        }
    }
    out
}

/// `x × a / 255`, rounded, in 8-bit arithmetic.
fn mul8(x: u32, a: u32) -> u32 {
    let t = x * a + 0x7f;
    ((t + (t >> 8)) >> 8) & 0xff
}

/// An opaque source over the destination at coverage `a`.
fn lerp8(source: u32, a: u32, destination: u32) -> u8 {
    (mul8(source, a) + mul8(destination, 255 - a)).min(255) as u8
}

/// Draws the strokes onto a `width`×`height` canvas; returns straight-alpha RGBA.
fn draw(document: &LogoDocument, width: usize, height: usize) -> Vec<u8> {
    let [view_x, view_y, view_width, view_height] = document.view_box;
    let (canvas_width, canvas_height) = (width as f64, height as f64);
    // The view box is fitted into the canvas, centered, its aspect ratio kept.
    let fit = (canvas_width / view_width).min(canvas_height / view_height);
    let fitted_width = view_width * fit;
    let fitted_height = view_height * fit;
    let x = (canvas_width - fitted_width) / 2.0;
    let y = (canvas_height - fitted_height) / 2.0;
    let scale_x = ((x + fitted_width) - x) / view_width;
    let scale_y = ((y + fitted_height) - y) / view_height;
    let ctm = Matrix {
        xx: scale_x,
        yy: scale_y,
        x0: x - view_x * scale_x,
        y0: y - view_y * scale_y,
    };
    let limits = Limits {
        x1: 0,
        y1: 0,
        x2: (width as i64) * 256,
        y2: (height as i64) * 256,
    };
    // Premultiplied RGBA.
    let mut canvas = vec![0u8; width * height * 4];
    for stroke in &document.strokes {
        let edges =
            stroke::stroke_polyline(&stroke.points, &ctm, document.stroke_width / 2.0, limits);
        let coverage = scan::rasterize(&edges, width, height);
        let [red, green, blue] = stroke.color;
        for (pixel, &alpha) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(&coverage) {
            match alpha {
                0 => {}
                255 => pixel.copy_from_slice(&[red, green, blue, 255]),
                _ => {
                    let alpha = u32::from(alpha);
                    for (channel, source) in pixel.iter_mut().zip([red, green, blue, 255]) {
                        *channel = lerp8(u32::from(source), alpha, u32::from(*channel));
                    }
                }
            }
        }
    }
    for pixel in canvas.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = (255 * u32::from(*channel) / alpha) as u8;
            }
        }
    }
    canvas
}

/// A scale and translation.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Matrix {
    xx: f64,
    yy: f64,
    x0: f64,
    y0: f64,
}

/// The device box polygon edges are clipped to, in 24.8 fixed point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
}

/// A 24.8 fixed-point device point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Point {
    x: i64,
    y: i64,
}

/// A polygon edge: the line through `p1` and `p2` (top to bottom), active from `top` to
/// `bottom`, with winding direction `dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edge {
    p1: Point,
    p2: Point,
    top: i64,
    bottom: i64,
    dir: i64,
}
