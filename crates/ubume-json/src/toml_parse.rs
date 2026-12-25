//! `Bun.TOML.parse` as the reference runs it: the same documents accepted, the same values
//! returned, and the same message for the first problem in a document it rejects.
//!
//! Bun reads TOML 1.1 (`\e` and `\xHH` escapes, newlines and a trailing comma in inline
//! tables, times without seconds, a space between date and time) and refuses integers a
//! JavaScript number cannot hold. Its values reach the reference as JavaScript values: dates
//! and times are objects with no keys, and `inf`/`nan` have no JSON form, so they become
//! empty objects and `null` here.

use indexmap::IndexMap;
use serde_json::{Map, Number, Value};

use crate::Object;
use crate::read::js_key_order;

/// 2^53 - 1, the largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;

/// How deeply arrays and inline tables may nest. Bun stops only when its call stack runs out,
/// at a depth that depends on the machine (about 28 000 arrays or 14 000 inline tables on
/// the reference host). Parsing, converting and dropping a value all recurse once per level,
/// so this limit keeps them inside the smallest thread stack the port runs on.
const MAX_NESTING: usize = 256;

/// What JavaScript throws when Bun's parser runs out of call stack. It is not a TOML
/// message, so it carries no `TOML Parse error: ` prefix.
const STACK_EXHAUSTED: &str = "Maximum call stack size exceeded.";

const BARE_CARRIAGE_RETURN: &str = "Bare carriage return is not allowed; use \\r\\n or \\n";
const UNTERMINATED_STRING: &str = "Unterminated string";
const UNDERSCORE: &str = "Underscores in numbers must be surrounded by digits";
const OUTSIDE_I64: &str = "Integer is outside the 64-bit signed range";
const NOT_LOSSLESS: &str = "Integer cannot be losslessly represented as a JavaScript number; \
                            it must be within +/-(2^53 - 1)";

/// Why parsing stopped: a TOML problem, reported with Bun's prefix, or exhausted nesting.
enum Failure {
    Syntax(String),
    Stack,
}

type Parsed<T> = Result<T, Failure>;

fn fail<T>(message: impl Into<String>) -> Parsed<T> {
    Err(Failure::Syntax(message.into()))
}

/// How a table came to exist, which decides what may later add to it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TableKind {
    /// Created on the way to a deeper `[header]`; a header of its own may still define it.
    Implicit,
    /// Defined by a `[header]` or an `[[array-of-tables]]` entry.
    Header,
    /// Created by a dotted key such as `a.b = 1`; more dotted keys may extend it.
    Dotted,
    /// Written inline as `{ ... }`; closed once written.
    Inline,
}

struct Table {
    kind: TableKind,
    entries: IndexMap<String, Entry>,
}

enum Entry {
    /// A string, number, boolean, date or time.
    Scalar(Value),
    /// An array written inline, closed once written.
    Array(Vec<Entry>),
    /// A table, by its index in the parser's arena.
    Table(usize),
    /// An array of tables built by `[[header]]` entries, by arena index.
    Tables(Vec<usize>),
}

/// What a key currently names, copied out of the arena so the arena can then change.
enum Existing {
    Missing,
    Table(usize, TableKind),
    Tables(Option<usize>),
    Array,
    Scalar,
}

/// Parses a TOML document as `Bun.TOML.parse` does, returning its top-level table. A failure
/// is the message the reference sees, such as `TOML Parse error: Missing value after '='`.
pub fn parse_toml_table(text: &str) -> Result<Object, String> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
        depth: 0,
        tables: vec![Table {
            kind: TableKind::Header,
            entries: IndexMap::new(),
        }],
    };
    match parser.document() {
        Ok(()) => Ok(parser.object(0)),
        Err(Failure::Syntax(message)) => Err(format!("TOML Parse error: {message}")),
        Err(Failure::Stack) => Err(STACK_EXHAUSTED.to_string()),
    }
}

/// [`parse_toml_table`] as a JSON value.
pub fn parse_toml(text: &str) -> Result<Value, String> {
    parse_toml_table(text).map(Value::Object)
}

/// How Bun names the character at a position in its messages.
fn describe(byte: Option<u8>) -> String {
    match byte {
        None => "end of file".to_string(),
        Some(byte @ 0x21..=0x7E) => format!("'{}'", byte as char),
        Some(byte) => format!("(0x{byte:02X})"),
    }
}

fn is_control(byte: u8) -> bool {
    (byte < 0x20 && byte != b'\t') || byte == 0x7F
}

fn is_bare_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn is_radix_digit(byte: u8, radix: u32) -> bool {
    (byte as char).is_digit(radix)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A JavaScript number: stored as an integer when it is one, `null` when JSON cannot hold it.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER as f64 {
        // Covers -0, which JavaScript writes as 0.
        return Value::Number(Number::from(value as i64));
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// An integer, refused as Bun refuses it when a JavaScript number cannot hold it.
fn js_integer(value: i128) -> Parsed<Entry> {
    if value > i128::from(i64::MAX) || value < i128::from(i64::MIN) {
        return fail(OUTSIDE_I64);
    }
    if value.abs() > MAX_SAFE_INTEGER {
        return fail(NOT_LOSSLESS);
    }
    // In range by the checks above.
    Ok(Entry::Scalar(Value::Number(Number::from(value as i64))))
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    tables: Vec<Table>,
}

impl Parser<'_> {
    // ─── Reading ─────────────────────────────────────────────────────────────

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn found(&self) -> String {
        describe(self.peek())
    }

    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(prefix)
    }

    fn is_digit_at(&self, offset: usize) -> bool {
        self.peek_at(offset)
            .is_some_and(|byte| byte.is_ascii_digit())
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    /// Consumes a carriage return that starts a `\r\n` line ending.
    fn carriage_return(&mut self) -> Parsed<()> {
        if self.peek_at(1) == Some(b'\n') {
            self.pos += 2;
            Ok(())
        } else {
            fail(BARE_CARRIAGE_RETURN)
        }
    }

    /// Consumes a comment up to, not including, the line ending.
    fn comment(&mut self) -> Parsed<()> {
        self.pos += 1;
        loop {
            match self.peek() {
                None | Some(b'\n') => return Ok(()),
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => return Ok(()),
                Some(b'\r') => return fail(BARE_CARRIAGE_RETURN),
                Some(byte) if is_control(byte) => {
                    return fail(format!(
                        "Control character is not allowed in a comment: {}",
                        describe(Some(byte))
                    ));
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// Skips whitespace, line endings and comments between array or inline-table items.
    fn skip_trivia(&mut self) -> Parsed<()> {
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some(b'\n') => self.pos += 1,
                Some(b'\r') => self.carriage_return()?,
                Some(b'#') => self.comment()?,
                _ => return Ok(()),
            }
        }
    }

    /// Requires the rest of the line to be blank or a comment.
    fn end_of_line(&mut self, message: &str) -> Parsed<()> {
        self.skip_whitespace();
        if self.peek() == Some(b'#') {
            self.comment()?;
        }
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.pos += 1;
                Ok(())
            }
            Some(b'\r') => self.carriage_return(),
            Some(_) => fail(message),
        }
    }

    // ─── Document ────────────────────────────────────────────────────────────

    fn document(&mut self) -> Parsed<()> {
        if self.starts_with("\u{FEFF}".as_bytes()) {
            self.pos += 3;
        }
        let mut section = 0;
        loop {
            self.skip_whitespace();
            match self.peek() {
                None => return Ok(()),
                Some(b'\n') => self.pos += 1,
                Some(b'\r') => self.carriage_return()?,
                Some(b'#') => self.comment()?,
                Some(b'[') => {
                    section = self.header()?;
                    self.end_of_line("Expected a newline or end of file after a table header")?;
                }
                Some(_) => {
                    self.key_value(section)?;
                    self.end_of_line("Expected a newline or end of file after a key/value pair")?;
                }
            }
        }
    }

    // ─── Keys ────────────────────────────────────────────────────────────────

    fn simple_key(&mut self) -> Parsed<String> {
        match self.peek() {
            Some(b'"') => self.basic_string(),
            Some(b'\'') => self.literal_string(),
            Some(byte) if is_bare_key_byte(byte) => {
                let start = self.pos;
                while self.peek().is_some_and(is_bare_key_byte) {
                    self.pos += 1;
                }
                Ok(String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned())
            }
            _ => fail(format!("Expected a key but found {}", self.found())),
        }
    }

    /// A dotted key; the whitespace after it is consumed.
    fn key(&mut self) -> Parsed<Vec<String>> {
        let mut keys = vec![self.simple_key()?];
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'.') {
                return Ok(keys);
            }
            self.pos += 1;
            self.skip_whitespace();
            keys.push(self.simple_key()?);
        }
    }

    fn key_value(&mut self, table: usize) -> Parsed<()> {
        let keys = self.key()?;
        if self.peek() != Some(b'=') {
            return fail(format!(
                "Expected '=' after a key but found {}",
                self.found()
            ));
        }
        self.pos += 1;
        self.skip_whitespace();
        match self.peek() {
            None => return fail("Missing value after '='"),
            Some(b'\n' | b'\r') => {
                return fail("Missing value after '='; values must be on the same line");
            }
            Some(_) => {}
        }
        let value = self.value()?;
        self.assign(table, &keys, value)
    }

    // ─── Tables ──────────────────────────────────────────────────────────────

    fn new_table(&mut self, kind: TableKind) -> usize {
        self.tables.push(Table {
            kind,
            entries: IndexMap::new(),
        });
        self.tables.len() - 1
    }

    fn existing(&self, table: usize, key: &str) -> Existing {
        match self.tables[table].entries.get(key) {
            None => Existing::Missing,
            Some(Entry::Table(index)) => Existing::Table(*index, self.tables[*index].kind),
            Some(Entry::Tables(list)) => Existing::Tables(list.last().copied()),
            Some(Entry::Array(_)) => Existing::Array,
            Some(Entry::Scalar(_)) => Existing::Scalar,
        }
    }

    fn insert(&mut self, table: usize, key: &str, entry: Entry) {
        self.tables[table].entries.insert(key.to_string(), entry);
    }

    fn insert_table(&mut self, table: usize, key: &str, kind: TableKind) -> usize {
        let child = self.new_table(kind);
        self.insert(table, key, Entry::Table(child));
        child
    }

    /// Sets `keys = value` in a table, creating the tables a dotted key names.
    fn assign(&mut self, table: usize, keys: &[String], value: Entry) -> Parsed<()> {
        let Some((last, path)) = keys.split_last() else {
            return Ok(());
        };
        let mut current = table;
        for key in path {
            current = match self.existing(current, key) {
                Existing::Missing => self.insert_table(current, key, TableKind::Dotted),
                Existing::Table(child, TableKind::Dotted) => child,
                Existing::Table(..) => {
                    return fail(format!("Cannot extend table '{key}' with a dotted key"));
                }
                Existing::Tables(_) | Existing::Array | Existing::Scalar => {
                    return fail(format!("Cannot redefine key '{key}'"));
                }
            };
        }
        if !matches!(self.existing(current, last), Existing::Missing) {
            return fail(format!("Cannot redefine key '{last}'"));
        }
        self.insert(current, last, value);
        Ok(())
    }

    /// Walks to the table a header key leads through, creating the tables it names.
    fn header_step(&mut self, table: usize, key: &str) -> Parsed<usize> {
        match self.existing(table, key) {
            Existing::Missing => Ok(self.insert_table(table, key, TableKind::Implicit)),
            Existing::Table(_, TableKind::Inline) => {
                fail(format!("Cannot extend inline table '{key}'"))
            }
            Existing::Table(child, _) | Existing::Tables(Some(child)) => Ok(child),
            Existing::Tables(None) | Existing::Array => {
                fail(format!("Cannot extend array '{key}'"))
            }
            Existing::Scalar => fail(format!("Cannot redefine key '{key}' as a table")),
        }
    }

    /// Parses a `[table]` or `[[array-of-tables]]` header and returns the table it opens.
    fn header(&mut self) -> Parsed<usize> {
        self.pos += 1;
        let array = self.peek() == Some(b'[');
        if array {
            self.pos += 1;
        }
        self.skip_whitespace();
        let keys = self.key()?;
        if array {
            if self.peek() != Some(b']') {
                return fail(format!(
                    "Expected ']]' to close an array-of-tables header but found {}",
                    self.found()
                ));
            }
            if self.peek_at(1) != Some(b']') {
                return fail(format!(
                    "Expected ']]' to close an array-of-tables header but found {}",
                    describe(self.peek_at(1))
                ));
            }
            self.pos += 2;
        } else {
            if self.peek() != Some(b']') {
                return fail(format!(
                    "Expected ']' to close a table header but found {}",
                    self.found()
                ));
            }
            self.pos += 1;
        }

        let Some((last, path)) = keys.split_last() else {
            return Ok(0);
        };
        let mut current = 0;
        for key in path {
            current = self.header_step(current, key)?;
        }
        let existing = self.existing(current, last);
        if array {
            match existing {
                Existing::Missing => {
                    let element = self.new_table(TableKind::Header);
                    self.insert(current, last, Entry::Tables(vec![element]));
                    Ok(element)
                }
                Existing::Tables(_) => {
                    let element = self.new_table(TableKind::Header);
                    if let Some(Entry::Tables(list)) = self.tables[current].entries.get_mut(last) {
                        list.push(element);
                    }
                    Ok(element)
                }
                Existing::Table(..) => fail(format!(
                    "Cannot redefine table '{last}' as an array of tables"
                )),
                Existing::Array => fail(format!("Cannot extend array '{last}'")),
                Existing::Scalar => fail(format!(
                    "Cannot redefine key '{last}' as an array of tables"
                )),
            }
        } else {
            match existing {
                Existing::Missing => Ok(self.insert_table(current, last, TableKind::Header)),
                Existing::Table(child, TableKind::Implicit) => {
                    self.tables[child].kind = TableKind::Header;
                    Ok(child)
                }
                Existing::Table(_, TableKind::Inline) => {
                    fail(format!("Cannot redefine inline table '{last}'"))
                }
                Existing::Table(..) => fail(format!("Cannot redefine table '{last}'")),
                Existing::Tables(_) => fail(format!(
                    "Cannot redefine array of tables '{last}' as a table"
                )),
                Existing::Array => fail(format!("Cannot extend array '{last}'")),
                Existing::Scalar => fail(format!("Cannot redefine key '{last}' as a table")),
            }
        }
    }

    // ─── Values ──────────────────────────────────────────────────────────────

    fn value(&mut self) -> Parsed<Entry> {
        match self.peek() {
            Some(b'"') if self.starts_with(b"\"\"\"") => {
                Ok(Entry::Scalar(Value::String(self.multiline_basic_string()?)))
            }
            Some(b'"') => Ok(Entry::Scalar(Value::String(self.basic_string()?))),
            Some(b'\'') if self.starts_with(b"'''") => Ok(Entry::Scalar(Value::String(
                self.multiline_literal_string()?,
            ))),
            Some(b'\'') => Ok(Entry::Scalar(Value::String(self.literal_string()?))),
            Some(b'[') => self.nested(Self::array),
            Some(b'{') => self.nested(Self::inline_table),
            Some(b'+' | b'-') => self.signed_number(),
            Some(byte) if byte.is_ascii_digit() => self.number(None),
            Some(byte) if byte.is_ascii_alphabetic() => self.word(),
            _ => fail(format!("Expected a value but found {}", self.found())),
        }
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Parsed<Entry>) -> Parsed<Entry> {
        if self.depth >= MAX_NESTING {
            return Err(Failure::Stack);
        }
        self.depth += 1;
        let entry = parse(self);
        self.depth -= 1;
        entry
    }

    fn array(&mut self) -> Parsed<Entry> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_trivia()?;
            match self.peek() {
                None => return fail("Unterminated array; expected ']'"),
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Entry::Array(items));
                }
                Some(_) => items.push(self.value()?),
            }
            self.skip_trivia()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Entry::Array(items));
                }
                _ => {
                    return fail(format!(
                        "Expected ',' or ']' in an array but found {}",
                        self.found()
                    ));
                }
            }
        }
    }

    fn inline_table(&mut self) -> Parsed<Entry> {
        self.pos += 1;
        let table = self.new_table(TableKind::Dotted);
        loop {
            self.skip_trivia()?;
            match self.peek() {
                None => return fail("Unterminated inline table; expected '}'"),
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => self.key_value(table)?,
            }
            self.skip_trivia()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return fail(format!(
                        "Expected ',' or '}}' in an inline table but found {}",
                        self.found()
                    ));
                }
            }
        }
        self.tables[table].kind = TableKind::Inline;
        Ok(Entry::Table(table))
    }

    /// A value that starts with a letter: a boolean, `inf`, `nan`, or an unquoted string.
    fn word(&mut self) -> Parsed<Entry> {
        let start = self.pos;
        while self.peek().is_some_and(is_bare_key_byte) {
            self.pos += 1;
        }
        match &self.bytes[start..self.pos] {
            b"true" => Ok(Entry::Scalar(Value::Bool(true))),
            b"false" => Ok(Entry::Scalar(Value::Bool(false))),
            b"inf" | b"nan" => {
                self.after_value()?;
                Ok(Entry::Scalar(Value::Null))
            }
            word => fail(format!(
                "Strings must be quoted: \"{}\"",
                String::from_utf8_lossy(word)
            )),
        }
    }

    /// Numbers, dates and times must end where a value may end.
    fn after_value(&self) -> Parsed<()> {
        match self.peek() {
            None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'#' | b',' | b']' | b'}') => Ok(()),
            Some(_) => fail(format!(
                "Unexpected character after a value: {}",
                self.found()
            )),
        }
    }

    fn signed_number(&mut self) -> Parsed<Entry> {
        let sign = self.peek();
        self.pos += 1;
        if (self.starts_with(b"inf") || self.starts_with(b"nan"))
            && !self.peek_at(3).is_some_and(is_bare_key_byte)
        {
            self.pos += 3;
            self.after_value()?;
            return Ok(Entry::Scalar(Value::Null));
        }
        if self.is_digit_at(0) {
            return self.number(sign);
        }
        fail(format!("Expected a number but found {}", self.found()))
    }

    /// Digits with single underscores between them; the first byte is a digit.
    fn digits(&mut self) -> Parsed<()> {
        loop {
            match self.peek() {
                Some(byte) if byte.is_ascii_digit() => self.pos += 1,
                Some(b'_') if self.is_digit_at(1) => self.pos += 1,
                Some(b'_') => return fail(UNDERSCORE),
                _ => return Ok(()),
            }
        }
    }

    /// A number, date or time that starts with a digit, after an optional sign.
    fn number(&mut self, sign: Option<u8>) -> Parsed<Entry> {
        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'b' | b'o' | b'x')) {
            if sign.is_some() {
                return fail("A sign is not allowed on hexadecimal, octal, or binary integers");
            }
            return self.radix_integer();
        }
        let start = self.pos;
        self.digits()?;
        let integer = &self.bytes[start..self.pos];
        if sign.is_none() && !integer.contains(&b'_') {
            if integer.len() == 2 && self.peek() == Some(b':') {
                self.pos = start;
                self.time(false)?;
                self.after_value()?;
                return Ok(Entry::Scalar(Value::Object(Map::new())));
            }
            if integer.len() == 4 && self.peek() == Some(b'-') {
                return self.date(start);
            }
        }
        if integer.len() > 1 && integer[0] == b'0' {
            return fail("Leading zeros are not allowed in numbers");
        }
        let mut float = false;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.is_digit_at(0) {
                return fail("A decimal point must be followed by at least one digit");
            }
            self.digits()?;
            float = true;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.is_digit_at(0) {
                return fail("An exponent must contain at least one digit");
            }
            self.digits()?;
            float = true;
        }
        self.after_value()?;

        let mut text: String = self.bytes[start..self.pos]
            .iter()
            .filter(|byte| **byte != b'_')
            .map(|byte| *byte as char)
            .collect();
        if sign == Some(b'-') {
            text.insert(0, '-');
        }
        if float {
            let value = text.parse::<f64>().unwrap_or(f64::NAN);
            return Ok(Entry::Scalar(js_number(value)));
        }
        let magnitude = text
            .bytes()
            .filter(u8::is_ascii_digit)
            .fold(0i128, |total, digit| {
                total
                    .saturating_mul(10)
                    .saturating_add(i128::from(digit - b'0'))
            });
        js_integer(if sign == Some(b'-') {
            -magnitude
        } else {
            magnitude
        })
    }

    fn radix_integer(&mut self) -> Parsed<Entry> {
        let radix = match self.peek_at(1) {
            Some(b'b') => 2,
            Some(b'o') => 8,
            _ => 16,
        };
        self.pos += 2;
        if !self.peek().is_some_and(|byte| is_radix_digit(byte, radix)) {
            return fail("Expected at least one digit after the radix prefix");
        }
        let mut value: i128 = 0;
        loop {
            match self.peek() {
                Some(byte) if is_radix_digit(byte, radix) => {
                    let digit = (byte as char).to_digit(radix).unwrap_or(0);
                    value = value
                        .saturating_mul(i128::from(radix))
                        .saturating_add(i128::from(digit));
                    self.pos += 1;
                }
                Some(b'_')
                    if self
                        .peek_at(1)
                        .is_some_and(|byte| is_radix_digit(byte, radix)) =>
                {
                    self.pos += 1;
                }
                Some(b'_') => return fail(UNDERSCORE),
                Some(byte) if byte.is_ascii_alphanumeric() => {
                    return fail(format!("Invalid digit in number: {}", self.found()));
                }
                _ => break,
            }
        }
        self.after_value()?;
        js_integer(value)
    }

    fn two_digits(&mut self) -> Option<u32> {
        if !(self.is_digit_at(0) && self.is_digit_at(1)) {
            return None;
        }
        let value = u32::from(self.bytes[self.pos] - b'0') * 10
            + u32::from(self.bytes[self.pos + 1] - b'0');
        self.pos += 2;
        Some(value)
    }

    /// A date, with an optional time and offset; `start` is the four-digit year.
    fn date(&mut self, start: usize) -> Parsed<Entry> {
        let year = self.bytes[start..start + 4]
            .iter()
            .fold(0u32, |total, digit| total * 10 + u32::from(digit - b'0'));
        self.pos += 1;
        let Some(month) = self.two_digits() else {
            return fail("Invalid date: expected a 2-digit month");
        };
        if self.peek() != Some(b'-') {
            return fail("Invalid date: expected '-' after the month");
        }
        self.pos += 1;
        let Some(day) = self.two_digits() else {
            return fail("Invalid date: expected a 2-digit day");
        };
        if !(1..=12).contains(&month) {
            return fail("Invalid date: month must be between 01 and 12");
        }
        if day == 0 || day > days_in_month(year, month) {
            return fail("Invalid date: day is out of range for the month");
        }
        let spaced_time = self.peek() == Some(b' ')
            && self.is_digit_at(1)
            && self.is_digit_at(2)
            && self.peek_at(3) == Some(b':');
        if matches!(self.peek(), Some(b'T' | b't')) || spaced_time {
            self.pos += 1;
            self.time(true)?;
        }
        self.after_value()?;
        Ok(Entry::Scalar(Value::Object(Map::new())))
    }

    /// A time of day; after a date it may carry an offset.
    fn time(&mut self, with_offset: bool) -> Parsed<()> {
        let Some(hours) = self.two_digits() else {
            return fail("Invalid time: expected 2-digit hours");
        };
        if self.peek() != Some(b':') {
            return fail("Invalid time: expected ':' after hours");
        }
        self.pos += 1;
        let Some(minutes) = self.two_digits() else {
            return fail("Invalid time: expected 2-digit minutes");
        };
        if hours > 23 {
            return fail("Invalid time: hours must be between 00 and 23");
        }
        if minutes > 59 {
            return fail("Invalid time: minutes must be between 00 and 59");
        }
        let has_seconds = self.peek() == Some(b':');
        if has_seconds {
            self.pos += 1;
            let Some(seconds) = self.two_digits() else {
                return fail("Invalid time: expected 2-digit seconds");
            };
            if seconds > 60 {
                return fail("Invalid time: seconds must be between 00 and 60");
            }
        }
        if has_seconds && self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.is_digit_at(0) {
                return fail("Invalid time: expected at least one digit of fractional seconds");
            }
            while self.is_digit_at(0) {
                self.pos += 1;
            }
        }
        if with_offset {
            self.offset()?;
        }
        Ok(())
    }

    fn offset(&mut self) -> Parsed<()> {
        match self.peek() {
            Some(b'Z' | b'z') => {
                self.pos += 1;
                Ok(())
            }
            Some(b'+' | b'-') => {
                self.pos += 1;
                let Some(hours) = self.two_digits() else {
                    return fail("Invalid date-time offset: expected 2-digit hours");
                };
                if self.peek() != Some(b':') {
                    return fail(
                        "Invalid date-time offset: expected ':' between hours and minutes",
                    );
                }
                self.pos += 1;
                let Some(minutes) = self.two_digits() else {
                    return fail("Invalid date-time offset: expected 2-digit minutes");
                };
                if hours > 23 {
                    return fail("Invalid date-time offset: hours must be between 00 and 23");
                }
                if minutes > 59 {
                    return fail("Invalid date-time offset: minutes must be between 00 and 59");
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    // ─── Strings ─────────────────────────────────────────────────────────────

    /// Reads exactly `count` hexadecimal digits as a code point.
    fn hex_digits(&mut self, count: usize, message: &str) -> Parsed<u32> {
        let mut value = 0u32;
        for offset in 0..count {
            match self
                .peek_at(offset)
                .and_then(|byte| (byte as char).to_digit(16))
            {
                Some(digit) => value = value * 16 + digit,
                None => return fail(message),
            }
        }
        self.pos += count;
        Ok(value)
    }

    /// Decodes the escape sequence at a backslash into `out`.
    fn escape(&mut self, out: &mut Vec<u8>) -> Parsed<()> {
        self.pos += 1;
        let simple = match self.peek() {
            None => return fail("Unterminated escape sequence"),
            // Bun takes a NUL that ends the document for the end itself here, and only here.
            Some(0) if self.pos + 1 == self.bytes.len() => {
                return fail("Unterminated escape sequence");
            }
            Some(b'b') => Some(0x08),
            Some(b't') => Some(b'\t'),
            Some(b'n') => Some(b'\n'),
            Some(b'f') => Some(0x0C),
            Some(b'r') => Some(b'\r'),
            Some(b'e') => Some(0x1B),
            Some(b'"') => Some(b'"'),
            Some(b'\\') => Some(b'\\'),
            Some(_) => None,
        };
        if let Some(byte) = simple {
            out.push(byte);
            self.pos += 1;
            return Ok(());
        }
        let code_point = match self.peek() {
            Some(b'x') => {
                self.pos += 1;
                self.hex_digits(2, "A hex escape must be followed by exactly 2 hex digits")?
            }
            Some(b'u') => {
                self.pos += 1;
                self.hex_digits(
                    4,
                    "A Unicode escape must be followed by exactly 4 hex digits",
                )?
            }
            Some(b'U') => {
                self.pos += 1;
                self.hex_digits(
                    8,
                    "A Unicode escape must be followed by exactly 8 hex digits",
                )?
            }
            _ => return fail(format!("Invalid escape sequence: {}", self.found())),
        };
        let Some(character) = char::from_u32(code_point) else {
            return fail("Escaped code point must be a Unicode scalar value");
        };
        let mut buffer = [0; 4];
        out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        Ok(())
    }

    fn basic_string(&mut self) -> Parsed<String> {
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None => return fail(UNTERMINATED_STRING),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
                Some(b'\\') => self.escape(&mut out)?,
                Some(b'\n') => {
                    return fail("Unterminated string; newlines must be escaped in basic strings");
                }
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                    return fail("Unterminated string; newlines must be escaped in basic strings");
                }
                Some(b'\r') => return fail(BARE_CARRIAGE_RETURN),
                Some(byte) if is_control(byte) => {
                    return fail(format!(
                        "Control character must be escaped in a string: {}",
                        describe(Some(byte))
                    ));
                }
                Some(byte) => {
                    out.push(byte);
                    self.pos += 1;
                }
            }
        }
    }

    fn literal_string(&mut self) -> Parsed<String> {
        self.pos += 1;
        let start = self.pos;
        loop {
            match self.peek() {
                None => return fail(UNTERMINATED_STRING),
                Some(b'\'') => {
                    let text = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
                    self.pos += 1;
                    return Ok(text);
                }
                Some(b'\n') => {
                    return fail("Unterminated string; literal strings cannot contain newlines");
                }
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                    return fail("Unterminated string; literal strings cannot contain newlines");
                }
                Some(b'\r') => return fail(BARE_CARRIAGE_RETURN),
                Some(byte) if is_control(byte) => {
                    return fail(format!(
                        "Control character is not allowed in a literal string: {}",
                        describe(Some(byte))
                    ));
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// Skips the line ending right after an opening `"""` or `'''`.
    fn skip_first_newline(&mut self) {
        if self.peek() == Some(b'\n') {
            self.pos += 1;
        } else if self.starts_with(b"\r\n") {
            self.pos += 2;
        }
    }

    /// At a run of closing quotes: `true` when it ends the string. Up to two quotes before the
    /// closing three belong to the text.
    fn closing_quotes(&mut self, quote: u8, out: &mut Vec<u8>) -> Parsed<bool> {
        let run = self.bytes[self.pos..]
            .iter()
            .take_while(|byte| **byte == quote)
            .count();
        self.pos += run;
        if run < 3 {
            out.extend(std::iter::repeat_n(quote, run));
            return Ok(false);
        }
        if run > 5 {
            return fail("Too many quotes at the end of a multi-line string");
        }
        out.extend(std::iter::repeat_n(quote, run - 3));
        Ok(true)
    }

    /// A backslash at the end of a line: it and all whitespace and line endings after it
    /// are dropped. `false` when the backslash starts an escape instead.
    fn line_ending_backslash(&mut self) -> bool {
        let mut next = self.pos + 1;
        while matches!(self.bytes.get(next), Some(b' ' | b'\t')) {
            next += 1;
        }
        let at_line_end = match self.bytes.get(next) {
            Some(b'\n') => true,
            Some(b'\r') => self.bytes.get(next + 1) == Some(&b'\n'),
            _ => false,
        };
        if !at_line_end {
            return false;
        }
        self.pos = next;
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n') => self.pos += 1,
                Some(b'\r') if self.peek_at(1) == Some(b'\n') => self.pos += 2,
                _ => return true,
            }
        }
    }

    fn multiline_basic_string(&mut self) -> Parsed<String> {
        self.pos += 3;
        self.skip_first_newline();
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None => return fail(UNTERMINATED_STRING),
                Some(b'"') => {
                    if self.closing_quotes(b'"', &mut out)? {
                        return Ok(String::from_utf8_lossy(&out).into_owned());
                    }
                }
                Some(b'\\') => {
                    if !self.line_ending_backslash() {
                        self.escape(&mut out)?;
                    }
                }
                Some(b'\n') => {
                    out.push(b'\n');
                    self.pos += 1;
                }
                Some(b'\r') => {
                    self.carriage_return()?;
                    out.push(b'\n');
                }
                Some(byte) if is_control(byte) => {
                    return fail(format!(
                        "Control character must be escaped in a string: {}",
                        describe(Some(byte))
                    ));
                }
                Some(byte) => {
                    out.push(byte);
                    self.pos += 1;
                }
            }
        }
    }

    fn multiline_literal_string(&mut self) -> Parsed<String> {
        self.pos += 3;
        self.skip_first_newline();
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None => return fail(UNTERMINATED_STRING),
                Some(b'\'') => {
                    if self.closing_quotes(b'\'', &mut out)? {
                        return Ok(String::from_utf8_lossy(&out).into_owned());
                    }
                }
                Some(b'\n') => {
                    out.push(b'\n');
                    self.pos += 1;
                }
                Some(b'\r') => {
                    self.carriage_return()?;
                    out.push(b'\n');
                }
                Some(byte) if is_control(byte) => {
                    return fail(format!(
                        "Control character is not allowed in a literal string: {}",
                        describe(Some(byte))
                    ));
                }
                Some(byte) => {
                    out.push(byte);
                    self.pos += 1;
                }
            }
        }
    }

    // ─── Result ──────────────────────────────────────────────────────────────

    fn object(&self, table: usize) -> Object {
        let mut object = Map::with_capacity(self.tables[table].entries.len());
        for (key, entry) in &self.tables[table].entries {
            object.insert(key.clone(), self.entry_value(entry));
        }
        js_key_order(&mut object);
        object
    }

    fn entry_value(&self, entry: &Entry) -> Value {
        match entry {
            Entry::Scalar(value) => value.clone(),
            Entry::Array(items) => {
                Value::Array(items.iter().map(|item| self.entry_value(item)).collect())
            }
            Entry::Table(table) => Value::Object(self.object(*table)),
            Entry::Tables(tables) => Value::Array(
                tables
                    .iter()
                    .map(|table| Value::Object(self.object(*table)))
                    .collect(),
            ),
        }
    }
}
