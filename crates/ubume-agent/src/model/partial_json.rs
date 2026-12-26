//! Reads tool arguments that are broken or cut off. References: pi-ai `utils/json-parse.js` and
//! the `partial-json` package.

use ubume_json::{MAX_DEPTH, Object, Value};

/// Escapes raw control characters inside strings and doubles backslashes before anything that
/// is no escape.
fn repair(json: &str) -> String {
    let chars: Vec<char> = json.chars().collect();
    let mut repaired = String::with_capacity(json.len());
    let mut inside = false;
    let mut index = 0;
    while index < chars.len() {
        let found = chars[index];
        index += 1;
        if !inside {
            repaired.push(found);
            inside = found == '"';
            continue;
        }
        match found {
            '"' => {
                repaired.push(found);
                inside = false;
            }
            '\\' => match chars.get(index) {
                Some('u')
                    if chars
                        .get(index + 1..index + 5)
                        .is_some_and(|digits| digits.iter().all(char::is_ascii_hexdigit)) =>
                {
                    repaired.push_str("\\u");
                    repaired.extend(&chars[index + 1..index + 5]);
                    index += 5;
                }
                Some(next @ ('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u')) => {
                    repaired.push('\\');
                    repaired.push(*next);
                    index += 1;
                }
                _ => repaired.push_str("\\\\"),
            },
            '\u{8}' => repaired.push_str("\\b"),
            '\u{c}' => repaired.push_str("\\f"),
            '\n' => repaired.push_str("\\n"),
            '\r' => repaired.push_str("\\r"),
            '\t' => repaired.push_str("\\t"),
            control if control < ' ' => {
                repaired.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => repaired.push(other),
        }
    }
    repaired
}

/// `JSON.parse`, tried once more on repaired text.
pub(super) fn parse_with_repair(json: &str) -> Result<Value, String> {
    ubume_json::parse(json).or_else(|error| {
        let repaired = repair(json);
        if repaired == json {
            Err(error)
        } else {
            ubume_json::parse(&repaired)
        }
    })
}

/// A number too large to hold is read as `Infinity` by JavaScript and written back as `null`.
fn number_or_null(text: &str) -> Result<Value, String> {
    match ubume_json::parse(text) {
        Err(error) if error == ubume_json::TOO_LARGE_NUMBER => Ok(Value::Null),
        other => other,
    }
}

/// `JSON.parse` of complete text, as it is written back.
pub(super) fn parse_complete(json: &str) -> Result<Value, String> {
    match ubume_json::parse(json) {
        Err(error) if error == ubume_json::TOO_LARGE_NUMBER => Partial::parse(json),
        other => other,
    }
}

/// The arguments of a call as far as they can be read; `{}` when they cannot.
pub(super) fn parse_streaming(json: &str) -> Value {
    if ubume_text::js::trim(json).is_empty() {
        return Value::Object(Object::new());
    }
    let value = parse_with_repair(json).or_else(|_| {
        let lenient = |text: &str| match Partial::parse(text) {
            Ok(Value::Null) => Ok(Value::Object(Object::new())),
            other => other,
        };
        lenient(json).or_else(|_| lenient(&repair(json)))
    });
    value.unwrap_or_else(|_| Value::Object(Object::new()))
}

/// The reader of the `partial-json` package with everything allowed to be cut off.
struct Partial<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
    /// Set when the text nests further than a value may; nothing of it is used then.
    too_deep: bool,
}

impl<'a> Partial<'a> {
    fn parse(text: &'a str) -> Result<Value, String> {
        let text = ubume_text::js::trim(text);
        if text.is_empty() {
            return Err("empty".into());
        }
        let mut partial = Partial {
            text,
            at: 0,
            depth: 0,
            too_deep: false,
        };
        let value = partial.any();
        if partial.too_deep {
            return Err(ubume_json::too_deep_message());
        }
        let mut value = value?;
        ubume_json::normalize(&mut value);
        Ok(value)
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.text.as_bytes().get(at).copied()
    }

    fn blank(&mut self) {
        while matches!(self.byte(self.at), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.at += 1;
        }
    }

    /// `String.prototype.substring`: out of range ends are clamped and swapped. A position that
    /// falls inside a character moves back to its start.
    fn substring(&self, start: usize, end: usize) -> &'a str {
        let clamp = |mut at: usize| {
            at = at.min(self.text.len());
            while !self.text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        let (start, end) = (clamp(start), clamp(end));
        &self.text[start.min(end)..start.max(end)]
    }

    /// Whether `word` starts here, whole or cut off by the end of the text.
    fn word(&mut self, word: &str, at_least: usize) -> bool {
        let rest = &self.text[self.at.min(self.text.len())..];
        let cut = rest.len() < word.len() && rest.len() >= at_least && word.starts_with(rest);
        let found = rest.starts_with(word) || cut;
        if found {
            self.at += word.len();
        }
        found
    }

    fn any(&mut self) -> Result<Value, String> {
        self.blank();
        if self.at >= self.text.len() {
            return Err("unexpected end".into());
        }
        match self.byte(self.at) {
            Some(b'"') => return self.string(),
            Some(opening @ (b'{' | b'[')) => {
                if self.depth == MAX_DEPTH {
                    self.too_deep = true;
                    return Err(ubume_json::too_deep_message());
                }
                self.depth += 1;
                let value = if opening == b'{' {
                    self.object()
                } else {
                    self.array()
                };
                self.depth -= 1;
                return Ok(value);
            }
            _ => {}
        }
        if self.word("null", 0) {
            return Ok(Value::Null);
        }
        if self.word("true", 0) {
            return Ok(Value::Bool(true));
        }
        if self.word("false", 0) {
            return Ok(Value::Bool(false));
        }
        // Numbers JSON cannot hold are written back as null.
        if self.word("Infinity", 0) || self.word("-Infinity", 2) || self.word("NaN", 0) {
            return Ok(Value::Null);
        }
        self.number()
    }

    fn string(&mut self) -> Result<Value, String> {
        let start = self.at;
        let mut escape = false;
        self.at += 1;
        while self.at < self.text.len()
            && (self.byte(self.at) != Some(b'"')
                || (escape && self.byte(self.at - 1) == Some(b'\\')))
        {
            escape = self.byte(self.at) == Some(b'\\') && !escape;
            self.at += 1;
        }
        if self.byte(self.at) == Some(b'"') {
            self.at += 1;
            return ubume_json::parse(self.substring(start, self.at - usize::from(escape)));
        }
        let closed = |text: &str| ubume_json::parse(&format!("{text}\""));
        closed(self.substring(start, self.at - usize::from(escape))).or_else(|_| {
            let backslash = self.text.rfind('\\').unwrap_or(0);
            closed(self.substring(start, backslash))
        })
    }

    /// Whatever goes wrong inside an object ends it where it is.
    fn object(&mut self) -> Value {
        self.at += 1;
        self.blank();
        let mut object = Object::new();
        while self.byte(self.at) != Some(b'}') {
            self.blank();
            if self.at >= self.text.len() {
                return Value::Object(object);
            }
            let Ok(key) = self.string() else {
                return Value::Object(object);
            };
            self.blank();
            self.at += 1;
            let Ok(value) = self.any() else {
                return Value::Object(object);
            };
            let key = match key {
                Value::String(key) => key,
                other => ubume_json::stringify(&other),
            };
            object.insert(key, value);
            self.blank();
            if self.byte(self.at) == Some(b',') {
                self.at += 1;
            }
        }
        self.at += 1;
        Value::Object(object)
    }

    fn array(&mut self) -> Value {
        self.at += 1;
        let mut array = Vec::new();
        while self.byte(self.at) != Some(b']') {
            let Ok(value) = self.any() else {
                return Value::Array(array);
            };
            array.push(value);
            self.blank();
            if self.byte(self.at) == Some(b',') {
                self.at += 1;
            }
        }
        self.at += 1;
        Value::Array(array)
    }

    fn number(&mut self) -> Result<Value, String> {
        let up_to_exponent = |partial: &Self, start: usize| {
            let exponent = partial.text.rfind('e').unwrap_or(0);
            number_or_null(partial.substring(start, exponent))
        };
        if self.at == 0 {
            if self.text == "-" {
                return Err("a lone minus sign".into());
            }
            return number_or_null(self.text)
                .or_else(|error| up_to_exponent(self, 0).map_err(|_| error));
        }
        let start = self.at;
        if self.byte(self.at) == Some(b'-') {
            self.at += 1;
        }
        while self
            .byte(self.at)
            .is_some_and(|byte| !b",]}".contains(&byte))
        {
            self.at += 1;
        }
        let number = self.substring(start, self.at);
        number_or_null(number).or_else(|error| {
            if number == "-" {
                return Err(error);
            }
            up_to_exponent(self, start)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nesting_past_the_limit_gives_nothing_instead_of_overflowing_the_stack() {
        for open in ["[", "{\"a\":"] {
            let deep = format!("{{\"a\":{}", open.repeat(1_000_000));
            assert_eq!(parse_streaming(&deep), ubume_json::json!({}));
        }
        let allowed = "[".repeat(MAX_DEPTH);
        assert!(parse_streaming(&allowed).is_array());
    }
}
