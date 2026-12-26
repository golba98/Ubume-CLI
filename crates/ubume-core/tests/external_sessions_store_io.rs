//! Replays the store readers' helpers against the reference
//! (`parity/core/external_sessions_store_io.ts`): protobuf text extraction, JSON lines,
//! bounded head and tail reads, streamed reads, string fields, home and environment lookups,
//! `file:` URLs, `Number(text)` and `encodeURI`.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use std::path::Path;

use base64::Engine;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};
use support::{Entry, Fixture, context, part_bytes};
use ubume_core::env::Platform;
use ubume_core::external_sessions::store_io::{
    DEFAULT_PROTOBUF_DEPTH, JsonRecord, encode_uri, env_value, extract_protobuf_strings,
    file_url_to_path, for_each_json_line, js_string_to_number, open_readonly_database,
    parse_json_lines, query_rows, read_head_json_lines, read_tail_json_lines, resolve_home,
    string_field,
};
use ubume_core::external_sessions::types::ExternalSessionOptions;
use ubume_testkit::{Report, load_golden};
use ubume_text::js;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    protobuf: Vec<Protobuf>,
    json_lines: Vec<JsonLines>,
    string_fields: Vec<StringField>,
    homes: Vec<Home>,
    env_values: Vec<EnvValue>,
    reads: Vec<ReadCase>,
    stream_errors: Vec<StreamError>,
    file_urls: Vec<FileUrl>,
    numbers: Vec<NumberCase>,
    encode_uris: Vec<EncodeUri>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Protobuf {
    bytes: String,
    max_depth: Option<i64>,
    strings: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonLines {
    text: String,
    #[serde(default)]
    drop_first: bool,
    #[serde(default)]
    drop_last: bool,
    records: Value,
}

#[derive(Deserialize)]
struct StringField {
    value: Value,
    field: Option<String>,
}

#[derive(Deserialize)]
struct Home {
    options: ExternalSessionOptions,
    home: String,
}

#[derive(Deserialize)]
struct EnvValue {
    value: Option<String>,
    result: Option<String>,
}

#[derive(Deserialize)]
struct ReadCase {
    tree: Value,
    calls: Vec<ReadCall>,
}

#[derive(Deserialize)]
struct ReadCall {
    kind: String,
    bytes: Option<u64>,
    result: Value,
}

#[derive(Deserialize)]
struct StreamError {
    path: String,
    error: String,
}

#[derive(Deserialize)]
struct FileUrl {
    url: String,
    posix: Value,
    win32: Value,
}

#[derive(Deserialize)]
struct NumberCase {
    text: String,
    value: String,
}

#[derive(Deserialize)]
struct EncodeUri {
    text: String,
    encoded: String,
}

/// JSON text with the reference's number formatting and key order, for comparing records.
fn js_json(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap();
    ubume_json::stringify(&ubume_json::parse(&text).unwrap())
}

fn records_json(records: Vec<JsonRecord>) -> String {
    js_json(&Value::Array(
        records.into_iter().map(Value::Object).collect(),
    ))
}

/// Records as the parity script's `scrub` copies them: assigning a `__proto__` key sets the
/// copy's prototype, so that key is missing from the recorded result.
fn scrubbed_records_json(records: Vec<JsonRecord>) -> String {
    fn scrub(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter(|(key, _)| key != "__proto__")
                    .map(|(key, item)| (key, scrub(item)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(scrub).collect()),
            other => other,
        }
    }
    js_json(&scrub(Value::Array(
        records.into_iter().map(Value::Object).collect(),
    )))
}

#[test]
fn protobuf_text_matches_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_store_io.json");
    let mut report = Report::default();
    for case in &golden.protobuf {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&case.bytes)
            .unwrap();
        report.check(
            || format!("{} at depth {:?}", case.bytes, case.max_depth),
            extract_protobuf_strings(&bytes, case.max_depth.unwrap_or(DEFAULT_PROTOBUF_DEPTH)),
            case.strings.clone(),
        );
    }
    report.finish("protobuf text");
}

#[test]
fn json_lines_and_fields_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_store_io.json");
    let mut report = Report::default();
    for case in &golden.json_lines {
        report.check(
            || {
                format!(
                    "{:?} first {} last {}",
                    case.text, case.drop_first, case.drop_last
                )
            },
            records_json(parse_json_lines(
                &case.text,
                case.drop_first,
                case.drop_last,
            )),
            js_json(&case.records),
        );
    }
    let last = golden.string_fields.len() - 1;
    for (index, case) in golden.string_fields.iter().enumerate() {
        // The last case reads a record without the field.
        let record = if index == last {
            JsonRecord::new()
        } else {
            JsonRecord::from_iter([("key".to_string(), case.value.clone())])
        };
        report.check(
            || format!("string field {}", case.value),
            string_field(&record, "key").map(str::to_string),
            case.field.clone(),
        );
    }
    let fixture = Fixture::temporary();
    let host = fixture.host();
    for case in &golden.homes {
        let options = ExternalSessionOptions {
            home: case.options.home.clone(),
            env: Some(case.options.env.clone().unwrap_or_else(|| {
                IndexMap::from_iter([("HOME".to_string(), "<default>".to_string())])
            })),
        };
        report.check(
            || format!("home of {:?}", case.options),
            resolve_home(&context(&host, &options)),
            case.home.clone(),
        );
    }
    for case in &golden.env_values {
        let options = ExternalSessionOptions {
            home: None,
            env: Some(
                case.value
                    .iter()
                    .map(|value| ("KEY".to_string(), value.clone()))
                    .collect(),
            ),
        };
        report.check(
            || format!("environment value {:?}", case.value),
            env_value(&context(&host, &options), "KEY"),
            case.result.clone(),
        );
    }
    report.finish("json lines, fields, homes and environment values");
}

#[test]
fn bounded_and_streamed_reads_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_store_io.json");
    let fixture = Fixture::temporary();
    let host = fixture.host();
    let mut report = Report::default();
    for (index, case) in golden.reads.iter().enumerate() {
        fixture.build(&case.tree);
        let entries: Vec<Entry> = fixture.materialize(&case.tree);
        let Entry::File { path, parts, .. } = &entries[0] else {
            panic!("read case {index} is not a file");
        };
        let size = part_bytes(parts).len() as u64;
        let path = format!("{}/store/{path}", fixture.base);
        for call in &case.calls {
            let got = match call.kind.as_str() {
                "head" => scrubbed_records_json(
                    read_head_json_lines(&host, &path, size, call.bytes.unwrap()).unwrap(),
                ),
                "tail" => scrubbed_records_json(
                    read_tail_json_lines(&host, &path, size, call.bytes.unwrap()).unwrap(),
                ),
                _ => {
                    let mut records = Vec::new();
                    for_each_json_line(&host, &path, &mut |record| records.push(record)).unwrap();
                    if call.result.is_number() {
                        records.len().to_string()
                    } else {
                        scrubbed_records_json(records)
                    }
                }
            };
            report.check(
                || format!("read case {index}: {} {:?}", call.kind, call.bytes),
                got,
                js_json(&call.result),
            );
        }
    }
    fixture.build(&json!([{ "path": "folder", "kind": "dir" }]));
    for case in &golden.stream_errors {
        let path: String = fixture.materialize(&Value::String(case.path.clone()));
        let got = for_each_json_line(&host, &path, &mut |_| {})
            .err()
            .unwrap_or_default();
        report.check(
            || format!("streaming {}", case.path),
            fixture.portable(&got),
            Value::String(case.error.clone()),
        );
    }
    report.finish("bounded and streamed reads");
}

#[test]
fn runtime_helpers_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_store_io.json");
    let mut report = Report::default();
    let outcome = |path: Option<String>| match path {
        Some(path) => json!({ "ok": path }),
        None => json!({ "error": "ERR_INVALID_FILE_URL_PATH" }),
    };
    // The reference names its refusals by code; a refusal of any kind is one here.
    let refusal = |want: &Value| {
        if want.get("error").is_some() {
            json!({ "error": "ERR_INVALID_FILE_URL_PATH" })
        } else {
            want.clone()
        }
    };
    for case in &golden.file_urls {
        report.check(
            || format!("POSIX path of {:?}", case.url),
            outcome(file_url_to_path(&case.url, Platform::Darwin)),
            refusal(&case.posix),
        );
        report.check(
            || format!("Windows path of {:?}", case.url),
            outcome(file_url_to_path(&case.url, Platform::Win32)),
            refusal(&case.win32),
        );
    }
    for case in &golden.numbers {
        report.check(
            || format!("Number({:?})", case.text),
            js::number_to_string(js_string_to_number(&case.text)),
            case.value.clone(),
        );
    }
    for case in &golden.encode_uris {
        report.check(
            || format!("encodeURI({:?})", case.text),
            encode_uri(&case.text),
            case.encoded.clone(),
        );
    }
    report.finish("file URLs, numbers and encodeURI");
}

/// A write-ahead-log database another tool has open is read through its log, as the reference
/// reads it, so rows the tool has not checkpointed yet are seen. Nothing is created beside it,
/// and the main file and the log keep their bytes.
#[test]
fn a_live_write_ahead_log_database_is_read_through_its_log() {
    let fixture = Fixture::temporary();
    fixture.build(&json!([{ "path": "live", "kind": "dir" }]));
    let path = format!("{}/store/live/state.sqlite", fixture.base);
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer
        .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
        .unwrap();
    writer
        .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);")
        .unwrap();
    writer
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    writer.execute("INSERT INTO t VALUES (2)", []).unwrap();
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(format!("{}/store/live", fixture.base))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        names(),
        ["state.sqlite", "state.sqlite-shm", "state.sqlite-wal"]
    );
    let main_before = std::fs::read(&path).unwrap();
    let log_before = std::fs::read(format!("{path}-wal")).unwrap();

    let host = fixture.host();
    let database = open_readonly_database(&host, &path).unwrap();
    let rows = query_rows(&database, "SELECT a FROM t ORDER BY a").unwrap();
    drop(database);
    assert_eq!(rows.len(), 2, "the row that is only in the log is seen");
    assert_eq!(
        names(),
        ["state.sqlite", "state.sqlite-shm", "state.sqlite-wal"]
    );
    assert_eq!(std::fs::read(&path).unwrap(), main_before);
    assert_eq!(std::fs::read(format!("{path}-wal")).unwrap(), log_before);

    // The tool can still write, and checkpoint, after the read.
    writer.execute("INSERT INTO t VALUES (3)", []).unwrap();
    writer
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop(writer);
}

/// A write-ahead-log database that was closed cleanly, in a folder named `name`.
fn closed_write_ahead_log_database(fixture: &Fixture, name: &str) -> String {
    fixture.build(&json!([{ "path": name, "kind": "dir" }]));
    let path = format!("{}/store/{name}/state.sqlite", fixture.base);
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer
        .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
        .unwrap();
    writer
        .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);")
        .unwrap();
    drop(writer);
    // A clean close removes both side files.
    assert!(!Path::new(&format!("{path}-wal")).exists());
    assert!(!Path::new(&format!("{path}-shm")).exists());
    path
}

/// With a log but no shared-memory file, the main file is read as a snapshot and nothing is
/// created beside it. The reference lets SQLite create the missing file: DIVERGENCES.md, 23.
#[test]
fn a_write_ahead_log_database_with_only_its_log_is_read_as_a_snapshot() {
    let fixture = Fixture::temporary();
    let path = closed_write_ahead_log_database(&fixture, "log-only");
    std::fs::write(format!("{path}-wal"), b"").unwrap();

    let before = fixture.snapshot();
    let database = open_readonly_database(&fixture.host(), &path).unwrap();
    let rows = query_rows(&database, "SELECT a FROM t").unwrap();
    drop(database);
    assert_eq!(rows.len(), 1);
    assert_eq!(fixture.snapshot(), before);
}

/// Without a log the reference's read fails, whether or not a shared-memory file is there.
#[test]
fn a_write_ahead_log_database_without_its_log_is_not_read() {
    let fixture = Fixture::temporary();
    let path = closed_write_ahead_log_database(&fixture, "no-log");
    let host = fixture.host();
    let before = fixture.snapshot();
    assert!(open_readonly_database(&host, &path).is_none());
    assert_eq!(fixture.snapshot(), before);

    std::fs::write(format!("{path}-shm"), b"").unwrap();
    let before = fixture.snapshot();
    assert!(open_readonly_database(&host, &path).is_none());
    assert_eq!(fixture.snapshot(), before);
}
