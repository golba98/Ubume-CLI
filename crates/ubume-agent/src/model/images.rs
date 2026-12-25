//! The pictures of a conversation: which ones a request carries, and the text that stands for
//! them. References: `dsh-llm` `content.js` and `dsh-llm-pi-ai` `context` conversion.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use base64::Engine;
use ubume_json::Value;

use super::{ImageSource, RequestImage};
use crate::message::{ContentBlock, Message};

/// The most base64 text of pictures one request carries.
const MAX_REQUEST_BYTES: u64 = 20 * 1024 * 1024;
/// The most one picture is taken to weigh before it has been read.
const MAX_IMAGE_BYTES: u64 = 1024 * 1024;

/// A picture as a request carries it.
pub(super) struct Loaded {
    pub media_type: String,
    pub data: String,
    bytes: u64,
    size: (u32, u32),
}

pub(super) fn has_image(content: &[ContentBlock]) -> bool {
    content.iter().any(|block| match block {
        ContentBlock::Image { .. } => true,
        ContentBlock::ToolResult { content, .. } => has_image(content),
        _ => false,
    })
}

fn attachment_id(attachment: &Value) -> &str {
    attachment
        .get("attachmentId")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn identity(attachment: &Value) -> String {
    let id = attachment_id(attachment);
    match attachment.get("name") {
        Some(name) => format!("{} ({id})", ubume_json::stringify(name)),
        None => id.to_string(),
    }
}

/// What a model without vision reads in place of a picture.
pub(super) fn text_only(attachment: &Value) -> String {
    format!(
        "[image omitted because this model accepts text only; attachment sha256:{}]",
        ubume_text::js::slice(attachment_id(attachment), 7, 15)
    )
}

/// What a model reads in place of a picture left out to keep the request small.
fn omitted(attachment: &Value) -> String {
    format!(
        "[image omitted to fit request image limits; {}. No local normalized image path is available; ask the user to attach it again if needed.]",
        identity(attachment)
    )
}

/// The text sent before a picture.
pub(super) fn handle(attachment: &Value, image: &Loaded) -> String {
    format!(
        "Image {}; request preview {}x{}px. It may be resized or re-encoded; source dimensions, format, and byte size may differ.",
        identity(attachment),
        image.size.0,
        image.size.1
    )
}

/// The messages with every picture replaced by `placeholder`.
pub(super) fn replace_all(messages: &[Message], placeholder: fn(&Value) -> String) -> Vec<Message> {
    let mut messages = messages.to_vec();
    let mut all = usize::MAX;
    for message in &mut messages {
        replace_oldest(&mut message.content, &mut all, placeholder);
    }
    messages
}

fn replace_oldest(
    content: &mut [ContentBlock],
    remaining: &mut usize,
    placeholder: fn(&Value) -> String,
) {
    for block in content {
        match block {
            ContentBlock::Image { attachment } if *remaining > 0 => {
                *remaining -= 1;
                *block = ContentBlock::text(placeholder(attachment));
            }
            ContentBlock::ToolResult { content, .. } => {
                replace_oldest(content, remaining, placeholder);
            }
            _ => {}
        }
    }
}

fn attachments<'a>(content: &'a [ContentBlock], found: &mut Vec<&'a Value>) {
    for block in content {
        match block {
            ContentBlock::Image { attachment } => found.push(attachment),
            ContentBlock::ToolResult { content, .. } => attachments(content, found),
            _ => {}
        }
    }
}

/// Leaves out the oldest pictures until the rest fit, each weighed by `bytes`.
fn offload(messages: &mut [Message], bytes: &dyn Fn(&Value) -> u64) {
    let mut found = Vec::new();
    for message in messages.iter() {
        attachments(&message.content, &mut found);
    }
    let lengths: Vec<u64> = found.iter().map(|one| bytes(one).div_ceil(3) * 4).collect();
    let excess = lengths
        .iter()
        .sum::<u64>()
        .saturating_sub(MAX_REQUEST_BYTES);
    let (mut count, mut removed) = (0, 0);
    for length in lengths {
        if removed >= excess {
            break;
        }
        removed += length;
        count += 1;
    }
    for message in messages {
        replace_oldest(&mut message.content, &mut count, omitted);
    }
}

/// Reads the pictures the request will carry, leaving out the oldest ones when they are too
/// much for one request.
pub(super) fn prepare(
    messages: &mut [Message],
    source: &dyn ImageSource,
) -> Result<HashMap<String, Loaded>, String> {
    offload(messages, &|attachment| {
        attachment
            .get("bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(MAX_IMAGE_BYTES)
    });
    let mut found = Vec::new();
    for message in messages.iter() {
        attachments(&message.content, &mut found);
    }
    let mut loaded = HashMap::new();
    for attachment in found {
        let id = attachment_id(attachment).to_string();
        if let Entry::Vacant(slot) = loaded.entry(id) {
            slot.insert(load(source.load(attachment)?)?);
        }
    }
    offload(messages, &|attachment| {
        loaded
            .get(attachment_id(attachment))
            .map_or(0, |image| image.bytes)
    });
    Ok(loaded)
}

pub(super) fn find<'a>(
    loaded: &'a HashMap<String, Loaded>,
    attachment: &Value,
) -> Option<&'a Loaded> {
    loaded.get(attachment_id(attachment))
}

fn load(image: RequestImage) -> Result<Loaded, String> {
    let size = dimensions(&image.data)
        .ok_or_else(|| "the size of an attached picture cannot be read".to_string())?;
    Ok(Loaded {
        media_type: image.media_type,
        bytes: image.data.len() as u64,
        data: base64::engine::general_purpose::STANDARD.encode(&image.data),
        size,
    })
}

/// Width and height as the header of a PNG, JPEG, GIF or WebP file states them.
fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let little = |at: usize, size: usize| {
        let bytes = data.get(at..at + size)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0u32, |all, byte| (all << 8) | u32::from(*byte)),
        )
    };
    let big = |at: usize, size: usize| {
        let bytes = data.get(at..at + size)?;
        Some(
            bytes
                .iter()
                .fold(0u32, |all, byte| (all << 8) | u32::from(*byte)),
        )
    };
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((big(16, 4)?, big(20, 4)?));
    }
    if data.starts_with(b"GIF8") {
        return Some((little(6, 2)?, little(8, 2)?));
    }
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        return match data.get(12..16)? {
            b"VP8X" => Some((little(24, 3)? + 1, little(27, 3)? + 1)),
            b"VP8 " => Some((little(26, 2)? & 0x3fff, little(28, 2)? & 0x3fff)),
            b"VP8L" => {
                let packed = little(21, 4)?;
                Some(((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1))
            }
            _ => None,
        };
    }
    if data.starts_with(b"\xff\xd8") {
        let mut at = 2;
        loop {
            if *data.get(at)? != 0xff {
                return None;
            }
            let marker = *data.get(at + 1)?;
            match marker {
                0xff => at += 1,
                // A frame header; the others in the range are tables.
                0xc0..=0xcf if ![0xc4, 0xc8, 0xcc].contains(&marker) => {
                    return Some((big(at + 7, 2)?, big(at + 5, 2)?));
                }
                0x01 | 0xd0..=0xd8 => at += 2,
                _ => at += 2 + big(at + 2, 2)? as usize,
            }
        }
    }
    None
}
