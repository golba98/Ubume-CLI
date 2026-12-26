//! What the header of a picture says, without decoding its pixels. The answers are the ones the
//! reference gets from libvips (`sharp(data).metadata()`), for the four formats it accepts.
//! Every read is bounds checked: the bytes are whatever a file holds.

use crate::provider_runtime::types::ImageMediaType;

/// The colour model the file declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Space {
    Srgb,
    Gray,
    Cmyk,
}

#[derive(Debug, Clone)]
pub(super) struct Facts {
    pub media_type: ImageMediaType,
    /// As stored, before the orientation is applied.
    pub width: u32,
    pub height: u32,
    /// The EXIF orientation, 1 to 8, when the file states one.
    pub orientation: Option<u8>,
    pub animated: bool,
    /// Whether it holds anything the reference would not keep: EXIF, XMP, IPTC, a colour
    /// profile or comments. A PNG colour profile is judged after decoding.
    pub carries_metadata: bool,
    /// Sixteen bits per sample.
    pub deep: bool,
    pub space: Space,
    pub has_alpha: bool,
    /// Where the last `IDAT` chunk of a PNG ends. What follows is not looked at: libpng
    /// accepts a file that stops there, and the decoder used here does not.
    pub png_end: Option<usize>,
    /// A JPEG that stops before its end marker, or a PNG that stops inside its pixels, does
    /// not decode.
    pub truncated: bool,
    /// The colour profile of a WebP, which its decoder does not hand out.
    pub webp_profile: Option<std::ops::Range<usize>>,
}

impl Facts {
    fn new(media_type: ImageMediaType, width: u32, height: u32) -> Facts {
        Facts {
            media_type,
            width,
            height,
            orientation: None,
            animated: false,
            carries_metadata: false,
            deep: false,
            space: Space::Srgb,
            has_alpha: false,
            png_end: None,
            truncated: false,
            webp_profile: None,
        }
    }

    /// Width and height as the picture is shown.
    pub fn oriented(&self) -> (u32, u32) {
        if self.orientation.is_some_and(|value| value >= 5) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// `None` for bytes that are not the header of a PNG, JPEG, GIF or WebP picture.
pub(super) fn inspect(data: &[u8]) -> Option<Facts> {
    let facts = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(data)
    } else if data.starts_with(b"\xff\xd8") {
        jpeg(data)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        gif(data).map(|(facts, _)| facts)
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        webp(data)
    } else {
        None
    }?;
    (facts.width > 0 && facts.height > 0).then_some(facts)
}

fn take(data: &[u8], at: usize, size: usize) -> Option<&[u8]> {
    data.get(at..at.checked_add(size)?)
}

fn big(data: &[u8], at: usize, size: usize) -> Option<u32> {
    Some(
        take(data, at, size)?
            .iter()
            .fold(0, |all, byte| (all << 8) | u32::from(*byte)),
    )
}

fn little(data: &[u8], at: usize, size: usize) -> Option<u32> {
    Some(
        take(data, at, size)?
            .iter()
            .rev()
            .fold(0, |all, byte| (all << 8) | u32::from(*byte)),
    )
}

/// The orientation in a TIFF block, which EXIF is. A value out of range reads as 1.
fn orientation(tiff: &[u8]) -> Option<u8> {
    let number: fn(&[u8], usize, usize) -> Option<u32> = match tiff.get(..2)? {
        b"II" => little,
        b"MM" => big,
        _ => return None,
    };
    if number(tiff, 2, 2)? != 42 {
        return None;
    }
    let ifd = number(tiff, 4, 4)? as usize;
    let count = number(tiff, ifd, 2)? as usize;
    for index in 0..count {
        let entry = ifd.checked_add(2 + index * 12)?;
        if number(tiff, entry, 2)? != 0x0112 {
            continue;
        }
        let size = match number(tiff, entry + 2, 2)? {
            1 => 1,
            3 => 2,
            4 => 4,
            _ => return None,
        };
        let value = number(tiff, entry + 8, size)?;
        return Some(
            u8::try_from(value)
                .ok()
                .filter(|value| (1..=8).contains(value))
                .unwrap_or(1),
        );
    }
    None
}

/// A text chunk libpng reads: a keyword of 1 to 79 bytes, a zero, and for the compressed and
/// international kinds the bytes that follow it.
fn png_text(kind: &[u8], body: &[u8]) -> bool {
    let Some(end) = body.iter().position(|byte| *byte == 0) else {
        return false;
    };
    if !(1..=79).contains(&end) {
        return false;
    }
    let rest = &body[end + 1..];
    match kind {
        b"zTXt" => rest.first() == Some(&0) && rest.len() > 1,
        b"iTXt" => rest.len() >= 4 && rest[0] <= 1,
        _ => true,
    }
}

/// The end of the run of `IDAT` chunks that starts at `at`; `None` when one is cut.
fn png_pixels_end(data: &[u8], mut at: usize) -> Option<usize> {
    while take(data, at + 4, 4) == Some(b"IDAT") {
        let length = big(data, at, 4)? as usize;
        take(data, at + 8, length.checked_add(4)?)?;
        at += 12 + length;
    }
    Some(at)
}

fn png(data: &[u8]) -> Option<Facts> {
    if big(data, 8, 4)? != 13 || take(data, 12, 4)? != b"IHDR" {
        return None;
    }
    let (width, height) = (big(data, 16, 4)?, big(data, 20, 4)?);
    let header = take(data, 24, 5)?;
    let (depth, color) = (header[0], header[1]);
    let allowed: &[u8] = match color {
        0 => &[1, 2, 4, 8, 16],
        3 => &[1, 2, 4, 8],
        2 | 4 | 6 => &[8, 16],
        _ => return None,
    };
    if !allowed.contains(&depth)
        || width > 0x7fff_ffff
        || height > 0x7fff_ffff
        || header[2] != 0
        || header[3] != 0
        || header[4] > 1
    {
        return None;
    }
    let mut facts = Facts::new(ImageMediaType::Png, width, height);
    facts.deep = depth == 16;
    if color == 0 || color == 4 {
        facts.space = Space::Gray;
    }
    facts.has_alpha = color == 4 || color == 6;
    let mut palette = 0;
    let mut at = 33;
    loop {
        let length = big(data, at, 4)? as usize;
        let kind = take(data, at + 4, 4)?;
        if kind == b"IDAT" {
            facts.png_end = png_pixels_end(data, at);
            facts.truncated = facts.png_end.is_none();
            break;
        }
        let body = take(data, at + 8, length)?;
        match kind {
            b"PLTE" => palette = length / 3,
            b"tRNS" => {
                facts.has_alpha |= match color {
                    0 => length == 2,
                    2 => length == 6,
                    3 => length >= 1 && length <= palette,
                    _ => false,
                };
            }
            b"tEXt" | b"zTXt" | b"iTXt" => facts.carries_metadata |= png_text(kind, body),
            b"eXIf" if body.starts_with(b"II") || body.starts_with(b"MM") => {
                facts.carries_metadata = true;
                facts.orientation = facts.orientation.or_else(|| orientation(body));
            }
            b"IEND" => return None,
            _ => {}
        }
        at = at.checked_add(12 + length)?;
    }
    (color != 3 || palette > 0).then_some(facts)
}

fn jpeg(data: &[u8]) -> Option<Facts> {
    let mut at = 2;
    let mut frame: Option<Facts> = None;
    let mut exif_seen = false;
    let mut orientation_found = None;
    let mut metadata = false;
    loop {
        if *data.get(at)? != 0xff {
            // Bytes between segments are skipped, as libjpeg does.
            at += 1;
            continue;
        }
        let marker = *data.get(at + 1)?;
        match marker {
            0xff => {
                at += 1;
                continue;
            }
            0x00 | 0x01 | 0xd0..=0xd8 => {
                at += 2;
                continue;
            }
            0xd9 => return None,
            _ => {}
        }
        let length = big(data, at + 2, 2)? as usize;
        let body = take(data, at + 4, length.checked_sub(2)?)?;
        match marker {
            0xc0..=0xcf if ![0xc4, 0xc8, 0xcc].contains(&marker) => {
                let precision = *body.first()?;
                let height = big(body, 1, 2)?;
                let width = big(body, 3, 2)?;
                let mut found = Facts::new(ImageMediaType::Jpeg, width, height);
                found.deep = precision > 8;
                found.space = match *body.get(5)? {
                    1 => Space::Gray,
                    3 => Space::Srgb,
                    4 => Space::Cmyk,
                    _ => return None,
                };
                frame = Some(found);
            }
            0xe1 if body.starts_with(b"Exif\0\0") => {
                metadata = true;
                if !exif_seen {
                    exif_seen = true;
                    orientation_found = orientation(&body[6..]);
                }
            }
            0xe1 => metadata |= body.starts_with(b"http://ns.adobe.com/xap/1.0/\0"),
            0xe2 => metadata |= body.starts_with(b"ICC_PROFILE\0"),
            0xed => metadata |= body.starts_with(b"Photoshop 3.0\0"),
            0xda => {
                let mut facts = frame?;
                facts.carries_metadata = metadata;
                facts.orientation = orientation_found;
                facts.truncated = !jpeg_ends(data, at + 2 + length);
                return Some(facts);
            }
            _ => {}
        }
        at += 2 + length;
    }
}

/// Whether the end marker follows the picture data. The decoder fills a cut picture with grey
/// and says nothing, where libjpeg refuses it.
fn jpeg_ends(data: &[u8], mut at: usize) -> bool {
    while let Some(&byte) = data.get(at) {
        if byte != 0xff {
            at += 1;
            continue;
        }
        match data.get(at + 1) {
            None => return false,
            Some(0xd9) => return true,
            Some(0xff) => at += 1,
            Some(0x00 | 0x01 | 0xd0..=0xd8) => at += 2,
            // A table or the next scan of a progressive picture.
            Some(_) => match big(data, at + 2, 2) {
                Some(length) => at += 2 + length as usize,
                None => return false,
            },
        }
    }
    false
}

/// The position after the sub-blocks that start at `at`.
fn gif_blocks(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let size = usize::from(*data.get(at)?);
        at += 1 + size;
        if size == 0 {
            return Some(at);
        }
    }
}

/// The facts of a GIF, and its screen: what its frames are drawn on, which grows to hold them.
pub(super) fn gif(data: &[u8]) -> Option<(Facts, (u32, u32))> {
    let table = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 7) + 1)
        }
    };
    let mut width = little(data, 6, 2)?;
    let mut height = little(data, 8, 2)?;
    let mut at = 13 + table(*data.get(10)?);
    let mut frames = 0;
    let mut transparent = false;
    while let Some(&block) = data.get(at) {
        match block {
            0x21 => {
                let graphic = data.get(at + 1) == Some(&0xf9);
                if graphic && data.get(at + 2).is_some_and(|size| *size >= 4) {
                    transparent |= data.get(at + 3).is_some_and(|flags| flags & 1 != 0);
                }
                match gif_blocks(data, at + 2) {
                    Some(end) => at = end,
                    None => break,
                }
            }
            0x2c => {
                let Some(descriptor) = take(data, at + 1, 9) else {
                    break;
                };
                let end = gif_blocks(data, at + 10 + table(descriptor[8]) + 1);
                if end.is_none() && frames == 0 {
                    return None;
                }
                width = width.max(little(descriptor, 0, 2)? + little(descriptor, 4, 2)?);
                height = height.max(little(descriptor, 2, 2)? + little(descriptor, 6, 2)?);
                frames += 1;
                match end {
                    Some(end) => at = end,
                    None => break,
                }
            }
            _ => break,
        }
    }
    if frames == 0 {
        return None;
    }
    let mut facts = Facts::new(ImageMediaType::Gif, width, height);
    facts.animated = frames > 1;
    facts.has_alpha = transparent;
    Some((facts, (width, height)))
}

/// Width and height from the start of a `VP8 ` or `VP8L` chunk, and whether it says it has
/// transparency.
fn webp_frame(kind: &[u8], body: &[u8]) -> Option<(u32, u32, bool)> {
    match kind {
        b"VP8 " => {
            if body.get(3..6)? != [0x9d, 0x01, 0x2a] || body[0] & 1 != 0 {
                return None;
            }
            Some((
                little(body, 6, 2)? & 0x3fff,
                little(body, 8, 2)? & 0x3fff,
                false,
            ))
        }
        b"VP8L" => {
            if *body.first()? != 0x2f {
                return None;
            }
            let packed = little(body, 1, 4)?;
            Some((
                (packed & 0x3fff) + 1,
                ((packed >> 14) & 0x3fff) + 1,
                packed & (1 << 28) != 0,
            ))
        }
        _ => None,
    }
}

fn webp(data: &[u8]) -> Option<Facts> {
    let end = (little(data, 4, 4)? as usize).checked_add(8)?;
    let data = data.get(..end)?;
    let chunk = |at: usize| {
        let size = little(data, at + 4, 4)? as usize;
        Some((
            take(data, at, 4)?,
            take(data, at + 8, size)?,
            at + 8 + size + (size & 1),
        ))
    };
    let (kind, body, mut at) = chunk(12)?;
    if kind != b"VP8X" {
        let (width, height, alpha) = webp_frame(kind, body)?;
        let mut facts = Facts::new(ImageMediaType::Webp, width, height);
        facts.has_alpha = alpha;
        return Some(facts);
    }
    let flags = *body.first()?;
    let (width, height) = (little(body, 4, 3)? + 1, little(body, 7, 3)? + 1);
    let mut facts = Facts::new(ImageMediaType::Webp, width, height);
    facts.has_alpha = flags & 0x10 != 0;
    let animation = flags & 0x02 != 0;
    let mut frames = 0;
    let mut picture = false;
    while at < data.len() {
        let (kind, body, next) = chunk(at)?;
        match kind {
            b"ANMF" => frames += 1,
            b"ALPH" => facts.has_alpha = true,
            b"VP8 " | b"VP8L" => {
                let (inner_width, inner_height, alpha) = webp_frame(kind, body)?;
                if (inner_width, inner_height) != (width, height) {
                    return None;
                }
                facts.has_alpha |= alpha;
                picture = true;
            }
            b"ICCP" if flags & 0x20 != 0 => {
                facts.carries_metadata = true;
                facts.webp_profile = Some(at + 8..at + 8 + body.len());
            }
            b"EXIF" if flags & 0x08 != 0 => {
                facts.carries_metadata = true;
                let tiff = body.strip_prefix(b"Exif\0\0").unwrap_or(body);
                facts.orientation = facts.orientation.or_else(|| orientation(tiff));
            }
            b"XMP " => facts.carries_metadata |= flags & 0x04 != 0,
            _ => {}
        }
        at = next;
    }
    facts.animated = animation && frames > 1;
    let whole = if animation { frames > 0 } else { picture };
    whole.then_some(facts)
}
