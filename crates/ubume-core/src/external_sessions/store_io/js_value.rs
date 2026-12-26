//! JavaScript conversions the store readers rely on: `Number(text)`, `Number(sqliteValue)`,
//! `String(jsonValue)` and `array.join(" ")` over JSON values.

use rusqlite::types::Value as SqlValue;
use ubume_json::Value;
use ubume_text::js;

fn radix_value(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
        return f64::NAN;
    }
    if let Ok(value) = u128::from_str_radix(digits, radix) {
        // Exact below 2^128, then rounded once, as JavaScript rounds.
        return value as f64;
    }
    digits.chars().fold(0.0, |total, digit| {
        total * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or(0))
    })
}

fn is_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let integer = bytes[index..]
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    index += integer;
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        fraction = bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        index += fraction;
    }
    if integer + fraction == 0 {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exponent = bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if exponent == 0 {
            return false;
        }
        index += exponent;
    }
    index == bytes.len()
}

/// `Number(text)`: surrounding whitespace ignored, blank is 0, `0x`/`0o`/`0b` prefixes,
/// `Infinity` with an optional sign, otherwise a decimal literal; anything else is NaN.
pub fn js_string_to_number(text: &str) -> f64 {
    let text = js::trim(text);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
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
            return radix_value(digits, radix);
        }
    }
    if !is_decimal_literal(text) {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Number(value)` for a value read from SQLite: null is 0, text is read as above, and a blob
/// is read as its bytes joined with commas (how a byte array turns into text).
pub fn sql_value_to_number(value: &SqlValue) -> f64 {
    match value {
        SqlValue::Null => 0.0,
        SqlValue::Integer(integer) => *integer as f64,
        SqlValue::Real(real) => *real,
        SqlValue::Text(text) => js_string_to_number(text),
        SqlValue::Blob(bytes) => js_string_to_number(
            &bytes
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ),
    }
}

/// How `array.join` writes one element: null as nothing, arrays joined with commas, objects
/// as `[object Object]`.
pub fn js_join_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        other => js_string_of(other),
    }
}

/// `String(value)` for a JSON value.
pub fn js_string_of(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(js_join_value)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_from_text() {
        assert_eq!(js_string_to_number(" 0x10 "), 16.0);
        assert!(js_string_to_number("1_0").is_nan());
        assert!(js_string_to_number("-0x10").is_nan());
        assert!(js_string_to_number("inf").is_nan());
        assert_eq!(js_string_to_number("5."), 5.0);
        assert_eq!(js_string_to_number(""), 0.0);
    }

    #[test]
    fn numbers_from_sqlite() {
        assert_eq!(sql_value_to_number(&SqlValue::Blob(vec![5])), 5.0);
        assert!(sql_value_to_number(&SqlValue::Blob(vec![1, 2])).is_nan());
        assert_eq!(sql_value_to_number(&SqlValue::Blob(vec![])), 0.0);
        assert_eq!(sql_value_to_number(&SqlValue::Null), 0.0);
    }

    #[test]
    fn joined_values() {
        let value = ubume_json::json!(["ls", 3, null, true, ["n", "e", null], {"o": 1}]);
        let Value::Array(items) = value else {
            unreachable!()
        };
        let joined: Vec<String> = items.iter().map(js_join_value).collect();
        assert_eq!(joined.join(" "), "ls 3  true n,e, [object Object]");
    }
}
