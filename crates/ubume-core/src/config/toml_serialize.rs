//! Writes JSON values as a TOML document: scalars and inline arrays first, then each table
//! under its `[dotted.path]` header, then each array of tables as `[[dotted.path]]` entries.
//! Keys are bare when they can be and JSON-quoted otherwise, and so are strings.
//!
//! Keys are written in JavaScript's object order (array-index keys first, ascending), the
//! order the app's own objects hold them in.
//!
//! A table nested inside an entry of an array of tables is written under its full path
//! (`[parent.sub]`), so the document reads back as it was written. `null` has no TOML form:
//! a table entry or array item that is null is left out.

use ubume_json::{Object, Value};
use ubume_text::js;

/// The entries of `map` in the order JavaScript's `Object.entries` lists them.
fn js_entries(map: &Object) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u32, (&String, &Value))> = Vec::new();
    let mut named: Vec<(&String, &Value)> = Vec::new();
    for (key, value) in map {
        if ubume_json::is_array_index_key(key) {
            indexed.push((key.parse().unwrap_or(u32::MAX), (key, value)));
        } else {
            named.push((key, value));
        }
    }
    if indexed.is_empty() {
        return named;
    }
    indexed.sort_by_key(|(index, _)| *index);
    indexed
        .into_iter()
        .map(|(_, entry)| entry)
        .chain(named)
        .collect()
}

/// `JSON.stringify` of a string.
fn quote(text: &str) -> String {
    ubume_json::stringify(&Value::String(text.to_string()))
}

/// A key as TOML writes it: bare when it holds only ASCII letters, digits, `_` and `-`,
/// otherwise as a JSON-quoted string.
pub fn format_toml_key(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if bare { key.to_string() } else { quote(key) }
}

/// A table path as a header writes it: each segment formatted as a key, joined by dots.
/// `["projects", "C:/Workspace"]` gives `projects."C:/Workspace"`.
pub fn format_toml_path<S: AsRef<str>>(path: &[S]) -> String {
    path.iter()
        .map(|segment| format_toml_key(segment.as_ref()))
        .collect::<Vec<_>>()
        .join(".")
}

/// A number as TOML writes it: `nan`, `inf` and `-inf` by their TOML names, any other as
/// JavaScript prints it. (A JSON number is always finite; the names are for the reference's
/// sake, whose values can hold the others.)
fn format_toml_number(value: f64) -> String {
    if value.is_nan() {
        "nan".to_string()
    } else if value == f64::INFINITY {
        "inf".to_string()
    } else if value == f64::NEG_INFINITY {
        "-inf".to_string()
    } else {
        js::number_to_string(value)
    }
}

/// A value written inline: strings JSON-quoted, numbers as JavaScript prints them, arrays
/// as `[a, b]`, tables as `{ k = v, ... }`. TOML has no `null`: a null inside an array or
/// table is left out, and a bare one is written as `""`.
fn format_toml_value(value: &Value) -> String {
    match value {
        Value::String(text) => quote(text),
        Value::Bool(flag) => if *flag { "true" } else { "false" }.to_string(),
        Value::Number(number) => format_toml_number(number.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .filter(|item| !item.is_null())
                .map(format_toml_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{ {} }}",
            js_entries(map)
                .into_iter()
                .filter(|(_, item)| !item.is_null())
                .map(|(key, item)| format!(
                    "{} = {}",
                    format_toml_key(key),
                    format_toml_value(item)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Null => "\"\"".to_string(),
    }
}

/// A non-empty array whose every item is a table.
fn is_array_of_tables(value: &Value) -> bool {
    matches!(value, Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object))
}

/// Pushes a blank line unless the output is empty or already ends with one.
fn separate(lines: &mut Vec<String>) {
    if lines.last().is_some_and(|line| !line.is_empty()) {
        lines.push(String::new());
    }
}

/// Writes the table `value` at `path` into `lines`. The header is left out when
/// `emit_header` is false: an entry of an array of tables has its `[[path]]` line already,
/// and its own sub-tables are written under that path.
fn serialize_section(path: &[&str], value: &Object, lines: &mut Vec<String>, emit_header: bool) {
    let entries = js_entries(value);

    if emit_header && !path.is_empty() {
        lines.push(format!("[{}]", format_toml_path(path)));
    }

    let scalars = entries
        .iter()
        .filter(|(_, item)| !item.is_null() && !item.is_object() && !item.is_array());
    let arrays = entries
        .iter()
        .filter(|(_, item)| item.is_array() && !is_array_of_tables(item));
    for (key, item) in scalars.chain(arrays) {
        lines.push(format!(
            "{} = {}",
            format_toml_key(key),
            format_toml_value(item)
        ));
    }

    for (key, item) in &entries {
        if let Value::Object(table) = item {
            separate(lines);
            let mut nested: Vec<&str> = path.to_vec();
            nested.push(key);
            serialize_section(&nested, table, lines, true);
        }
    }

    for (key, item) in &entries {
        let Value::Array(tables) = item else {
            continue;
        };
        if !is_array_of_tables(item) {
            continue;
        }
        let mut entry_path: Vec<&str> = path.to_vec();
        entry_path.push(key);
        for table in tables {
            let Value::Object(table) = table else {
                continue;
            };
            separate(lines);
            lines.push(format!("[[{}]]", format_toml_path(&entry_path)));
            // The entry's own lines decide its blank lines, as if it began a document.
            let mut table_lines = Vec::new();
            serialize_section(&entry_path, table, &mut table_lines, false);
            lines.extend(table_lines);
        }
    }
}

/// `data` as a TOML document ending with a newline. An empty table gives `"\n"`.
pub fn serialize_toml_document(data: &Object) -> String {
    let mut lines = Vec::new();
    serialize_section(&[], data, &mut lines, true);
    format!("{}\n", js::trim(&lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_json::json;

    fn document(value: Value) -> String {
        match value {
            Value::Object(map) => serialize_toml_document(&map),
            _ => panic!("tests pass tables"),
        }
    }

    #[test]
    fn keys_are_bare_only_when_toml_allows() {
        assert_eq!(format_toml_key("model"), "model");
        assert_eq!(format_toml_key(""), "\"\"");
        assert_eq!(format_toml_key("é"), "\"é\"");
        assert_eq!(format_toml_key("a\"b"), "\"a\\\"b\"");
        assert_eq!(format_toml_path::<&str>(&[]), "");
    }

    #[test]
    fn non_finite_numbers_are_named_the_toml_way() {
        assert_eq!(format_toml_number(f64::NAN), "nan");
        assert_eq!(format_toml_number(f64::INFINITY), "inf");
        assert_eq!(format_toml_number(f64::NEG_INFINITY), "-inf");
        assert_eq!(format_toml_number(1.5), "1.5");
        assert_eq!(format_toml_value(&Value::Null), "\"\"");
    }

    #[test]
    fn array_index_keys_come_first_as_in_javascript() {
        assert_eq!(
            document(json!({"b": 1, "10": 2, "2": 3, "a": {"1": true, "x": false}})),
            "2 = 3\n10 = 2\nb = 1\n\n[a]\n1 = true\nx = false\n"
        );
    }

    #[test]
    fn values_without_a_toml_form_are_written_as_javascript_writes_them() {
        assert_eq!(
            document(json!({"n": null, "f": 1.5e300, "s": 1e21, "e": {}, "l": [{}, 1, null]})),
            "f = 1.5e+300\ns = 1e+21\nl = [{  }, 1]\n\n[e]\n"
        );
        assert_eq!(document(json!({})), "\n");
    }
}
