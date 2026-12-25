//! Builds the content blocks of a harness prompt, storing attached images in the harness's
//! own attachment store first.

use ubume_json::{Object, Value, json};

use super::super::messages::HarnessError;
use crate::attachments::{ImageLimits, save_image};
use crate::computer_use::types::ImageAttachmentRef;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::provider_runtime::types::ProviderImageAttachment;

/// The most images one prompt may carry.
pub const MAX_IMAGES_PER_MESSAGE: usize = 20;

/// The largest image file accepted, as the attachment store's `DEFAULT_MAX_IMAGE_BYTES`.
pub const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// The reference as the harness writes it after an import, in its order of keys.
fn reference_block(reference: ImageAttachmentRef) -> Value {
    let mut attachment = Object::new();
    attachment.insert("attachmentId".into(), reference.attachment_id.into());
    attachment.insert("mediaType".into(), reference.media_type.id().into());
    attachment.insert("width".into(), reference.width.into());
    attachment.insert("height".into(), reference.height.into());
    attachment.insert("bytes".into(), reference.bytes.into());
    if let Some(name) = reference.name {
        attachment.insert("name".into(), name.into());
    }
    if let Some(size) = &reference.original_dimensions {
        attachment.insert(
            "originalDimensions".into(),
            json!({ "width": size.width, "height": size.height }),
        );
    }
    json!({ "type": "image", "attachment": attachment })
}

/// The prompt as content blocks: its text, then one image block per attachment, each image
/// first stored in the harness's attachment store under `dsh_home`.
pub fn build_local_harness_prompt_content_blocks(
    dsh_home: &str,
    prompt: &str,
    attachments: &[ProviderImageAttachment],
    host: &Host,
) -> Result<Vec<Value>, HarnessError> {
    let mut blocks = vec![json!({ "type": "text", "text": prompt })];
    if attachments.is_empty() {
        return Ok(blocks);
    }
    if dsh_home.is_empty() {
        return Err(HarnessError::new(
            "Local Harness image storage is unavailable.",
        ));
    }
    if attachments.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(HarnessError::new(format!(
            "Local Harness accepts at most {MAX_IMAGES_PER_MESSAGE} images in one prompt."
        )));
    }
    let directory = host
        .flavor()
        .resolve(&host.cwd, &[dsh_home, "attachments", "v1"]);
    for attachment in attachments {
        let info = std::fs::metadata(&attachment.path).map_err(|error| {
            HarnessError::new(path_error_message(&error, "stat", &attachment.path))
        })?;
        if !info.is_file() || info.len() > MAX_IMAGE_BYTES {
            return Err(HarnessError::new(format!(
                "Local Harness image attachment must be a regular file at most {MAX_IMAGE_BYTES} bytes."
            )));
        }
        let data = std::fs::read(&attachment.path).map_err(|error| {
            HarnessError::new(path_error_message(&error, "open", &attachment.path))
        })?;
        let reference = save_image(
            &directory,
            &data,
            attachment.media_type,
            Some(&attachment.name),
            &ImageLimits::default(),
        )
        .map_err(HarnessError::new)?;
        blocks.push(reference_block(reference));
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};
    use crate::provider_runtime::types::ImageMediaType;

    #[test]
    fn an_attachment_that_is_not_a_regular_file_is_refused_before_anything_is_imported() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_string_lossy().into_owned();
        let host = Host::new(Platform::Linux, Env::new(Platform::Linux), &path, &path);
        let attachment = ProviderImageAttachment {
            path: path.clone(),
            media_type: ImageMediaType::Png,
            name: "folder.png".to_string(),
            bytes: 1,
        };
        let error = build_local_harness_prompt_content_blocks(&path, "look", &[attachment], &host)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Local Harness image attachment must be a regular file at most 20971520 bytes."
        );
    }

    fn chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let named = [kind, body].concat();
        let crc = !named.iter().fold(!0u32, |mut crc, byte| {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
            crc
        });
        let length = (body.len() as u32).to_be_bytes();
        [&length[..], &named, &crc.to_be_bytes()].concat()
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(width, height)
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        data.into_inner()
    }

    /// A small PNG of exactly `size` bytes: a private chunk, which is no metadata, fills it.
    fn png_of(size: usize) -> Vec<u8> {
        let mut data = png(4, 4);
        let filler = chunk(b"abCd", &vec![0; size - data.len() - 12]);
        // After the signature and the header chunk.
        data.splice(33..33, filler);
        assert_eq!(data.len(), size);
        data
    }

    /// The attachment the prompt block carries, or why there is none.
    fn imported(data: &[u8]) -> Result<Value, String> {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_string_lossy().into_owned();
        let path = folder.path().join("in.png").to_string_lossy().into_owned();
        std::fs::write(&path, data).unwrap();
        let host = Host::new(
            Platform::current(),
            Env::new(Platform::current()),
            &root,
            &root,
        );
        let attachment = ProviderImageAttachment {
            path,
            media_type: ImageMediaType::Png,
            name: "in.png".to_string(),
            bytes: data.len() as u64,
        };
        build_local_harness_prompt_content_blocks(&root, "look", &[attachment], &host)
            .map(|blocks| blocks[1]["attachment"].clone())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn prompt_pictures_are_imported_with_the_default_limits_of_the_store() {
        assert_eq!(
            ImageLimits::default(),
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
        );
        // Stored as it came up to exactly 4 MiB, encoded again one byte above.
        let stored = imported(&png_of(4 * 1024 * 1024)).unwrap();
        assert_eq!(stored["mediaType"], "image/png");
        assert_eq!(stored["bytes"].as_u64(), Some(4 * 1024 * 1024));
        let encoded = imported(&png_of(4 * 1024 * 1024 + 1)).unwrap();
        assert_eq!(encoded["mediaType"], "image/jpeg");

        let scaled = imported(&png(2049, 2049)).unwrap();
        assert_eq!(scaled["width"].as_u64(), Some(2048));
        assert_eq!(scaled["height"].as_u64(), Some(2048));
        assert_eq!(
            imported(&png(8193, 1)).unwrap_err(),
            "Image exceeds the configured per-side pixel limit."
        );
        // Only the header counts for this one.
        let mut many = png(1, 1);
        let header = [
            &8001u32.to_be_bytes()[..],
            &8001u32.to_be_bytes(),
            &[8, 2, 0, 0, 0],
        ]
        .concat();
        many.splice(8..33, chunk(b"IHDR", &header));
        assert_eq!(
            imported(&many).unwrap_err(),
            "Image exceeds the configured decoded-pixel limit."
        );
    }

    #[test]
    fn a_relative_harness_home_is_taken_from_the_folder_of_the_host() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_string_lossy().into_owned();
        let path = folder.path().join("in.png").to_string_lossy().into_owned();
        std::fs::write(&path, png(2, 2)).unwrap();
        let host = Host::new(
            Platform::current(),
            Env::new(Platform::current()),
            &root,
            &root,
        );
        let attachment = ProviderImageAttachment {
            path,
            media_type: ImageMediaType::Png,
            name: "in.png".to_string(),
            bytes: 1,
        };
        build_local_harness_prompt_content_blocks("relative-home", "look", &[attachment], &host)
            .unwrap();
        assert!(
            folder
                .path()
                .join("relative-home/attachments/v1/objects")
                .is_dir()
        );
    }
}
