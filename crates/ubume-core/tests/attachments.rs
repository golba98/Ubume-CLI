//! The attachment store against the harness's own: `golden/core/attachments.json`, and the two
//! stores reading each other's files when the reference is there.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use base64::Engine;
use image::RgbaImage;
use ubume_core::attachments::{
    ImageLimits, load_image, object_path, request_image, request_variant_id, save_image,
};
use ubume_core::computer_use::types::ImageAttachmentRef;
use ubume_core::provider_runtime::types::ImageMediaType;
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden, oracle_dir};

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(value.as_str().unwrap())
        .unwrap()
}

fn media(id: &str) -> ImageMediaType {
    ImageMediaType::from_id(id).unwrap()
}

fn text(folder: &Path) -> String {
    folder.to_str().unwrap().to_string()
}

fn limits(over: &serde_json::Value) -> ImageLimits {
    let mut limits = ImageLimits::default();
    for (name, value) in over.as_object().into_iter().flatten() {
        let value = value.as_u64().unwrap();
        *match name.as_str() {
            "maxImageBytes" => &mut limits.max_image_bytes,
            "maxImagePixels" => &mut limits.max_image_pixels,
            "maxImageDimension" => &mut limits.max_image_dimension,
            "normalizedImageMaxPixels" => &mut limits.normalized_max_pixels,
            "normalizedImageMaxDimension" => &mut limits.normalized_max_dimension,
            "normalizedImageMaxBytes" => &mut limits.normalized_max_bytes,
            other => panic!("unknown limit {other}"),
        } = value;
    }
    limits
}

/// The pixels with the colour of a transparent one weighed by how much of it is seen.
fn pixels(data: &[u8]) -> RgbaImage {
    let mut image = image::load_from_memory(data).unwrap().into_rgba8();
    for pixel in image.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for sample in &mut pixel.0[..3] {
            *sample = (u32::from(*sample) * alpha / 255) as u8;
        }
    }
    image
}

/// The mean differences out of 255: of the colour samples, and of the alpha samples. They are
/// kept apart because alpha is equal in an opaque picture and would hide a quarter of the colour.
fn apart(one: &RgbaImage, other: &RgbaImage) -> (f64, f64) {
    assert_eq!(one.dimensions(), other.dimensions());
    let (mut color, mut alpha) = (0, 0);
    for (a, b) in one.pixels().zip(other.pixels()) {
        for channel in 0..3 {
            color += u64::from(a[channel].abs_diff(b[channel]));
        }
        alpha += u64::from(a[3].abs_diff(b[3]));
    }
    let count = f64::from(one.width()) * f64::from(one.height());
    (color as f64 / (3.0 * count), alpha as f64 / count)
}

fn difference(one: &[u8], other: &[u8]) -> (f64, f64) {
    apart(&pixels(one), &pixels(other))
}

#[test]
fn a_difference_in_colour_is_not_diluted_by_equal_alpha() {
    let one = RgbaImage::from_pixel(2, 2, image::Rgba([10, 10, 10, 255]));
    let other = RgbaImage::from_pixel(2, 2, image::Rgba([14, 14, 14, 255]));
    assert_eq!(apart(&one, &other), (4.0, 0.0));
    let clear = RgbaImage::from_pixel(2, 2, image::Rgba([10, 10, 10, 250]));
    assert_eq!(apart(&one, &clear), (0.0, 5.0));
}

/// Everything of a reference but the two facts that depend on the encoder.
fn facts(reference: &serde_json::Value) -> serde_json::Value {
    let mut reference = reference.clone();
    let map = reference.as_object_mut().unwrap();
    map.remove("attachmentId");
    map.remove("bytes");
    reference
}

fn as_json(reference: &ImageAttachmentRef) -> serde_json::Value {
    serde_json::to_value(reference).unwrap()
}

// Where this store differs from the reference. Each entry is asserted, so that a change either
// way is noticed.

/// Scaled pictures further from the reference's pixels than the rest, with the difference they
/// may have. libwebp scales a WebP while decoding it, on its half-size colour planes, which
/// cannot be asked of it here. The GIF is hard-edged colour blocks far below their size, where
/// a difference of 1 before encoding becomes 4 after it. CMYK is turned into RGB without libvips'
/// printing profile, which this program does not carry.
const FARTHER: [(&str, f64); 4] = [
    ("jpeg cmyk", 21.5),
    ("scaled webp 90x7", 9.5),
    ("scaled webp 7x90", 7.5),
    ("scaled gif", 6.0),
];

/// JPEGs that only lack their end marker, or half of it. libjpeg keeps one when its bit reader
/// never looked past the data, which depends on the picture; here the marker has to be there.
const REFUSED_HERE: [&str; 2] = ["jpeg cut to 324", "jpeg cut to 325"];

#[test]
fn pictures_are_checked_and_stored_as_the_reference_stores_them() {
    let golden: serde_json::Value = load_golden("core", "attachments.json");
    let folder = tempfile::tempdir().unwrap();
    let folder = text(&folder.path().join("attachments/v1"));
    let mut report = Report::default();
    let mut largest = (0.0, String::new());
    let mut largest_alpha = 0.0;
    for case in golden["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let data = bytes(&case["data"]);
        let limits = limits(&case["limits"]);
        let got = save_image(
            &folder,
            &data,
            media(case["mediaType"].as_str().unwrap()),
            case["fileName"].as_str(),
            &limits,
        );
        let want = &case["ref"];
        if REFUSED_HERE.contains(&name) {
            report.check(
                || name.to_string(),
                got.err(),
                Some("Unsupported or malformed image data.".to_string()),
            );
            continue;
        }
        let (got, want) = match (got, want.is_null()) {
            (Ok(got), false) => (got, want),
            (got, _) => {
                report.check(
                    || name.to_string(),
                    got.map(|got| as_json(&got).to_string()),
                    match case["error"].as_str() {
                        Some(error) => Err(error.to_string()),
                        None => Ok(want.to_string()),
                    },
                );
                continue;
            }
        };
        let stored = fs::read(object_path(&folder, &got.attachment_id).unwrap()).unwrap();
        assert_eq!(stored.len() as u64, got.bytes, "{name}");
        if case["stored"].is_null() {
            report.check(|| name.to_string(), as_json(&got), want.clone());
            report.check(|| format!("{name}: bytes"), stored == data, true);
            continue;
        }
        let theirs = bytes(&case["stored"]);
        report.check(|| name.to_string(), facts(&as_json(&got)), facts(want));
        report.check(|| format!("{name}: changed"), stored != data, true);
        // Both encoders meet the byte limit, or neither can.
        report.check(
            || format!("{name}: {} bytes within the limit", got.bytes),
            got.bytes <= limits.normalized_max_bytes,
            theirs.len() as u64 <= limits.normalized_max_bytes,
        );
        if as_json(&got)["width"] != want["width"] || as_json(&got)["height"] != want["height"] {
            continue;
        }
        let (color, alpha) = difference(&stored, &theirs);
        report.check(
            || format!("{name}: alpha {alpha:.2} apart"),
            alpha < 3.0,
            true,
        );
        if let Some((_, bound)) = FARTHER.iter().find(|(farther, _)| *farther == name) {
            report.check(
                || format!("{name}: colours {color:.2} apart"),
                color >= 3.0 && color < *bound,
                true,
            );
            println!("{name}: colours {color:.3}, alpha {alpha:.3} apart");
        } else {
            report.check(
                || format!("{name}: colours {color:.2} apart"),
                color < 3.0,
                true,
            );
        }
        if color > largest.0 && !FARTHER.iter().any(|(farther, _)| *farther == name) {
            largest = (color, name.to_string());
        }
        largest_alpha = f64::max(largest_alpha, alpha);
    }
    println!(
        "largest mean colour difference: {:.3} ({})",
        largest.0, largest.1
    );
    println!("largest mean alpha difference: {largest_alpha:.3}");
    report.finish("attachments");
}

#[test]
fn pictures_for_a_model_request_are_derived_as_the_reference_derives_them() {
    let golden: serde_json::Value = load_golden("core", "attachments.json");
    let folder = tempfile::tempdir().unwrap();
    let folder = text(&folder.path().join("attachments/v1"));
    let mut report = Report::default();
    for case in golden["requests"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let object = bytes(&case["object"]);
        let id = case["ref"]["attachmentId"].as_str().unwrap();
        let path = object_path(&folder, id).unwrap();
        fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        if !Path::new(&path).exists() {
            fs::write(&path, &object).unwrap();
        }
        let (max_pixels, max_bytes) = (
            case["maxPixels"].as_u64().unwrap(),
            case["maxBytes"].as_u64().unwrap(),
        );
        report.check(
            || format!("{name}: identity"),
            request_variant_id(id, max_pixels, max_bytes),
            case["variantId"].as_str().unwrap().to_string(),
        );
        let reference: Value = ubume_json::parse(&case["ref"].to_string()).unwrap();
        let (media_type, data) = request_image(&folder, &reference, max_pixels, max_bytes).unwrap();
        report.check(
            || format!("{name}: type"),
            media_type.id(),
            case["mediaType"].as_str().unwrap(),
        );
        report.check(
            || format!("{name}: unchanged"),
            data == object,
            case["unchanged"].as_bool().unwrap(),
        );
        let theirs = bytes(&case["data"]);
        let size = |data: &[u8]| pixels(data).dimensions();
        report.check(|| format!("{name}: size"), size(&data), size(&theirs));
        if size(&data) == size(&theirs) {
            let (color, alpha) = difference(&data, &theirs);
            println!("{name}: colours {color:.3}, alpha {alpha:.3} apart");
            report.check(|| format!("{name}: colours"), color < 3.0, true);
            report.check(|| format!("{name}: alpha"), alpha < 3.0, true);
        }
        // The second time it comes from the cache, the same.
        let again = request_image(&folder, &reference, max_pixels, max_bytes).unwrap();
        report.check(
            || format!("{name}: again"),
            again == (media_type, data),
            true,
        );
    }
    report.finish("attachment requests");
}

fn sample() -> Vec<u8> {
    let image = RgbaImage::from_fn(48, 32, |x, y| {
        image::Rgba([(x * 5) as u8, (y * 7) as u8, 90, 255])
    });
    let mut data = std::io::Cursor::new(Vec::new());
    image.write_to(&mut data, image::ImageFormat::Png).unwrap();
    data.into_inner()
}

fn encoded(image: image::DynamicImage) -> Vec<u8> {
    let mut data = std::io::Cursor::new(Vec::new());
    image.write_to(&mut data, image::ImageFormat::Png).unwrap();
    data.into_inner()
}

#[test]
fn a_cached_version_is_used_only_when_it_could_have_been_derived() {
    use image::{DynamicImage, ImageBuffer, Luma, Rgb, RgbImage, Rgba};

    let folder = tempfile::tempdir().unwrap();
    let store = text(&folder.path().join("attachments/v1"));
    let source =
        encoded(RgbImage::from_fn(40, 30, |x, y| Rgb([x as u8 * 6, y as u8 * 8, 90])).into());
    let limits = ImageLimits::default();
    let stored = save_image(&store, &source, ImageMediaType::Png, None, &limits).unwrap();
    let value: Value = ubume_json::parse(&as_json(&stored).to_string()).unwrap();
    let derive = || request_image(&store, &value, 300, 100_000).unwrap();
    let derived = derive();
    let (width, height) = pixels(&derived.1).dimensions();
    let hash = request_variant_id(&stored.attachment_id, 300, 100_000).replace("sha256:", "");
    let cache = Path::new(&store)
        .join("request-images")
        .join(&hash[..2])
        .join(&hash);
    assert_eq!(fs::read(&cache).unwrap(), derived.1);

    let unfit: [(&str, DynamicImage); 4] = [
        ("too large", RgbImage::new(width + 1, height).into()),
        (
            "with transparency the source has not",
            RgbaImage::from_pixel(width, height, Rgba([1, 2, 3, 9])).into(),
        ),
        (
            "of 16 bits",
            ImageBuffer::from_pixel(width, height, Rgb([7u16, 8, 9])).into(),
        ),
        (
            "grey",
            ImageBuffer::from_pixel(width, height, Luma([7u8])).into(),
        ),
    ];
    for (name, planted) in unfit {
        fs::write(&cache, encoded(planted)).unwrap();
        assert_eq!(derive(), derived, "{name}");
        assert_eq!(fs::read(&cache).unwrap(), derived.1, "{name}");
    }

    let other = encoded(RgbImage::from_pixel(width, height, Rgb([255, 0, 255])).into());
    fs::write(&cache, &other).unwrap();
    assert_eq!(derive(), (ImageMediaType::Png, other));
}

#[test]
fn only_an_id_of_the_exact_shape_becomes_a_path() {
    let hash = "a".repeat(64);
    let good = format!("sha256:{hash}");
    assert!(object_path("/store", &good).unwrap().ends_with(&hash));
    for id in [
        String::new(),
        hash.clone(),
        format!("sha256:{}", "a".repeat(63)),
        format!("sha256:{}", "A".repeat(64)),
        format!("sha256:{}", "../".repeat(22)),
        format!("{good}\n"),
        format!(" {good}"),
    ] {
        assert_eq!(object_path("/store", &id), None, "{id:?}");
        let error = load_image("/store", &json!({ "attachmentId": id })).unwrap_err();
        assert_eq!(error, "Attachment reference is invalid.");
    }
}

#[test]
fn a_stored_picture_that_no_longer_matches_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let store = text(&folder.path().join("attachments/v1"));
    let data = sample();
    let limits = ImageLimits::default();
    let reference = save_image(&store, &data, ImageMediaType::Png, None, &limits).unwrap();
    let value: Value = ubume_json::parse(&as_json(&reference).to_string()).unwrap();
    assert_eq!(load_image(&store, &value).unwrap().1, data);

    for (key, wrong) in [
        ("width", json!(47)),
        ("height", json!(33)),
        ("bytes", json!(1)),
        ("mediaType", json!("image/jpeg")),
    ] {
        let mut changed = value.clone();
        if let Value::Object(map) = &mut changed {
            map.insert(key.into(), wrong);
        }
        assert_eq!(
            load_image(&store, &changed).unwrap_err(),
            "Stored attachment metadata does not match its reference.",
            "{key}"
        );
    }

    let path = object_path(&store, &reference.attachment_id).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(
        load_image(&store, &value).unwrap_err(),
        "Attachment object is missing."
    );
    fs::write(&path, b"something else").unwrap();
    assert_eq!(
        load_image(&store, &value).unwrap_err(),
        "Stored attachment failed integrity verification."
    );
    assert_eq!(
        save_image(&store, &data, ImageMediaType::Png, None, &limits).unwrap_err(),
        "Stored attachment failed integrity verification."
    );
}

#[cfg(unix)]
#[test]
fn a_stored_file_is_read_only_in_private_folders_and_nothing_is_left_in_staging() {
    use std::os::unix::fs::PermissionsExt;

    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("dsh");
    let store = text(&home.join("attachments/v1"));
    let reference = save_image(
        &store,
        &sample(),
        ImageMediaType::Png,
        None,
        &ImageLimits::default(),
    )
    .unwrap();
    let object = object_path(&store, &reference.attachment_id).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(Path::new(&object)), 0o400);
    assert_eq!(mode(Path::new(&object).parent().unwrap()), 0o700);
    assert_eq!(mode(&home.join("attachments/v1/tmp")), 0o700);
    assert_eq!(mode(&home), 0o700);
    assert_eq!(
        fs::read_dir(home.join("attachments/v1/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn many_writers_of_one_picture_all_get_the_one_stored_file() {
    let folder = tempfile::tempdir().unwrap();
    let store = text(&folder.path().join("attachments/v1"));
    let data = sample();
    let ids: HashSet<String> = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let limits = ImageLimits::default();
                    save_image(&store, &data, ImageMediaType::Png, None, &limits)
                        .unwrap()
                        .attachment_id
                })
            })
            .collect();
        writers.into_iter().map(|one| one.join().unwrap()).collect()
    });
    assert_eq!(ids.len(), 1);
    let id = ids.iter().next().unwrap();
    assert_eq!(fs::read(object_path(&store, id).unwrap()).unwrap(), data);
}

/// Cut and altered files of every kind, with limits that make each step run. Nothing may
/// panic, and what is accepted can be read back.
#[test]
fn damaged_pictures_are_refused_or_stored_and_never_panic() {
    let golden: serde_json::Value = load_golden("core", "attachments.json");
    let folder = tempfile::tempdir().unwrap();
    let store = text(&folder.path().join("attachments/v1"));
    let limits = ImageLimits {
        max_image_pixels: 1 << 20,
        normalized_max_pixels: 100,
        ..ImageLimits::default()
    };
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let mut tried = 0;
    for case in golden["cases"].as_array().unwrap() {
        if !case["error"].is_null() {
            continue;
        }
        let data = bytes(&case["data"]);
        let kind = media(case["mediaType"].as_str().unwrap());
        for _ in 0..60 {
            let mut altered = data.clone();
            for _ in 0..1 + random(4) {
                if altered.is_empty() {
                    break;
                }
                let at = random(altered.len());
                match random(4) {
                    0 => altered[at] ^= 1 << random(8),
                    1 => altered[at] = [0, 1, 0x7f, 0x80, 0xff][random(5)],
                    2 => altered.truncate(at),
                    _ => {
                        altered.insert(at, random(256) as u8);
                    }
                }
            }
            tried += 1;
            if let Ok(reference) = save_image(&store, &altered, kind, None, &limits) {
                let value = ubume_json::parse(&as_json(&reference).to_string()).unwrap();
                load_image(&store, &value).unwrap();
                request_image(&store, &value, 30, 500).unwrap();
            }
        }
    }
    assert!(tried > 5000, "{tried}");
}

/// Runs the harness's store in Node: `save` stores a file and prints the reference, `read`
/// reads a reference back and derives its request version.
const REFERENCE_STORE: &str = r#"
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
const [modulePath, folder, action, input] = process.argv.slice(1);
const store = await import(pathToFileURL(modulePath).href);
if (action === "save") {
  const ref = await store.saveImageFile(folder, { data: readFileSync(input), mediaType: "image/png", name: "theirs.png" },
    { maxImageBytes: 1e9, maxImagePixels: 1e9, maxImageDimension: 1e5 }, { maxPixels: 600, maxDimension: 8192, maxBytes: 1e6 });
  process.stdout.write(JSON.stringify(ref));
} else {
  const image = await store.readImageFile(folder, JSON.parse(input));
  const version = await store.readRequestImageFile(folder, image, { maxPixels: 100, maxBytes: 1e6 });
  process.stdout.write(JSON.stringify({ bytes: image.data.length, variantId: version.variantId,
    data: Buffer.from(version.data).toString("base64") }));
}
"#;

#[test]
fn either_store_reads_what_the_other_stored() {
    let Some(oracle) = oracle_dir() else { return };
    let module = oracle.join("node_modules/@deepseek-ai/dsh-attachment-local/lib/index.js");
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let store = text(&root.join("attachments/v1"));
    let run = |action: &str, input: &str| -> Value {
        let output = Command::new("node")
            .args(["--input-type=module", "-e", REFERENCE_STORE])
            .arg(&module)
            .args([&store, action, input])
            .output()
            .expect("node runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        ubume_json::parse_slice(&output.stdout).unwrap()
    };

    // Stored here, read there: as it came and scaled.
    for max_pixels in [2048 * 2048, 600] {
        let limits = ImageLimits {
            normalized_max_pixels: max_pixels,
            ..ImageLimits::default()
        };
        let reference = save_image(&store, &sample(), ImageMediaType::Png, None, &limits).unwrap();
        let theirs = run("read", &as_json(&reference).to_string());
        assert_eq!(theirs["bytes"].as_u64(), Some(reference.bytes));
        let value = ubume_json::parse(&as_json(&reference).to_string()).unwrap();
        // The version they derived and kept is found here under the same identity.
        let (_, data) = request_image(&store, &value, 100, 1_000_000).unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD.encode(data),
            theirs["data"].as_str().unwrap()
        );
    }

    // Stored there, read here.
    let input = root.join("theirs.png");
    fs::write(&input, sample()).unwrap();
    let reference = run("save", input.to_str().unwrap());
    let (media_type, data) = load_image(&store, &reference).unwrap();
    // The sample has a transparency channel, so the reference encodes it as WebP.
    assert_eq!(media_type, ImageMediaType::Webp);
    assert_eq!(Some(data.len() as u64), reference["bytes"].as_u64());
    request_image(&store, &reference, 100, 1_000_000).unwrap();
}
