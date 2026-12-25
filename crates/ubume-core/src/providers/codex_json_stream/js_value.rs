//! A JSON value as `JSON.parse` leaves it in JavaScript, and the few JavaScript operations the
//! stream parser applies to one: property reads, truthiness, `String(value)` and
//! `JSON.stringify`.
//!
//! `ubume_json::parse` stops at 128 levels of nesting and refuses numbers beyond the range of
//! a double; `JSON.parse` accepts both (the latter as `Infinity`). Codex event lines are read
//! here instead, so a line is accepted or refused exactly as the reference decides, up to
//! [`MAX_DEPTH`] levels.

use indexmap::IndexMap;
use ubume_json::{Number, Value};
use ubume_text::js;

/// The deepest nesting read. Deeper lines are refused, where `JSON.parse` would accept them.
pub(crate) const MAX_DEPTH: usize = 1000;

/// A value produced by `JSON.parse`. Numbers are doubles and may be infinite. Object keys
/// are in JavaScript's order: array-index keys ascending, then the rest as first written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JsValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsValue>),
    Object(IndexMap<String, JsValue>),
}

impl JsValue {
    /// `value.key` on a value that is neither `null` nor `undefined`; `None` is `undefined`.
    /// Only plain objects have the keys read here.
    pub(crate) fn get(&self, key: &str) -> Option<&JsValue> {
        match self {
            JsValue::Object(map) => map.get(key),
            _ => None,
        }
    }
}

/// `value?.key`: `undefined` when the value is `null` or `undefined`.
pub(crate) fn get_optional<'a>(value: Option<&'a JsValue>, key: &str) -> Option<&'a JsValue> {
    match value {
        None | Some(JsValue::Null) => None,
        Some(value) => value.get(key),
    }
}

/// Whether a value is `null` or `undefined`.
pub(crate) fn is_nullish(value: Option<&JsValue>) -> bool {
    matches!(value, None | Some(JsValue::Null))
}

/// The value unless it is `null` or `undefined`: the left side of `value ?? fallback`.
pub(crate) fn or_else(value: Option<&JsValue>) -> Option<&JsValue> {
    if is_nullish(value) { None } else { value }
}

/// JavaScript truthiness.
pub(crate) fn truthy(value: Option<&JsValue>) -> bool {
    match value {
        None | Some(JsValue::Null) => false,
        Some(JsValue::Bool(value)) => *value,
        Some(JsValue::Number(value)) => *value != 0.0 && !value.is_nan(),
        Some(JsValue::String(text)) => !text.is_empty(),
        Some(JsValue::Array(_) | JsValue::Object(_)) => true,
    }
}

/// `String(value)`, as a template literal shows a value.
pub(crate) fn to_js_string(value: Option<&JsValue>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(value) => display(value),
    }
}

fn display(value: &JsValue) -> String {
    match value {
        JsValue::Null => "null".to_string(),
        JsValue::Bool(value) => value.to_string(),
        JsValue::Number(value) => js::number_to_string(*value),
        JsValue::String(text) => text.clone(),
        // `Array.prototype.join`: holes, null and undefined become empty.
        JsValue::Array(items) => items
            .iter()
            .map(|item| match item {
                JsValue::Null => String::new(),
                item => display(item),
            })
            .collect::<Vec<_>>()
            .join(","),
        JsValue::Object(_) => "[object Object]".to_string(),
    }
}

/// The same value as a JSON value for writing; infinite numbers become `null`, as
/// `JSON.stringify` writes them.
fn to_json(value: &JsValue) -> Value {
    match value {
        JsValue::Null => Value::Null,
        JsValue::Bool(value) => Value::Bool(*value),
        JsValue::Number(value) => Number::from_f64(*value).map_or(Value::Null, Value::Number),
        JsValue::String(text) => Value::String(text.clone()),
        JsValue::Array(items) => Value::Array(items.iter().map(to_json).collect()),
        JsValue::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), to_json(value)))
                .collect(),
        ),
    }
}

/// `JSON.stringify(value)`.
pub(crate) fn stringify(value: &JsValue) -> String {
    ubume_json::stringify(&to_json(value))
}

/// `JSON.parse(text)`, or `None` where it would throw. Lone surrogate escapes are dropped,
/// as Rust strings cannot hold them.
pub(crate) fn parse(text: &str) -> Option<JsValue> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        text,
        at: 0,
    };
    reader.skip_space();
    let value = reader.value(0)?;
    reader.skip_space();
    (reader.at == reader.bytes.len()).then_some(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// JSON whitespace: space, tab, line feed and carriage return only.
    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &str, value: JsValue) -> Option<JsValue> {
        if self.bytes[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Some(value)
        } else {
            None
        }
    }

    fn value(&mut self, depth: usize) -> Option<JsValue> {
        match self.peek()? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(JsValue::String),
            b't' => self.literal("true", JsValue::Bool(true)),
            b'f' => self.literal("false", JsValue::Bool(false)),
            b'n' => self.literal("null", JsValue::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn array(&mut self, depth: usize) -> Option<JsValue> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.at += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.peek()? == b']' {
            self.at += 1;
            return Some(JsValue::Array(items));
        }
        loop {
            self.skip_space();
            items.push(self.value(depth)?);
            self.skip_space();
            match self.peek()? {
                b',' => self.at += 1,
                b']' => {
                    self.at += 1;
                    return Some(JsValue::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self, depth: usize) -> Option<JsValue> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.at += 1;
        let mut map: IndexMap<String, JsValue> = IndexMap::new();
        self.skip_space();
        if self.peek()? == b'}' {
            self.at += 1;
            return Some(JsValue::Object(map));
        }
        loop {
            self.skip_space();
            if self.peek()? != b'"' {
                return None;
            }
            let key = self.string()?;
            self.skip_space();
            if self.peek()? != b':' {
                return None;
            }
            self.at += 1;
            self.skip_space();
            let value = self.value(depth)?;
            // A repeated key keeps its first position and takes the last value.
            map.insert(key, value);
            self.skip_space();
            match self.peek()? {
                b',' => self.at += 1,
                b'}' => {
                    self.at += 1;
                    return Some(JsValue::Object(js_order(map)));
                }
                _ => return None,
            }
        }
    }

    fn number(&mut self) -> Option<JsValue> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek()? {
            b'0' => self.at += 1,
            b'1'..=b'9' => self.digits(),
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.peek()?.is_ascii_digit() {
                return None;
            }
            self.digits();
        }
        self.text[start..self.at]
            .parse::<f64>()
            .ok()
            .map(JsValue::Number)
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
    }

    fn hex4(&mut self) -> Option<u16> {
        let digits = self.text.get(self.at..self.at + 4)?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        self.at += 4;
        u16::from_str_radix(digits, 16).ok()
    }

    fn string(&mut self) -> Option<String> {
        self.at += 1;
        let mut out = String::new();
        // A high surrogate waiting for its low half.
        let mut high: Option<u16> = None;
        loop {
            let byte = self.peek()?;
            match byte {
                b'"' => {
                    self.at += 1;
                    return Some(out);
                }
                0x00..=0x1F => return None,
                b'\\' => {
                    self.at += 1;
                    let escape = self.peek()?;
                    self.at += 1;
                    let unit = match escape {
                        b'"' => u16::from(b'"'),
                        b'\\' => u16::from(b'\\'),
                        b'/' => u16::from(b'/'),
                        b'b' => 0x08,
                        b'f' => 0x0C,
                        b'n' => u16::from(b'\n'),
                        b'r' => u16::from(b'\r'),
                        b't' => u16::from(b'\t'),
                        b'u' => self.hex4()?,
                        _ => return None,
                    };
                    match unit {
                        0xD800..=0xDBFF => high = Some(unit),
                        0xDC00..=0xDFFF => {
                            if let Some(lead) = high.take() {
                                let scalar = 0x10000
                                    + ((u32::from(lead) - 0xD800) << 10)
                                    + (u32::from(unit) - 0xDC00);
                                out.extend(char::from_u32(scalar));
                            }
                        }
                        unit => {
                            high = None;
                            out.extend(char::from_u32(u32::from(unit)));
                        }
                    }
                    continue;
                }
                _ => {}
            }
            high = None;
            // Copy one whole scalar; the text is valid UTF-8.
            let rest = &self.text[self.at..];
            let scalar = rest.chars().next()?;
            out.push(scalar);
            self.at += scalar.len_utf8();
        }
    }
}

/// Puts array-index keys first, ascending, as a JavaScript object holds them.
fn js_order(map: IndexMap<String, JsValue>) -> IndexMap<String, JsValue> {
    if !map.keys().any(|key| ubume_json::is_array_index_key(key)) {
        return map;
    }
    let (mut indexed, named): (Vec<_>, Vec<_>) = map
        .into_iter()
        .partition(|(key, _)| ubume_json::is_array_index_key(key));
    indexed.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(u64::MAX));
    indexed.into_iter().chain(named).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Option<String> {
        parse(text).map(|value| stringify(&value))
    }

    #[test]
    fn reads_what_json_parse_reads() {
        assert_eq!(
            parsed(" {\"a\":[1,2.5,-0,1e400]} "),
            Some("{\"a\":[1,2.5,0,null]}".into())
        );
        assert_eq!(parsed("\"\\u0041\\ud83d\\ude00\""), Some("\"A😀\"".into()));
        assert_eq!(parsed("\"a\\ud800b\""), Some("\"ab\"".into()));
        assert_eq!(
            parsed("{\"b\":1,\"2\":2,\"1\":3,\"b\":4}"),
            Some("{\"1\":3,\"2\":2,\"b\":4}".into())
        );
        assert!(parsed(&format!("{}{}", "[".repeat(900), "]".repeat(900))).is_some());
    }

    #[test]
    fn refuses_what_json_parse_refuses() {
        for text in [
            "",
            " ",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "'a'",
            "\"a\tb\"",
            "\"\\x41\"",
            "NaN",
            "Infinity",
            "tru",
            "nul",
            "{} {}",
            "\u{a0}1",
            "\"\\u12\"",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        assert_eq!(parse(&deep), None);
    }

    #[test]
    fn shows_values_as_javascript_does() {
        let value = parse("[1,null,[2,[3]],{\"a\":1},true,\"x\",1e21,0.1]").unwrap();
        assert_eq!(
            to_js_string(Some(&value)),
            "1,,2,3,[object Object],true,x,1e+21,0.1"
        );
        assert_eq!(to_js_string(None), "undefined");
        assert_eq!(
            to_js_string(Some(&JsValue::Number(f64::INFINITY))),
            "Infinity"
        );
        assert!(!truthy(Some(&JsValue::Number(0.0))));
        assert!(truthy(Some(&JsValue::Array(Vec::new()))));
        assert!(!truthy(Some(&JsValue::String(String::new()))));
    }
}
