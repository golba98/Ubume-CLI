//! Behavior the goldens cannot express: values JavaScript holds that Rust cannot, and the
//! typed helpers.

use serde::{Deserialize, Serialize};
use ubume_json::{
    Tri, Value, from_str, is_array_index_key, json, parse, stringify, to_string, to_string_pretty,
};

#[test]
fn lone_surrogate_escapes_are_dropped_and_pairs_kept() {
    // "aaa" + a high surrogate cut from an emoji + "...", as a 72-unit title cut produces.
    let value = parse(r#"{"title":"aaa\ud83d...","ok":"\ud83d\ude00","low":"x\ude00y","both":"\ud83d\ud83d\ude00"}"#)
        .expect("a document with lone surrogates still parses");
    assert_eq!(value["title"], "aaa...");
    assert_eq!(value["ok"], "😀");
    assert_eq!(value["low"], "xy");
    assert_eq!(value["both"], "😀");
}

#[test]
fn escaped_backslashes_are_not_mistaken_for_surrogate_escapes() {
    let value = parse(r#"{"path":"C:\\ud83d","quote":"\"\\ud83d\""}"#).expect("valid JSON");
    assert_eq!(value["path"], "C:\\ud83d");
    assert_eq!(value["quote"], "\"\\ud83d\"");
}

#[test]
fn array_index_keys_follow_the_javascript_definition() {
    for key in ["0", "1", "42", "4294967294"] {
        assert!(is_array_index_key(key), "{key} is an array index");
    }
    for key in [
        "",
        "01",
        "-1",
        "1.0",
        "1e3",
        "4294967295",
        "4294967296",
        " 1",
        "a",
    ] {
        assert!(!is_array_index_key(key), "{key:?} is not an array index");
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Record {
    id: String,
    count: u32,
    ratio: f64,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    note: Tri<String>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    parent: Tri<String>,
}

#[test]
fn tri_distinguishes_absent_from_null() {
    let record: Record =
        from_str(r#"{"id":"a","count":1.0,"ratio":2,"parent":null}"#).expect("parses");
    assert_eq!(record.note, Tri::Absent);
    assert_eq!(record.parent, Tri::Null);
    assert_eq!(record.count, 1, "1.0 is an integer in JavaScript");
    // Written back, the absent key stays absent, null stays null, and 2.0 is written as 2.
    assert_eq!(
        to_string(&record).expect("serializes"),
        r#"{"id":"a","count":1,"ratio":2,"parent":null}"#
    );

    let with_note = Record {
        note: Tri::Value("n".into()),
        parent: Tri::Absent,
        ..record
    };
    assert_eq!(
        to_string_pretty(&with_note).expect("serializes"),
        "{\n  \"id\": \"a\",\n  \"count\": 1,\n  \"ratio\": 2,\n  \"note\": \"n\"\n}"
    );
}

#[test]
fn numbers_are_written_as_javascript_writes_them() {
    let value: Value =
        json!({ "a": 1.0, "b": 1e21, "c": 0.1, "d": u64::MAX, "e": -0.0, "f": 1.5e-7 });
    assert_eq!(
        stringify(&value),
        r#"{"a":1,"b":1e+21,"c":0.1,"d":18446744073709552000,"e":0,"f":1.5e-7}"#
    );
}

#[test]
fn invalid_utf8_in_a_file_is_replaced_not_fatal() {
    let value = ubume_json::parse_slice(b"{\"name\":\"caf\xff\"}").expect("lossy decoding");
    assert_eq!(value["name"], "caf\u{FFFD}");
}

#[test]
fn numbers_beyond_a_double_are_rejected() {
    // Recorded in DIVERGENCES.md: JavaScript reads this as Infinity.
    assert!(parse("[1e999]").is_err());
    assert!(parse("[1e308]").is_ok());
}

#[test]
fn nesting_is_read_to_a_fixed_depth() {
    // JavaScript reads any depth. Here the limit is fixed, so that no value can exhaust the call
    // stack while it is cloned, walked, written or dropped. DIVERGENCES.md, entry 19.
    let arrays = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth: usize| format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    let limit = ubume_json::MAX_DEPTH;
    assert!(ubume_json::parse(&arrays(limit)).is_ok());
    assert!(ubume_json::parse(&objects(limit)).is_ok());
    for document in [arrays(limit + 1), objects(limit + 1), arrays(100_000)] {
        let error = ubume_json::parse(&document).expect_err("deeper than the limit");
        assert_eq!(error, ubume_json::too_deep_message());
        assert_eq!(
            ubume_json::validate(&document),
            Ok(()),
            "JSON.parse reads it"
        );
    }
}
