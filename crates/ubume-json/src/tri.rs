//! A field that may be absent, explicitly `null`, or hold a value.
//!
//! JavaScript code distinguishes `{}` from `{"x": null}`, and so do the files it writes. Use
//! with `#[serde(default, skip_serializing_if = "Tri::is_absent")]`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Tri<T> {
    /// The key is not present (`undefined`).
    #[default]
    Absent,
    /// The key is present with `null`.
    Null,
    /// The key is present with a value.
    Value(T),
}

impl<T> Tri<T> {
    pub fn is_absent(&self) -> bool {
        matches!(self, Tri::Absent)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Tri::Null)
    }

    /// The value, treating absent and `null` alike (`value ?? fallback` in the reference).
    pub fn value(&self) -> Option<&T> {
        match self {
            Tri::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn into_value(self) -> Option<T> {
        match self {
            Tri::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> Tri<U> {
        match self {
            Tri::Absent => Tri::Absent,
            Tri::Null => Tri::Null,
            Tri::Value(value) => Tri::Value(map(value)),
        }
    }
}

impl<T> From<Option<T>> for Tri<T> {
    /// `None` is absent, matching how the reference leaves `undefined` fields out.
    fn from(value: Option<T>) -> Self {
        value.map_or(Tri::Absent, Tri::Value)
    }
}

impl<T: Serialize> Serialize for Tri<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // Reached only when a field forgot `skip_serializing_if`, or inside an array,
            // where JavaScript also writes `null` for `undefined`.
            Tri::Absent | Tri::Null => serializer.serialize_none(),
            Tri::Value(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Tri<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<T>::deserialize(deserializer)?.map_or(Tri::Null, Tri::Value))
    }
}
