//! JSON and TOML with the reference's JavaScript semantics, so files written by either
//! implementation are byte-identical and each reads what the other wrote.
//!
//! - [`parse`] is `JSON.parse`: integer-like keys move to the front in numeric order, numbers
//!   are doubles, and lone surrogate escapes (which a Rust string cannot hold) are dropped.
//! - [`stringify`] and [`stringify_pretty`] are `JSON.stringify(value)` and
//!   `JSON.stringify(value, null, 2)`, with JavaScript number formatting.
//! - [`Tri`] distinguishes an absent field from an explicit `null`.
//! - [`parse_toml`] is `Bun.TOML.parse`.

mod read;
mod toml_parse;
mod tri;
mod write;

pub use read::{
    MAX_DEPTH, TOO_LARGE_NUMBER, from_slice, from_str, is_array_index_key, js_key_order, normalize,
    parse, parse_slice, too_deep_message, validate,
};
pub use serde_json::{Map, Number, Value, json};
pub use toml_parse::{parse_toml, parse_toml_table};
pub use tri::Tri;
pub use write::{stringify, stringify_pretty, to_string, to_string_pretty, to_value};

/// A JSON object with JavaScript's key order.
pub type Object = Map<String, Value>;
