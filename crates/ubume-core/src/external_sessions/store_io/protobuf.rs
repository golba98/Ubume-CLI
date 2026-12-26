//! Schemaless protobuf text extraction. Antigravity stores conversation steps as protobuf
//! messages without a published schema, so the transcript viewer walks the wire format and
//! keeps every length-delimited field that reads as text.
//!
//! Numbers are doubles, as in the reference, so oversized varints behave the same.

const TWO_POW_32: f64 = 4_294_967_296.0;

fn read_varint(bytes: &[u8], offset: &mut usize) -> Option<f64> {
    let mut result = 0.0;
    let mut multiplier = 1.0;
    for _ in 0..10 {
        let byte = *bytes.get(*offset)?;
        *offset += 1;
        result += f64::from(byte & 0x7f) * multiplier;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        multiplier *= 128.0;
    }
    None
}

/// JavaScript's `ToUint32` for a non-negative whole number.
fn to_uint32(value: f64) -> u32 {
    value.rem_euclid(TWO_POW_32) as u32
}

/// The text of a field: valid UTF-8 (a leading byte-order mark dropped) with no control
/// characters other than tab, line feed and carriage return.
fn decode_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let control = |character: char| {
        (character < '\u{20}' && !matches!(character, '\n' | '\r' | '\t')) || character == '\u{7f}'
    };
    if text.chars().any(control) {
        return None;
    }
    Some(text.to_string())
}

/// Walks one message; `false` when the bytes are not a well-formed message. Text found
/// before a malformed tail stays in `output`.
fn walk_message(bytes: &[u8], depth: i64, max_depth: i64, output: &mut Vec<String>) -> bool {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let Some(tag) = read_varint(bytes, &mut offset) else {
            return false;
        };
        let tag = to_uint32(tag);
        if tag >> 3 == 0 {
            return false;
        }
        match tag & 7 {
            0 => {
                if read_varint(bytes, &mut offset).is_none() {
                    return false;
                }
            }
            1 => offset += 8,
            5 => offset += 4,
            2 => {
                let Some(length) = read_varint(bytes, &mut offset) else {
                    return false;
                };
                if offset as f64 + length > bytes.len() as f64 {
                    return false;
                }
                let end = offset + length as usize;
                let payload = &bytes[offset..end];
                offset = end;
                if let Some(text) = decode_text(payload) {
                    output.push(text);
                } else if depth < max_depth {
                    let mut nested = Vec::new();
                    if walk_message(payload, depth + 1, max_depth, &mut nested) {
                        output.extend(nested);
                    }
                }
            }
            _ => return false,
        }
        if offset > bytes.len() {
            return false;
        }
    }
    true
}

/// The text fields of a protobuf message in wire order, descending at most `max_depth`
/// levels into nested messages. Never fails; a malformed tail is dropped.
pub fn extract_protobuf_strings(bytes: &[u8], max_depth: i64) -> Vec<String> {
    let mut output = Vec::new();
    walk_message(bytes, 0, max_depth, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value > 0x7f {
            bytes.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    fn field(number: u64, payload: &[u8]) -> Vec<u8> {
        let mut bytes = varint((number << 3) | 2);
        bytes.extend(varint(payload.len() as u64));
        bytes.extend_from_slice(payload);
        bytes
    }

    fn varint_field(number: u64, value: u64) -> Vec<u8> {
        let mut bytes = varint(number << 3);
        bytes.extend(varint(value));
        bytes
    }

    fn strings(bytes: &[u8]) -> Vec<String> {
        extract_protobuf_strings(bytes, super::super::DEFAULT_PROTOBUF_DEPTH)
    }

    #[test]
    fn returns_text_fields_in_order_including_nested_messages() {
        let mut inner = field(1, b"inner reply");
        inner.extend(varint_field(2, 300));
        let mut message = varint_field(1, 7);
        message.extend(field(2, b"What model are you?"));
        message.extend(field(3, &inner));
        message.extend(field(4, b"tail"));
        assert_eq!(
            strings(&message),
            ["What model are you?", "inner reply", "tail"]
        );
    }

    #[test]
    fn skips_fixed_width_fields_and_binary_payloads() {
        let mut message = vec![(5 << 3) | 1, 1, 2, 3, 4, 5, 6, 7, 8];
        message.extend([(6 << 3) | 5, 1, 2, 3, 4]);
        message.extend(field(7, &[0xff, 0xfe, 0x00, 0x01]));
        message.extend(field(8, b"kept"));
        assert_eq!(strings(&message), ["kept"]);
    }

    #[test]
    fn keeps_multi_line_markdown_and_unicode_text() {
        let text = "I'm running on **GPT**.\n\n- item ✓\n\tindented";
        assert_eq!(strings(&field(1, text.as_bytes())), [text]);
    }

    #[test]
    fn never_fails_on_malformed_input_and_keeps_what_it_decoded() {
        let mut truncated = field(1, b"complete");
        truncated.extend(varint((2 << 3) | 2));
        truncated.extend([50, 65, 66]);
        assert_eq!(strings(&truncated), ["complete"]);
        assert!(strings(&[0xff, 0xff, 0xff]).is_empty());
        assert!(strings(&[]).is_empty());
    }

    #[test]
    fn stops_descending_past_the_depth_limit() {
        let mut payload = field(1, b"deep");
        for _ in 0..10 {
            payload = field(1, &payload);
        }
        assert!(extract_protobuf_strings(&payload, 3).is_empty());
        assert_eq!(extract_protobuf_strings(&payload, 12), ["deep"]);
    }
}
