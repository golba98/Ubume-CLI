//! Replays the Local backend helpers against the reference (`parity/core/local_backends.ts`):
//! the LM Studio management API root, both LM Studio model-list shapes, model-info and
//! model-list requests, and Unsloth Studio connections with their key checks, live status,
//! loopback identity proof, credential cache and secret database. Every request goes to the
//! scripted server and is compared with the one the reference sent.

#[path = "local_support.rs"]
mod support;

use std::fs;
use std::path::Path;

use support::{ScriptedServer, js_json, report, report_text, unreport, unreport_text};
use ubume_core::cancel::CancelToken;
use ubume_core::env::{Env, Platform};
use ubume_core::provider_runtime::local_backends::{
    LmStudioModelList, RequestLimits, UnslothConnectionOptions, derive_lm_studio_api_root,
    fetch_lm_studio_model_info, fetch_lm_studio_models, parse_lm_studio_models_response,
    resolve_unsloth_connection,
};
use ubume_json::{Object, Tri, Value};
use ubume_testkit::{Report, load_golden};

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// A model list in the golden's form: `{object, data}` with a missing object as `null`.
fn list_value(list: Option<LmStudioModelList>) -> Value {
    match list {
        None => Value::Null,
        Some(list) => {
            let mut value = Object::new();
            value.insert(
                "object".into(),
                list.object.map_or(Value::Null, Value::String),
            );
            value.insert(
                "data".into(),
                Value::Array(
                    list.data
                        .into_iter()
                        .map(|model| Value::Object(model.into_record()))
                        .collect(),
                ),
            );
            Value::Object(value)
        }
    }
}

/// Compares the requests sent and the result or error with a golden case.
fn compare(
    report_card: &mut Report,
    what: &str,
    server: &ScriptedServer,
    case: &Value,
    outcome: Result<Value, String>,
) {
    let requests = Value::Array(server.take());
    report_card.check(
        || format!("{what}: requests"),
        js_json(&requests),
        js_json(&case["requests"]),
    );
    let got = match outcome {
        Ok(result) => format!("result {}", js_json(&unreport(&result))),
        Err(error) => format!("error {}", unreport_text(&error)),
    };
    let want = match case.get("error") {
        Some(error) => format!("error {}", error.as_str().unwrap_or("")),
        None => format!("result {}", js_json(&case["result"])),
    };
    report_card.check(|| format!("{what}: outcome"), got, want);
}

#[test]
fn the_management_root_and_model_lists_match_the_reference() {
    let golden: Value = load_golden("core", "local_backends.json");
    let mut report_card = Report::default();
    for case in golden["derive"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        report_card.check(
            || format!("derive {input:?}"),
            derive_lm_studio_api_root(input),
            text(&case["output"]),
        );
    }
    for (index, case) in golden["parse"].as_array().unwrap().iter().enumerate() {
        let got = list_value(parse_lm_studio_models_response(&case["input"]));
        report_card.check(
            || format!("parse #{index}: {}", ubume_json::stringify(&case["input"])),
            js_json(&got),
            js_json(&case["output"]),
        );
    }
    report_card.finish("local backends: shapes");
}

#[test]
fn model_info_and_model_list_requests_match_the_reference() {
    let golden: Value = load_golden("core", "local_backends.json");
    let server = ScriptedServer::new();
    let cancel = CancelToken::new();
    let mut report_card = Report::default();
    for (index, case) in golden["info"].as_array().unwrap().iter().enumerate() {
        server.set_routes(&case["routes"]);
        let api_root = report_text(case["apiRoot"].as_str().unwrap());
        let model_id = case["modelId"].as_str().unwrap();
        let api_key = case["apiKey"].as_str();
        let result = fetch_lm_studio_model_info(
            &server,
            &api_root,
            model_id,
            api_key,
            RequestLimits::new(&cancel),
        );
        let outcome = Ok(result.map_or(Value::Null, |info| Value::Object(info.into_record())));
        compare(
            &mut report_card,
            &format!("info #{index}"),
            &server,
            case,
            outcome,
        );
    }
    for (index, case) in golden["models"].as_array().unwrap().iter().enumerate() {
        server.set_routes(&case["routes"]);
        let api_root = report_text(case["apiRoot"].as_str().unwrap());
        let prefer_v1 = case["preferV1"].as_bool() == Some(true);
        let outcome = fetch_lm_studio_models(
            &server,
            &api_root,
            case["apiKey"].as_str(),
            prefer_v1,
            RequestLimits::new(&cancel),
        )
        .map(list_value);
        compare(
            &mut report_card,
            &format!("models #{index}"),
            &server,
            case,
            outcome,
        );
    }
    assert!(server.unexpected().is_empty(), "{:?}", server.unexpected());
    report_card.finish("local backends: LM Studio requests");
}

fn hex_bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// Writes the Studio secret database a case describes.
fn write_database(dir: &Path, spec: &Value) {
    let path = dir.join("auth.db");
    match spec["kind"].as_str().unwrap() {
        "none" => {}
        "garbage" => fs::write(&path, "this is not a database").unwrap(),
        "rows" => {
            let database = rusqlite::Connection::open(&path).unwrap();
            let table = spec["table"].as_str().unwrap();
            database
                .execute(&format!("CREATE TABLE {table} (key TEXT, value)"), [])
                .unwrap();
            for row in spec["rows"].as_array().unwrap() {
                let key = row[0].as_str().unwrap().to_string();
                let value = match &row[1] {
                    Value::String(text) => rusqlite::types::Value::Text(text.clone()),
                    Value::Number(number) => {
                        rusqlite::types::Value::Integer(number.as_i64().unwrap())
                    }
                    Value::Null => rusqlite::types::Value::Null,
                    Value::Object(blob) => {
                        rusqlite::types::Value::Blob(hex_bytes(blob["blob"].as_str().unwrap()))
                    }
                    other => panic!("unexpected stored value {other}"),
                };
                database
                    .execute(
                        &format!("INSERT INTO {table} (key, value) VALUES (?1, ?2)"),
                        rusqlite::params![key, value],
                    )
                    .unwrap();
            }
        }
        other => panic!("unknown database kind {other}"),
    }
}

#[test]
fn unsloth_connections_match_the_reference() {
    let golden: Value = load_golden("core", "local_backends.json");
    let server = ScriptedServer::new();
    let cancel = CancelToken::new();
    let platform = Platform::current();
    let mut report_card = Report::default();
    for (index, case) in golden["unsloth"].as_array().unwrap().iter().enumerate() {
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().to_string_lossy().into_owned();
        let auth = home.path().join(".unsloth").join("studio").join("auth");
        fs::create_dir_all(&auth).unwrap();
        write_database(&auth, &case["db"]);
        if let Some(keys) = case["keyFile"].as_str() {
            fs::write(auth.join("agent_api_key.json"), report_text(keys)).unwrap();
        }
        let env = Env::from_pairs(
            platform,
            case["env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        report_text(value.as_str().unwrap()).replace("{HOME}", &home_path),
                    )
                }),
        );
        let mut options = UnslothConnectionOptions::new(env, platform);
        options.base_url = case["baseUrl"].as_str().map(report_text);
        options.api_key = case["apiKey"].as_str().map(str::to_string);
        options.identity_secret = match &case["identitySecret"] {
            Value::Null => Tri::Null,
            Value::String(secret) if secret == "absent" => Tri::Absent,
            Value::String(secret) => Tri::Value(hex_bytes(secret)),
            other => panic!("unexpected identity secret {other}"),
        };
        server.set_routes(&case["routes"]);
        let outcome = resolve_unsloth_connection(&server, &options, RequestLimits::new(&cancel))
            .map(|connection| connection.to_value());
        compare(
            &mut report_card,
            &format!("unsloth #{index}"),
            &server,
            case,
            outcome,
        );
    }
    assert!(server.unexpected().is_empty(), "{:?}", server.unexpected());
    report_card.finish("local backends: Unsloth connections");
}

#[test]
fn the_port_placeholders_round_trip() {
    let value =
        ubume_json::parse(r#"{"url":"http://127.0.0.1:{PORT}/x","closed":":{CLOSED}"}"#).unwrap();
    let reported = report(&value);
    assert_eq!(
        unreport(&reported),
        value,
        "placeholders come back unchanged"
    );
}
