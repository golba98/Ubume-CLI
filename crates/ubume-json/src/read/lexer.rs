//! The tokens of `JSON.parse` as JavaScriptCore's JSON lexer cuts them, with the messages it
//! gives for text it cannot make a token of.
//!
//! The lexer reads one token each time [`Lexer::next`] is called, exactly when the engine's
//! parser asks for one, so a fault further on in the text is never seen before the parser has
//! had its say about the tokens in front of it.
//!
//! Messages quote characters as the engine holds them, one UTF-16 unit at a time. Where a quote
//! cuts a character outside the Basic Multilingual Plane in half, the half is written as U+FFFD,
//! which is how the engine's half character reaches the screen.

/// What the engine calls a token type. The lexer knows more punctuation than JSON allows, so
/// that the parser can name it in its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tok {
    End,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    LParen,
    RParen,
    Dot,
    Assign,
    Semi,
    Str,
    Num,
    True,
    False,
    Null,
    Ident,
    Error,
}

/// Where the text of the current string token is: still in the source (no escapes), or
/// decoded into the lexer's scratch buffer.
#[derive(Clone, Copy)]
enum StrAt {
    Source(usize, usize),
    Scratch,
}

/// The longest identifier the engine quotes in full; a longer one is cut and given `...`.
const IDENTIFIER_QUOTE_LIMIT: usize = 200;

/// A lexer over one document. With `decode` off it only decides what each token is, which is
/// all [`super::validate`] needs.
pub(super) struct Lexer<'t> {
    text: &'t str,
    bytes: &'t [u8],
    pos: usize,
    decode: bool,
    /// The current token.
    pub(super) tok: Tok,
    start: usize,
    end: usize,
    /// The value of the current number token, when decoding.
    pub(super) number: f64,
    string: StrAt,
    scratch: String,
    error: String,
}

impl<'t> Lexer<'t> {
    pub(super) fn new(text: &'t str, decode: bool) -> Self {
        Lexer {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            decode,
            tok: Tok::End,
            start: 0,
            end: 0,
            number: 0.0,
            string: StrAt::Source(0, 0),
            scratch: String::new(),
            error: String::new(),
        }
    }

    /// The lexer's message for the current token, which is [`Tok::Error`].
    pub(super) fn error_message(&mut self) -> String {
        std::mem::take(&mut self.error)
    }

    /// The current string token's text. Call once per token, before [`Lexer::next`].
    pub(super) fn take_string(&mut self) -> String {
        match self.string {
            StrAt::Source(start, end) => self.text[start..end].to_owned(),
            StrAt::Scratch => self.scratch.clone(),
        }
    }

    /// The parser's message for an identifier where a value belongs.
    pub(super) fn identifier_message(&self) -> String {
        let name = &self.text[self.start..self.end];
        // Identifiers hold only characters of one UTF-16 unit, so characters count units.
        match name.char_indices().nth(IDENTIFIER_QUOTE_LIMIT) {
            Some((cut, _)) => format!("Unexpected identifier \"{}...\"", &name[..cut]),
            None => format!("Unexpected identifier \"{name}\""),
        }
    }

    fn fail(&mut self, message: String) -> Tok {
        self.error = message;
        self.tok = Tok::Error;
        Tok::Error
    }

    fn set(&mut self, tok: Tok, end: usize) -> Tok {
        self.end = end;
        self.pos = end;
        self.tok = tok;
        tok
    }

    /// Reads the next token.
    pub(super) fn next(&mut self) -> Tok {
        let bytes = self.bytes;
        let mut pos = self.pos;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\n' | b'\r') {
            pos += 1;
        }
        self.start = pos;
        self.pos = pos;
        let Some(&byte) = bytes.get(pos) else {
            return self.set(Tok::End, pos);
        };
        let single = |tok| (tok, pos + 1);
        let (tok, end) = match byte {
            b'"' => return self.lex_string(),
            b'-' | b'0'..=b'9' => return self.lex_number(),
            b'[' => single(Tok::LBracket),
            b']' => single(Tok::RBracket),
            b'{' => single(Tok::LBrace),
            b'}' => single(Tok::RBrace),
            b',' => single(Tok::Comma),
            b':' => single(Tok::Colon),
            b'(' => single(Tok::LParen),
            b')' => single(Tok::RParen),
            b'.' => single(Tok::Dot),
            b'=' => single(Tok::Assign),
            b';' => single(Tok::Semi),
            b'\'' => return self.fail("Single quotes (') are not allowed in JSON".to_owned()),
            b't' if bytes.get(pos + 1..pos + 4) == Some(b"rue") => (Tok::True, pos + 4),
            b'f' if bytes.get(pos + 1..pos + 5) == Some(b"alse") => (Tok::False, pos + 5),
            b'n' if bytes.get(pos + 1..pos + 4) == Some(b"ull") => (Tok::Null, pos + 4),
            b'a'..=b'z' | b'A'..=b'Z' | b'$' | b'_' => (Tok::Ident, self.identifier_end(pos + 1)),
            _ => {
                let unit = first_unit(&self.text[pos..]);
                return self.fail(format!("Unrecognized token '{unit}'"));
            }
        };
        self.set(tok, end)
    }

    /// Where an identifier ends: ASCII letters, digits, `_` and `$`, and the two zero-width
    /// joiners U+200C and U+200D.
    fn identifier_end(&self, mut pos: usize) -> usize {
        let bytes = self.bytes;
        while let Some(&byte) = bytes.get(pos) {
            if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' {
                pos += 1;
            } else if byte == 0xE2
                && bytes.get(pos + 1) == Some(&0x80)
                && matches!(bytes.get(pos + 2), Some(0x8C | 0x8D))
            {
                pos += 3;
            } else {
                break;
            }
        }
        pos
    }

    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?` and an exponent when one follows in full. An `e` without
    /// digits after it is left for the next token.
    fn lex_number(&mut self) -> Tok {
        let bytes = self.bytes;
        let start = self.pos;
        let mut pos = start;
        if bytes[pos] == b'-' {
            pos += 1;
        }
        match bytes.get(pos) {
            Some(b'0') => pos += 1,
            Some(b'1'..=b'9') => pos = digits_end(bytes, pos + 1),
            _ => return self.fail("Invalid number".to_owned()),
        }
        let mut integer = true;
        if bytes.get(pos) == Some(&b'.') {
            if !bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                return self.fail("Invalid digits after decimal point".to_owned());
            }
            pos = digits_end(bytes, pos + 2);
            integer = false;
        }
        if matches!(bytes.get(pos), Some(b'e' | b'E')) {
            let mut digits = pos + 1;
            if matches!(bytes.get(digits), Some(b'+' | b'-')) {
                digits += 1;
            }
            if bytes.get(digits).is_some_and(u8::is_ascii_digit) {
                pos = digits_end(bytes, digits + 1);
                integer = false;
            }
        }
        if self.decode {
            self.number = number_value(&self.text[start..pos], integer);
        }
        self.set(Tok::Num, pos)
    }

    fn lex_string(&mut self) -> Tok {
        let bytes = self.bytes;
        let start = self.pos + 1;
        let mut pos = start;
        while let Some(&byte) = bytes.get(pos) {
            if byte == b'"' {
                self.string = StrAt::Source(start, pos);
                return self.set(Tok::Str, pos + 1);
            }
            if byte == b'\\' || byte < 0x20 {
                break;
            }
            pos += 1;
        }
        self.lex_string_slow(start, pos)
    }

    /// The rest of a string that holds an escape, or that is not closed.
    fn lex_string_slow(&mut self, start: usize, mut pos: usize) -> Tok {
        let bytes = self.bytes;
        let text = self.text;
        if self.decode {
            self.scratch.clear();
            self.scratch.push_str(&text[start..pos]);
        }
        loop {
            let Some(&byte) = bytes.get(pos) else {
                return self.fail("Unterminated string".to_owned());
            };
            match byte {
                b'"' => {
                    self.string = StrAt::Scratch;
                    return self.set(Tok::Str, pos + 1);
                }
                0..=0x1F => return self.fail("Unterminated string".to_owned()),
                b'\\' => {
                    pos += 1;
                    let Some(&escaped) = bytes.get(pos) else {
                        return self.fail("Unterminated string".to_owned());
                    };
                    let simple = match escaped {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => match self.unicode_escape(pos) {
                            Ok(next) => {
                                pos = next;
                                continue;
                            }
                            Err(message) => return self.fail(message),
                        },
                        _ => {
                            let unit = first_unit(&text[pos..]);
                            return self.fail(format!("Invalid escape character {unit}"));
                        }
                    };
                    if self.decode {
                        self.scratch.push(simple);
                    }
                    pos += 1;
                }
                _ => {
                    let run = pos;
                    while bytes
                        .get(pos)
                        .is_some_and(|&byte| byte >= 0x20 && byte != b'"' && byte != b'\\')
                    {
                        pos += 1;
                    }
                    if self.decode {
                        self.scratch.push_str(&text[run..pos]);
                    }
                }
            }
        }
    }

    /// A `\uXXXX` escape whose `u` is at `pos`; returns where the text after it starts. When
    /// decoding, a surrogate pair written as two escapes becomes its character and a surrogate
    /// without its partner is dropped.
    fn unicode_escape(&mut self, pos: usize) -> Result<usize, String> {
        let Some(unit) = hex4(self.bytes, pos + 1) else {
            return Err(bad_unicode_escape(&self.text[pos + 1..]));
        };
        let next = pos + 5;
        if !self.decode {
            return Ok(next);
        }
        match unit {
            0xD800..=0xDBFF => {
                let low = (self.bytes.get(next) == Some(&b'\\')
                    && self.bytes.get(next + 1) == Some(&b'u'))
                .then(|| hex4(self.bytes, next + 2))
                .flatten()
                .filter(|low| (0xDC00..=0xDFFF).contains(low));
                if let Some(low) = low {
                    let code =
                        0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    self.scratch
                        .push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    return Ok(next + 6);
                }
            }
            0xDC00..=0xDFFF => {}
            _ => self
                .scratch
                .push(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}')),
        }
        Ok(next)
    }
}

/// The value of four hexadecimal digits at `pos`.
fn hex4(bytes: &[u8], pos: usize) -> Option<u16> {
    let digits = bytes.get(pos..pos + 4)?;
    digits.iter().try_fold(0u16, |value, &digit| {
        let nibble = (digit as char).to_digit(16)?;
        Some(value << 4 | nibble as u16)
    })
}

/// The message for a `\u` not followed by four hexadecimal digits. `rest` is the text after
/// the `u`. The engine first asks whether four more UTF-16 units remain in the whole document,
/// and otherwise quotes the `u` and the four units after it.
fn bad_unicode_escape(rest: &str) -> String {
    let mut units = 0;
    let mut quoted = String::from("u");
    for character in rest.chars() {
        if units >= 4 {
            break;
        }
        let width = character.len_utf16();
        quoted.push(if units + width > 4 {
            '\u{FFFD}'
        } else {
            character
        });
        units += width;
    }
    if units < 4 {
        return "\\u must be followed by 4 hex digits".to_owned();
    }
    format!("\"\\{quoted}\" is not a valid unicode escape")
}

/// The first UTF-16 unit of `text`, as a message quotes it.
fn first_unit(text: &str) -> char {
    match text.chars().next() {
        Some(character) if character.len_utf16() == 1 => character,
        _ => '\u{FFFD}',
    }
}

fn digits_end(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    pos
}

/// The double a number token stands for, rounded to nearest as the engine rounds it.
fn number_value(text: &str, integer: bool) -> f64 {
    // Up to 15 digits an integer is exact in a double, so it can be summed directly.
    if integer && text.len() <= 15 {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(digits) => (true, digits),
            None => (false, text),
        };
        let magnitude = digits
            .bytes()
            .fold(0u64, |value, digit| value * 10 + u64::from(digit - b'0'))
            as f64;
        return if negative { -magnitude } else { magnitude };
    }
    // The grammar above is a subset of what `f64::from_str` accepts.
    text.parse().unwrap_or(f64::INFINITY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_integers_sum_to_the_double_the_full_reader_gives() {
        for text in [
            "0",
            "-0",
            "7",
            "-42",
            "999999999999999",
            "-99999999999999",
            "123456789012345",
            "1234567890123456",
            "9007199254740993",
        ] {
            let summed = number_value(text, true);
            let read: f64 = text.parse().expect("a number");
            assert_eq!(summed.to_bits(), read.to_bits(), "{text}");
        }
    }

    #[test]
    fn hex_digits_of_either_case_are_read_and_others_refused() {
        assert_eq!(hex4(b"u00e9", 1), Some(0xe9));
        assert_eq!(hex4(b"uD83D", 1), Some(0xd83d));
        assert_eq!(hex4(b"uabCF", 1), Some(0xabcf));
        assert_eq!(hex4(b"u12G4", 1), None);
        assert_eq!(hex4(b"u123", 1), None);
    }

    #[test]
    fn a_bad_unicode_escape_quotes_four_units_or_says_it_is_short() {
        assert_eq!(
            bad_unicode_escape("12G4\""),
            "\"\\u12G4\" is not a valid unicode escape"
        );
        assert_eq!(
            bad_unicode_escape("12\""),
            "\\u must be followed by 4 hex digits"
        );
        assert_eq!(
            bad_unicode_escape("123😀\""),
            "\"\\u123\u{FFFD}\" is not a valid unicode escape"
        );
    }

    #[test]
    fn tokens_are_cut_as_the_engine_cuts_them() {
        let mut lexer = Lexer::new(" [1e5,-0.5e,true,a\u{200c}b", true);
        let mut seen = Vec::new();
        loop {
            let tok = lexer.next();
            seen.push(tok);
            if matches!(tok, Tok::End | Tok::Error) {
                break;
            }
        }
        assert_eq!(
            seen,
            [
                Tok::LBracket,
                Tok::Num,
                Tok::Comma,
                Tok::Num,
                Tok::Ident,
                Tok::Comma,
                Tok::True,
                Tok::Comma,
                Tok::Ident,
                Tok::End
            ]
        );
    }
}
