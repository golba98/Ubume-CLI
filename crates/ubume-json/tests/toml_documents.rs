//! Replays `parity/json/toml_documents.ts`: `Bun.TOML.parse` over valid and broken documents.

use serde::Deserialize;
use ubume_json::{Value, parse_toml, parse_toml_table};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Case {
    text: String,
    ok: bool,
    value: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn toml_documents_parse_as_in_bun() {
    let golden: Golden = load_golden("json", "toml_documents.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let got = parse_toml_table(&case.text);
        report.check(
            || format!("outcome of {:?}", case.text),
            got.is_ok(),
            case.ok,
        );
        match got {
            Ok(object) => report.check(
                || format!("value of {:?}", case.text),
                Some(ubume_json::stringify(&Value::Object(object))),
                case.value.clone(),
            ),
            Err(message) => report.check(
                || format!("error of {:?}", case.text),
                Some(message),
                case.error.clone(),
            ),
        }
    }
    report.finish("TOML documents");
}

#[test]
fn nesting_past_the_limit_fails_like_an_exhausted_stack() {
    let deep = format!("a = {}{}", "[".repeat(257), "]".repeat(257));
    assert_eq!(
        parse_toml(&deep),
        Err("Maximum call stack size exceeded.".to_string())
    );
}
