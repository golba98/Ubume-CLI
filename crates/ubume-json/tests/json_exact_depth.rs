//! The nesting limit: a document exactly [`MAX_DEPTH`] deep is read and survives everything
//! the port does with a value, on a small thread stack; one level more is refused.

use ubume_json::{MAX_DEPTH, Value, normalize, parse, stringify, too_deep_message, validate};

fn arrays(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

fn objects(depth: usize) -> String {
    format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth))
}

/// Half of the 1 MiB main-thread stack of Windows, the smallest the port runs on.
const SMALL_STACK: usize = 512 * 1024;

/// Reads `document` and puts its value through every recursive operation on values, on a
/// thread with [`SMALL_STACK`]. A stack overflow aborts the test process.
fn survives_on_a_small_stack(document: String) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let value = parse(&document).expect("within the limit");
            let mut copy = value.clone();
            normalize(&mut copy);
            let text = stringify(&copy);
            assert_eq!(text.len(), document.len());
            let converted: Value = serde_json::from_value(copy).expect("converts");
            let typed: Value = ubume_json::from_str(&text).expect("reads back");
            drop((value, converted, typed));
        })
        .expect("thread starts")
        .join()
        .expect("no panic");
}

#[test]
fn a_document_at_the_limit_survives_every_operation_on_a_small_stack() {
    survives_on_a_small_stack(arrays(MAX_DEPTH));
    survives_on_a_small_stack(objects(MAX_DEPTH));
}

/// A value nested `depth` levels deep, built without the reader (whose limit it measures).
fn nested(depth: usize, array: bool) -> Value {
    let mut value = Value::from(1);
    for _ in 0..depth {
        value = if array {
            Value::Array(vec![value])
        } else {
            let mut map = ubume_json::Map::new();
            map.insert("a".to_owned(), value);
            Value::Object(map)
        };
    }
    value
}

/// Puts a value `depth` levels deep through every recursive operation on values, on a thread
/// with [`SMALL_STACK`], one operation at a time, and prints each that finishes. A stack
/// overflow aborts the process, so the last line printed names the operation that failed.
fn measure(depth: usize, array: bool) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let shape = if array { "arrays" } else { "objects" };
            let step = |name: &str| println!("{depth} {shape}: {name} ok");
            let value = nested(depth, array);
            let copy = value.clone();
            step("clone");
            let mut normalized = copy.clone();
            normalize(&mut normalized);
            step("normalize");
            let text = stringify(&normalized);
            step("stringify");
            assert_eq!(validate(&text), Ok(()));
            let converted: Value = serde_json::from_value(normalized).expect("converts");
            step("serde_json::from_value");
            drop((value, copy, converted));
            step("drop");
        })
        .expect("thread starts")
        .join()
        .expect("no panic");
}

/// How [`MAX_DEPTH`] was chosen. Run in a debug build with
/// `MEASURE_DEPTH=<n> cargo test -p ubume-json --test json_exact_depth -- --ignored --nocapture`
/// to try another depth; a depth that fails aborts the process.
#[test]
#[ignore = "a measurement; a failure aborts the process"]
fn measure_a_depth_on_a_small_stack() {
    let depth = std::env::var("MEASURE_DEPTH")
        .ok()
        .and_then(|depth| depth.parse().ok())
        .unwrap_or(MAX_DEPTH);
    measure(depth, true);
    measure(depth, false);
    println!("{depth} levels survive on a {SMALL_STACK}-byte stack");
}

#[test]
fn one_level_past_the_limit_is_refused_and_still_valid() {
    for document in [arrays(MAX_DEPTH + 1), objects(MAX_DEPTH + 1)] {
        assert_eq!(parse(&document), Err(too_deep_message()));
        assert_eq!(validate(&document), Ok(()));
    }
    assert!(parse(&arrays(MAX_DEPTH)).is_ok());
    assert!(parse(&objects(MAX_DEPTH)).is_ok());
}

#[test]
fn a_fault_past_the_limit_gets_the_engine_message() {
    let deep_and_broken = format!("{}1,]", "[".repeat(MAX_DEPTH + 5));
    let message = "JSON Parse error: Unexpected comma at the end of array expression";
    assert_eq!(parse(&deep_and_broken), Err(message.to_owned()));
    assert_eq!(validate(&deep_and_broken), Err(message.to_owned()));
}

#[test]
fn validate_reads_any_depth_without_recursion() {
    let depth = 2_000_000;
    let deep = arrays(depth);
    assert_eq!(validate(&deep), Ok(()));
    assert_eq!(parse(&deep), Err(too_deep_message()));
    let unclosed = "[".repeat(depth);
    assert_eq!(
        validate(&unclosed),
        Err("JSON Parse error: Unexpected EOF".to_owned())
    );
    let objects_deep = format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth - 1));
    assert_eq!(
        validate(&objects_deep),
        Err("JSON Parse error: Expected '}'".to_owned())
    );
}
