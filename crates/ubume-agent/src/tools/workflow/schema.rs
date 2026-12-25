//! Whether a schema a script asks a child to fill is one this runtime can check. Reference:
//! `dsh-tools` `json-schema.ts` `assertObjectJsonSchema`.

use ubume_json::{Object, Value};

/// The keywords that say something about a value, and those that only describe it.
const CONSTRAINTS: [&str; 8] = [
    "type",
    "oneOf",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
];
const ANNOTATIONS: [&str; 4] = ["description", "title", "default", "examples"];
const TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];
const SCALARS: [&str; 5] = ["string", "number", "integer", "boolean", "null"];

/// Why `schema` cannot be the shape of a child's result, as the script is told; None when it can.
pub fn refusal(schema: &Value) -> Option<String> {
    let mut found = Vec::new();
    check(schema, "schema", &mut found);
    if found.is_empty() && schema.get("type").and_then(Value::as_str) != Some("object") {
        found.push("schema.type must be \"object\" (structured output is object-rooted)".into());
    }
    (!found.is_empty()).then(|| format!("unsupported JSON schema: {}", found.join("; ")))
}

fn check(node: &Value, path: &str, found: &mut Vec<String>) {
    let Some(node) = node.as_object() else {
        found.push(format!("{path} must be a schema object"));
        return;
    };
    for key in node.keys() {
        let key = key.as_str();
        if !CONSTRAINTS.contains(&key) && !ANNOTATIONS.contains(&key) {
            found.push(format!(
                "{path}.{key} is not a supported keyword (subset: type/oneOf/properties/required/additionalProperties/items/enum/const + annotations)"
            ));
        }
    }
    for key in ["description", "title"] {
        if node.get(key).is_some_and(|value| !value.is_string()) {
            found.push(format!("{path}.{key} must be a string"));
        }
    }
    let (kind, branches) = (node.get("type"), node.get("oneOf"));
    if kind.is_some() && branches.is_some() {
        found.push(format!("{path} cannot declare both type and oneOf"));
        return;
    }
    let beside = |found: &mut Vec<String>, why: &str| {
        for key in &CONSTRAINTS[2..] {
            if node.contains_key(*key) {
                found.push(format!("{path}.{key} {why}"));
            }
        }
    };
    if let Some(branches) = branches {
        match branches.as_array().filter(|branches| branches.len() >= 2) {
            Some(branches) => {
                for (index, branch) in branches.iter().enumerate() {
                    check(branch, &format!("{path}.oneOf[{index}]"), found);
                }
            }
            None => found.push(format!(
                "{path}.oneOf must be an array of at least two schemas"
            )),
        }
        beside(found, "is not supported beside oneOf");
        return;
    }
    let Some(kind) = kind else {
        beside(found, "requires type or oneOf");
        return;
    };
    let Some(kind) = kind.as_str().filter(|kind| TYPES.contains(kind)) else {
        found.push(if kind.is_array() {
            format!("{path}.type must be a single type string (type arrays are not supported)")
        } else {
            format!("{path}.type must be one of {}", TYPES.join("/"))
        });
        return;
    };
    let owners: [(&str, &[&str]); 6] = [
        ("properties", &["object"]),
        ("required", &["object"]),
        ("additionalProperties", &["object"]),
        ("items", &["array"]),
        ("enum", &SCALARS),
        ("const", &SCALARS),
    ];
    for (key, types) in owners {
        if node.contains_key(key) && !types.contains(&kind) {
            found.push(format!("{path}.{key} is not supported on type \"{kind}\""));
        }
    }
    match kind {
        "object" => check_object(node, path, found),
        "array" => {
            if let Some(items) = node.get("items") {
                check(items, &format!("{path}.items"), found);
            }
        }
        _ => check_scalar(node, kind, path, found),
    }
}

fn check_object(node: &Object, path: &str, found: &mut Vec<String>) {
    let properties = node.get("properties");
    match properties.map(Value::as_object) {
        Some(Some(properties)) => {
            for (key, property) in properties {
                check(property, &format!("{path}.properties.{key}"), found);
            }
        }
        Some(None) => found.push(format!("{path}.properties must be an object of schemas")),
        None => {}
    }
    if let Some(required) = node.get("required") {
        let names = required
            .as_array()
            .filter(|names| names.iter().all(Value::is_string));
        match names {
            Some(names) => {
                let declared = properties.and_then(Value::as_object);
                for name in names.iter().filter_map(Value::as_str) {
                    if !declared.is_some_and(|declared| declared.contains_key(name)) {
                        found.push(format!(
                            "{path}.required names \"{name}\" which is not in properties"
                        ));
                    }
                }
            }
            None => found.push(format!("{path}.required must be an array of strings")),
        }
    }
    if node
        .get("additionalProperties")
        .is_some_and(|value| !value.is_boolean())
    {
        found.push(format!("{path}.additionalProperties must be a boolean"));
    }
}

fn check_scalar(node: &Object, kind: &str, path: &str, found: &mut Vec<String>) {
    let matches = |value: &Value| match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "boolean" => value.is_boolean(),
        _ => value.is_null(),
    };
    let allowed = node.get("enum").map(|allowed| {
        allowed
            .as_array()
            .filter(|entries| !entries.is_empty() && entries.iter().all(matches))
    });
    if allowed == Some(None) {
        found.push(format!(
            "{path}.enum must be a non-empty array of {kind} values"
        ));
    }
    let Some(constant) = node.get("const") else {
        return;
    };
    // Numbers are compared as JavaScript compares them: 1 and 1.0 are the same.
    let same = |other: &Value| match (constant.as_f64(), other.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => constant == other,
    };
    if !matches(constant) {
        found.push(format!("{path}.const must be a {kind} value"));
    } else if allowed
        .flatten()
        .is_some_and(|entries| !entries.iter().any(same))
    {
        found.push(format!(
            "{path}.const must be one of {path}.enum when both are declared"
        ));
    }
}
