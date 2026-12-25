//! `JSON.stringify`. serde_json already escapes strings and lays out pretty output exactly
//! as JavaScript does; only numbers differ, so the formatter overrides those.

use std::io;

use serde::Serialize;
use serde_json::Value;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter, Serializer};

/// Wraps a serde_json formatter and writes every number the way `Number::toString` does.
struct Js<F>(F);

fn write_number<W: ?Sized + io::Write>(writer: &mut W, value: f64) -> io::Result<()> {
    if !value.is_finite() {
        return writer.write_all(b"null");
    }
    writer.write_all(ryu_js::Buffer::new().format_finite(value).as_bytes())
}

macro_rules! numbers {
    ($($method:ident: $type:ty),* $(,)?) => {$(
        // JavaScript has one number type; integers beyond 2^53 lose precision there too.
        fn $method<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: $type) -> io::Result<()> {
            write_number(writer, value as f64)
        }
    )*};
}

macro_rules! delegate {
    ($($method:ident($($arg:ident: $type:ty),*)),* $(,)?) => {$(
        fn $method<W: ?Sized + io::Write>(&mut self, writer: &mut W $(, $arg: $type)*) -> io::Result<()> {
            self.0.$method(writer $(, $arg)*)
        }
    )*};
}

impl<F: Formatter> Formatter for Js<F> {
    numbers! {
        write_i8: i8, write_i16: i16, write_i32: i32, write_i64: i64, write_i128: i128,
        write_u8: u8, write_u16: u16, write_u32: u32, write_u64: u64, write_u128: u128,
        write_f32: f32, write_f64: f64,
    }

    delegate! {
        begin_array(), end_array(), begin_array_value(first: bool), end_array_value(),
        begin_object(), end_object(), begin_object_key(first: bool), end_object_key(),
        begin_object_value(), end_object_value(),
    }
}

fn serialize<T: Serialize + ?Sized, F: Formatter>(
    value: &T,
    formatter: F,
) -> Result<String, String> {
    let mut out = Vec::with_capacity(128);
    let mut serializer = Serializer::with_formatter(&mut out, Js(formatter));
    value
        .serialize(&mut serializer)
        .map_err(|error| error.to_string())?;
    String::from_utf8(out).map_err(|error| error.to_string())
}

/// `JSON.stringify(value)` for any serializable value.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> Result<String, String> {
    serialize(value, CompactFormatter)
}

/// `JSON.stringify(value, null, 2)` for any serializable value.
pub fn to_string_pretty<T: Serialize + ?Sized>(value: &T) -> Result<String, String> {
    serialize(value, PrettyFormatter::with_indent(b"  "))
}

/// `JSON.stringify(value)`.
pub fn stringify(value: &Value) -> String {
    to_string(value).expect("a JSON value always serializes")
}

/// `JSON.stringify(value, null, 2)`.
pub fn stringify_pretty(value: &Value) -> String {
    to_string_pretty(value).expect("a JSON value always serializes")
}

/// Converts a serializable value into a [`Value`], keeping field order.
pub fn to_value<T: Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}
