//! The reference's own cases for the LM Studio and Unsloth Studio helpers
//! (`lmstudio.test.ts`, and the helper cases of `localConnections.test.ts` and
//! `unslothDiscovery.test.ts`), and the same helpers over real HTTP: what reaches a loopback
//! server, and how statuses, malformed bodies, dropped connections and stalls end.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use ubume_core::cancel::CancelToken;
use ubume_core::env::{Env, Platform};
use ubume_core::http::{HttpError, Request, Response, SystemHttp};
use ubume_core::provider_runtime::local_backends::{
    LmStudioModelInfo, RequestLimits, UnslothAuthSource, UnslothConnectionOptions,
    derive_lm_studio_api_root, fetch_lm_studio_model_info, fetch_lm_studio_models,
    parse_lm_studio_models_response, resolve_unsloth_connection,
};
use ubume_json::{Tri, Value, json};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer};

fn fixture() -> Value {
    json!({
        "id": "google/gemma-4-26b-a4b",
        "object": "model",
        "type": "vlm",
        "publisher": "google",
        "arch": "gemma4",
        "compatibility_type": "gguf",
        "quantization": "Q4_K_M",
        "state": "loaded",
        "max_context_length": 262144,
        "loaded_context_length": 64000,
        "capabilities": ["tool_use"],
    })
}

fn list_fixture() -> Value {
    json!({
        "data": [{
            "id": "qwen/qwen3.6-27b",
            "object": "model",
            "type": "vlm",
            "publisher": "qwen",
            "arch": "qwen35",
            "compatibility_type": "gguf",
            "quantization": "Q4_K_M",
            "state": "loaded",
            "max_context_length": 262144,
            "loaded_context_length": 32000,
            "capabilities": ["tool_use"],
        }],
        "object": "list",
    })
}

/// LM Studio's management list: one loaded instance of a downloaded model, and an embedding
/// model that is not a chat model.
fn modern() -> Value {
    json!({
        "models": [
            {
                "type": "llm",
                "key": "download-key",
                "max_context_length": 131072,
                "capabilities": { "vision": true, "trained_for_tool_use": true },
                "loaded_instances": [{ "id": "exact-instance", "config": { "context_length": 8192 } }],
            },
            { "type": "embedding", "key": "not-a-chat-model" },
        ],
    })
}

fn body(value: &Value) -> Result<Response, HttpError> {
    Ok(Response::new(200).with_body(ubume_json::stringify(value).into_bytes()))
}

fn record(info: Option<LmStudioModelInfo>) -> Value {
    info.map_or(Value::Null, |info| Value::Object(info.into_record()))
}

fn no_limits(cancel: &CancelToken) -> RequestLimits<'_> {
    RequestLimits::new(cancel)
}

// ─── lmstudio.test.ts ───────────────────────────────────────────────────────────────────────

#[test]
fn derive_lm_studio_api_root_strips_the_v1_path() {
    assert_eq!(
        derive_lm_studio_api_root("http://localhost:1234/v1").as_deref(),
        Some("http://localhost:1234/api/v0")
    );
}

#[test]
fn derive_lm_studio_api_root_strips_a_trailing_slash_after_v1() {
    assert_eq!(
        derive_lm_studio_api_root("http://localhost:1234/v1/").as_deref(),
        Some("http://localhost:1234/api/v0")
    );
}

#[test]
fn derive_lm_studio_api_root_works_with_any_host_and_port() {
    assert_eq!(
        derive_lm_studio_api_root("http://my-server.local:8080/api/v1").as_deref(),
        Some("http://my-server.local:8080/api/v0")
    );
}

#[test]
fn derive_lm_studio_api_root_returns_none_for_an_invalid_url() {
    assert_eq!(derive_lm_studio_api_root("not-a-url"), None);
}

#[test]
fn fetch_lm_studio_model_info_url_encodes_model_ids_containing_slashes() {
    let captured = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&captured);
    let http = move |request: Request, _: &CancelToken| {
        *seen.lock().unwrap() = request.url.clone();
        body(&fixture())
    };
    let cancel = CancelToken::new();
    fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "google/gemma-4-26b-a4b",
        None,
        no_limits(&cancel),
    );
    let url = captured.lock().unwrap().clone();
    assert!(url.contains("google%2Fgemma-4-26b-a4b"), "{url}");
    assert!(!url.contains("google/gemma"), "{url}");
}

#[test]
fn fetch_lm_studio_model_info_returns_the_fixture_on_success() {
    let http = |_: Request, _: &CancelToken| body(&fixture());
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "google/gemma-4-26b-a4b",
        None,
        no_limits(&cancel),
    );
    assert_eq!(record(result), fixture());
}

#[test]
fn fetch_lm_studio_model_info_returns_none_on_a_non_success_status() {
    let http = |_: Request, _: &CancelToken| Ok(Response::new(404).with_body(&b"Not Found"[..]));
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "some-model",
        None,
        no_limits(&cancel),
    );
    assert!(result.is_none());
}

#[test]
fn fetch_lm_studio_model_info_returns_none_on_a_network_error() {
    let http = |_: Request, _: &CancelToken| Err(HttpError::other("ECONNREFUSED"));
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "some-model",
        None,
        no_limits(&cancel),
    );
    assert!(result.is_none());
}

#[test]
fn fetch_lm_studio_model_info_returns_none_on_invalid_json() {
    let http = |_: Request, _: &CancelToken| Ok(Response::new(200).with_body(&b"not json{{{"[..]));
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "some-model",
        None,
        no_limits(&cancel),
    );
    assert!(result.is_none());
}

#[test]
fn fetch_lm_studio_model_info_returns_none_without_an_id() {
    let http = |_: Request, _: &CancelToken| body(&json!({ "object": "model", "type": "vlm" }));
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_model_info(
        &http,
        "http://localhost:1234/api/v0",
        "some-model",
        None,
        no_limits(&cancel),
    );
    assert!(result.is_none());
}

#[test]
fn parse_lm_studio_models_response_reads_the_data_list() {
    let parsed = parse_lm_studio_models_response(&list_fixture()).unwrap();
    assert_eq!(parsed.object.as_deref(), Some("list"));
    let first = &parsed.data[0];
    assert_eq!(first.id(), "qwen/qwen3.6-27b");
    assert_eq!(first.state(), Some("loaded"));
    assert_eq!(first.number("loaded_context_length"), Some(32000.0));
    assert_eq!(first.number("max_context_length"), Some(262144.0));
    assert_eq!(first.get("capabilities"), Some(&json!(["tool_use"])));
}

#[test]
fn parse_lm_studio_models_response_does_not_take_a_bare_list() {
    let entry = list_fixture()["data"][0].clone();
    assert!(parse_lm_studio_models_response(&json!([entry])).is_none());
}

#[test]
fn fetch_lm_studio_models_reads_the_native_v0_list() {
    let captured = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&captured);
    let http = move |request: Request, _: &CancelToken| {
        *seen.lock().unwrap() = request.url.clone();
        body(&list_fixture())
    };
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_models(
        &http,
        "http://localhost:1234/api/v0",
        None,
        false,
        no_limits(&cancel),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        *captured.lock().unwrap(),
        "http://localhost:1234/api/v0/models"
    );
    assert_eq!(result.data[0].id(), "qwen/qwen3.6-27b");
}

// ─── localConnections.test.ts (helpers) ─────────────────────────────────────────────────────

#[test]
fn lm_studio_v1_discovery_keeps_the_loaded_instance_its_capacity_and_capabilities() {
    let parsed = parse_lm_studio_models_response(&modern()).unwrap();
    assert_eq!(parsed.data.len(), 1);
    let entry = &parsed.data[0];
    assert_eq!(entry.id(), "exact-instance");
    assert_eq!(entry.text("model_key"), Some("download-key"));
    assert_eq!(entry.number("loaded_context_length"), Some(8192.0));
    assert_eq!(entry.get("supports_tool_calls"), Some(&Value::Bool(true)));
}

#[test]
fn authenticated_management_requests_never_fall_back_after_a_credential_failure() {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&urls);
    let http = move |request: Request, _: &CancelToken| {
        seen.lock().unwrap().push(request.url.clone());
        assert_eq!(
            request.header_value("authorization"),
            Some("Bearer private-token")
        );
        Ok(Response::new(401))
    };
    let cancel = CancelToken::new();
    let error = fetch_lm_studio_models(
        &http,
        "http://localhost:1234/api/v0",
        Some("private-token"),
        true,
        no_limits(&cancel),
    )
    .unwrap_err();
    assert!(error.contains("authentication failed"), "{error}");
    assert_eq!(
        *urls.lock().unwrap(),
        ["http://localhost:1234/api/v1/models"]
    );
}

#[test]
fn lm_studio_falls_back_to_the_legacy_api_only_when_v1_is_unavailable() {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&urls);
    let http = move |request: Request, _: &CancelToken| {
        seen.lock().unwrap().push(request.url.clone());
        if request.url.contains("/api/v1/") {
            Ok(Response::new(404))
        } else {
            body(&json!({ "data": [{ "id": "legacy", "state": "loaded" }] }))
        }
    };
    let cancel = CancelToken::new();
    let result = fetch_lm_studio_models(
        &http,
        "http://localhost:1234/api/v0",
        None,
        true,
        no_limits(&cancel),
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.data[0].id(), "legacy");
    assert_eq!(urls.lock().unwrap().len(), 2);
}

fn options(env: &[(&str, &str)]) -> UnslothConnectionOptions {
    let platform = Platform::current();
    UnslothConnectionOptions::new(Env::from_pairs(platform, env.iter().copied()), platform)
}

#[test]
fn unsloth_uses_the_saved_endpoint_and_key_and_never_another_default_server() {
    let http = |request: Request, _: &CancelToken| {
        assert!(
            request.url.starts_with("http://127.0.0.1:9999/"),
            "{}",
            request.url
        );
        assert_eq!(
            request.header_value("authorization"),
            Some("Bearer configured")
        );
        if request.url.ends_with("/api/inference/status") {
            return Ok(Response::new(404));
        }
        body(&json!({ "data": [{ "id": "exact", "loaded": true }] }))
    };
    let mut options = options(&[("UNSLOTH_API_KEY", "other")]);
    options.base_url = Some("http://localhost:9999/v1".into());
    options.api_key = Some("configured".into());
    let cancel = CancelToken::new();
    let result = resolve_unsloth_connection(&http, &options, no_limits(&cancel)).unwrap();
    assert_eq!(result.base_url, "http://127.0.0.1:9999/v1");
    assert_eq!(result.auth_source, UnslothAuthSource::Config);
}

// ─── unslothDiscovery.test.ts (helpers) ─────────────────────────────────────────────────────

/// The nonce of an identity request: `?nonce=` with padded base64url, the padding escaped.
fn nonce_of(path: &str) -> Vec<u8> {
    let (_, query) = path.split_once("?nonce=").expect("a nonce");
    URL_SAFE
        .decode(query.replace("%3D", "="))
        .expect("base64url")
}

fn proof(secret: &[u8], nonce: &[u8], port: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).unwrap();
    mac.update(nonce);
    mac.update(format!("|127.0.0.1|{port}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn cached_unsloth_credentials_still_need_the_loopback_identity_proof_first() {
    let secret = vec![7u8; 32];
    let home = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let port = Arc::new(Mutex::new(String::new()));
    let server = {
        let seen = Arc::clone(&seen);
        let port = Arc::clone(&port);
        let secret = secret.clone();
        LoopbackServer::start(move |request: &LoopbackRequest| {
            let path = request.path.split('?').next().unwrap_or("").to_string();
            seen.lock().unwrap().push(path.clone());
            if path == "/api/auth/identity" {
                assert_eq!(request.header("authorization"), None);
                let nonce = nonce_of(&request.path);
                let proof = proof(&secret, &nonce, &port.lock().unwrap());
                return LoopbackResponse::json(200, &json!({ "proof": proof }));
            }
            assert_eq!(path, "/api/inference/status");
            assert_eq!(
                request.header("authorization"),
                Some("Bearer sk-unsloth-fixture")
            );
            LoopbackResponse::json(
                200,
                &json!({ "active_model": null, "loaded": [], "loading": [] }),
            )
        })
    };
    *port.lock().unwrap() = server.url().rsplit(':').next().unwrap().to_string();
    let auth = home.path().join(".unsloth/studio/auth");
    std::fs::create_dir_all(&auth).unwrap();
    std::fs::write(
        auth.join("agent_api_key.json"),
        ubume_json::stringify(
            &json!({ "servers": { server.url(): { "saved": ["sk-unsloth-fixture"] } } }),
        ),
    )
    .unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let mut options = options(&[("HOME", home_path.as_str())]);
    options.base_url = Some(server.url().to_string());
    options.identity_secret = Tri::Value(secret);
    let cancel = CancelToken::new();
    let limits = RequestLimits::with_timeout(&cancel, Duration::from_millis(500));
    let connection = resolve_unsloth_connection(&SystemHttp, &options, limits).unwrap();
    assert!(connection.models.is_empty());
    assert_eq!(connection.auth_source, UnslothAuthSource::AgentCache);
    assert_eq!(
        *seen.lock().unwrap(),
        ["/api/auth/identity", "/api/inference/status"]
    );
}

#[test]
fn authentication_failures_and_server_errors_never_become_an_empty_success() {
    for code in [401u16, 403, 503] {
        let paths = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&paths);
        let http = move |request: Request, _: &CancelToken| {
            let url = reqwest::Url::parse(&request.url).unwrap();
            seen.lock().unwrap().push(url.path().to_string());
            Ok(Response::new(code))
        };
        let mut options = options(&[]);
        options.base_url = Some("http://localhost:9988".into());
        options.api_key = Some("bad".into());
        let cancel = CancelToken::new();
        let error = resolve_unsloth_connection(&http, &options, no_limits(&cancel)).unwrap_err();
        if code == 503 {
            assert!(error.contains("HTTP 503"), "{error}");
        } else {
            assert!(error.contains("rejected"), "{error}");
        }
        assert_eq!(*paths.lock().unwrap(), ["/api/inference/status"]);
    }
}

#[test]
fn a_failed_identity_connection_is_an_unreachable_server_not_an_authentication_claim() {
    let http = |_: Request, _: &CancelToken| Err(HttpError::other("ECONNREFUSED"));
    let mut options = options(&[]);
    options.base_url = Some("http://localhost:9988".into());
    options.identity_secret = Tri::Value(vec![7u8; 32]);
    let cancel = CancelToken::new();
    let error = resolve_unsloth_connection(&http, &options, no_limits(&cancel)).unwrap_err();
    assert!(error.contains("Could not connect"), "{error}");
    let lower = error.to_lowercase();
    for word in ["api key", "authentication", "identity"] {
        assert!(!lower.contains(word), "{error}");
    }
}

#[test]
fn a_malformed_live_status_cannot_be_reported_as_no_loaded_model() {
    for status in [
        json!({ "active_model": 12, "loaded": [false] }),
        json!({ "loaded": "small" }),
    ] {
        let http = move |_: Request, _: &CancelToken| body(&status);
        let mut options = options(&[]);
        options.base_url = Some("http://localhost:9988".into());
        options.api_key = Some("test".into());
        let cancel = CancelToken::new();
        let error = resolve_unsloth_connection(&http, &options, no_limits(&cancel)).unwrap_err();
        assert!(error.contains("invalid inference status"), "{error}");
    }
}

// ─── Over real HTTP ─────────────────────────────────────────────────────────────────────────

/// Method, path and Authorization header of every request a server received.
fn requests(server: &LoopbackServer) -> Vec<(String, String, Option<String>)> {
    server
        .requests()
        .into_iter()
        .map(|request| {
            (
                request.method.clone(),
                request.path.clone(),
                request.header("authorization").map(str::to_string),
            )
        })
        .collect()
}

fn get(path: &str, authorization: Option<&str>) -> (String, String, Option<String>) {
    ("GET".into(), path.into(), authorization.map(str::to_string))
}

#[test]
fn management_requests_reach_the_server_as_bare_gets_with_the_bearer_token() {
    let server = LoopbackServer::start(|request: &LoopbackRequest| {
        if request.path == "/api/v1/models" {
            LoopbackResponse::text(404, "missing")
        } else {
            LoopbackResponse::json(200, &list_fixture())
        }
    });
    let cancel = CancelToken::new();
    let api_root = format!("{}/api/v0", server.url());
    let result = fetch_lm_studio_models(
        &SystemHttp,
        &api_root,
        Some("token"),
        true,
        no_limits(&cancel),
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.data[0].id(), "qwen/qwen3.6-27b");
    assert_eq!(
        requests(&server),
        [
            get("/api/v1/models", Some("Bearer token")),
            get("/api/v0/models", Some("Bearer token")),
        ]
    );
    for request in server.requests() {
        assert!(request.body.is_empty());
        assert_eq!(request.header("content-type"), None);
        assert_eq!(request.header("content-length"), None);
    }
    let info = fetch_lm_studio_model_info(
        &SystemHttp,
        &api_root,
        "google/gemma 4",
        None,
        no_limits(&cancel),
    );
    assert!(info.is_none(), "a list is not one model's details");
    assert_eq!(
        requests(&server).last().unwrap(),
        &get("/api/v0/models/google%2Fgemma%204", None)
    );
}

#[test]
fn every_management_status_ends_as_the_reference_says() {
    for (status, expected) in [
        (200u16, "list"),
        (201, "list"),
        (204, "none"),
        (400, "none"),
        (401, "auth"),
        (403, "auth"),
        (404, "none"),
        (405, "none"),
        (429, "none"),
        (500, "none"),
        (501, "none"),
        (503, "none"),
    ] {
        let server = LoopbackServer::start(move |_: &LoopbackRequest| {
            LoopbackResponse::json(status, &list_fixture())
        });
        let cancel = CancelToken::new();
        let api_root = format!("{}/api/v0", server.url());
        let outcome =
            fetch_lm_studio_models(&SystemHttp, &api_root, None, false, no_limits(&cancel));
        let got = match outcome {
            Ok(Some(_)) => "list",
            Ok(None) => "none",
            Err(error) => {
                assert_eq!(
                    error,
                    format!(
                        "LM Studio management API authentication failed (HTTP {status}). Check the configured API token."
                    )
                );
                "auth"
            }
        };
        assert_eq!(got, expected, "HTTP {status}");
    }
}

#[test]
fn malformed_dropped_and_stalled_management_answers_give_no_inventory() {
    let answers: Vec<(&str, LoopbackResponse)> = vec![
        ("malformed", LoopbackResponse::text(200, "not json{{{")),
        ("empty", LoopbackResponse::status(200)),
        (
            "dropped",
            LoopbackResponse::status(200)
                .header("content-type", "application/json")
                .body(r#"{"data":[{"id":"#)
                .then_drop(),
        ),
        (
            "stalled",
            LoopbackResponse::status(200)
                .header("content-type", "application/json")
                .body(r#"{"data":["#)
                .then_stall(),
        ),
    ];
    for (name, answer) in answers {
        let server = LoopbackServer::start(move |_: &LoopbackRequest| answer.clone());
        let cancel = CancelToken::new();
        let api_root = format!("{}/api/v0", server.url());
        let started = Instant::now();
        let limits = RequestLimits::with_timeout(&cancel, Duration::from_millis(200));
        let outcome = fetch_lm_studio_models(&SystemHttp, &api_root, None, false, limits);
        assert_eq!(outcome, Ok(None), "{name}");
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
    }
}

#[test]
fn an_unsloth_key_check_over_http_asks_the_live_status_then_the_old_list() {
    let server = LoopbackServer::start(|request: &LoopbackRequest| match request.path.as_str() {
        "/api/inference/status" => LoopbackResponse::text(404, "missing"),
        "/v1/models" => LoopbackResponse::json(
            200,
            &json!({ "data": [{ "id": " exact ", "loaded": true }, { "id": "EXACT" }] }),
        ),
        _ => LoopbackResponse::status(500),
    });
    let mut options = options(&[]);
    options.base_url = Some(format!("{}/v1/", server.url()));
    options.api_key = Some("  configured  ".into());
    let cancel = CancelToken::new();
    let connection = resolve_unsloth_connection(&SystemHttp, &options, no_limits(&cancel)).unwrap();
    assert_eq!(connection.base_url, format!("{}/v1", server.url()));
    assert_eq!(connection.api_key, "configured");
    assert_eq!(
        ubume_json::stringify(&Value::Array(
            connection.models.into_iter().map(Value::Object).collect()
        )),
        r#"[{"id":"exact","loaded":true}]"#
    );
    assert_eq!(
        requests(&server),
        [
            get("/api/inference/status", Some("Bearer configured")),
            get("/v1/models", Some("Bearer configured")),
        ]
    );
}

#[test]
fn an_unsloth_status_cut_off_mid_body_is_an_error_not_an_empty_success() {
    let server = LoopbackServer::start(|_: &LoopbackRequest| {
        LoopbackResponse::status(200)
            .header("content-type", "application/json")
            .body(r#"{"active_model":"#)
            .then_drop()
    });
    let mut options = options(&[]);
    options.base_url = Some(server.url().to_string());
    options.api_key = Some("key".into());
    let cancel = CancelToken::new();
    let error = resolve_unsloth_connection(&SystemHttp, &options, no_limits(&cancel)).unwrap_err();
    assert_eq!(
        error,
        "ECONNRESET: The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()"
    );
}

#[test]
fn a_blank_bearer_token_is_sent_without_trailing_spaces() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&captured);
    let http = move |request: Request, _: &CancelToken| {
        seen.lock()
            .unwrap()
            .push(request.header_value("authorization").map(str::to_string));
        Ok(Response::new(404))
    };
    let cancel = CancelToken::new();
    for key in ["  ", "key\t", "\tkey"] {
        let _ = fetch_lm_studio_models(
            &http,
            "http://localhost:1234/api/v0",
            Some(key),
            false,
            no_limits(&cancel),
        );
    }
    assert_eq!(
        *captured.lock().unwrap(),
        [
            Some("Bearer".to_string()),
            Some("Bearer key".to_string()),
            Some("Bearer \tkey".to_string())
        ]
    );
}
