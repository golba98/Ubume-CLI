//! Replays `parity/core/config_files_toml.ts` and ports the cases of
//! `src/config/tomlSerialize.test.ts`.
//!
//! Every case must be byte-identical to the reference's output. The one exception is a
//! document holding `inf` or `nan`, which the port's reader cannot carry (DIVERGENCES.md,
//! entry 22): such cases are checked against what the port writes instead.

use serde::Deserialize;
use ubume_core::config::layered_config::parse_toml_document;
use ubume_core::config::toml_serialize::{
    format_toml_key, format_toml_path, serialize_toml_document,
};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct KeyCase {
    key: String,
    output: String,
}

#[derive(Deserialize)]
struct PathCase {
    path: Vec<String>,
    output: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentCase {
    data: Object,
    output: String,
    reads_back: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextCase {
    text: String,
    output: String,
    js_only: bool,
}

#[derive(Deserialize)]
struct Golden {
    keys: Vec<KeyCase>,
    paths: Vec<PathCase>,
    cases: Vec<DocumentCase>,
    friendly: Vec<DocumentCase>,
    texts: Vec<TextCase>,
}

#[test]
fn documents_are_written_as_the_reference_writes_them() {
    let golden: Golden = load_golden("core", "config_files_toml.json");
    let mut report = Report::default();
    for case in &golden.keys {
        report.check(
            || format!("key {:?}", case.key),
            format_toml_key(&case.key),
            case.output.clone(),
        );
    }
    for case in &golden.paths {
        report.check(
            || format!("path {:?}", case.path),
            format_toml_path(&case.path),
            case.output.clone(),
        );
    }
    for (index, case) in golden.cases.iter().enumerate() {
        report.check(
            || format!("case {index}: document"),
            serialize_toml_document(&case.data),
            case.output.clone(),
        );
    }
    for (index, case) in golden.friendly.iter().enumerate() {
        let what = format!("friendly case {index}");
        report.check(
            || format!("{what}: document"),
            serialize_toml_document(&case.data),
            case.output.clone(),
        );
        let ours = parse_toml_document(&serialize_toml_document(&case.data));
        report.check(
            || format!("{what}: reads back"),
            ours.as_ref(),
            Ok(&case.data),
        );
        report.check(
            || format!("{what}: the reference reads back"),
            case.reads_back,
            Some(true),
        );
    }
    for (index, case) in golden.texts.iter().enumerate() {
        let parsed = parse_toml_document(&case.text).expect("the corpus parses");
        if case.js_only {
            continue;
        }
        report.check(
            || format!("text {index} {:?}", case.text),
            serialize_toml_document(&parsed),
            case.output.clone(),
        );
    }
    report.finish("config_files_toml");
}

#[test]
fn serialize_toml_document_nests_subtables_inside_array_of_tables_and_leaves_out_nulls() {
    // `serializeTomlDocument nests subtables inside array-of-tables and handles Date/NaN/null`.
    // The port has no Date value; a null is written nowhere.
    let data = object(json!({
        "ignored_null": null,
        "items": [{"name": "first", "nested": {"key": "value"}}],
    }));
    let serialized = serialize_toml_document(&data);
    assert!(!serialized.lines().any(|line| line == "[nested]"));
    assert!(serialized.contains("[items.nested]"));
    let parsed = parse_toml_document(&serialized).unwrap();
    assert_eq!(
        parsed["items"],
        json!([{"name": "first", "nested": {"key": "value"}}])
    );
    assert!(!parsed.contains_key("ignored_null"));
}

#[test]
fn sub_tables_inside_arrays_of_tables_keep_their_full_path() {
    let data = object(json!({
        "servers": [
            {"name": "one", "env": {"TOKEN": "x"}, "tools": [{"id": 1}]},
            {"name": "two", "env": {"deep": {"a": true}}},
        ],
    }));
    let written = serialize_toml_document(&data);
    assert_eq!(
        written,
        "[[servers]]\nname = \"one\"\n\n[servers.env]\nTOKEN = \"x\"\n\n[[servers.tools]]\nid = 1\n\n\
         [[servers]]\nname = \"two\"\n\n[servers.env]\n\n[servers.env.deep]\na = true\n"
    );
    assert_eq!(parse_toml_document(&written), Ok(data));
}

#[test]
fn null_array_items_and_inline_table_values_are_left_out() {
    let data = object(json!({
        "a": [null, 1, null],
        "b": [null],
        "c": {"x": null, "y": [null, {"z": null}]},
    }));
    assert_eq!(
        serialize_toml_document(&data),
        "a = [1]\nb = []\n\n[c]\ny = [{  }]\n"
    );
}

#[test]
fn infinite_and_not_a_number_values_the_reader_cannot_carry_are_left_out() {
    // DIVERGENCES.md, entry 22: the reference keeps them and writes `inf`, `-inf` and `nan`;
    // the port's reader returns null for them, and a null is not written.
    let data = parse_toml_document("a = inf\nb = -inf\nc = nan\nd = 1.5\n").unwrap();
    assert_eq!(serialize_toml_document(&data), "d = 1.5\n");
    let data = parse_toml_document("list = [inf, 1, nan]\nt = { a = inf, b = 2 }\n").unwrap();
    assert_eq!(serialize_toml_document(&data), "list = [1]\n\n[t]\nb = 2\n");
}

#[test]
fn format_toml_key_quotes_keys_only_when_necessary() {
    assert_eq!(format_toml_key("model"), "model");
    assert_eq!(format_toml_key("plan_mode"), "plan_mode");
    assert_eq!(format_toml_key("danger-full-access"), "danger-full-access");
    assert_eq!(format_toml_key("/home/user/path"), "\"/home/user/path\"");
    assert_eq!(
        format_toml_key("/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI"),
        "\"/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI\""
    );
    assert_eq!(format_toml_key("key with space"), "\"key with space\"");
    assert_eq!(format_toml_key("key.with.dots"), "\"key.with.dots\"");
}

#[test]
fn format_toml_path_formats_dotted_section_paths_with_quotes_where_needed() {
    assert_eq!(format_toml_path(&["projects"]), "projects");
    assert_eq!(
        format_toml_path(&[
            "projects",
            "/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI"
        ]),
        "projects.\"/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI\""
    );
    assert_eq!(
        format_toml_path(&["apps", "github", "tools.create_pull_request"]),
        "apps.github.\"tools.create_pull_request\""
    );
}

fn object(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => panic!("expected a table"),
    }
}

#[test]
fn serialize_toml_document_produces_valid_parseable_toml_for_paths_with_spaces_and_special_chars() {
    let input = object(json!({
        "sandbox_mode": "danger-full-access",
        "approval_policy": "never",
        "projects": {
            "/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI": {"trust_level": "trusted"},
            "/simple/path": {"trust_level": "trusted"},
        },
        "ubume": {"mode": "full-auto", "plan_mode": false},
    }));
    let serialized = serialize_toml_document(&input);
    assert!(
        serialized
            .contains("[projects.\"/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI\"]"),
        "Expected quoted table header in:\n{serialized}"
    );
    let parsed = parse_toml_document(&serialized).unwrap();
    assert_eq!(parsed["sandbox_mode"], "danger-full-access");
    assert_eq!(parsed["approval_policy"], "never");
    assert_eq!(
        parsed["projects"]["/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI"],
        json!({"trust_level": "trusted"})
    );
    assert_eq!(
        parsed["ubume"],
        json!({"mode": "full-auto", "plan_mode": false})
    );
}

#[test]
fn serialize_toml_document_handles_arrays_of_primitives_empty_arrays_and_inline_tables() {
    let input = object(json!({
        "empty_list": [],
        "tags": ["typescript", "cli", "ai"],
        "numbers": [1, 2, 42],
        "booleans": [true, false],
        "inline_map": {"a": "alpha", "b": 123},
        "array_of_tables": [
            {"name": "item1", "score": 10},
            {"name": "item2", "score": 20},
        ],
    }));
    let parsed = parse_toml_document(&serialize_toml_document(&input)).unwrap();
    assert_eq!(parsed["empty_list"], json!([]));
    assert_eq!(parsed["tags"], json!(["typescript", "cli", "ai"]));
    assert_eq!(parsed["numbers"], json!([1, 2, 42]));
    assert_eq!(parsed["booleans"], json!([true, false]));
    assert_eq!(parsed["inline_map"], json!({"a": "alpha", "b": 123}));
    assert_eq!(
        parsed["array_of_tables"],
        json!([
            {"name": "item1", "score": 10},
            {"name": "item2", "score": 20},
        ])
    );
}
