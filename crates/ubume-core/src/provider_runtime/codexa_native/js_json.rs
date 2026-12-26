//! A JSON value as `JSON.parse` leaves it in the reference's JavaScript engine, the parser
//! that produces it with the engine's own error messages, and the few JavaScript operations
//! the Codexa adapters apply to one: property reads, truthiness, `String(value)`,
//! `Number(value)` and `JSON.stringify`.
//!
//! The worker protocols and the model registry show `JSON.parse` failures to the user
//! (`JSON Parse error: Unexpected identifier "not"`), so the parser reproduces the wording of
//! the engine the reference runs on. Numbers beyond the range of a double become infinite as
//! they do in JavaScript. Two limits differ from the engine: nesting deeper than
//! [`MAX_DEPTH`] levels is refused (the engine accepts any depth; the values built here are
//! walked recursively), and a lone surrogate, which a Rust string cannot hold, becomes U+FFFD.

use indexmap::IndexMap;
use ubume_json::{Number, Object, Value};
use ubume_text::js;

/// A value produced by `JSON.parse`. Numbers are doubles and may be infinite. Object keys are
/// in JavaScript's order: array-index keys ascending, then the rest as first written.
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
    /// Only objects have the keys the adapters read.
    pub(crate) fn get(&self, key: &str) -> Option<&JsValue> {
        match self {
            JsValue::Object(map) => map.get(key),
            _ => None,
        }
    }

    /// The text of a string value.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            JsValue::String(text) => Some(text),
            _ => None,
        }
    }

    /// The double of a number value.
    pub(crate) fn as_number(&self) -> Option<f64> {
        match self {
            JsValue::Number(value) => Some(*value),
            _ => None,
        }
    }

    /// The same value as a JSON value; infinite numbers become `null`, as `JSON.stringify`
    /// writes them.
    pub(crate) fn to_json(&self) -> Value {
        match self {
            JsValue::Null => Value::Null,
            JsValue::Bool(value) => Value::Bool(*value),
            JsValue::Number(value) => number_value(*value),
            JsValue::String(text) => Value::String(text.clone()),
            JsValue::Array(items) => Value::Array(items.iter().map(JsValue::to_json).collect()),
            JsValue::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), value.to_json()))
                    .collect(),
            ),
        }
    }

    /// The JavaScript value a JSON value stands for.
    pub(crate) fn from_json(value: &Value) -> JsValue {
        match value {
            Value::Null => JsValue::Null,
            Value::Bool(value) => JsValue::Bool(*value),
            Value::Number(number) => JsValue::Number(number.as_f64().unwrap_or(f64::NAN)),
            Value::String(text) => JsValue::String(text.clone()),
            Value::Array(items) => JsValue::Array(items.iter().map(JsValue::from_json).collect()),
            Value::Object(map) => {
                let mut object: IndexMap<String, JsValue> = map
                    .iter()
                    .map(|(key, value)| (key.clone(), JsValue::from_json(value)))
                    .collect();
                order_keys(&mut object);
                JsValue::Object(object)
            }
        }
    }
}

/// A number as a JSON value: integral doubles are stored as integers, as `ubume_json` holds
/// them, and values JSON cannot hold become `null`.
pub(crate) fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        return Value::Number(Number::from(value as i64));
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// An object as a JSON object, in the same key order.
pub(crate) fn to_object(map: &IndexMap<String, JsValue>) -> Object {
    map.iter()
        .map(|(key, value)| (key.clone(), value.to_json()))
        .collect()
}

/// Puts array-index keys first, ascending, as a JavaScript object holds them.
pub(crate) fn order_keys(map: &mut IndexMap<String, JsValue>) {
    if !map.keys().any(|key| ubume_json::is_array_index_key(key)) {
        return;
    }
    let entries: Vec<(String, JsValue)> = std::mem::take(map).into_iter().collect();
    let (mut indexed, named): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(key, _)| ubume_json::is_array_index_key(key));
    indexed.sort_by_key(|(key, _)| key.parse::<u32>().unwrap_or(u32::MAX));
    map.extend(indexed);
    map.extend(named);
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
        // `Array.prototype.join`: null and undefined become empty.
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

/// `Number(value)`.
pub(crate) fn to_number(value: Option<&JsValue>) -> f64 {
    match value {
        None => f64::NAN,
        Some(JsValue::Null) => 0.0,
        Some(JsValue::Bool(value)) => f64::from(u8::from(*value)),
        Some(JsValue::Number(value)) => *value,
        Some(JsValue::String(text)) => string_to_number(text),
        Some(other @ (JsValue::Array(_) | JsValue::Object(_))) => string_to_number(&display(other)),
    }
}

/// `Number(text)`: the JavaScript grammar for numeric strings.
pub(crate) fn string_to_number(text: &str) -> f64 {
    let text = js::trim(text);
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |total, digit| {
                total * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or(0))
            });
        }
    }
    let unsigned = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if unsigned == "Infinity" {
        return if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if !is_decimal_literal(unsigned) {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// Whether `text` is a JavaScript `StrUnsignedDecimalLiteral` without `Infinity`.
fn is_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0;
    let digits = |at: &mut usize| {
        let start = *at;
        while *at < bytes.len() && bytes[*at].is_ascii_digit() {
            *at += 1;
        }
        *at - start
    };
    let whole = digits(&mut at);
    let mut fraction = 0;
    if at < bytes.len() && bytes[at] == b'.' {
        at += 1;
        fraction = digits(&mut at);
    }
    if whole == 0 && fraction == 0 {
        return false;
    }
    if at < bytes.len() && (bytes[at] == b'e' || bytes[at] == b'E') {
        at += 1;
        if at < bytes.len() && (bytes[at] == b'+' || bytes[at] == b'-') {
            at += 1;
        }
        if digits(&mut at) == 0 {
            return false;
        }
    }
    at == bytes.len()
}

/// `Number.isInteger(value)`.
pub(crate) fn is_integer(value: Option<&JsValue>) -> bool {
    matches!(value, Some(JsValue::Number(number)) if number.is_finite() && number.fract() == 0.0)
}

/// `value === text`.
pub(crate) fn is_str(value: Option<&JsValue>, text: &str) -> bool {
    matches!(value, Some(JsValue::String(own)) if own == text)
}

/// `value === number`.
pub(crate) fn is_number(value: Option<&JsValue>, number: f64) -> bool {
    matches!(value, Some(JsValue::Number(own)) if *own == number)
}

// ─── JSON.parse ──────────────────────────────────────────────────────────────────────────

/// The deepest nesting accepted. Deeper text is refused with [`TOO_DEEP`].
pub(crate) const MAX_DEPTH: usize = 1000;
/// The error for text nested deeper than [`MAX_DEPTH`]; the engine has no such limit.
pub(crate) const TOO_DEEP: &str = "JSON Parse error: Nesting exceeds 1000 levels";

#[derive(Debug, Clone, PartialEq)]
enum Token {
    LeftBracket,
    RightBracket,
    LeftBrace,
    RightBrace,
    Colon,
    Comma,
    /// `(`, `)`, `;`, `=` and `.`: lexed as tokens, refused by the parser.
    Other(char),
    String(String),
    Number(f64),
    True,
    False,
    Null,
    Identifier(String),
    End,
}

struct Lexer {
    units: Vec<u16>,
    at: usize,
}

fn unit_text(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn is_digit(unit: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&unit)
}

fn is_identifier_part(unit: u16) -> bool {
    u8::try_from(unit)
        .is_ok_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$')
}

impl Lexer {
    fn peek(&self, offset: usize) -> Option<u16> {
        self.units.get(self.at + offset).copied()
    }

    fn starts_with(&self, word: &str) -> bool {
        word.bytes()
            .enumerate()
            .all(|(index, byte)| self.peek(index) == Some(u16::from(byte)))
    }

    fn next(&mut self) -> Result<Token, String> {
        while matches!(self.peek(0), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.at += 1;
        }
        let Some(unit) = self.peek(0) else {
            return Ok(Token::End);
        };
        let punctuator = match unit {
            0x5b => Some(Token::LeftBracket),
            0x5d => Some(Token::RightBracket),
            0x7b => Some(Token::LeftBrace),
            0x7d => Some(Token::RightBrace),
            0x3a => Some(Token::Colon),
            0x2c => Some(Token::Comma),
            0x28 | 0x29 | 0x3b | 0x3d | 0x2e => Some(Token::Other(char::from(unit as u8))),
            _ => None,
        };
        if let Some(token) = punctuator {
            self.at += 1;
            return Ok(token);
        }
        match unit {
            0x22 => self.string(),
            0x27 => Err("Single quotes (') are not allowed in JSON".to_string()),
            0x2d | 0x30..=0x39 => self.number(),
            _ if u8::try_from(unit)
                .is_ok_and(|byte| byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$') =>
            {
                for (word, token) in [
                    ("true", Token::True),
                    ("false", Token::False),
                    ("null", Token::Null),
                ] {
                    if self.starts_with(word) {
                        self.at += word.len();
                        return Ok(token);
                    }
                }
                let start = self.at;
                while self.peek(0).is_some_and(is_identifier_part) {
                    self.at += 1;
                }
                Ok(Token::Identifier(unit_text(&self.units[start..self.at])))
            }
            _ => Err(format!("Unrecognized token '{}'", unit_text(&[unit]))),
        }
    }

    fn number(&mut self) -> Result<Token, String> {
        let start = self.at;
        if self.peek(0) == Some(u16::from(b'-')) {
            self.at += 1;
        }
        match self.peek(0) {
            Some(0x30) => self.at += 1,
            Some(0x31..=0x39) => {
                while self.peek(0).is_some_and(is_digit) {
                    self.at += 1;
                }
            }
            _ => return Err("Invalid number".to_string()),
        }
        if self.peek(0) == Some(u16::from(b'.')) {
            self.at += 1;
            if !self.peek(0).is_some_and(is_digit) {
                return Err("Invalid digits after decimal point".to_string());
            }
            while self.peek(0).is_some_and(is_digit) {
                self.at += 1;
            }
        }
        if matches!(self.peek(0), Some(0x65 | 0x45)) {
            let mut after = 1;
            if matches!(self.peek(after), Some(0x2b | 0x2d)) {
                after += 1;
            }
            if self.peek(after).is_some_and(is_digit) {
                self.at += after;
                while self.peek(0).is_some_and(is_digit) {
                    self.at += 1;
                }
            }
        }
        let text = unit_text(&self.units[start..self.at]);
        Ok(Token::Number(text.parse::<f64>().unwrap_or(f64::NAN)))
    }

    fn string(&mut self) -> Result<Token, String> {
        const UNTERMINATED: &str = "Unterminated string";
        self.at += 1;
        let mut out: Vec<u16> = Vec::new();
        loop {
            let Some(unit) = self.peek(0) else {
                return Err(UNTERMINATED.to_string());
            };
            if unit == 0x22 {
                self.at += 1;
                return Ok(Token::String(unit_text(&out)));
            }
            if unit < 0x20 {
                return Err(UNTERMINATED.to_string());
            }
            if unit != 0x5c {
                out.push(unit);
                self.at += 1;
                continue;
            }
            self.at += 1;
            let Some(escape) = self.peek(0) else {
                return Err(UNTERMINATED.to_string());
            };
            let simple = match escape {
                0x22 | 0x5c | 0x2f => Some(escape),
                0x62 => Some(0x08),
                0x66 => Some(0x0c),
                0x6e => Some(0x0a),
                0x72 => Some(0x0d),
                0x74 => Some(0x09),
                _ => None,
            };
            if let Some(simple) = simple {
                out.push(simple);
                self.at += 1;
                continue;
            }
            if escape != 0x75 {
                return Err(format!("Invalid escape character {}", unit_text(&[escape])));
            }
            let digits = self.units.get(self.at + 1..self.at + 5);
            let Some(digits) = digits else {
                return Err("\\u must be followed by 4 hex digits".to_string());
            };
            let hex = unit_text(digits);
            let Some(code) = u16::from_str_radix(&hex, 16)
                .ok()
                .filter(|_| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            else {
                return Err(format!("\"\\u{hex}\" is not a valid unicode escape"));
            };
            out.push(code);
            self.at += 5;
        }
    }
}

enum Frame {
    Array(Vec<JsValue>),
    Object(IndexMap<String, JsValue>, String),
}

/// `JSON.parse(text)`; `Err` carries the message of the `SyntaxError` it would throw, such as
/// `JSON Parse error: Unexpected EOF`.
pub(crate) fn parse(text: &str) -> Result<JsValue, String> {
    parse_inner(text)
}

fn parse_inner(text: &str) -> Result<JsValue, String> {
    parse_frames(text).map_err(|error| match error {
        ParseError::Syntax(message) => format!("JSON Parse error: {message}"),
        ParseError::TooDeep => TOO_DEEP.to_string(),
    })
}

enum ParseError {
    Syntax(String),
    TooDeep,
}

impl From<String> for ParseError {
    fn from(message: String) -> ParseError {
        ParseError::Syntax(message)
    }
}

fn syntax<T>(message: &str) -> Result<T, ParseError> {
    Err(ParseError::Syntax(message.to_string()))
}

fn parse_frames(text: &str) -> Result<JsValue, ParseError> {
    let mut lexer = Lexer {
        units: text.encode_utf16().collect(),
        at: 0,
    };
    let mut stack: Vec<Frame> = Vec::new();
    let mut token = lexer.next()?;
    loop {
        if matches!(token, Token::LeftBracket | Token::LeftBrace) && stack.len() >= MAX_DEPTH {
            return Err(ParseError::TooDeep);
        }
        let mut value = match token {
            Token::LeftBracket => {
                token = lexer.next()?;
                if token == Token::RightBracket {
                    JsValue::Array(Vec::new())
                } else {
                    stack.push(Frame::Array(Vec::new()));
                    continue;
                }
            }
            Token::LeftBrace => {
                token = lexer.next()?;
                match token {
                    Token::RightBrace => JsValue::Object(IndexMap::new()),
                    Token::String(key) => {
                        if lexer.next()? != Token::Colon {
                            return syntax(EXPECTED_COLON);
                        }
                        token = lexer.next()?;
                        stack.push(Frame::Object(IndexMap::new(), key));
                        continue;
                    }
                    _ => return syntax("Expected '}'"),
                }
            }
            Token::String(text) => JsValue::String(text),
            Token::Number(number) => JsValue::Number(number),
            Token::True => JsValue::Bool(true),
            Token::False => JsValue::Bool(false),
            Token::Null => JsValue::Null,
            Token::End => return syntax("Unexpected EOF"),
            Token::Identifier(name) => {
                return Err(ParseError::Syntax(format!(
                    "Unexpected identifier \"{name}\""
                )));
            }
            Token::RightBracket => return syntax("Unexpected token ']'"),
            Token::RightBrace => return syntax("Unexpected token '}'"),
            Token::Colon => return syntax("Unexpected token ':'"),
            Token::Comma => return syntax("Unexpected token ','"),
            Token::Other(character) => {
                return Err(ParseError::Syntax(format!(
                    "Unexpected token '{character}'"
                )));
            }
        };
        // A value is complete: hand it to the enclosing array or object until one of them
        // needs another value.
        loop {
            match stack.last_mut() {
                None => {
                    if lexer.next()? != Token::End {
                        return syntax("Unable to parse JSON string");
                    }
                    return Ok(value);
                }
                Some(Frame::Array(items)) => {
                    items.push(value);
                    match lexer.next()? {
                        Token::Comma => {
                            token = lexer.next()?;
                            if token == Token::RightBracket {
                                return syntax("Unexpected comma at the end of array expression");
                            }
                            break;
                        }
                        Token::RightBracket => {
                            // The frame on top is the array being closed.
                            let Some(Frame::Array(items)) = stack.pop() else {
                                return syntax("Expected ']'");
                            };
                            value = JsValue::Array(items);
                        }
                        _ => return syntax("Expected ']'"),
                    }
                }
                Some(Frame::Object(map, key)) => {
                    map.insert(std::mem::take(key), value);
                    match lexer.next()? {
                        Token::Comma => match lexer.next()? {
                            Token::String(next_key) => {
                                if lexer.next()? != Token::Colon {
                                    return syntax(EXPECTED_COLON);
                                }
                                *key = next_key;
                                token = lexer.next()?;
                                break;
                            }
                            _ => {
                                return syntax("Property name must be a string literal");
                            }
                        },
                        Token::RightBrace => {
                            // The frame on top is the object being closed.
                            let Some(Frame::Object(mut map, _)) = stack.pop() else {
                                return syntax("Expected '}'");
                            };
                            order_keys(&mut map);
                            value = JsValue::Object(map);
                        }
                        _ => return syntax("Expected '}'"),
                    }
                }
            }
        }
    }
}

const EXPECTED_COLON: &str = "Expected ':' before value in object property definition";

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        parse(text).unwrap_err()
    }

    #[test]
    fn values_come_out_as_javascript_holds_them() {
        assert_eq!(
            parse(r#" {"b":1,"2":[true,null,"x\u0041"],"a":-0.5e1} "#).unwrap(),
            JsValue::Object(IndexMap::from([
                (
                    "2".to_string(),
                    JsValue::Array(vec![
                        JsValue::Bool(true),
                        JsValue::Null,
                        JsValue::String("xA".into())
                    ])
                ),
                ("b".to_string(), JsValue::Number(1.0)),
                ("a".to_string(), JsValue::Number(-5.0)),
            ]))
        );
        assert_eq!(parse("1e400").unwrap(), JsValue::Number(f64::INFINITY));
        assert_eq!(
            parse(r#""\ud83c""#).unwrap(),
            JsValue::String("\u{fffd}".into())
        );
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(parse(&nested(MAX_DEPTH)).is_ok());
        assert_eq!(parse(&nested(MAX_DEPTH + 1)).unwrap_err(), TOO_DEEP);
        assert_eq!(parse(&nested(200_000)).unwrap_err(), TOO_DEEP);
    }

    #[test]
    fn errors_are_worded_as_the_engine_words_them() {
        assert_eq!(error(""), "JSON Parse error: Unexpected EOF");
        assert_eq!(
            error("not json"),
            "JSON Parse error: Unexpected identifier \"not\""
        );
        assert_eq!(
            error("{\"a\":1,}"),
            "JSON Parse error: Property name must be a string literal"
        );
        assert_eq!(error("1e"), "JSON Parse error: Unable to parse JSON string");
        assert_eq!(
            error("[🌍]"),
            "JSON Parse error: Unrecognized token '\u{fffd}'"
        );
        assert_eq!(
            error("\"\\u12\"}"),
            "JSON Parse error: \"\\u12\"}\" is not a valid unicode escape"
        );
    }

    /// Replays the engine's results and messages for the corpus in
    /// `golden/core/codexa_native_config.json`.
    #[test]
    fn parse_results_and_messages_match_the_engine() {
        let golden: Value = ubume_testkit::load_golden("core", "codexa_native_config.json");
        let mut report = ubume_testkit::Report::default();
        for case in golden["json"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let got = match parse(text) {
                Ok(value) => Ok(ubume_json::stringify(&value.to_json())),
                Err(message) => Err(message),
            };
            let want = match case.get("ok") {
                Some(ok) => Ok(ok.as_str().unwrap().to_string()),
                None => Err(case["error"].as_str().unwrap().to_string()),
            };
            report.check(|| format!("JSON.parse({text:?})"), got, want);
        }
        report.finish("codexa JSON.parse");
    }

    #[test]
    fn numbers_and_strings_convert_as_javascript_converts_them() {
        assert_eq!(to_number(Some(&JsValue::String(" 0x10 ".into()))), 16.0);
        assert_eq!(to_number(Some(&JsValue::String("".into()))), 0.0);
        assert!(to_number(Some(&JsValue::String("1e".into()))).is_nan());
        assert!(to_number(Some(&JsValue::String("inf".into()))).is_nan());
        assert_eq!(
            to_number(Some(&JsValue::String("-Infinity".into()))),
            f64::NEG_INFINITY
        );
        assert_eq!(
            to_number(Some(&JsValue::Array(vec![JsValue::Number(5.0)]))),
            5.0
        );
        assert_eq!(to_number(Some(&JsValue::Bool(true))), 1.0);
        assert!(to_number(None).is_nan());
        assert_eq!(
            to_js_string(Some(&JsValue::Array(vec![
                JsValue::Null,
                JsValue::Number(1.5)
            ]))),
            ",1.5"
        );
        assert_eq!(to_js_string(None), "undefined");
    }
}
