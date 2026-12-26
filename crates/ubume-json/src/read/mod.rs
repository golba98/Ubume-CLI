//! `JSON.parse`, including what happens to a value simply by passing through JavaScript.
//!
//! The reader accepts exactly the documents the reference runtime's `JSON.parse` accepts
//! (JavaScriptCore, as Bun runs it) and refuses the others with the same message, prefix
//! included, for example `JSON Parse error: Unexpected EOF`.
//!
//! The value it gives is the one JavaScript would hold:
//!
//! - Every number is a double, rounded to nearest. A double that is an integer no larger than
//!   2^53 is stored as an integer, so `1.0` and `-0` read as `1` and `0` (JavaScript writes them
//!   so); any other is stored as a float.
//! - Keys are in JavaScript's order: array-index keys ascending, then the rest as written. A
//!   repeated key keeps its first place and its last value. `__proto__` is an ordinary key.
//! - A `\uXXXX` escape for a surrogate without its partner is dropped: a Rust string cannot hold
//!   one (DIVERGENCES.md, entry 4). Where a message quotes half of a character, the half is
//!   U+FFFD.
//!
//! Two kinds of document JavaScript reads are refused, because a [`Value`] cannot hold them
//! safely: one with a number too large for a double (JavaScript reads `1e999` as `Infinity`;
//! DIVERGENCES.md, entry 5), refused with [`TOO_LARGE_NUMBER`], and one nested deeper than
//! [`MAX_DEPTH`], refused with [`too_deep_message`]. A document with a syntax fault as well
//! gets the engine's message for the fault. [`validate`] has neither limit.

mod lexer;
mod machine;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use machine::{Build, Check, Stop};

/// How deeply [`parse`] nests arrays and objects. A value this deep can still be cloned,
/// normalized, written, converted and dropped by the recursive code that handles values, in a
/// debug build, on a thread with half of the smallest main-thread stack the port runs on
/// (1 MiB, on Windows). Measured on that 512 KiB stack in a debug build (the ignored test
/// `measure_a_depth_on_a_small_stack`), `serde_json::from_value` of nested objects fails first,
/// between 170 and 174 levels, and of nested arrays between 200 and 256; 128 is the largest
/// power of two below both.
pub const MAX_DEPTH: usize = 128;

/// The message for a document holding a number too large for a double.
pub const TOO_LARGE_NUMBER: &str =
    "JSON Parse error: A number is too large to hold (JavaScript would read it as Infinity)";

/// The message for a document nested deeper than [`MAX_DEPTH`].
pub fn too_deep_message() -> String {
    format!("JSON Parse error: Arrays and objects nest more than {MAX_DEPTH} levels deep")
}

/// Whether `key` is an array index: a canonical integer below 2^32 - 1. JavaScript lists such
/// keys first, in numeric order, ahead of all other keys.
pub fn is_array_index_key(key: &str) -> bool {
    array_index(key).is_some()
}

fn array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes[0] == b'0' && bytes.len() > 1 {
        return None;
    }
    key.parse::<u32>().ok().filter(|index| *index != u32::MAX)
}

/// Reorders a map's keys as a JavaScript object would hold them: array-index keys ascending,
/// then every other key in insertion order.
pub fn js_key_order(map: &mut Map<String, Value>) {
    if !map.keys().any(|key| is_array_index_key(key)) {
        return;
    }
    let entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
    let (mut indexed, named): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(key, _)| is_array_index_key(key));
    indexed.sort_by_key(|(key, _)| array_index(key));
    map.extend(indexed);
    map.extend(named);
}

/// Puts a value built in Rust into the form [`parse`] gives: numbers as JavaScript holds them
/// and keys in JavaScript's order.
pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if let Some(js) = number.as_f64().and_then(machine::js_number) {
                *value = js;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(map) => {
            map.values_mut().for_each(normalize);
            js_key_order(map);
        }
        Value::Null | Value::Bool(_) | Value::String(_) => {}
    }
}

/// `JSON.parse(text)`. The error is the `SyntaxError` message JavaScript gives, or one of the
/// two limits described in the module documentation.
pub fn parse(text: &str) -> Result<Value, String> {
    match machine::run(text, Build::new()) {
        Ok(value) => Ok(value),
        Err(Stop::Syntax(message)) => Err(message),
        Err(Stop::Limit) => {
            // Past a limit the value is no longer built, but a fault further on still gets the
            // engine's message.
            validate(text)?;
            let too_deep = machine::run(text, Check::new(MAX_DEPTH)).is_err();
            Err(if too_deep {
                too_deep_message()
            } else {
                TOO_LARGE_NUMBER.to_owned()
            })
        }
    }
}

/// Whether `JSON.parse(text)` succeeds, with its message when it does not. No value is built,
/// and neither of [`parse`]'s limits applies.
pub fn validate(text: &str) -> Result<(), String> {
    match machine::run(text, Check::new(usize::MAX)) {
        Ok(()) | Err(Stop::Limit) => Ok(()),
        Err(Stop::Syntax(message)) => Err(message),
    }
}

/// `JSON.parse` of a file's bytes, decoded as the reference's `readFileSync(path, "utf8")`
/// does: invalid sequences become U+FFFD instead of failing, and a leading byte order mark is
/// kept, so `JSON.parse` refuses it.
pub fn parse_slice(bytes: &[u8]) -> Result<Value, String> {
    parse(&String::from_utf8_lossy(bytes))
}

/// Parses into a typed value by way of [`parse`], so `1.0` is accepted where an integer is
/// expected, as it is in JavaScript.
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_value(parse(text)?).map_err(|error| error.to_string())
}

/// [`from_str`] for a file's bytes.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    from_str(&String::from_utf8_lossy(bytes))
}
