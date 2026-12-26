//! Splitting a large frame into writes that never cut an escape sequence or a line.
//! A port of `terminalChunkEnd` in the reference's `terminalWriteQueue.ts`, over bytes.

/// Frames below this size are written in one piece.
pub const CHUNK_THRESHOLD: usize = 32_768;
/// Target size of each piece of a larger frame.
pub const CHUNK_SIZE: usize = 8_192;

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|found| found + from)
}

/// The end of the chunk that starts at `start`: the first line boundary at least `limit`
/// bytes in, never inside a control string or CSI sequence. Returns the text's length when
/// no such boundary remains.
pub fn chunk_end(text: &[u8], start: usize, limit: usize) -> usize {
    let mut cursor = start;
    let mut line = start;
    while cursor < text.len() {
        if text[cursor] == 0x1B {
            match text.get(cursor + 1) {
                // OSC, DCS, APC and PM run to a string terminator (or BEL, for OSC).
                Some(kind @ (b']' | b'P' | b'_' | b'^')) => {
                    let terminator = find(text, b"\x1b\\", cursor + 2);
                    let bell = if *kind == b']' {
                        find(text, b"\x07", cursor + 2)
                    } else {
                        None
                    };
                    cursor = match (bell, terminator) {
                        (Some(bell), Some(terminator)) if bell < terminator => bell + 1,
                        (Some(bell), None) => bell + 1,
                        (_, Some(terminator)) => terminator + 2,
                        (None, None) => text.len(),
                    };
                }
                Some(b'[') => {
                    cursor += 2;
                    while cursor < text.len() && !(0x40..=0x7E).contains(&text[cursor]) {
                        cursor += 1;
                    }
                    cursor += 1;
                }
                _ => cursor += 2,
            }
        } else {
            let byte = text[cursor];
            cursor += 1;
            if byte == b'\n' {
                line = cursor;
            }
        }
        if cursor - start >= limit && line > start {
            return line;
        }
    }
    text.len()
}

/// The pieces a frame is written in: whole when small, otherwise split at safe line
/// boundaries. Graphics payloads are never split.
pub fn chunks(frame: &[u8]) -> Vec<&[u8]> {
    let graphic = find(frame, b"\x1b_G", 0).is_some()
        || find(frame, b"\x1bP", 0).is_some()
        || find(frame, b"\x1b]1337;", 0).is_some();
    if frame.len() < CHUNK_THRESHOLD || graphic {
        return vec![frame];
    }
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < frame.len() {
        let end = chunk_end(frame, start, CHUNK_SIZE).min(frame.len());
        pieces.push(&frame[start..end]);
        start = end;
    }
    pieces
}
