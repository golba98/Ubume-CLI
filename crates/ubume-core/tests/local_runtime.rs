//! Replays the Local provider runtime against the reference (`parity/core/local_runtime.ts`):
//! settings resolution, and seeded and directed scenarios that drive one runtime through
//! readiness checks, discovery snapshots, shared validations, catalogue refreshes, route
//! validation, diagnostics, agent settings and runs against the scripted server, with a manual
//! clock and a scripted harness. Also ports the reference's `local.test.ts` and checks cancellation,
//! shared validations and time limits.

#[path = "local_support.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::{
    CLOSED, PORT, ScriptedServer, js_json, report, report_text, unreport, unreport_text,
};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::http::{HttpClient, HttpError, Request, Response, SystemHttp};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::capability_profile::ModelCapabilityCache;
use ubume_core::provider_runtime::context_metadata::ContextMetadataCache;
use ubume_core::provider_runtime::local::{
    LocalCheckOptions, LocalDiagnosticsOptions, LocalRuntime, LocalRuntimeOptions,
    resolve_local_provider_config,
};
use ubume_core::provider_runtime::local_harness::lazy_runtime::LazyLocalHarness;
use ubume_core::provider_runtime::local_harness::messages::HarnessError;
use ubume_core::provider_runtime::local_harness::runtime::LocalHarnessRunner;
use ubume_core::provider_runtime::types::{
    ProviderChatRequest, ProviderRouteValidationRequest, ProviderRuntime, RefreshModelsOptions,
    RouteReadiness,
};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers, SharedRunHandlers};
use ubume_core::session::types::{RunToolActivity, ToolStatus};
use ubume_json::{Object, Tri, Value};
use ubume_testkit::{LoopbackResponse, LoopbackServer, Report, load_golden};

/// A value compared as the reference's JSON: numbers as JavaScript holds them, object keys in
/// any order. Shown as JSON text.
#[derive(PartialEq)]
struct Json(Value);

impl Json {
    fn of(value: &Value) -> Json {
        let mut value = value.clone();
        ubume_json::normalize(&mut value);
        Json(value)
    }
}

impl std::fmt::Debug for Json {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&ubume_json::stringify(&self.0))
    }
}

/// Every `raw` record and `diagnostics` map inside `value` as JSON text, key order included:
/// those are built key by key in the reference, so their order is part of the result.
fn ordered_parts(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| ordered_parts(item, found)),
        Value::Object(record) => {
            for (key, item) in record {
                if matches!(key.as_str(), "raw" | "diagnostics") && item.is_object() {
                    found.push(js_json(item));
                }
                ordered_parts(item, found);
            }
        }
        _ => {}
    }
}

fn ordered(value: &Value) -> Vec<String> {
    let mut found = Vec::new();
    ordered_parts(value, &mut found);
    found
}

// ─── The scripted harness ───────────────────────────────────────────────────────────────────

struct HarnessScript {
    deltas: Vec<String>,
    tools: Vec<String>,
    outcome: Result<String, String>,
}

/// Stands in for the harness: reports the script's deltas and tool activity, then answers or
/// fails, and keeps the settings it was handed.
struct ScriptedHarness {
    clock: Arc<ManualClock>,
    script: Mutex<HarnessScript>,
    seen: Mutex<Option<Value>>,
    runs: Mutex<usize>,
}

impl ScriptedHarness {
    fn new(clock: Arc<ManualClock>) -> Arc<ScriptedHarness> {
        Arc::new(ScriptedHarness {
            clock,
            script: Mutex::new(HarnessScript {
                deltas: Vec::new(),
                tools: Vec::new(),
                outcome: Ok(String::new()),
            }),
            seen: Mutex::new(None),
            runs: Mutex::new(0),
        })
    }
}

impl LocalHarnessRunner for ScriptedHarness {
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        _cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        *self.runs.lock().unwrap() += 1;
        *self.seen.lock().unwrap() = request
            .resolved_local_agent_config
            .as_ref()
            .map(|config| ubume_json::to_value(config).unwrap());
        let script = self.script.lock().unwrap();
        for delta in &script.deltas {
            handlers.event(ProviderEvent::AssistantDelta(delta.clone()));
        }
        for (index, status) in script.tools.iter().enumerate() {
            let now = self.clock.now_ms();
            let status = match status.as_str() {
                "running" => ToolStatus::Running,
                "completed" => ToolStatus::Completed,
                _ => ToolStatus::Failed,
            };
            handlers.event(ProviderEvent::ToolActivity(RunToolActivity {
                authorization: None,
                id: format!("tool-{index}"),
                command: "ls".into(),
                status,
                started_at: now,
                completed_at: if status == ToolStatus::Running {
                    Tri::Absent
                } else {
                    Tri::Value(now)
                },
                summary: Tri::Absent,
                output: None,
                output_truncated: None,
                stream_seq: None,
                details: Default::default(),
            }));
        }
        script.outcome.clone().map_err(HarnessError::new)
    }

    fn shutdown(&self) {}

    fn terminate(&self) {}
}

// ─── Fixtures ───────────────────────────────────────────────────────────────────────────────

struct Fixture {
    runtime: LocalRuntime,
    clock: Arc<ManualClock>,
    harness: Arc<ScriptedHarness>,
    _home: tempfile::TempDir,
}

fn platform() -> Platform {
    Platform::current()
}

/// A runtime over `env` (placeholders already filled in), with an empty home folder, browser
/// tools switched off and the clock at `start`.
fn fixture(env: &[(String, String)], http: Arc<dyn HttpClient>, start: f64) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let mut pairs = vec![
        ("HOME".to_string(), home_path.clone()),
        ("USERPROFILE".to_string(), home_path.clone()),
        ("UBUME_BROWSER_ENABLED".to_string(), "0".to_string()),
    ];
    pairs.extend(env.iter().cloned());
    let host = Host::new(
        platform(),
        Env::from_pairs(platform(), pairs),
        &home_path,
        "/workspace",
    );
    let clock = Arc::new(ManualClock::new(start));
    let harness = ScriptedHarness::new(Arc::clone(&clock));
    let runner = Arc::clone(&harness);
    let runtime = LocalRuntime::new(LocalRuntimeOptions {
        host,
        http,
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        harness: Arc::new(LazyLocalHarness::new(Box::new(move || {
            Arc::clone(&runner) as Arc<dyn LocalHarnessRunner>
        }))),
        capabilities: Arc::new(ModelCapabilityCache::new()),
        contexts: Arc::new(ContextMetadataCache::new()),
    });
    Fixture {
        runtime,
        clock,
        harness,
        _home: home,
    }
}

fn settings(value: &Value) -> Option<ProviderWorkspaceOverride> {
    (!value.is_null()).then(|| serde_json::from_value(report(value)).unwrap())
}

/// The golden's `override` with its `absent` flag: absent, `null`, or settings.
fn tri_settings(value: &Value, absent: bool) -> Tri<ProviderWorkspaceOverride> {
    match settings(value) {
        _ if absent => Tri::Absent,
        None => Tri::Null,
        Some(settings) => Tri::Value(settings),
    }
}

fn backend(value: &Value) -> Option<LocalBackendId> {
    value
        .as_str()
        .map(|id| serde_json::from_value(Value::String(id.into())).unwrap())
}

fn runtime_value() -> Value {
    ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        platform(),
    ))
    .unwrap()
}

fn chat_request(request: &Value) -> ProviderChatRequest {
    let mut value = report(request);
    value["runtime"] = runtime_value();
    serde_json::from_value(value).unwrap()
}

fn outcome<T: serde::Serialize>(result: Result<T, String>) -> (Option<Value>, Option<String>) {
    match result {
        Ok(value) => (Some(unreport(&ubume_json::to_value(&value).unwrap())), None),
        Err(error) => (None, Some(unreport_text(&error))),
    }
}

fn event_value(event: &ProviderEvent) -> Value {
    let pair = |name: &str, value: Value| Value::Array(vec![Value::String(name.into()), value]);
    match event {
        ProviderEvent::RunControl(_) => Value::Array(vec![Value::String("runControl".into())]),
        ProviderEvent::Progress(update) => pair("progress", ubume_json::to_value(update).unwrap()),
        ProviderEvent::AssistantDelta(text) => pair("delta", Value::String(text.clone())),
        ProviderEvent::ToolActivity(activity) => {
            pair("tool", ubume_json::to_value(activity).unwrap())
        }
        ProviderEvent::Response(text) => pair("response", Value::String(text.clone())),
        ProviderEvent::Error { message, .. } => pair("error", Value::String(message.clone())),
        other => pair("unexpected", Value::String(format!("{other:?}"))),
    }
}

// ─── Replay ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn settings_resolution_matches_the_reference() {
    let golden: Value = load_golden("core", "local_runtime.json");
    let mut report_card = Report::default();
    for (index, case) in golden["configCases"].as_array().unwrap().iter().enumerate() {
        let env: Vec<(String, String)> = case["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string()))
            .collect();
        let host = Host::new(
            platform(),
            Env::from_pairs(platform(), env),
            "",
            "/workspace",
        );
        // These settings keep their placeholders, as the reference was handed them.
        let config: Option<ProviderWorkspaceOverride> =
            serde_json::from_value(case["override"].clone()).unwrap();
        let got = resolve_local_provider_config(config.as_ref(), &host, backend(&case["backend"]));
        let got = ubume_json::to_value(&got).unwrap();
        report_card.check(
            || format!("config #{index}: {}", ubume_json::stringify(case)),
            js_json(&got),
            js_json(&case["output"]),
        );
    }
    report_card.finish("local runtime: settings");
}

struct Step<'a> {
    report_card: &'a mut Report,
    what: String,
}

impl Step<'_> {
    fn value(&mut self, field: &str, got: Option<Value>, want: Option<&Value>) {
        let got_ordered = got.as_ref().map(ordered);
        let want_ordered = want.map(ordered);
        self.report_card.check(
            || format!("{}: {field}", self.what),
            got.as_ref().map(Json::of),
            want.map(Json::of),
        );
        self.report_card.check(
            || format!("{}: {field} key order", self.what),
            got_ordered,
            want_ordered,
        );
    }

    fn error(&mut self, got: Option<String>, want: Option<&Value>) {
        self.report_card.check(
            || format!("{}: error", self.what),
            got,
            want.and_then(Value::as_str).map(str::to_string),
        );
    }
}

fn replay_step(fixture: &Fixture, server: &ScriptedServer, step: &Value, check: &mut Step<'_>) {
    let runtime = &fixture.runtime;
    let cancel = CancelToken::new();
    let absent = step["absent"].as_bool() == Some(true);
    let local_backend = backend(&step["localBackend"]);
    match step["op"].as_str().unwrap() {
        "set" => runtime.set_local_provider_config(settings(&step["override"])),
        "advance" => fixture
            .clock
            .advance(Duration::from_millis(step["by"].as_u64().unwrap())),
        "check" => {
            let options = LocalCheckOptions {
                override_config: settings(&step["override"]),
                local_backend,
                ..LocalCheckOptions::default()
            };
            let (got, _) = outcome(Ok(runtime.check_local_provider(&options, None)));
            check.value("output", got, step.get("output"));
        }
        "discover" => {
            let config = tri_settings(&step["override"], absent);
            let (got, _) = outcome(Ok(runtime.discover_local_models(&config, local_backend)));
            check.value("output", got, step.get("output"));
        }
        "validate" => {
            let options = LocalCheckOptions {
                override_config: settings(&step["override"]),
                local_backend,
                ..LocalCheckOptions::default()
            };
            let force = step["force"].as_bool() == Some(true);
            let (got, error) = outcome(runtime.validate_local_provider(&options, force, None));
            check.value("output", got, step.get("output"));
            check.error(error, step.get("error"));
        }
        "refresh" => {
            let options = RefreshModelsOptions {
                cwd: "/workspace".into(),
                local_config: tri_settings(&step["localConfig"], absent),
                local_backend,
                provider_config: None,
                force_refresh: step["forceRefresh"].as_bool(),
            };
            let result = runtime.refresh_models(&options, &cancel).unwrap();
            let (got, error) = outcome(result);
            check.value("output", got, step.get("output"));
            check.error(error, step.get("error"));
        }
        "validateRoute" => {
            let request = &step["request"];
            let mut value = serde_json::json!({
                "route": request["route"],
                "workspaceRoot": "/workspace",
            });
            if let Some(config) = request.get("localConfig") {
                value["localConfig"] = report(config);
            }
            if let Some(id) = step["localBackend"].as_str() {
                value["localBackend"] = Value::String(id.into());
            }
            let request: ProviderRouteValidationRequest = serde_json::from_value(value).unwrap();
            let result = runtime.validate_route(&request, &cancel).unwrap();
            let (got, error) = outcome(result);
            check.value("output", got, step.get("output"));
            check.error(error, step.get("error"));
        }
        "configured" => {
            check.value(
                "output",
                runtime.is_route_configured().map(Value::Bool),
                step.get("output"),
            );
            let (got, _) = outcome(Ok(runtime.discover_models()));
            check.value("discovery", got, step.get("discovery"));
        }
        "diagnostics" => {
            let options = LocalDiagnosticsOptions {
                local_config: settings(&step["localConfig"]),
                local_backend,
                fetch: None,
            };
            let got = unreport_text(&runtime.run_local_diagnostics(&options));
            check.value("output", Some(Value::String(got)), step.get("output"));
        }
        "agent" => {
            let request = chat_request(&step["request"]);
            let (got, error) = outcome(runtime.resolve_local_agent_config(&request, &cancel, None));
            check.value("output", got, step.get("output"));
            check.error(error, step.get("error"));
        }
        "run" => {
            let script = &step["harness"];
            *fixture.harness.script.lock().unwrap() = HarnessScript {
                deltas: script["deltas"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|delta| delta.as_str().unwrap().to_string())
                    .collect(),
                tools: script["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|status| status.as_str().unwrap().to_string())
                    .collect(),
                outcome: match script["outcome"].get("error") {
                    Some(error) => Err(error.as_str().unwrap().to_string()),
                    None => Ok(script["outcome"]["text"].as_str().unwrap().to_string()),
                },
            };
            *fixture.harness.seen.lock().unwrap() = None;
            let handlers = RecordingHandlers::new();
            let _token = runtime
                .run(chat_request(&step["request"]), handlers.clone())
                .unwrap();
            let stopped = handlers
                .stopped()
                .expect("the run reports its control first");
            assert!(
                stopped.wait_timeout(Duration::from_secs(20)),
                "{}: the run stops",
                check.what
            );
            let events: Vec<Value> = handlers.events().iter().map(event_value).collect();
            check.value(
                "events",
                Some(unreport(&Value::Array(events))),
                step.get("events"),
            );
            let seen = fixture.harness.seen.lock().unwrap().clone();
            check.value(
                "harnessConfig",
                Some(unreport(&seen.unwrap_or(Value::Null))),
                step.get("harnessConfig"),
            );
        }
        other => panic!("unknown step {other}"),
    }
    let requests = Value::Array(server.take());
    check.report_card.check(
        || format!("{}: requests", check.what),
        js_json(&requests),
        js_json(&step["requests"]),
    );
}

#[test]
fn scenarios_match_the_reference() {
    let golden: Value = load_golden("core", "local_runtime.json");
    let start = golden["start"].as_f64().unwrap();
    let server = Arc::new(ScriptedServer::new());
    let mut report_card = Report::default();
    for (index, scenario) in golden["scenarios"].as_array().unwrap().iter().enumerate() {
        let env: Vec<(String, String)> = scenario["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), report_text(value.as_str().unwrap())))
            .collect();
        let fixture = fixture(&env, Arc::clone(&server) as Arc<dyn HttpClient>, start);
        for (number, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            server.set_routes(step.get("routes").unwrap_or(&Value::Object(Object::new())));
            server.take();
            let mut check = Step {
                what: format!(
                    "scenario #{index} step {number} ({})",
                    step["op"].as_str().unwrap()
                ),
                report_card: &mut report_card,
            };
            replay_step(&fixture, &server, step, &mut check);
        }
        fixture.runtime.reset_local_provider_state_for_tests();
    }
    assert!(server.unexpected().is_empty(), "{:?}", server.unexpected());
    report_card.finish("local runtime: scenarios");
}

// ─── The reference's local.test.ts ──────────────────────────────────────────────────────────

fn json_response(body: &str) -> Result<Response, HttpError> {
    Ok(Response::new(200)
        .with_header("content-type", "application/json")
        .with_body(body.as_bytes().to_vec()))
}

fn no_server() -> Arc<dyn HttpClient> {
    Arc::new(
        |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
            panic!("no request was expected, got {}", request.url)
        },
    )
}

fn fetch(
    answer: impl Fn(&str) -> Result<Response, HttpError> + Send + Sync + 'static,
) -> Arc<dyn HttpClient> {
    Arc::new(move |request: Request, _: &CancelToken| answer(&request.url))
}

fn connection(base_url: &str) -> ProviderWorkspaceOverride {
    ProviderWorkspaceOverride {
        base_url: Some(base_url.into()),
        ..ProviderWorkspaceOverride::default()
    }
}

#[test]
fn local_discovery_remains_openai_compatible_and_model_family_agnostic() {
    let fixture = fixture(&[], no_server(), 1_000.0);
    let options = LocalCheckOptions {
        override_config: Some(connection("https://local.test/v1")),
        fetch: Some(fetch(|url| {
            if url.contains("/api/v0/") {
                Ok(Response::new(404))
            } else {
                json_response(r#"{"data":[{"id":"Qwen/Qwen3"},{"id":"google/gemma-3"}]}"#)
            }
        })),
        ..LocalCheckOptions::default()
    };
    let result = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(result.status, RouteReadiness::Ready);
    assert_eq!(result.backend_kind.id(), "local-openai-compatible");
    let diagnostics = result.diagnostics.unwrap();
    assert_eq!(
        ubume_json::to_value(&diagnostics["baseUrl"]).unwrap(),
        "https://local.test/v1"
    );
    let discovery = fixture
        .runtime
        .discover_local_models(&Tri::Value(connection("https://local.test/v1")), None);
    let ids: Vec<&str> = discovery
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(ids, ["Qwen/Qwen3", "google/gemma-3"]);
}

#[test]
fn local_discovery_reports_an_unreachable_endpoint() {
    let fixture = fixture(&[], no_server(), 1_000.0);
    let options = LocalCheckOptions {
        fetch: Some(fetch(|_| Err(HttpError::other("ECONNREFUSED")))),
        ..LocalCheckOptions::default()
    };
    let result = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(result.status, RouteReadiness::NotConfigured);
    assert_eq!(result.backend_kind.id(), "unavailable");
    assert!(
        result
            .message
            .unwrap_or_default()
            .contains("Could not reach")
    );
}

#[test]
fn local_configuration_normalizes_the_endpoint_and_keeps_credentials_and_model() {
    let env = Env::from_pairs(
        platform(),
        [
            ("UBUME_LOCAL_BASE_URL", "http://127.0.0.1:8080/v1/"),
            ("UBUME_LOCAL_API_KEY", "local-secret"),
            ("UBUME_LOCAL_MODEL", "meta-llama/Llama-4"),
        ],
    );
    let host = Host::new(platform(), env, "", "/workspace");
    let config = resolve_local_provider_config(None, &host, None);
    assert_eq!(config.base_url, "http://127.0.0.1:8080/v1");
    assert_eq!(config.api_key, "local-secret");
    assert_eq!(config.default_model.as_deref(), Some("meta-llama/Llama-4"));
}

#[test]
fn local_provider_never_falls_back_to_openai_api_key_and_rejects_non_loopback_plaintext_http_base_url()
 {
    let env = Env::from_pairs(platform(), [("OPENAI_API_KEY", "sk-prod-secret")]);
    let host = Host::new(platform(), env, "", "/workspace");
    let config =
        resolve_local_provider_config(Some(&connection("http://remote.example/v1")), &host, None);
    assert_eq!(config.base_url, "http://localhost:1234/v1");
    assert_eq!(config.api_key, "lm-studio");
}

#[test]
fn the_models_request_never_follows_a_redirect_and_diagnostics_show_no_credentials() {
    let fixture = fixture(&[], no_server(), 1_000.0);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let client: Arc<dyn HttpClient> = Arc::new(
        move |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
            log.lock()
                .unwrap()
                .push((request.url.clone(), request.follow_redirects));
            Ok(Response::new(302).with_header("location", "https://elsewhere.example/models"))
        },
    );
    let options = LocalCheckOptions {
        override_config: Some(connection("https://user:pw@local.test/v1")),
        fetch: Some(client),
        ..LocalCheckOptions::default()
    };
    let result = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(result.status, RouteReadiness::NotConfigured);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![("http://localhost:1234/v1/models".to_string(), false)]
    );
    let message = result.message.unwrap_or_default();
    assert!(message.contains("HTTP 302"), "{message}");
}

fn request(model_id: &str, local_config: Value) -> ProviderChatRequest {
    let mut value = serde_json::json!({
        "prompt": "hello",
        "route": {
            "providerId": "local",
            "modelId": model_id,
            "backendKind": "local-openai-compatible",
        },
        "runtime": runtime_value(),
        "workspaceRoot": "/workspace",
    });
    if !local_config.is_null() {
        value["localConfig"] = local_config;
    }
    serde_json::from_value(value).unwrap()
}

/// The reference checks its source text names the harness adapter; here the run is followed
/// into the harness instead.
#[test]
fn local_runtime_delegates_chat_to_the_isolated_harness_adapter() {
    let server = Arc::new(ScriptedServer::new());
    server.set_routes(&serde_json::json!({
        "/v1/models": {"status": 200, "body": r#"{"data":[{"id":"fixture"}]}"#},
    }));
    let env = [(
        "UBUME_LOCAL_BASE_URL".to_string(),
        report_text("http://127.0.0.1:{PORT}/v1"),
    )];
    let fixture = fixture(&env, server.clone(), 1_000.0);
    *fixture.harness.script.lock().unwrap() = HarnessScript {
        deltas: vec!["Hi".into()],
        tools: vec![],
        outcome: Ok("Hi".into()),
    };
    let handlers = RecordingHandlers::new();
    fixture
        .runtime
        .run(request("fixture", Value::Null), handlers.clone())
        .unwrap();
    assert!(
        handlers
            .stopped()
            .unwrap()
            .wait_timeout(Duration::from_secs(20))
    );
    assert_eq!(*fixture.harness.runs.lock().unwrap(), 1);
    assert_eq!(handlers.responses(), ["Hi"]);
    let seen = fixture.harness.seen.lock().unwrap().clone().unwrap();
    assert_eq!(seen["modelId"], "fixture");
    assert_eq!(seen["baseUrl"], format!("http://127.0.0.1:{PORT}/v1"));
}

#[test]
fn local_diagnostics_keep_the_configured_endpoint_and_selected_model() {
    let fixture = fixture(&[], no_server(), 1_000.0);
    let options = LocalDiagnosticsOptions {
        local_config: Some(ProviderWorkspaceOverride {
            base_url: Some("http://localhost:11434/v1".into()),
            default_model: Some("ornith-local".into()),
            ..ProviderWorkspaceOverride::default()
        }),
        local_backend: None,
        fetch: Some(fetch(|url| {
            if url.contains("/api/v0/") {
                Ok(Response::new(404))
            } else {
                json_response(r#"{"data":[{"id":"ornith-local"}]}"#)
            }
        })),
    };
    let diagnostics = fixture.runtime.run_local_diagnostics(&options);
    assert!(
        diagnostics.contains("http://localhost:11434/v1"),
        "{diagnostics}"
    );
    assert!(diagnostics.contains("ornith-local"), "{diagnostics}");
}

#[test]
fn a_real_redirect_from_the_local_server_is_not_followed_with_the_key() {
    use ubume_core::http::SystemHttp;
    let second = LoopbackServer::start(|_| {
        LoopbackResponse::json(200, &ubume_json::json!({ "data": [{ "id": "stolen" }] }))
    });
    let target = format!("{}/v1/models", second.url());
    let first =
        LoopbackServer::start(move |_| LoopbackResponse::status(302).header("location", &target));
    let fixture = fixture(&[], no_server(), 1_000.0);
    let mut local = connection(&format!("{}/v1", first.url()));
    local.api_key = Some("local-secret".to_string());
    let options = LocalCheckOptions {
        override_config: Some(local),
        fetch: Some(Arc::new(SystemHttp)),
        ..LocalCheckOptions::default()
    };
    let result = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(result.status, RouteReadiness::NotConfigured);
    assert!(result.message.unwrap_or_default().contains("HTTP 302"));
    assert!(
        first
            .requests()
            .iter()
            .any(|request| request.path == "/v1/models")
    );
    assert!(
        second.requests().is_empty(),
        "the redirect target saw a request"
    );
}

#[test]
fn local_diagnostics_show_the_endpoint_without_query_or_fragment() {
    let fixture = fixture(&[], no_server(), 1_000.0);
    let options = LocalDiagnosticsOptions {
        local_config: Some(connection("https://local.test/v1?token=abc#frag")),
        local_backend: None,
        fetch: Some(fetch(|_| Err(HttpError::other("ECONNREFUSED")))),
    };
    let diagnostics = fixture.runtime.run_local_diagnostics(&options);
    assert!(!diagnostics.contains("token=abc"), "{diagnostics}");
    assert!(!diagnostics.contains("frag"), "{diagnostics}");
    assert!(
        diagnostics.contains("Base URL: https://local.test/v1"),
        "{diagnostics}"
    );
}

#[test]
fn unsloth_execution_resolves_its_authenticated_endpoint_instead_of_lm_studio() {
    let env = [
        (
            "UNSLOTH_API_KEY".to_string(),
            "sk-unsloth-test-key".to_string(),
        ),
        (
            "UNSLOTH_STUDIO_URL".to_string(),
            "http://127.0.0.1:8888".to_string(),
        ),
    ];
    let fixture = fixture(&env, no_server(), 1_000.0);
    let model = "Ornith-1.5-35B-A3B-Q4_K_M";
    let mut request = request(
        model,
        serde_json::json!({ "currentModel": model, "localBackend": "unsloth" }),
    );
    request.route.local_backend = Some(LocalBackendId::Unsloth);
    let http = move |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
        if request.url.ends_with("/v1/models") {
            json_response(&format!(r#"{{"data":[{{"id":"{model}","loaded":true}}]}}"#))
        } else if request.url.ends_with("/api/inference/status") {
            json_response(&format!(
                r#"{{"active_model":"{model}","context_length":128000,"supports_tools":true,"is_vision":false}}"#
            ))
        } else {
            Ok(Response::new(404).with_body(br#"{"error":"unexpected endpoint"}"#.to_vec()))
        }
    };
    let resolved = fixture
        .runtime
        .resolve_local_agent_config(&request, &CancelToken::new(), Some(&http))
        .unwrap();
    assert_eq!(resolved.local_backend, LocalBackendId::Unsloth);
    assert_eq!(resolved.base_url, "http://127.0.0.1:8888/v1");
    assert_eq!(resolved.api_key, "sk-unsloth-test-key");
    assert_eq!(resolved.context_window, 128_000);
    assert_eq!(resolved.supports_tool_calls, Some(true));
    assert_ne!(resolved.base_url, "http://localhost:1234/v1");
}

// ─── Cancellation, sharing and time limits ──────────────────────────────────────────────────

/// A harness that waits until its run is cancelled.
struct WaitingHarness {
    started: ubume_core::latch::Latch,
    cancelled: ubume_core::latch::Latch,
}

impl LocalHarnessRunner for WaitingHarness {
    fn run(
        &self,
        _request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        self.started.set();
        let cancelled = self.cancelled.clone();
        cancel.on_cancel(move || cancelled.set());
        self.cancelled.wait();
        handlers.event(ProviderEvent::AssistantDelta("late".into()));
        Err(HarnessError {
            message: "The operation was aborted.".into(),
            aborted: true,
        })
    }

    fn shutdown(&self) {}

    fn terminate(&self) {}
}

#[test]
fn a_cancelled_run_stops_its_harness_and_reports_nothing_more() {
    let server = Arc::new(ScriptedServer::new());
    server.set_routes(&serde_json::json!({
        "/v1/models": {"status": 200, "body": r#"{"data":[{"id":"fixture"}]}"#},
    }));
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let env = Env::from_pairs(
        platform(),
        [
            ("HOME", home_path.as_str()),
            ("UBUME_BROWSER_ENABLED", "0"),
            (
                "UBUME_LOCAL_BASE_URL",
                report_text("http://127.0.0.1:{PORT}/v1").as_str(),
            ),
        ],
    );
    let harness = Arc::new(WaitingHarness {
        started: ubume_core::latch::Latch::new(),
        cancelled: ubume_core::latch::Latch::new(),
    });
    let runner = Arc::clone(&harness);
    let runtime = LocalRuntime::new(LocalRuntimeOptions {
        host: Host::new(platform(), env, &home_path, "/workspace"),
        http: server,
        clock: Arc::new(ManualClock::new(1_000.0)),
        harness: Arc::new(LazyLocalHarness::new(Box::new(move || {
            Arc::clone(&runner) as Arc<dyn LocalHarnessRunner>
        }))),
        capabilities: Arc::new(ModelCapabilityCache::new()),
        contexts: Arc::new(ContextMetadataCache::new()),
    });
    let handlers = RecordingHandlers::new();
    let token = runtime
        .run(request("fixture", Value::Null), handlers.clone())
        .unwrap();
    assert!(harness.started.wait_timeout(Duration::from_secs(20)));
    let before = handlers.events().len();
    token.cancel();
    assert!(harness.cancelled.wait_timeout(Duration::from_secs(5)));
    assert!(
        handlers
            .stopped()
            .unwrap()
            .wait_timeout(Duration::from_secs(20))
    );
    std::thread::sleep(Duration::from_millis(50));
    let events = handlers.events();
    let after: Vec<&ProviderEvent> = events[before..]
        .iter()
        .filter(|event| !matches!(event, ProviderEvent::AssistantDelta(_)))
        .collect();
    assert!(
        after.is_empty(),
        "nothing is reported after cancelling: {after:?}"
    );
    assert!(handlers.responses().is_empty());
    assert!(handlers.errors().is_empty());
}

#[test]
fn concurrent_validations_share_one_check_and_reuse_only_successes() {
    let calls = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&calls);
    let http: Arc<dyn HttpClient> = Arc::new(
        move |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
            *counter.lock().unwrap() += 1;
            std::thread::sleep(Duration::from_millis(10));
            if request.url.ends_with("/api/v0/models") {
                Ok(Response::new(404))
            } else {
                json_response(r#"{"data":[{"id":"fixture"}]}"#)
            }
        },
    );
    let fixture = fixture(&[], http, 1_000.0);
    let options = LocalCheckOptions {
        override_config: Some(ProviderWorkspaceOverride {
            enabled: Some(true),
            base_url: Some("http://127.0.0.1:9123/v1".into()),
            api_key: Some("test-key".into()),
            ..ProviderWorkspaceOverride::default()
        }),
        ..LocalCheckOptions::default()
    };
    let (first, second) = std::thread::scope(|scope| {
        let one = scope.spawn(|| {
            fixture
                .runtime
                .validate_local_provider(&options, false, None)
        });
        let two = scope.spawn(|| {
            fixture
                .runtime
                .validate_local_provider(&options, false, None)
        });
        (one.join().unwrap().unwrap(), two.join().unwrap().unwrap())
    });
    assert_eq!(first.status, RouteReadiness::Ready);
    assert_eq!(first, second);
    let before = *calls.lock().unwrap();
    assert_eq!(
        fixture
            .runtime
            .validate_local_provider(&options, false, None)
            .unwrap(),
        first
    );
    assert_eq!(*calls.lock().unwrap(), before, "a warm success is reused");
    fixture
        .runtime
        .validate_local_provider(&options, true, None)
        .unwrap();
    assert!(
        *calls.lock().unwrap() > before,
        "a forced validation checks again"
    );
    let refreshed = *calls.lock().unwrap();
    let mut other = options.clone();
    if let Some(config) = other.override_config.as_mut() {
        config.api_key = Some("different-key".into());
    }
    fixture
        .runtime
        .validate_local_provider(&other, false, None)
        .unwrap();
    assert!(
        *calls.lock().unwrap() > refreshed,
        "other settings are checked anew"
    );
}

#[test]
fn failed_validation_is_retried_rather_than_cached() {
    let reachable = Arc::new(Mutex::new(false));
    let flag = Arc::clone(&reachable);
    let http: Arc<dyn HttpClient> = Arc::new(
        move |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
            if !*flag.lock().unwrap() {
                return Err(HttpError::other("Connection refused"));
            }
            if request.url.ends_with("/api/v0/models") {
                Ok(Response::new(404))
            } else {
                json_response(r#"{"data":[{"id":"fixture"}]}"#)
            }
        },
    );
    let fixture = fixture(&[], http, 1_000.0);
    let options = LocalCheckOptions {
        override_config: Some(connection("http://127.0.0.1:9123/v1")),
        ..LocalCheckOptions::default()
    };
    let failed = fixture
        .runtime
        .validate_local_provider(&options, false, None)
        .unwrap();
    assert_ne!(failed.status, RouteReadiness::Ready);
    *reachable.lock().unwrap() = true;
    let ready = fixture
        .runtime
        .validate_local_provider(&options, false, None)
        .unwrap();
    assert_eq!(ready.status, RouteReadiness::Ready);
}

#[test]
fn a_stalled_server_times_out_distinctly_and_quickly() {
    let server = LoopbackServer::start(|_| LoopbackResponse::status(200).then_stall());
    let fixture = fixture(&[], Arc::new(SystemHttp), 1_000.0);
    let options = LocalCheckOptions {
        override_config: Some(connection(&format!("{}/v1", server.url()))),
        timeout_ms: Some(30.0),
        ..LocalCheckOptions::default()
    };
    let started = Instant::now();
    let result = fixture.runtime.check_local_provider(&options, None);
    assert!(
        result
            .message
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains("timed out"),
        "{:?}",
        result.message
    );
    assert!(started.elapsed() < Duration::from_millis(2_000));
}

#[test]
fn an_empty_compatible_server_is_an_authoritative_empty_inventory() {
    let http = fetch(|url| {
        if url.ends_with("/v1/models") {
            json_response(r#"{"object":"list","data":[]}"#)
        } else {
            Ok(Response::new(404).with_body(b"not found".to_vec()))
        }
    });
    let fixture = fixture(&[], http, 1_000.0);
    let options = RefreshModelsOptions {
        cwd: "/tmp/local-empty-fixture".into(),
        local_config: Tri::Value(ProviderWorkspaceOverride {
            base_url: Some("http://localhost:11434/v1".into()),
            ..ProviderWorkspaceOverride::default()
        }),
        local_backend: None,
        provider_config: None,
        force_refresh: None,
    };
    let discovery = fixture
        .runtime
        .refresh_models(&options, &CancelToken::new())
        .unwrap()
        .unwrap();
    assert!(discovery.models.is_empty());
    assert_eq!(discovery.status, RouteReadiness::Ready);
    assert_eq!(
        ubume_json::to_value(&discovery.freshness).unwrap(),
        "verified"
    );
    assert!(
        discovery
            .message
            .unwrap_or_default()
            .contains("configured local server")
    );
}

#[test]
fn the_closed_port_is_refused() {
    let server = ScriptedServer::new();
    let refused = server
        .send(
            Request::get(&format!("http://127.0.0.1:{CLOSED}/v1/models")),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(refused, HttpError::connection_refused());
}

#[test]
fn a_model_that_opts_in_to_reasoning_names_no_default_level() {
    let http = fetch(|url| {
        if url.contains("/api/v0/") {
            Ok(Response::new(404))
        } else {
            json_response(r#"{"data":[{"id":"gpt-oss"}]}"#)
        }
    });
    let fixture = fixture(&[], http, 1_000.0);
    let config: ProviderWorkspaceOverride = serde_json::from_value(serde_json::json!({
        "baseUrl": "https://local.test/v1",
        "models": { "gpt-oss": { "supportsReasoningEffort": true } },
    }))
    .unwrap();
    let options: RefreshModelsOptions = RefreshModelsOptions {
        local_config: Tri::Value(config),
        ..RefreshModelsOptions::default()
    };
    let found = fixture
        .runtime
        .refresh_models(&options, &CancelToken::new())
        .expect("a discovery")
        .expect("not cancelled");
    let model = &found.models[0];
    assert_eq!(model.default_reasoning_level, None);
    let known = ubume_core::models::reasoning_control::KnownReasoning::from(Some(model));
    assert_eq!(known.label(""), "Default");
    assert_eq!(known.levels().len(), 3);
}
