//! Replays what the reference runtime's `JSON.parse` returned or threw for every document of
//! the corpus recorded by `parity/json/json_exact_corpus.ts`: random valid documents, hostile
//! forms, every prefix and single-character edit of valid documents, and files as
//! `readFileSync(path, "utf8")` delivers them.

use serde::Deserialize;
use ubume_json::{
    MAX_DEPTH, TOO_LARGE_NUMBER, Value, parse, parse_slice, stringify, too_deep_message, validate,
};
use ubume_testkit::{Report, golden_dir, load_golden};

/// What `JSON.parse` gave: the value's text and the keys of each object in pre-order, or the
/// message it threw.
#[derive(Deserialize)]
struct Recorded {
    v: Option<String>,
    #[serde(default)]
    k: Vec<Vec<String>>,
    #[serde(default)]
    inf: bool,
    depth: Option<usize>,
    e: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Value {
        text: String,
        keys: Vec<Vec<String>>,
    },
    Error(String),
}

/// The keys of every object in `value`, in document pre-order.
fn key_orders(value: &Value) -> Vec<Vec<String>> {
    let mut orders = Vec::new();
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(map) => {
                orders.push(map.keys().cloned().collect());
                pending.extend(map.values().rev());
            }
            Value::Array(items) => pending.extend(items.iter().rev()),
            _ => {}
        }
    }
    orders
}

fn outcome(parsed: Result<Value, String>) -> Outcome {
    match parsed {
        Ok(value) => Outcome::Value {
            text: stringify(&value),
            keys: key_orders(&value),
        },
        Err(message) => Outcome::Error(message),
    }
}

// The corpus records the depth of every value deeper than 100 levels.
const _: () = assert!(MAX_DEPTH >= 100);

/// What `parse` and `validate` must give for a recorded result.
fn expected(recorded: &Recorded) -> (Outcome, Result<(), String>) {
    if let Some(message) = &recorded.e {
        return (Outcome::Error(message.clone()), Err(message.clone()));
    }
    if recorded.depth.is_some_and(|depth| depth > MAX_DEPTH) {
        return (Outcome::Error(too_deep_message()), Ok(()));
    }
    if recorded.inf {
        return (Outcome::Error(TOO_LARGE_NUMBER.to_owned()), Ok(()));
    }
    let value = Outcome::Value {
        text: recorded.v.clone().unwrap_or_default(),
        keys: recorded.k.clone(),
    };
    (value, Ok(()))
}

fn short(source: &str) -> String {
    let mut shown: String = source.chars().take(160).collect();
    if shown.len() < source.len() {
        shown.push_str("...");
    }
    format!("{shown:?}")
}

fn check_text(report: &mut Report, what: &str, source: &str, recorded: &Recorded) {
    let (want, want_valid) = expected(recorded);
    report.check(
        || format!("parse {what} {}", short(source)),
        outcome(parse(source)),
        want,
    );
    report.check(
        || format!("validate {what} {}", short(source)),
        validate(source),
        want_valid,
    );
}

/// The golden files `golden/json/json_exact_<kind>_<n>.json`, in order.
fn chunks(kind: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(golden_dir("json"))
        .expect("the golden folder is readable")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(&format!("json_exact_{kind}_")) && name.ends_with(".json"))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no golden files for {kind}");
    names
}

#[derive(Deserialize)]
struct Golden<T> {
    cases: Vec<T>,
}

#[derive(Deserialize)]
struct SourceCase {
    s: String,
    r: Recorded,
}

fn replay_sources(kind: &str) {
    let mut report = Report::default();
    for name in chunks(kind) {
        let golden: Golden<SourceCase> = load_golden("json", &name);
        for case in &golden.cases {
            check_text(&mut report, kind, &case.s, &case.r);
        }
    }
    report.finish(&format!("JSON.parse, {kind} documents"));
}

#[test]
fn valid_documents_read_as_json_parse_reads_them() {
    replay_sources("valid");
}

#[test]
fn hostile_documents_are_refused_with_json_parse_messages() {
    replay_sources("hostile");
}

#[derive(Deserialize)]
struct Mutation(String, usize, String, Recorded);

#[derive(Deserialize)]
struct MutationGroup {
    base: String,
    ops: Vec<Mutation>,
}

#[test]
fn every_prefix_and_single_edit_of_valid_documents_matches() {
    let mut report = Report::default();
    for name in chunks("mutations") {
        let golden: Golden<MutationGroup> = load_golden("json", &name);
        for group in &golden.cases {
            let points: Vec<char> = group.base.chars().collect();
            for Mutation(kind, index, edit, recorded) in &group.ops {
                let index = *index;
                let mut edited: Vec<char> = points.clone();
                match kind.as_str() {
                    "prefix" => edited.truncate(index),
                    "delete" => {
                        edited.remove(index);
                    }
                    "insert" => edited.splice(index..index, edit.chars()).for_each(drop),
                    "replace" => edited.splice(index..=index, edit.chars()).for_each(drop),
                    other => panic!("unknown edit {other}"),
                }
                let source: String = edited.into_iter().collect();
                check_text(&mut report, &format!("{kind} {index}"), &source, recorded);
            }
        }
    }
    report.finish("JSON.parse, edited documents");
}

#[derive(Deserialize)]
struct FileCase {
    hex: String,
    r: Recorded,
}

fn from_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn files_read_as_read_file_sync_delivers_them_to_json_parse() {
    let mut report = Report::default();
    for name in chunks("files") {
        let golden: Golden<FileCase> = load_golden("json", &name);
        for case in &golden.cases {
            let bytes = from_hex(&case.hex);
            let (want, want_valid) = expected(&case.r);
            report.check(
                || format!("parse_slice {}", case.hex),
                outcome(parse_slice(&bytes)),
                want,
            );
            report.check(
                || format!("validate {}", case.hex),
                validate(&String::from_utf8_lossy(&bytes)),
                want_valid,
            );
        }
    }
    report.finish("JSON.parse, file bytes");
}
