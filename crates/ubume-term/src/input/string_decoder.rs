//! Streaming UTF-8 decoding of terminal input with the exact behaviour of
//! `new StringDecoder("utf8")` in the reference's runtime (Bun), which the reference applies to
//! raw stdin bytes both in its query-reply filter and through Ink's `stdin.setEncoding("utf8")`.
//!
//! A character split across reads is held until its remaining bytes arrive. Which tails are
//! held follows Node's rules, so a lead byte such as `0xF5` or `0xC0` is held as if it began a
//! character. When the next read does not continue a held character, the held bytes are
//! decoded on their own, each invalid part becoming U+FFFD.

/// Decodes a stream of UTF-8 byte chunks into text, holding characters split across chunks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Utf8Decoder {
    /// Bytes still needed to finish the held character.
    need: usize,
    /// The held bytes.
    held: Vec<u8>,
}

/// What a byte says about the character it starts: 0 for ASCII, 2–4 for a lead byte's
/// sequence length, -1 for a continuation byte, -2 for a byte that can never appear.
fn check_byte(byte: u8) -> i8 {
    if byte <= 0x7f {
        0
    } else if byte >> 5 == 0x06 {
        2
    } else if byte >> 4 == 0x0e {
        3
    } else if byte >> 3 == 0x1e {
        4
    } else if byte >> 6 == 0x02 {
        -1
    } else {
        -2
    }
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Looks at up to the last three bytes of `buf[start..]` for a character that is not complete
/// yet. Returns `(needed, total)`: the bytes still missing and the character's full length, or
/// `(0, 0)` when the text ends on a character boundary.
fn incomplete_tail(buf: &[u8], start: usize) -> (usize, usize) {
    let last = buf.len() - 1;
    // How many bytes before the last one the inspected byte sits.
    for back in 0..3 {
        let Some(index) = last.checked_sub(back).filter(|index| *index >= start) else {
            return (0, 0);
        };
        let kind = check_byte(buf[index]);
        if kind >= 0 {
            let total = kind as usize;
            if total > back + 1 {
                return (total - back - 1, total);
            }
            return (0, 0);
        }
        if kind == -2 {
            return (0, 0);
        }
    }
    (0, 0)
}

impl Utf8Decoder {
    /// A decoder holding nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one chunk. Returns the text completed by it, which may be empty when the chunk
    /// only starts or continues a held character.
    pub fn write(&mut self, buf: &[u8]) -> String {
        if buf.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        let mut start = 0;
        if self.need > 0 {
            let continued = buf
                .iter()
                .take(self.need)
                .take_while(|byte| is_continuation(**byte))
                .count();
            if continued < self.need && continued < buf.len() {
                // A byte that cannot continue the held character: decode what was held.
                self.held.extend_from_slice(&buf[..continued]);
            } else if continued < self.need {
                self.held.extend_from_slice(buf);
                self.need -= buf.len();
                return String::new();
            } else {
                self.held.extend_from_slice(&buf[..continued]);
            }
            out = lossy(&self.held);
            self.held.clear();
            self.need = 0;
            start = continued;
        }
        if start >= buf.len() {
            return out;
        }
        let (need, total) = incomplete_tail(buf, start);
        if need == 0 {
            out.push_str(&lossy(&buf[start..]));
            return out;
        }
        let end = buf.len() - (total - need);
        self.need = need;
        self.held = buf[end..].to_vec();
        out.push_str(&lossy(&buf[start..end]));
        out
    }

    /// Whether part of a character is held, waiting for more bytes.
    pub fn has_held_bytes(&self) -> bool {
        self.need > 0
    }
}

#[cfg(test)]
mod tests {
    use super::Utf8Decoder;

    fn decode(chunks: &[&[u8]]) -> Vec<String> {
        let mut decoder = Utf8Decoder::new();
        chunks.iter().map(|chunk| decoder.write(chunk)).collect()
    }

    #[test]
    fn holds_characters_split_across_chunks() {
        assert_eq!(decode(&[&[0xe2], &[0x82], &[0xac]]), ["", "", "€"]);
        assert_eq!(decode(&[&[0xf0, 0x9f], &[0x98, 0x80]]), ["", "😀"]);
        assert_eq!(decode(&[&[0xf0, 0x9f, 0x98], &[0x80, 0xf0]]), ["", "😀"]);
    }

    #[test]
    fn replaces_invalid_bytes_like_the_reference_runtime() {
        let fffd = |count: usize| "\u{FFFD}".repeat(count);
        assert_eq!(decode(&[&[0xe2], &[0x41]]), ["", &format!("{}A", fffd(1))]);
        assert_eq!(decode(&[&[0xf5], &[0x80, 0x80, 0x80]]), ["", &fffd(4)]);
        assert_eq!(decode(&[&[0xf8], &[0x41]]), [fffd(1).as_str(), "A"]);
        assert_eq!(
            decode(&[&[0xe2], &[0xe2], &[0x82, 0xac]]),
            ["", &fffd(1), "€"]
        );
        assert_eq!(decode(&[&[0xe0], &[0x80], &[0x80]]), ["", "", &fffd(3)]);
        assert_eq!(
            decode(&[&[0xe0, 0x80], &[0x41]]),
            ["", &format!("{}A", fffd(2))]
        );
        assert_eq!(
            decode(&[&[0xf5], &[0x80], &[0x1b]]),
            ["", "", &format!("{}\u{1b}", fffd(2))]
        );
    }
}
