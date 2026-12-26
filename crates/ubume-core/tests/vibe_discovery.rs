//! Replays Mistral API discovery against the reference (`parity/core/vibe_discovery.ts`):
//! `.env` parsing, the model inventory normaliser, connection resolution over generated
//! configuration trees, and live discovery through a stand-in HTTP client.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::http::{HttpError, HttpErrorKind, Request, Response};
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::mistral_discovery::{
    FetchMistralModelsOptions, fetch_mistral_models, parse_env, parse_mistral_models,
    resolve_mistral_connection,
};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn value_of<T: serde::Serialize>(value: &T) -> Value {
    numbers_as_doubles(&serde_json::to_value(value).expect("serializable"))
}

/// The recorded models as Ubume describes them: the reference claimed `high` as the default
/// of a reasoning model, which nothing sets, so Ubume claims none.
fn claiming_no_default(models: &Value) -> Value {
    let mut models = models.clone();
    for model in models.as_array_mut().expect("a list of models") {
        if model["reasoningControl"]["default"] == "high" {
            model["reasoningControl"]["default"] = json!("");
            model["defaultReasoningLevel"] = Value::Null;
        }
    }
    models
}

#[derive(Deserialize)]
struct EnvCase {
    text: String,
    parsed: Value,
}

#[derive(Deserialize)]
struct ModelCase {
    body: Value,
    models: Option<Value>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ConnectionCase {
    tree: indexmap::IndexMap<String, String>,
    env: indexmap::IndexMap<String, String>,
    config: Option<ProviderWorkspaceOverride>,
    cwd: String,
    connection: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchCase {
    config_text: String,
    has_key: bool,
    status: u16,
    retry_after: Option<String>,
    kind: String,
    body_text: String,
    seen: Value,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    env_cases: Vec<EnvCase>,
    model_cases: Vec<ModelCase>,
    connection_cases: Vec<ConnectionCase>,
    fetch_cases: Vec<FetchCase>,
}

fn write_tree(base: &Path, tree: &indexmap::IndexMap<String, String>) {
    for (path, text) in tree {
        let file = base.join(path);
        fs::create_dir_all(file.parent().expect("a parent")).expect("folders are created");
        fs::write(file, text).expect("the file is written");
    }
}

#[test]
fn discovery_matches_the_reference() {
    let golden: Golden = load_golden("core", "vibe_discovery.json");
    let mut report = Report::default();

    for case in &golden.env_cases {
        let parsed: serde_json::Map<String, Value> = parse_env(&case.text)
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect();
        report.check(
            || format!("parseEnv {:?}", case.text),
            Value::Object(parsed),
            case.parsed.clone(),
        );
    }

    for case in &golden.model_cases {
        let got = parse_mistral_models(&case.body);
        match (&got, &case.models, &case.error) {
            (Ok(models), Some(want), None) => report.check(
                || format!("parseMistralModels {}", case.body),
                value_of(models),
                numbers_as_doubles(&claiming_no_default(want)),
            ),
            (Err(message), None, Some(want)) => report.check(
                || format!("parseMistralModels error {}", case.body),
                message.clone(),
                want.clone(),
            ),
            _ => report.check(
                || format!("parseMistralModels outcome {}", case.body),
                format!("{got:?}"),
                format!("{:?} / {:?}", case.models, case.error),
            ),
        }
    }

    let scratch = tempfile::tempdir().expect("a temporary folder");
    let scratch = scratch.path().canonicalize().expect("the folder resolves");
    for (index, case) in golden.connection_cases.iter().enumerate() {
        let base = scratch.join(format!("c{index}"));
        write_tree(&base, &case.tree);
        fs::create_dir_all(base.join("project/src/deep")).expect("folders are created");
        fs::create_dir_all(base.join("home")).expect("folders are created");
        let root = base.to_string_lossy().into_owned();
        let env = Env::from_pairs(
            Platform::current(),
            case.env
                .iter()
                .map(|(key, value)| (key.clone(), value.replace("<root>", &root))),
        );
        let home = base.join("home").to_string_lossy().into_owned();
        let host = Host::new(Platform::current(), env, &home, &root);
        let cwd = base.join(&case.cwd).to_string_lossy().into_owned();
        let connection = resolve_mistral_connection(&cwd, case.config.as_ref(), &host);
        let got = json!({
            "baseUrl": connection.base_url,
            "apiKey": connection.api_key,
            "providerName": connection.provider_name,
            "apiKeyEnv": connection.api_key_env,
            "configuredModels": connection.configured_models,
        });
        report.check(
            || format!("resolveMistralConnection case {index} {:?}", case.tree),
            numbers_as_doubles(&got),
            numbers_as_doubles(&case.connection),
        );
    }

    for (index, case) in golden.fetch_cases.iter().enumerate() {
        let base = scratch.join(format!("f{index}"));
        fs::create_dir_all(base.join("project")).expect("folders are created");
        fs::create_dir_all(base.join("vibe")).expect("folders are created");
        fs::write(base.join("vibe/config.toml"), &case.config_text).expect("config is written");
        let mut pairs = vec![(
            "VIBE_HOME".to_string(),
            base.join("vibe").to_string_lossy().into_owned(),
        )];
        if case.has_key {
            pairs.push(("MISTRAL_API_KEY".to_string(), "sk-secret-value".to_string()));
        }
        let root = base.to_string_lossy().into_owned();
        let host = Host::new(
            Platform::current(),
            Env::from_pairs(Platform::current(), pairs),
            &root,
            &root,
        );
        let seen = Mutex::new(Vec::new());
        let client = |request: Request, _cancel: &CancelToken| -> Result<Response, HttpError> {
            let authorization = request
                .headers
                .iter()
                .find(|(name, _)| name == "Authorization")
                .map(|(_, value)| value.clone());
            seen.lock().unwrap().push(json!({
                "url": request.url,
                "authorization": if authorization.as_deref() == Some("Bearer sk-secret-value") {
                    Some("Bearer <key>".to_string())
                } else {
                    authorization
                },
            }));
            if case.kind == "throw" {
                return Err(HttpError {
                    kind: HttpErrorKind::Connect,
                    code: None,
                    message: "network down sk-secret-value".to_string(),
                });
            }
            let mut response = Response::new(case.status).with_body(case.body_text.clone());
            if let Some(retry_after) = &case.retry_after {
                response = response.with_header("retry-after", retry_after);
            }
            Ok(response)
        };
        let project = base.join("project").to_string_lossy().into_owned();
        let result = fetch_mistral_models(
            &FetchMistralModelsOptions {
                cwd: &project,
                provider_config: None,
                signal: None,
                http: Some(&client),
            },
            &host,
        );
        let got = value_of(&result);
        assert!(
            !got.to_string().contains("sk-secret-value"),
            "the credential must never appear in a result"
        );
        let mut want = case.result.clone();
        if want["models"].is_array() {
            want["models"] = claiming_no_default(&want["models"]);
        }
        report.check(
            || format!("fetchMistralModels case {index} {}", case.kind),
            got,
            numbers_as_doubles(&want),
        );
        report.check(
            || format!("fetchMistralModels request {index}"),
            Value::Array(seen.into_inner().unwrap()),
            case.seen.clone(),
        );
    }

    report.finish("vibe_discovery");
}
