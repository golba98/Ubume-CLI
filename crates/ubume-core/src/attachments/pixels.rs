//! Decoding, turning, scaling and encoding. The decoders are given the limits that were already
//! checked against the header, so a file that says one size and holds another takes no memory.

use std::io::Cursor;

use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage};
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

use super::inspect::{self, Facts, Space};
use super::jpeg;
use crate::provider_runtime::types::ImageMediaType;

/// The decoded first frame, in 8-bit sRGB, not yet turned.
pub(super) struct Decoded {
    pub image: DynamicImage,
    /// Whether a PNG colour profile counts as metadata the reference sees.
    pub profile: bool,
}

/// Decodes the whole picture. `None` when any of it is broken.
pub(super) fn decode(data: &[u8], facts: &Facts) -> Option<Decoded> {
    if facts.truncated {
        return None;
    }
    let mut copy;
    let mut data = data;
    let format = match facts.media_type {
        ImageMediaType::Png => {
            copy = data.get(..facts.png_end?)?.to_vec();
            copy.extend_from_slice(b"\0\0\0\0IEND\xae\x42\x60\x82");
            data = &copy;
            ImageFormat::Png
        }
        ImageMediaType::Jpeg => ImageFormat::Jpeg,
        ImageMediaType::Webp => ImageFormat::WebP,
        ImageMediaType::Gif => {
            // libvips grows the screen to hold the frames; the decoder has to be told.
            let (_, (width, height)) = inspect::gif(data)?;
            copy = data.to_vec();
            copy.get_mut(6..8)?
                .copy_from_slice(&u16::try_from(width).ok()?.to_le_bytes());
            copy.get_mut(8..10)?
                .copy_from_slice(&u16::try_from(height).ok()?.to_le_bytes());
            data = &copy;
            ImageFormat::Gif
        }
    };
    // libwebp's simple decoder takes no animation, not even one of a single frame.
    let still = facts.media_type == ImageMediaType::Webp
        && !webp::BitstreamFeatures::new(data)?.has_animation();
    let (image, icc) = if still {
        let icc = facts
            .webp_profile
            .clone()
            .and_then(|range| data.get(range))
            .map(<[u8]>::to_vec);
        (webp_still(data, facts)?, icc)
    } else {
        let mut limits = Limits::default();
        limits.max_image_width = Some(facts.width);
        limits.max_image_height = Some(facts.height);
        // Four samples of two bytes, and room for the decoder's own tables.
        limits.max_alloc = Some(u64::from(facts.width) * u64::from(facts.height) * 8 + (64 << 20));
        let mut reader = ImageReader::with_format(Cursor::new(data), format);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().ok()?;
        if decoder.dimensions() != (facts.width, facts.height) {
            return None;
        }
        let icc = decoder.icc_profile().ok().flatten();
        (DynamicImage::from_decoder(decoder).ok()?, icc)
    };
    let profile = facts.media_type == ImageMediaType::Png
        && icc
            .as_deref()
            .is_some_and(|icc| png_accepts(icc, facts.space));
    // A 16-bit picture is cut to its high bytes and its profile is not applied.
    let apply = !facts.deep && (facts.media_type != ImageMediaType::Png || profile);
    let mut image = eight_bit(image, facts.has_alpha);
    if facts.media_type == ImageMediaType::Gif
        && let DynamicImage::ImageRgba8(pixels) = &mut image
    {
        for pixel in pixels.pixels_mut().filter(|pixel| pixel[3] == 0) {
            pixel.0 = [0; 4];
        }
    }
    let image = match icc {
        Some(icc) if apply => in_srgb(image, &icc, facts.space),
        _ => image,
    };
    Some(Decoded { image, profile })
}

/// A WebP that does not move, decoded by libwebp as the reference decodes it.
fn webp_still(data: &[u8], facts: &Facts) -> Option<DynamicImage> {
    let features = webp::BitstreamFeatures::new(data)?;
    if (features.width(), features.height()) != (facts.width, facts.height) {
        return None;
    }
    let decoded = webp::Decoder::new(data).decode()?;
    let (width, height) = (decoded.width(), decoded.height());
    if features.has_alpha() {
        RgbaImage::from_raw(width, height, decoded.to_vec()).map(DynamicImage::from)
    } else {
        RgbImage::from_raw(width, height, decoded.to_vec()).map(DynamicImage::from)
    }
}

/// What libpng asks of a profile before it keeps it.
fn png_accepts(icc: &[u8], space: Space) -> bool {
    let color: &[u8] = if space == Space::Gray {
        b"GRAY"
    } else {
        b"RGB "
    };
    icc.len() >= 132
        && icc.get(..4) == Some(&u32::try_from(icc.len()).unwrap_or(0).to_be_bytes())
        && icc.get(16..20) == Some(color)
        && icc.get(36..40) == Some(b"acsp")
}

/// Three or four samples of eight bits. Sixteen bits keep their high byte, as libvips casts.
fn eight_bit(image: DynamicImage, alpha: bool) -> DynamicImage {
    let high = |samples: &[u16]| samples.iter().map(|one| (one >> 8) as u8).collect();
    let (width, height) = (image.width(), image.height());
    let image = match image {
        DynamicImage::ImageLuma16(_)
        | DynamicImage::ImageLumaA16(_)
        | DynamicImage::ImageRgb16(_)
        | DynamicImage::ImageRgba16(_) => {
            let wide = image.into_rgba16();
            RgbaImage::from_raw(width, height, high(wide.as_raw())).map_or_else(
                || DynamicImage::new_rgba8(width, height),
                DynamicImage::from,
            )
        }
        other => other,
    };
    if alpha {
        image.into_rgba8().into()
    } else {
        image.into_rgb8().into()
    }
}

/// The colours converted from the embedded profile. A profile that cannot be used is left out.
fn in_srgb(mut image: DynamicImage, icc: &[u8], space: Space) -> DynamicImage {
    let Ok(source) = ColorProfile::new_from_slice(icc) else {
        return image;
    };
    let gray = match (source.color_space, space) {
        (DataColorSpace::Rgb, Space::Srgb) => false,
        (DataColorSpace::Gray, Space::Gray) => true,
        _ => return image,
    };
    let layout = if gray { Layout::Gray } else { Layout::Rgb };
    let Ok(transform) = source.create_transform_8bit(
        layout,
        &ColorProfile::new_srgb(),
        Layout::Rgb,
        TransformOptions::default(),
    ) else {
        return image;
    };
    let channels = usize::from(image.color().channel_count());
    let pixels: &mut [u8] = match &mut image {
        DynamicImage::ImageRgb8(image) => image,
        DynamicImage::ImageRgba8(image) => image,
        _ => return image,
    };
    let mut from = vec![0; layout.channels()];
    let mut to = [0; 3];
    let mut row_in = Vec::new();
    let mut row_out = Vec::new();
    for block in pixels.chunks_mut(channels * 4096) {
        row_in.clear();
        for pixel in block.chunks(channels) {
            from.copy_from_slice(&pixel[..layout.channels()]);
            row_in.extend_from_slice(&from);
        }
        row_out.resize(block.len() / channels * 3, 0);
        if transform.transform(&row_in, &mut row_out).is_err() {
            break;
        }
        for (pixel, color) in block.chunks_mut(channels).zip(row_out.chunks(3)) {
            to.copy_from_slice(color);
            pixel[..3].copy_from_slice(&to);
        }
    }
    image
}

/// Turns the picture as its EXIF orientation says.
pub(super) fn turned(mut image: DynamicImage, orientation: Option<u8>) -> DynamicImage {
    if let Some(turn) = orientation.and_then(Orientation::from_exif) {
        image.apply_orientation(turn);
    }
    image
}

/// The size `resize(width, height, {fit: "inside", withoutEnlargement: true})` gives, which is
/// not always the size asked for. libjpeg first shrinks a JPEG by a power of two and rounds
/// down, which changes what is left to do.
pub(super) fn fitted(
    (width, height): (u32, u32),
    (target_width, target_height): (u32, u32),
    jpeg: bool,
) -> (u32, u32) {
    let shrink_for = |width: f64, height: f64| {
        (width / f64::from(target_width))
            .max(height / f64::from(target_height))
            .max(1.0)
    };
    let (mut width, mut height) = (f64::from(width), f64::from(height));
    let mut shrink = shrink_for(width, height);
    if jpeg {
        let mut factor: u32 = match shrink {
            s if s >= 8.0 => 8,
            s if s >= 4.0 => 4,
            s if s >= 2.0 => 2,
            _ => 1,
        };
        if factor > 1 && shrink as u32 == factor {
            factor /= 2;
        }
        if factor > 1 {
            width = (width / f64::from(factor)).floor();
            height = (height / f64::from(factor)).floor();
            shrink = shrink_for(width, height);
        }
    }
    // libvips is given the scale and turns it back into a shrink, which the rounding follows.
    let shrink = 1.0 / (1.0 / shrink);
    let side = |length: f64| (length / shrink).round().max(1.0) as u32;
    (side(width), side(height))
}

/// Scales with transparent pixels weighing nothing, so their colour does not bleed.
pub(super) fn resized(image: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    if (image.width(), image.height()) == (width, height) {
        return image.clone();
    }
    let DynamicImage::ImageRgba8(rgba) = image else {
        return image.resize_exact(width, height, FilterType::Lanczos3);
    };
    let mut scaled = rgba.clone();
    for pixel in scaled.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for sample in &mut pixel.0[..3] {
            *sample = ((u32::from(*sample) * alpha + 127) / 255) as u8;
        }
    }
    let mut scaled = imageops::resize(&scaled, width, height, FilterType::Lanczos3);
    for pixel in scaled.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for sample in &mut pixel.0[..3] {
            *sample = (u32::from(*sample) * 255 + alpha / 2)
                .checked_div(alpha)
                .map_or(0, |value| value.min(255) as u8);
        }
    }
    scaled.into()
}

/// WebP for a picture with transparency, JPEG for the others, at `quality`.
pub(super) fn encode(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    match image {
        DynamicImage::ImageRgba8(rgba) => encode_webp(rgba, quality),
        other => jpeg::encode(other.as_rgb8()?, quality),
    }
}

fn encode_webp(image: &RgbaImage, quality: u8) -> Option<Vec<u8>> {
    let mut config = webp::WebPConfig::new().ok()?;
    config.quality = f32::from(quality);
    config.method = 0;
    let encoder = webp::Encoder::from_rgba(image, image.width(), image.height());
    Some(encoder.encode_advanced(&config).ok()?.to_vec())
}
