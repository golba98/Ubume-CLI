//! Stored pictures, in the harness's own store and format, so that either program reads what
//! the other wrote. References: `dsh-attachment` and `dsh-attachment-local`.
//!
//! A picture is named by the hash of its stored bytes. One that already is a clean 8-bit sRGB
//! file within the limits is stored as it came; any other is turned, converted, scaled and
//! encoded again, with other bytes than the reference's encoder would make.

mod inspect;
mod jpeg;
mod pixels;
mod sys;

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, PoisonError};

use sha2::{Digest, Sha256};
use ubume_json::{Value, json};

use self::inspect::{Facts, Space};
use crate::computer_use::types::{ImageAttachmentRef, ImageDimensions};
use crate::env::Platform;
use crate::node_error::path_error_message;
use crate::path::Flavor;
use crate::provider_runtime::types::ImageMediaType;

pub const TOO_LARGE: &str = "Image exceeds the configured byte limit.";
pub const EMPTY: &str = "Image is empty.";
pub const INVALID: &str = "Unsupported or malformed image data.";
pub const TOO_MANY_PIXELS: &str = "Image exceeds the configured decoded-pixel limit.";
pub const SIDE_TOO_LARGE: &str = "Image exceeds the configured per-side pixel limit.";
pub const TYPE_MISMATCH: &str = "Declared image type does not match its bytes.";

const INVALID_REF: &str = "Attachment reference is invalid.";
const CORRUPT: &str = "Stored attachment failed integrity verification.";
const METADATA_MISMATCH: &str = "Stored attachment metadata does not match its reference.";
const WRITE_FAILED: &str = "Unable to persist image attachment.";

const QUALITIES: [u8; 3] = [85, 75, 60];

/// How many pictures are decoded, scaled and encoded at a time, as the reference's store allows:
/// each can take hundreds of megabytes. Its callers hand over nothing to cancel a wait with.
struct Slots {
    taken: Mutex<u8>,
    freed: Condvar,
}

static TRANSFORMS: Slots = Slots {
    taken: Mutex::new(0),
    freed: Condvar::new(),
};

/// One of the two places, held until it is dropped.
struct Slot;

fn transform_slot() -> Slot {
    let mut taken = TRANSFORMS
        .freed
        .wait_while(
            TRANSFORMS
                .taken
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            |taken| *taken >= 2,
        )
        .unwrap_or_else(PoisonError::into_inner);
    *taken += 1;
    Slot
}

impl Drop for Slot {
    fn drop(&mut self) {
        *TRANSFORMS
            .taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner) -= 1;
        TRANSFORMS.freed.notify_one();
    }
}

/// The limits of one stored picture: what is accepted, and what it is scaled down to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    pub max_image_bytes: u64,
    pub max_images_per_message: u64,
    pub max_message_image_bytes: u64,
    pub max_image_pixels: u64,
    pub max_image_dimension: u64,
    pub normalized_max_pixels: u64,
    pub normalized_max_dimension: u64,
    pub normalized_max_bytes: u64,
}

impl Default for ImageLimits {
    fn default() -> ImageLimits {
        ImageLimits {
            max_image_bytes: 20 * 1024 * 1024,
            max_images_per_message: 20,
            max_message_image_bytes: 200 * 1024 * 1024,
            max_image_pixels: 64_000_000,
            max_image_dimension: 8192,
            normalized_max_pixels: 2048 * 2048,
            normalized_max_dimension: 8192,
            normalized_max_bytes: 4 * 1024 * 1024,
        }
    }
}

/// A normalized picture, ready to be written.
struct Normalized {
    data: Vec<u8>,
    media_type: ImageMediaType,
    width: u32,
    height: u32,
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `requestImageDimensions`: the largest size with the same shape within `max_pixels`.
fn within_pixels(width: u32, height: u32, max_pixels: u64) -> (u32, u32) {
    let max = max_pixels as f64;
    let (width_f, height_f) = (f64::from(width), f64::from(height));
    let scale = (max / (width_f * height_f)).sqrt().min(1.0);
    if scale == 1.0 {
        return (width, height);
    }
    let fit = |long: f64, short: f64| {
        let mut new_long = (long * scale).floor().max(1.0);
        let other = |new_long: f64| (new_long * short / long).round().max(1.0);
        let mut new_short = other(new_long);
        while new_long * new_short > max && new_long > 1.0 {
            new_long -= 1.0;
            new_short = other(new_long);
        }
        (new_long as u32, new_short as u32)
    };
    if width >= height {
        fit(width_f, height_f)
    } else {
        let (height, width) = fit(height_f, width_f);
        (width, height)
    }
}

/// The size of the pixel budget, then of the long edge.
fn normalized_size(width: u32, height: u32, limits: &ImageLimits) -> (u32, u32) {
    let (width, height) = within_pixels(width, height, limits.normalized_max_pixels);
    let long = u64::from(width.max(height));
    if long <= limits.normalized_max_dimension {
        return (width, height);
    }
    let scale = limits.normalized_max_dimension as f64 / long as f64;
    let side = |length: u32| (f64::from(length) * scale).floor().max(1.0) as u32;
    (side(width), side(height))
}

/// The first quality that fits in `max_bytes`, else the smallest of them all.
fn encode_within(image: &image::DynamicImage, max_bytes: u64) -> Option<Vec<u8>> {
    let mut smallest: Option<Vec<u8>> = None;
    for quality in QUALITIES {
        let data = pixels::encode(image, quality)?;
        if data.len() as u64 <= max_bytes {
            return Some(data);
        }
        if smallest.as_ref().is_none_or(|one| data.len() < one.len()) {
            smallest = Some(data);
        }
    }
    smallest
}

/// The stored version of one checked and decoded picture.
fn normalize(
    data: &[u8],
    facts: &Facts,
    decoded: pixels::Decoded,
    limits: &ImageLimits,
) -> Result<Normalized, String> {
    let (width, height) = facts.oriented();
    let clean = facts.media_type != ImageMediaType::Gif
        && !facts.animated
        && !facts.carries_metadata
        && !decoded.profile
        && facts.orientation.is_none()
        && !facts.deep
        && facts.space == Space::Srgb
        && data.len() as u64 <= limits.normalized_max_bytes
        && u64::from(width) * u64::from(height) <= limits.normalized_max_pixels
        && u64::from(width.max(height)) <= limits.normalized_max_dimension;
    if clean {
        return Ok(Normalized {
            data: data.to_vec(),
            media_type: facts.media_type,
            width,
            height,
        });
    }
    let failed = || {
        let kind = facts.media_type.id()[6..].to_uppercase();
        let what = match (facts.media_type, facts.deep) {
            (ImageMediaType::Png, true) => "16-bit PNG".to_string(),
            (_, true) => format!("ushort {kind}"),
            _ => format!("uchar {kind}"),
        };
        format!("The {what} could not be converted to the normalized 8-bit sRGB form.")
    };
    let target = normalized_size(width, height, limits);
    let size = pixels::fitted(
        (width, height),
        target,
        facts.media_type == ImageMediaType::Jpeg,
    );
    let image = pixels::turned(decoded.image, facts.orientation);
    let image = pixels::resized(&image, size.0, size.1);
    let data = encode_within(&image, limits.normalized_max_bytes).ok_or_else(failed)?;
    let written = inspect::inspect(&data).ok_or_else(failed)?;
    if (written.width, written.height) != size {
        return Err(failed());
    }
    Ok(Normalized {
        data,
        media_type: written.media_type,
        width: size.0,
        height: size.1,
    })
}

/// The name shown for a picture: no folders, no control characters.
fn display_name(value: &str) -> Option<String> {
    let base = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base
        .chars()
        .filter(|one| !matches!(one, '\0'..='\u{1f}' | '\u{7f}'))
        .collect();
    let clean = ubume_text::js::slice(ubume_text::js::trim(&clean), 0, 255);
    (!clean.is_empty()).then(|| clean.to_string())
}

/// Checks, normalizes where needed and stores one picture. `folder` is
/// `<dsh_home>/attachments/v1`, absolute.
pub fn save_image(
    folder: &str,
    data: &[u8],
    media_type: ImageMediaType,
    name: Option<&str>,
    limits: &ImageLimits,
) -> Result<ImageAttachmentRef, String> {
    let slot = transform_slot();
    if data.len() as u64 > limits.max_image_bytes {
        return Err(TOO_LARGE.into());
    }
    if data.is_empty() {
        return Err(EMPTY.into());
    }
    let facts = inspect::inspect(data).ok_or(INVALID)?;
    let (width, height) = facts.oriented();
    if u64::from(width) * u64::from(height) > limits.max_image_pixels {
        return Err(TOO_MANY_PIXELS.into());
    }
    if u64::from(width.max(height)) > limits.max_image_dimension {
        return Err(SIDE_TOO_LARGE.into());
    }
    let decoded = pixels::decode(data, &facts).ok_or(INVALID)?;
    if facts.media_type != media_type {
        return Err(TYPE_MISMATCH.into());
    }
    let stored = normalize(data, &facts, decoded, limits)?;
    let digest = hex(&stored.data);
    let reference = ImageAttachmentRef {
        attachment_id: format!("sha256:{digest}"),
        media_type: stored.media_type,
        bytes: stored.data.len() as u64,
        width: stored.width.into(),
        height: stored.height.into(),
        name: name.and_then(display_name),
        original_dimensions: ((width, height) != (stored.width, stored.height)).then(|| {
            ImageDimensions {
                width: width.into(),
                height: height.into(),
            }
        }),
    };
    drop(slot);
    commit(folder, &digest, &stored.data)?;
    Ok(reference)
}

fn flavor() -> Flavor {
    if Platform::current().is_windows() {
        Flavor::Win32
    } else {
        Flavor::Posix
    }
}

fn join(folder: &str, parts: &[&str]) -> String {
    let mut all = vec![folder];
    all.extend_from_slice(parts);
    flavor().join(&all)
}

/// The hash in an attachment id that is exactly `sha256:` and 64 lower case hex digits.
fn id_hash(id: &str) -> Option<&str> {
    let hash = id.strip_prefix("sha256:")?;
    (hash.len() == 64
        && hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(hash)
}

/// Where the picture with `attachment_id` is kept, whether or not it is there. `None` for an id
/// of another shape.
pub fn object_path(folder: &str, attachment_id: &str) -> Option<String> {
    let hash = id_hash(attachment_id)?;
    Some(join(folder, &["objects", &hash[..2], hash]))
}

/// Creates a private folder and writes its entry, and those above it up to `boundary`, to the
/// disk. A folder that already exists may not be on the disk yet: another program may have just
/// made it.
fn durable_directory(path: &str, boundary: &str) -> Result<(), String> {
    sys::create_private_dir(Path::new(path))
        .map_err(|error| path_error_message(&error, "mkdir", path))?;
    let mut level = path.to_string();
    while level != boundary {
        let parent = flavor().dirname(&level).to_string();
        sys::sync_directory(Path::new(&parent))
            .map_err(|error| path_error_message(&error, "open", &parent))?;
        if parent == level {
            break;
        }
        level = parent;
    }
    Ok(())
}

/// The folder that holds `attachments/v1`, made durable once per process.
fn durable_home(folder: &str) -> Result<String, String> {
    static DURABLE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    let home = flavor().dirname(flavor().dirname(folder)).to_string();
    let mut durable = DURABLE.lock().unwrap_or_else(PoisonError::into_inner);
    if !durable.contains(&home) {
        // The root of the file system is its own parent.
        let mut root = home.clone();
        while flavor().dirname(&root) != root {
            root = flavor().dirname(&root).to_string();
        }
        durable_directory(&home, &root)?;
        durable.insert(home.clone());
    }
    Ok(home)
}

/// Writes the object through a staging file and links it into place, so that it appears whole
/// or not at all, also when another program stores the same picture at the same time.
fn commit(folder: &str, hash: &str, data: &[u8]) -> Result<(), String> {
    let folder = flavor().normalize(folder);
    let objects = join(&folder, &["objects"]);
    let bucket = join(&objects, &[&hash[..2]]);
    let staging = join(&folder, &["tmp"]);
    let home = durable_home(&folder)?;
    durable_directory(&bucket, &home)?;
    durable_directory(&staging, &home)?;
    let temporary = PathBuf::from(join(&staging, &[&uuid::Uuid::new_v4().to_string()]));
    let target = PathBuf::from(join(&bucket, &[hash]));
    let written = (|| -> io::Result<Option<()>> {
        let mut file = sys::create_private_file(&temporary)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        match fs::hard_link(&temporary, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if hex(&fs::read(&target)?) != hash {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error),
        }
        fs::remove_file(&temporary)?;
        sys::make_read_only(&target)?;
        sys::sync_directory(Path::new(&bucket))?;
        sys::sync_directory(Path::new(&objects))?;
        Ok(Some(()))
    })();
    match written {
        Ok(Some(())) => Ok(()),
        failed => {
            // Best effort: what failed is the error to report.
            let _ = fs::remove_file(&temporary);
            Err(match failed {
                Ok(_) => CORRUPT.into(),
                Err(_) => WRITE_FAILED.into(),
            })
        }
    }
}

/// The stored picture a reference names, verified against it.
pub fn load_image(folder: &str, reference: &Value) -> Result<(ImageMediaType, Vec<u8>), String> {
    let id = reference
        .get("attachmentId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (path, hash) = object_path(folder, id)
        .zip(id_hash(id))
        .ok_or(INVALID_REF)?;
    let data = fs::read(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            "Attachment object is missing."
        } else {
            "Unable to read image attachment."
        }
    })?;
    if hex(&data) != hash {
        return Err(CORRUPT.into());
    }
    let facts = inspect::inspect(&data).ok_or(INVALID)?;
    let (width, height) = facts.oriented();
    let number = |name: &str| reference.get(name).and_then(Value::as_u64);
    if reference.get("mediaType").and_then(Value::as_str) != Some(facts.media_type.id())
        || number("bytes") != Some(data.len() as u64)
        || number("width") != Some(width.into())
        || number("height") != Some(height.into())
    {
        return Err(METADATA_MISMATCH.into());
    }
    Ok((facts.media_type, data))
}

/// The identity of one derived version of a picture: everything that decides its bytes.
pub fn request_variant_id(attachment_id: &str, max_pixels: u64, max_bytes: u64) -> String {
    let descriptor = json!({
        "transformVersion": "request-image-v5",
        "attachmentId": attachment_id,
        "routePixelBudget": max_pixels,
        "encodedByteBudget": max_bytes,
        "encoding": {
            "webpQualities": [85, 75, 60],
            "webpEffort": 0,
            "jpegQualities": [85, 75, 60],
            "order": ["alpha:webp", "opaque:jpeg"],
            "colourspace": "srgb",
        },
    });
    format!(
        "sha256:{}",
        hex(ubume_json::stringify(&descriptor).as_bytes())
    )
}

/// Whether a derived picture may stand for a source with or without transparency.
fn alpha_fits(source: bool, derived: &Facts) -> bool {
    derived.has_alpha == source
        || (source && !derived.has_alpha && derived.media_type == ImageMediaType::Webp)
}

/// Writes a derived picture through a temporary file beside it.
fn write_cached(path: &str, data: &[u8]) -> io::Result<()> {
    let folder = flavor().dirname(path).to_string();
    sys::create_private_dir(Path::new(&folder))?;
    let temporary = format!("{path}.{}.tmp", uuid::Uuid::new_v4());
    let written = sys::create_private_file(Path::new(&temporary))
        .and_then(|mut file| file.write_all(data))
        .and_then(|()| fs::rename(&temporary, path));
    let _ = fs::remove_file(&temporary);
    written
}

/// A stored picture in the size a model is sent: at most `max_pixels`, and at most `max_bytes`
/// if any quality gets there. Derived versions are kept under `request-images`.
pub fn request_image(
    folder: &str,
    reference: &Value,
    max_pixels: u64,
    max_bytes: u64,
) -> Result<(ImageMediaType, Vec<u8>), String> {
    let _slot = transform_slot();
    let (media_type, data) = load_image(folder, reference)?;
    let facts = inspect::inspect(&data).ok_or(INVALID)?;
    let (width, height) = facts.oriented();
    let size = within_pixels(width, height, max_pixels);
    let id = reference
        .get("attachmentId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let variant = request_variant_id(id, max_pixels, max_bytes);
    let hash = &variant["sha256:".len()..];
    let path = join(folder, &["request-images", &hash[..2], hash]);
    let cached = fs::read(&path).ok().filter(|bytes| {
        inspect::inspect(bytes).is_some_and(|cached| {
            let (cached_width, cached_height) = cached.oriented();
            !cached.deep
                && cached.space == Space::Srgb
                && cached_width <= size.0
                && cached_height <= size.1
                && alpha_fits(facts.has_alpha, &cached)
        })
    });
    if let Some(bytes) = cached {
        let cached = inspect::inspect(&bytes).ok_or(INVALID)?;
        return Ok((cached.media_type, bytes));
    }
    if size == (width, height) && data.len() as u64 <= max_bytes {
        return Ok((media_type, data));
    }
    let decoded = pixels::decode(&data, &facts).ok_or(INVALID)?;
    let size = pixels::fitted((width, height), size, media_type == ImageMediaType::Jpeg);
    let image = pixels::turned(decoded.image, facts.orientation);
    let image = pixels::resized(&image, size.0, size.1);
    let failed = "Encoded model-request image does not match its verified 8-bit sRGB metadata.";
    let derived = encode_within(&image, max_bytes).ok_or(failed)?;
    let written = inspect::inspect(&derived).ok_or(failed)?;
    if !alpha_fits(facts.has_alpha, &written) {
        return Err(failed.into());
    }
    write_cached(&path, &derived).map_err(|error| path_error_message(&error, "open", &path))?;
    Ok((written.media_type, derived))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn only_two_pictures_are_transformed_at_a_time() {
        let folder = tempfile::tempdir().unwrap();
        let store = folder.path().join("attachments/v1");
        let store = store.to_str().unwrap();
        let mut data = io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        let data = data.into_inner();
        let save = || {
            save_image(
                store,
                &data,
                ImageMediaType::Png,
                None,
                &ImageLimits::default(),
            )
        };
        let stored = save().unwrap();
        let reference = json!({
            "attachmentId": stored.attachment_id,
            "mediaType": "image/png",
            "bytes": stored.bytes,
            "width": 4,
            "height": 4,
        });
        let request = || request_image(store, &reference, 100, 100_000);

        let held = (transform_slot(), transform_slot());
        std::thread::scope(|scope| {
            let (done, finished) = mpsc::channel();
            let other = done.clone();
            scope.spawn(move || done.send(save().is_ok()));
            scope.spawn(move || other.send(request().is_ok()));
            assert!(finished.recv_timeout(Duration::from_millis(500)).is_err());
            drop(held.0);
            // One free place is enough for both, one after the other.
            let patience = Duration::from_secs(20);
            assert_eq!(finished.recv_timeout(patience), Ok(true));
            assert_eq!(finished.recv_timeout(patience), Ok(true));
        });
    }
}
