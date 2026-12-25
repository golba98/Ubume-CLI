//! Replays the raster goldens dumped from the reference by `parity/ui/logo_raster.ts`, and
//! ports `startupLogoRaster.test.ts` and the pixel half of `startupLogoAsset.test.ts`.

use std::sync::Arc;

use serde_json::Value;
use ubume_core::shared::startup_logo_dimensions::LogoCellSize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::startup_logo_asset::{LogoColors, LogoPose, startup_logo_svg};
use ubume_ui::render::startup_logo_raster::{
    LogoRasterOptions, MAX_LOGO_CACHE_BYTES, RasterBackend, RasterError, StartupLogoRasterizer,
    flatten_onto, render_startup_logo, rgba_to_sixel,
};
use ubume_ui::theme::{Theme, ThemeToken};

fn golden() -> Value {
    load_golden("ui", "logo_raster.json")
}

fn fnv(bytes: &[u8]) -> String {
    let mut hash: u32 = 0x811c9dc5;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x01000193);
    }
    format!("{hash:08x}")
}

fn counts(rgba: &[u8]) -> (u64, u64) {
    let pixels = rgba.as_chunks::<4>().0;
    let opaque = pixels.iter().filter(|pixel| pixel[3] == 255).count() as u64;
    let partial = pixels
        .iter()
        .filter(|pixel| pixel[3] > 0 && pixel[3] < 255)
        .count() as u64;
    (opaque, partial)
}

fn base64_decode(text: &str) -> Vec<u8> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("not base64: {byte}"),
    };
    let digits: Vec<u8> = text
        .bytes()
        .filter(|byte| *byte != b'=')
        .map(value)
        .collect();
    let mut out = Vec::new();
    for chunk in digits.chunks(4) {
        let mut bits: u32 = 0;
        for (index, digit) in chunk.iter().enumerate() {
            bits |= u32::from(*digit) << (18 - 6 * index);
        }
        let bytes = bits.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    out
}

/// Decodes a PNG to RGBA rows.
fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png header");
    let mut buffer = vec![0; reader.output_buffer_size().expect("png size")];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    buffer.truncate(info.buffer_size());
    (info.width, info.height, buffer)
}

/// A minimal sixel decoder: palette definitions, color selection, repeats, carriage returns
/// and band feeds; unset pixels stay transparent black.
fn decode_sixel(escape: &str) -> (usize, usize, Vec<u8>) {
    let body = escape
        .split_once('q')
        .map(|(_, rest)| rest.trim_end_matches("\x1b\\"))
        .expect("sixel body");
    let bytes = body.as_bytes();
    let mut index = 0;
    let number = |index: &mut usize| {
        let start = *index;
        while *index < bytes.len() && bytes[*index].is_ascii_digit() {
            *index += 1;
        }
        body[start..*index].parse::<usize>().unwrap_or(0)
    };
    let (mut width, mut height) = (0, 0);
    let mut palette = vec![[0u8; 3]; 256];
    let mut pixels: Vec<u8> = Vec::new();
    let (mut color, mut x, mut band) = (0usize, 0usize, 0usize);
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index += 1;
                let mut values = Vec::new();
                loop {
                    values.push(number(&mut index));
                    if index < bytes.len() && bytes[index] == b';' {
                        index += 1;
                    } else {
                        break;
                    }
                }
                width = values[2];
                height = values[3];
                pixels = vec![0; width * height * 4];
            }
            b'#' => {
                index += 1;
                color = number(&mut index);
                if index < bytes.len() && bytes[index] == b';' {
                    index += 1;
                    let _model = number(&mut index);
                    let mut channels = [0usize; 3];
                    for channel in &mut channels {
                        index += 1;
                        *channel = number(&mut index);
                    }
                    palette[color] =
                        channels.map(|percent| ((percent as f64) * 255.0 / 100.0).round() as u8);
                }
            }
            b'$' => {
                index += 1;
                x = 0;
            }
            b'-' => {
                index += 1;
                x = 0;
                band += 1;
            }
            b'\n' => index += 1,
            b'!' => {
                index += 1;
                let count = number(&mut index);
                let code = bytes[index] - 63;
                index += 1;
                for _ in 0..count {
                    paint(&mut pixels, width, height, x, band, code, palette[color]);
                    x += 1;
                }
            }
            byte @ 63..=126 => {
                index += 1;
                paint(
                    &mut pixels,
                    width,
                    height,
                    x,
                    band,
                    byte - 63,
                    palette[color],
                );
                x += 1;
            }
            other => panic!("unexpected sixel byte {other}"),
        }
    }
    (width, height, pixels)
}

fn paint(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    band: usize,
    code: u8,
    rgb: [u8; 3],
) {
    for bit in 0..6 {
        let y = band * 6 + bit;
        if code & (1 << bit) != 0 && x < width && y < height {
            let at = (y * width + x) * 4;
            pixels[at..at + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
}

fn options(
    backend: RasterBackend,
    cell_width: f64,
    cell_height: f64,
    size: Option<LogoCellSize>,
) -> LogoRasterOptions {
    LogoRasterOptions {
        backend,
        cell_width,
        cell_height,
        background: "#000000".to_string(),
        size,
    }
}

fn size(columns: u32, rows: u32) -> Option<LogoCellSize> {
    Some(LogoCellSize { columns, rows })
}

fn test_svg() -> String {
    startup_logo_svg(
        LogoPose {
            left: Some(0.0),
            right: Some(0.0),
        },
        &LogoColors {
            primary: "#ffffff".into(),
            secondary: "#aaaaaa".into(),
            highlight: "#ffffff".into(),
        },
        false,
    )
}

fn uint(value: &Value) -> usize {
    value.as_u64().unwrap_or(0) as usize
}

// ── Goldens ────────────────────────────────────────────────────────────────────────────────

#[test]
fn pixels_match_the_reference_renderer() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["pixels"].as_array().expect("pixels") {
        let svg = case["svg"].as_str().unwrap_or("");
        let (width, height) = (uint(&case["width"]), uint(&case["height"]));
        let rgba = render_startup_logo(svg, width, height).expect("render");
        let (opaque, partial) = counts(&rgba);
        let what = || format!("{width}x{height} {svg}");
        report.check(
            what,
            fnv(&rgba),
            case["hash"].as_str().unwrap_or("").to_string(),
        );
        report.check(what, opaque, case["opaque"].as_u64().unwrap_or(0));
        report.check(what, partial, case["partial"].as_u64().unwrap_or(0));
    }
    report.finish("logo_raster pixels");
}

#[test]
fn sixel_tiles_match_the_reference_byte_for_byte() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["sixelTiles"].as_array().expect("sixel tiles") {
        let svg = case["svg"].as_str().unwrap_or("");
        let (cell_width, cell_height) = (uint(&case["cellWidth"]), uint(&case["cellHeight"]));
        let (columns, rows) = (uint(&case["columns"]), uint(&case["rows"]));
        let background = case["background"].as_str().unwrap_or("").to_string();
        let what = || format!("{cell_width}x{cell_height} {columns}x{rows} on {background}");
        // The flattened tiles the encoder receives.
        let width = cell_width * columns;
        let rgba = render_startup_logo(svg, width, cell_height * rows).expect("render");
        for (row, want) in case["flattened"]
            .as_array()
            .expect("flattened")
            .iter()
            .enumerate()
        {
            let tile = &rgba[row * cell_height * width * 4..(row + 1) * cell_height * width * 4];
            let flat = flatten_onto(tile, &background).expect("flatten");
            report.check(what, fnv(&flat), want.as_str().unwrap_or("").to_string());
        }
        let mut rasterizer = StartupLogoRasterizer::new(1);
        let raster = rasterizer
            .rasterize(
                svg,
                &LogoRasterOptions {
                    backend: RasterBackend::Sixel,
                    cell_width: cell_width as f64,
                    cell_height: cell_height as f64,
                    background: background.clone(),
                    size: size(columns as u32, rows as u32),
                },
            )
            .expect("sixel raster");
        let want: Vec<String> = case["tiles"]
            .as_array()
            .expect("tiles")
            .iter()
            .map(|tile| tile.as_str().unwrap_or("").to_string())
            .collect();
        report.check(what, raster.tiles, Some(want));
    }
    report.finish("logo_raster sixel tiles");
}

#[test]
fn the_sixel_encoder_matches_the_reference_on_synthetic_images() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["encoder"].as_array().expect("encoder") {
        let (width, height) = (uint(&case["width"]), uint(&case["height"]));
        let rgba = base64_decode(case["rgba"].as_str().unwrap_or(""));
        let got = rgba_to_sixel(&rgba, width, height).expect("encode");
        report.check(
            || format!("{width}x{height}"),
            got,
            case["sixel"].as_str().unwrap_or("").to_string(),
        );
    }
    report.finish("logo_raster encoder");
}

#[test]
fn iterm_tiles_carry_the_reference_header_and_pixels() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["iterm"].as_array().expect("iterm") {
        let svg = case["svg"].as_str().unwrap_or("");
        let (cell_width, cell_height) = (uint(&case["cellWidth"]), uint(&case["cellHeight"]));
        let (columns, rows) = (uint(&case["columns"]), uint(&case["rows"]));
        let raster = StartupLogoRasterizer::new(7)
            .rasterize(
                svg,
                &options(
                    RasterBackend::Iterm2,
                    cell_width as f64,
                    cell_height as f64,
                    size(columns as u32, rows as u32),
                ),
            )
            .expect("iterm raster");
        let tiles = raster.tiles.expect("tiles");
        report.check(|| format!("{svg} tiles"), tiles.len(), rows);
        for ((tile, header), want) in tiles
            .iter()
            .zip(case["headers"].as_array().expect("headers"))
            .zip(case["tiles"].as_array().expect("tile pixels"))
        {
            let colon = tile.find(':').expect("payload");
            report.check(
                || format!("{svg} header"),
                &tile[..=colon],
                header.as_str().unwrap_or(""),
            );
            assert!(tile.ends_with('\x07'));
            let (width, height, rgba) =
                decode_png(&base64_decode(&tile[colon + 1..tile.len() - 1]));
            report.check(
                || format!("{svg} tile width"),
                width as usize,
                uint(&want["width"]),
            );
            report.check(
                || format!("{svg} tile height"),
                height as usize,
                uint(&want["height"]),
            );
            report.check(
                || format!("{svg} tile pixels"),
                fnv(&rgba),
                want["hash"].as_str().unwrap_or("").to_string(),
            );
        }
    }
    report.finish("logo_raster iterm");
}

#[test]
fn implausible_regions_report_the_reference_message() {
    let golden = golden();
    let mut report = Report::default();
    for case in golden["errors"].as_array().expect("errors") {
        let number = |value: &Value| match value {
            Value::String(text) if text == "NaN" => f64::NAN,
            Value::String(text) if text == "Infinity" => f64::INFINITY,
            other => other.as_f64().unwrap_or(0.0),
        };
        let (cell_width, cell_height) = (number(&case["cellWidth"]), number(&case["cellHeight"]));
        let (columns, rows) = (uint(&case["columns"]), uint(&case["rows"]));
        let message = case["message"].as_str().unwrap_or("");
        if message.is_empty() {
            // The accepted 4096×2048 region is rendered in full only by the reference; its
            // acceptance is the absence of a region error, checked on a small sibling below.
            continue;
        }
        let result = StartupLogoRasterizer::new(1).rasterize(
            &test_svg(),
            &options(
                RasterBackend::Kitty,
                cell_width,
                cell_height,
                size(columns as u32, rows as u32),
            ),
        );
        report.check(
            || format!("{cell_width}x{cell_height} {columns}x{rows}"),
            result.err(),
            Some(RasterError::InvalidRegion(message.to_string())),
        );
    }
    report.finish("logo_raster errors");
    // A fractional cell width whose region is whole is accepted.
    let accepted = StartupLogoRasterizer::new(1)
        .rasterize(
            &test_svg(),
            &options(RasterBackend::Kitty, 10.5, 24.0, size(12, 3)),
        )
        .expect("126x72 region");
    assert_eq!(decode_png(&accepted.png).0, 126);
}

// ── startupLogoRaster.test.ts ──────────────────────────────────────────────────────────────

#[test]
fn all_image_backends_preserve_the_same_pixel_dimensions_and_continuous_geometry() {
    let svg = test_svg();
    let mut rasterizer = StartupLogoRasterizer::with_random_ids();
    let kitty = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 19.0, 43.0, None))
        .expect("kitty");
    let (width, height, kitty_rgba) = decode_png(&kitty.png);
    assert_eq!((width, height), (228, 129));
    for backend in [RasterBackend::Iterm2, RasterBackend::Sixel] {
        let asset = rasterizer
            .rasterize(&svg, &options(backend, 19.0, 43.0, None))
            .expect("tiles");
        let tiles = asset.tiles.expect("tiles");
        assert_eq!(tiles.len(), 3);
        for (row, tile) in tiles.iter().enumerate() {
            let actual = if backend == RasterBackend::Iterm2 {
                assert!(tile.contains("inline=1;width=12;height=1"));
                let colon = tile.find(':').expect("payload");
                let (width, height, rgba) =
                    decode_png(&base64_decode(&tile[colon + 1..tile.len() - 1]));
                assert_eq!((width, height), (228, 43));
                flatten_onto(&rgba, "#000").expect("flatten")
            } else {
                let (width, height, rgba) = decode_sixel(tile);
                assert_eq!((width, height), (228, 43));
                rgba
            };
            let expected = flatten_onto(
                &kitty_rgba[row * 43 * 228 * 4..(row + 1) * 43 * 228 * 4],
                "#000",
            )
            .expect("flatten");
            let mismatches = expected
                .as_chunks::<4>()
                .0
                .iter()
                .zip(actual.as_chunks::<4>().0)
                .filter(|(want, got)| want[0].abs_diff(got[0]) > 20)
                .count();
            assert!(
                (mismatches as f64) < 228.0 * 43.0 * 0.02,
                "{backend:?} row {row}: raster must not read pooled Buffer bytes"
            );
        }
    }
}

#[test]
fn raster_cache_reuses_assets_and_changes_dimensions_without_stretching() {
    let svg = test_svg();
    let mut rasterizer = StartupLogoRasterizer::with_random_ids();
    let first = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 8.0, 20.0, None))
        .expect("first");
    let second = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 8.0, 20.0, None))
        .expect("second");
    assert_eq!(first.id, second.id);
    assert!(Arc::ptr_eq(&first.png, &second.png));
    let (width, height, rgba) = decode_png(&first.png);
    assert_eq!((width, height), (96, 60));
    assert_eq!(rgba[3], 0);
}

#[test]
fn larger_regions_rasterize_at_full_resolution_with_one_tile_per_logo_row() {
    let svg = test_svg();
    let mut rasterizer = StartupLogoRasterizer::with_random_ids();
    let kitty = rasterizer
        .rasterize(
            &svg,
            &options(RasterBackend::Kitty, 20.0, 48.0, size(32, 8)),
        )
        .expect("kitty");
    let (width, height, _) = decode_png(&kitty.png);
    assert_eq!((width, height), (640, 384));
    let iterm = rasterizer
        .rasterize(
            &svg,
            &options(RasterBackend::Iterm2, 10.0, 24.0, size(32, 8)),
        )
        .expect("iterm");
    let tiles = iterm.tiles.expect("tiles");
    assert_eq!(tiles.len(), 8);
    for tile in tiles {
        assert!(tile.contains("inline=1;width=32;height=1"));
    }
}

#[test]
fn a_larger_region_keeps_edges_crisp_stroke_interiors_reach_full_opacity() {
    let raster = StartupLogoRasterizer::with_random_ids()
        .rasterize(
            &test_svg(),
            &options(RasterBackend::Kitty, 20.0, 48.0, size(40, 10)),
        )
        .expect("kitty");
    let (width, _, rgba) = decode_png(&raster.png);
    let (opaque, partial) = counts(&rgba);
    assert!(
        opaque > partial * 2,
        "opaque {opaque} vs partial {partial} at {width}px"
    );
}

#[test]
fn implausible_regions_are_rejected_before_any_pixels_are_allocated() {
    for cell_width in [0.0, 256.0, 10.01] {
        let result = StartupLogoRasterizer::with_random_ids().rasterize(
            &test_svg(),
            &options(RasterBackend::Kitty, cell_width, 512.0, size(40, 10)),
        );
        assert!(
            matches!(result, Err(RasterError::InvalidRegion(_))),
            "{cell_width}"
        );
    }
}

// ── The cache and ids ──────────────────────────────────────────────────────────────────────

#[test]
fn ids_follow_the_seed_and_wrap_inside_the_color_space() {
    let svg = test_svg();
    let mut rasterizer = StartupLogoRasterizer::new(0xfffffe);
    let first = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 10.0, 24.0, None))
        .expect("first");
    let second = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 11.0, 24.0, None))
        .expect("second");
    let third = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 12.0, 24.0, None))
        .expect("third");
    assert_eq!((first.id, second.id, third.id), (0xffffff, 1, 2));
    // A failed preparation does not consume an id.
    assert!(
        rasterizer
            .rasterize("<svg/>", &options(RasterBackend::Kitty, 10.0, 24.0, None))
            .is_err()
    );
    let fourth = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 13.0, 24.0, None))
        .expect("fourth");
    assert_eq!(fourth.id, 3);
}

#[test]
fn the_cache_keeps_the_latest_48_assets_within_its_byte_budget() {
    let svg = test_svg();
    let mut rasterizer = StartupLogoRasterizer::new(1);
    for cell_width in 1..=50 {
        rasterizer
            .rasterize(
                &svg,
                &options(RasterBackend::Kitty, f64::from(cell_width), 4.0, None),
            )
            .expect("raster");
    }
    assert_eq!(rasterizer.cached_len(), 48);
    assert!(rasterizer.cached_bytes() <= MAX_LOGO_CACHE_BYTES);
    // The oldest entries were evicted: asking again prepares a new image.
    let again = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 1.0, 4.0, None))
        .expect("again");
    assert_eq!(again.id, 52);
    let kept = rasterizer
        .rasterize(&svg, &options(RasterBackend::Kitty, 50.0, 4.0, None))
        .expect("kept");
    assert_eq!(kept.id, 51);
}

#[test]
fn an_unparsable_sixel_background_fails_after_the_image_is_drawn() {
    let mut rasterizer = StartupLogoRasterizer::new(1);
    let mut sixel = options(RasterBackend::Sixel, 10.0, 24.0, None);
    sixel.background = "teal-ish".to_string();
    let error = rasterizer
        .rasterize(&test_svg(), &sixel)
        .expect_err("bad color");
    assert_eq!(
        error.message(),
        "Unable to parse color from string: teal-ish"
    );
}

// ── startupLogoAsset.test.ts (pixels) ──────────────────────────────────────────────────────

#[test]
fn the_original_svg_keeps_solid_geometry_and_transparent_margins_across_themes() {
    for name in Theme::built_in_names() {
        let theme = Theme::built_in(name).expect("theme");
        let color = |token| theme.raw(token).unwrap_or("").to_string();
        let svg = startup_logo_svg(
            LogoPose {
                left: Some(0.0),
                right: Some(0.0),
            },
            &LogoColors {
                primary: color(ThemeToken::LogoPrimary),
                secondary: color(ThemeToken::LogoSecondary),
                highlight: color(ThemeToken::Text),
            },
            false,
        );
        let rgba = render_startup_logo(&svg, 120, 72).expect("render");
        assert_eq!(rgba.len(), 120 * 72 * 4);
        assert_eq!(
            rgba[3], 0,
            "corner remains transparent on light and dark terminals"
        );
        assert!(
            rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255),
            "{name}"
        );
    }
}
