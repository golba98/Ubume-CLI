//! The `read_image` tool, and the stored pictures as a model request reads them.
//! References: `dsh-tool-fs` `read-image.ts` and `dsh-llm-pi-ai`.

use std::fs::File;
use std::io::Read;
use std::sync::Arc;

use ubume_core::Host;
use ubume_core::attachments::{self, ImageLimits};
use ubume_core::computer_use::types::ImageAttachmentRef;
use ubume_core::path::Flavor;
use ubume_core::provider_runtime::types::ImageMediaType;
use ubume_json::{Object, Value, json};
use ubume_text::js;

use crate::fs::{FsError, FsErrorCode, FsTarget, Observation, local};
use crate::message::{ContentBlock, ToolSchema};
use crate::model::{ImageSource, RequestImage};
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};
use crate::tools::files::{fs_error, resolve, session_cwd};

/// The pixels and bytes of one picture in a request, as `dsh-llm-pi-ai` sets them.
const REQUEST_MAX_PIXELS: u64 = 2048 * 2048;
const REQUEST_MAX_BYTES: u64 = 1024 * 1024;

const DESCRIPTION: &str = "Read a PNG/JPEG/WebP/GIF file and return the image itself. A path \
     without a file extension is accepted; the format is detected from the file content, so \
     normalized attachment paths can be passed directly without copying or renaming. Harness \
     validates and downscales large supported images before the next model request, so use this \
     tool directly instead of installing image libraries or creating thumbnails merely to \
     inspect an image. Independent files may be read concurrently in small batches. Requires the \
     current model to accept image input.";

/// The folder of the attachment store in the harness home.
fn store_folder(flavor: Flavor, cwd: &str, dsh_home: &str) -> String {
    flavor.resolve(cwd, &[dsh_home, "attachments", "v1"])
}

pub fn kit(shared: &Shared) -> Kit {
    Kit {
        tools: vec![read_image_tool(shared.config.home.clone())],
        ..Kit::default()
    }
}

/// The tool, storing what it reads under `dsh_home`.
pub fn read_image_tool(dsh_home: String) -> Arc<dyn Tool> {
    let parameters = json!({
        "type": "object",
        "properties": {
            "file_path": {
                "type": "string",
                "description": "Path to the image file, resolved by the filesystem backend."
            }
        },
        "required": ["file_path"]
    });
    let parameters = match parameters {
        Value::Object(parameters) => parameters,
        _ => Object::new(),
    };
    Arc::new(ReadImage {
        schema: ToolSchema {
            name: "read_image".to_string(),
            description: DESCRIPTION.to_string(),
            parameters,
        },
        dsh_home,
    })
}

/// The pictures of the harness home `dsh_home`, each in the size a model server accepts.
pub struct StoredImages {
    folder: String,
}

impl StoredImages {
    /// A relative `dsh_home` is taken from the folder of `host`.
    pub fn new(host: &Host, dsh_home: &str) -> StoredImages {
        StoredImages {
            folder: store_folder(host.flavor(), &host.cwd, dsh_home),
        }
    }
}

impl ImageSource for StoredImages {
    fn load(&self, attachment: &Value) -> Result<RequestImage, String> {
        let (media_type, data) = attachments::request_image(
            &self.folder,
            attachment,
            REQUEST_MAX_PIXELS,
            REQUEST_MAX_BYTES,
        )?;
        Ok(RequestImage {
            media_type: media_type.id().to_string(),
            data,
        })
    }
}

struct ReadImage {
    schema: ToolSchema,
    dsh_home: String,
}

fn declared(extension: &str) -> Option<ImageMediaType> {
    match extension {
        ".png" => Some(ImageMediaType::Png),
        ".jpg" | ".jpeg" => Some(ImageMediaType::Jpeg),
        ".webp" => Some(ImageMediaType::Webp),
        ".gif" => Some(ImageMediaType::Gif),
        _ => None,
    }
}

/// The type the first bytes of a file claim.
fn sniff(data: &[u8]) -> Option<ImageMediaType> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageMediaType::Png)
    } else if data.starts_with(b"\xff\xd8\xff") {
        Some(ImageMediaType::Jpeg)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some(ImageMediaType::Gif)
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some(ImageMediaType::Webp)
    } else {
        None
    }
}

/// The whole file, if it is no longer than `cap`.
fn read_bytes(target: &FsTarget, size: u64, cap: u64) -> Result<Vec<u8>, ToolError> {
    let shown = &target.display_path;
    let refused = |message| fs_error(FsError::new(FsErrorCode::TooLarge, message));
    if size > cap {
        return Err(refused(format!(
            "cannot read \"{shown}\": {size} bytes exceeds the {cap}-byte limit"
        )));
    }
    let file = File::open(&target.key)
        .map_err(|error| fs_error(FsError::io(&error, "open", &target.key)))?;
    let mut data = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut data)
        .map_err(|error| fs_error(FsError::io(&error, "read", &target.key)))?;
    if data.len() as u64 > cap {
        return Err(refused(format!(
            "cannot read \"{shown}\": content exceeds the {cap}-byte limit"
        )));
    }
    Ok(data)
}

/// What the store's refusal means for the person who asked to see the file.
fn refusal(
    message: String,
    shown: &str,
    extension: &str,
    declared: Option<ImageMediaType>,
    sniffed: ImageMediaType,
    limits: &ImageLimits,
) -> ToolError {
    let cannot = |what: String| ToolError::new(format!("cannot read \"{shown}\": {what}"));
    match message.as_str() {
        attachments::SIDE_TOO_LARGE => cannot(format!(
            "at least one image side exceeds the {}px limit; downscale the image and read the \
             smaller copy",
            limits.max_image_dimension
        )),
        attachments::TOO_MANY_PIXELS => cannot(format!(
            "the image exceeds the {}-pixel decoded-size limit; downscale the image and read the \
             smaller copy",
            limits.max_image_pixels
        )),
        attachments::TOO_LARGE => cannot(
            "the image cannot be stored within the deployment's byte limits; downscale the image \
             and read the smaller copy"
                .to_string(),
        ),
        attachments::INVALID if declared.is_none() => cannot(
            "the bytes do not decode as a supported PNG/JPEG/WebP/GIF image; the file may be \
             truncated or corrupt"
                .to_string(),
        ),
        attachments::TYPE_MISMATCH => match declared {
            None => cannot(format!(
                "the file signature claims {}, but the bytes decode as a different image format; \
                 the file may be corrupt",
                sniffed.id()
            )),
            Some(declared) => cannot(format!(
                "the {extension} extension declares {}, but the bytes use a different image \
                 format; rename the file to match its actual format if it is PNG/JPEG/WebP/GIF, \
                 or convert it to one of those formats",
                declared.id()
            )),
        },
        _ if message.starts_with("The 16-bit PNG ") => cannot(
            "the 16-bit PNG could not be converted to the normalized 8-bit sRGB form; convert it \
             to an 8-bit PNG/JPEG/WebP and retry"
                .to_string(),
        ),
        _ => ToolError::new(message),
    }
}

/// The reference as the tool hands it on, in its order of keys.
fn attachment(reference: &ImageAttachmentRef) -> Value {
    let mut value = Object::new();
    value.insert(
        "attachmentId".into(),
        reference.attachment_id.clone().into(),
    );
    value.insert("mediaType".into(), reference.media_type.id().into());
    value.insert("bytes".into(), reference.bytes.into());
    value.insert("width".into(), reference.width.into());
    value.insert("height".into(), reference.height.into());
    if let Some(name) = &reference.name {
        value.insert("name".into(), name.clone().into());
    }
    if let Some(size) = &reference.original_dimensions {
        value.insert(
            "originalDimensions".into(),
            json!({ "width": size.width, "height": size.height }),
        );
    }
    Value::Object(value)
}

/// What the model reads beside the picture.
fn envelope(shown: &str, image: &ImageAttachmentRef) -> String {
    let scaled = image
        .original_dimensions
        .as_ref()
        .map_or_else(String::new, |size| {
            let x = js::to_fixed(size.width as f64 / image.width as f64, 2);
            let y = js::to_fixed(size.height as f64 / image.height as f64, 2);
            let advice = if x == y {
                format!("multiply coordinates by {x}")
            } else {
                format!("multiply x coordinates by {x} and y coordinates by {y}")
            };
            format!(
                " (downscaled from {}x{} px; {advice} to locate features in the original file)",
                size.width, size.height
            )
        });
    format!(
        "<path>{shown}</path>\n<type>image</type>\n<content>\n{} image, {}x{} px, {} \
         bytes{scaled}\n</content>",
        image.media_type.id(),
        image.width,
        image.height,
        image.bytes
    )
}

impl Tool for ReadImage {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn runs_in_parallel(&self, _arguments: &Object) -> bool {
        true
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let path = arguments
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if js::trim(path).is_empty() {
            return Err(ToolError::new("file_path must be a non-empty string"));
        }
        let session = call.session;
        let flavor = session.host.flavor();
        let extension = flavor.extname(path).to_lowercase();
        let declared = declared(&extension);
        if declared.is_none() && !extension.is_empty() {
            return Err(ToolError::new(format!(
                "cannot read \"{path}\": the {extension} extension does not declare a supported \
                 image format; read_image accepts PNG/JPEG/WebP/GIF files, including \
                 extension-less files in those formats"
            )));
        }
        if !session.vision {
            // One process serves one model, the one it was started with.
            return Err(ToolError::new(
                match session.host.env.get("UBUME_DSH_MODEL") {
                    Some(model) => format!(
                        "cannot read \"{path}\" as an image: model \"{model}\" does not declare image \
                     input; switch to an image-capable model to read images"
                    ),
                    None => format!(
                        "cannot read \"{path}\" as an image: the current model route could not be \
                     resolved"
                    ),
                },
            ));
        }
        let target = resolve(session, &session_cwd(&session.cwd, path), path)?;
        let shown = &target.display_path;
        let cannot = |code, what: &str| {
            fs_error(FsError::new(
                code,
                format!("cannot read \"{shown}\": {what}"),
            ))
        };
        let Some(found) = local::probe(&target.key).map_err(fs_error)? else {
            session.observations.observe(&target, Observation::Absent);
            return Err(cannot(FsErrorCode::NotFound, "not found"));
        };
        if !found.is_file {
            return Err(cannot(FsErrorCode::NotRegularFile, "not a regular file"));
        }
        let limits = ImageLimits::default();
        let cap = limits.max_image_bytes.min(limits.max_message_image_bytes);
        if call.cancel.is_cancelled() {
            return Err(fs_error(FsError::new(FsErrorCode::Aborted, "read aborted")));
        }
        let data = read_bytes(&target, found.size, cap)?;
        let Some(media_type) = declared.or_else(|| sniff(&data)) else {
            return Err(ToolError::new(format!(
                "cannot read \"{shown}\": the file content is not a supported image format; \
                 read_image accepts PNG/JPEG/WebP/GIF"
            )));
        };
        let folder = store_folder(flavor, &session.host.cwd, &self.dsh_home);
        let name = flavor.basename(shown, None);
        let image = attachments::save_image(&folder, &data, media_type, Some(name), &limits)
            .map_err(|message| {
                refusal(message, shown, &extension, declared, media_type, &limits)
            })?;
        session
            .observations
            .observe(&target, Observation::Present(found.version));
        Ok(ToolOutput {
            content: vec![
                ContentBlock::text(envelope(shown, &image)),
                ContentBlock::Image {
                    attachment: attachment(&image),
                },
            ],
            ..ToolOutput::default()
        })
    }
}
