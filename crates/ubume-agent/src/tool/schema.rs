//! Checks a model's arguments against a tool's schema. Reference: `dsh-tools`
//! `json-schema.ts` `validateJsonSchemaValue`.

use ubume_json::{Object, Value, stringify};

/// Everything in `value` that does not fit `schema`, in the order the schema is walked. `path`
/// names the value in the messages; it is empty for a call's arguments.
pub fn violations(schema: &Object, value: &Value, path: &str) -> Vec<String> {
    let named = if path.is_empty() { "arguments" } else { path };
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let matched = branches
            .iter()
            .filter_map(Value::as_object)
            .filter(|branch| violations(branch, value, path).is_empty())
            .count();
        return if matched == 1 {
            Vec::new()
        } else {
            vec![format!(
                "\"{named}\" must match exactly one oneOf branch (matched {matched})"
            )]
        };
    }
    let wrong = |kind: &str| vec![format!("\"{named}\" must be {kind}")];
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => match value.as_object() {
            Some(record) => object_violations(schema, record, path),
            None => wrong("an object"),
        },
        Some("array") => {
            let Some(entries) = value.as_array() else {
                return wrong("an array");
            };
            let Some(items) = schema.get("items").and_then(Value::as_object) else {
                return Vec::new();
            };
            let numbered = entries.iter().enumerate();
            numbered
                .flat_map(|(index, entry)| violations(items, entry, &format!("{path}[{index}]")))
                .collect()
        }
        Some("string") if !value.is_string() => wrong("a string"),
        Some("number") if !value.is_number() => wrong("a number"),
        Some("integer")
            if !value
                .as_f64()
                .is_some_and(|number| number.is_finite() && number.fract() == 0.0) =>
        {
            wrong("an integer")
        }
        Some("boolean") if !value.is_boolean() => wrong("a boolean"),
        Some("null") if !value.is_null() => wrong("null"),
        Some(_) => scalar_violations(schema, value, named),
        None => Vec::new(),
    }
}

fn object_violations(schema: &Object, record: &Object, path: &str) -> Vec<String> {
    let nested = |key: &str| {
        if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        }
    };
    let empty = Object::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let required = schema.get("required").and_then(Value::as_array);
    let mut found: Vec<String> = required
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|key| !record.contains_key(*key))
        .map(|key| format!("missing required property \"{}\"", nested(key)))
        .collect();
    for (key, property) in properties {
        if let (Some(property), Some(value)) = (property.as_object(), record.get(key)) {
            found.extend(violations(property, value, &nested(key)));
        }
    }
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        found.extend(
            record
                .keys()
                .filter(|key| !properties.contains_key(*key))
                .map(|key| {
                    format!(
                        "\"{}\" is not a declared property (additionalProperties: false)",
                        nested(key)
                    )
                }),
        );
    }
    found
}

fn scalar_violations(schema: &Object, value: &Value, named: &str) -> Vec<String> {
    // Numbers are compared as JavaScript compares them: 1 and 1.0 are the same.
    let same = |other: &Value| match (value.as_f64(), other.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => value == other,
    };
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.iter().any(same)
    {
        let allowed = stringify(&Value::Array(allowed.clone()));
        return vec![format!("\"{named}\" must be one of {allowed}")];
    }
    if let Some(wanted) = schema.get("const")
        && !same(wanted)
    {
        return vec![format!("\"{named}\" must be {}", stringify(wanted))];
    }
    Vec::new()
}
