//! The reference's own cases for the Local runtime outside `local.test.ts`
//! (`localConnections.test.ts`, `unslothDiscovery.test.ts` and
//! `localSelectionIsolation.test.ts`): exact-model routing, connection identity and
//! connection-scoped discovery, shared and cancelled validations, catalogue refreshes of
//! several connections, one cancellable generation per selection; and checks over real HTTP
//! and with a real harness child.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::http::{HttpClient, HttpError, Request, Response, SystemHttp};
use ubume_core::latch::Latch;
use ubume_core::models::model_catalog::{CatalogContext, ModelCatalog, provider_connection_key};
use ubume_core::models::selection_coordinator::SelectionCoordinator;
use ubume_core::provider_launcher::types::{
    LocalBackendId, LocalBackendSettings, ProviderId, ProviderWorkspaceConfig,
    ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::capability_profile::{
    ModelCapabilityCache, ResolveModelCapabilityProfileOptions,
};
use ubume_core::provider_runtime::context_metadata::{
    ContextMetadataCache, ResolveModelContextLengthOptions,
};
use ubume_core::provider_runtime::local::{
    LocalCheckOptions, LocalRuntime, LocalRuntimeOptions, resolve_local_provider_config,
};
use ubume_core::provider_runtime::local_backends::{
    RequestLimits, UnslothConnectionOptions, fetch_lm_studio_model_info, fetch_lm_studio_models,
    resolve_unsloth_connection,
};
use ubume_core::provider_runtime::local_harness::lazy_runtime::LazyLocalHarness;
use ubume_core::provider_runtime::local_harness::messages::HarnessError;
use ubume_core::provider_runtime::local_harness::runtime::LocalHarnessRunner;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, ProviderBackendKind, ProviderChatRequest, ProviderModelDiscoveryResult,
    ProviderRouteValidationResult, ProviderRuntime, RefreshModelsOptions, RouteReadiness,
};
use ubume_core::providers::types::SharedRunHandlers;
use ubume_json::{Tri, Value, json};
use ubume_testkit::{LoopbackRequest, LoopbackResponse, LoopbackServer};

// ─── Fixtures ───────────────────────────────────────────────────────────────────────────────

/// A harness that must not be reached.
struct NoHarness;

impl LocalHarnessRunner for NoHarness {
    fn run(
        &self,
        _request: ProviderChatRequest,
        _handlers: SharedRunHandlers,
        _cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        panic!("these cases never run the harness")
    }

    fn shutdown(&self) {}

    fn terminate(&self) {}
}

struct Fixture {
    runtime: LocalRuntime,
    host: Host,
    _home: tempfile::TempDir,
}

fn platform() -> Platform {
    Platform::current()
}

/// A runtime over an empty home folder with browser tools off, `env` on top, a clock that
/// never moves, and `http` for every request.
fn fixture(env: &[(&str, &str)], http: Arc<dyn HttpClient>) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let mut pairs: Vec<(String, String)> = vec![
        ("HOME".into(), home_path.clone()),
        ("USERPROFILE".into(), home_path.clone()),
        ("UBUME_BROWSER_ENABLED".into(), "0".into()),
    ];
    pairs.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let host = Host::new(
        platform(),
        Env::from_pairs(platform(), pairs),
        &home_path,
        "/workspace",
    );
    let runtime = LocalRuntime::new(LocalRuntimeOptions {
        host: host.clone(),
        http,
        clock: Arc::new(ManualClock::new(1_000_000.0)) as Arc<dyn Clock>,
        harness: Arc::new(LazyLocalHarness::new(Box::new(|| {
            Arc::new(NoHarness) as Arc<dyn LocalHarnessRunner>
        }))),
        capabilities: Arc::new(ModelCapabilityCache::new()),
        contexts: Arc::new(ContextMetadataCache::new()),
    });
    Fixture {
        runtime,
        host,
        _home: home,
    }
}

fn no_server() -> Arc<dyn HttpClient> {
    Arc::new(
        |request: Request, _: &CancelToken| -> Result<Response, HttpError> {
            panic!("no request was expected, got {}", request.url)
        },
    )
}

fn overrides(value: Value) -> ProviderWorkspaceOverride {
    serde_json::from_value(value).unwrap()
}

/// Unsloth settings for a server at `host`, with a key so no identity proof is needed.
fn settings(host: &str) -> ProviderWorkspaceOverride {
    overrides(json!({
        "localBackend": "unsloth",
        "baseUrl": format!("{}://{host}/v1", if host.starts_with("localhost") { "http" } else { "https" }),
        "apiKey": "synthetic-token",
    }))
}

/// Studio's live status with `id` loaded, serving and active.
fn status(id: &str) -> Result<Response, HttpError> {
    Ok(Response::json_value(&json!({
        "active_model": id,
        "loaded": [id],
        "serving": [id],
        "loading": [],
        "context_length": 8192,
    })))
}

fn json_body(value: &Value) -> Result<Response, HttpError> {
    Ok(Response::json_value(value))
}

fn runtime_value() -> Value {
    ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        platform(),
    ))
    .unwrap()
}

fn chat_request(route: Value, local_config: Value) -> ProviderChatRequest {
    serde_json::from_value(json!({
        "prompt": "hello",
        "route": route,
        "workspaceRoot": "/workspace",
        "runtime": runtime_value(),
        "localConfig": local_config,
    }))
    .unwrap()
}

fn check(
    fixture: &Fixture,
    settings: &ProviderWorkspaceOverride,
    http: Arc<dyn HttpClient>,
) -> ProviderRouteValidationResult {
    let options = LocalCheckOptions {
        override_config: Some(settings.clone()),
        local_backend: settings.local_backend,
        fetch: Some(http),
        timeout_ms: None,
    };
    fixture.runtime.check_local_provider(&options, None)
}

fn discovered_ids(fixture: &Fixture, settings: &ProviderWorkspaceOverride) -> Vec<String> {
    fixture
        .runtime
        .discover_local_models(&Tri::Value(settings.clone()), settings.local_backend)
        .models
        .into_iter()
        .map(|model| model.model_id)
        .collect()
}

fn diagnostic<'a>(result: &'a ProviderRouteValidationResult, key: &str) -> Option<&'a str> {
    match result.diagnostics.as_ref()?.get(key)? {
        DiagnosticValue::Text(text) => Some(text),
        _ => None,
    }
}

/// The state the provider picker shows for a validation, as the app classifies it.
fn picker_state(result: &ProviderRouteValidationResult) -> &'static str {
    let message = result.message.clone().unwrap_or_default().to_lowercase();
    let endpoint = diagnostic(result, "endpointCheckResult");
    if result.status == RouteReadiness::Ready {
        "ready"
    } else if endpoint == Some("loading") {
        "loading"
    } else if endpoint == Some("no-models")
        || message.contains("no model is loaded")
        || message.contains("no models were returned")
    {
        "no-model"
    } else if message.contains("timed out") {
        "timeout"
    } else {
        "other"
    }
}

/// Waits up to ten seconds for `condition`.
fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Paths a loopback server was asked for, without their queries.
fn paths(server: &LoopbackServer) -> Vec<String> {
    server
        .requests()
        .into_iter()
        .map(|request| request.path.split('?').next().unwrap_or("").to_string())
        .collect()
}

/// The reference sends these requests with `redirect: "manual"`: only the configured server may
/// see the key and answer for its models.
#[test]
fn a_server_that_redirects_its_management_requests_is_not_followed() {
    let target = LoopbackServer::start(|_: &LoopbackRequest| {
        LoopbackResponse::json(
            200,
            &json!({
                "active_model": "other",
                "data": [{ "id": "other", "state": "loaded" }],
                "models": [{ "key": "other", "type": "llm", "loaded_instances": [{ "id": "other" }] }],
            }),
        )
    });
    let elsewhere = target.url().to_string();
    let server = LoopbackServer::start(move |request: &LoopbackRequest| {
        LoopbackResponse::status(302).header("location", &format!("{elsewhere}{}", request.path))
    });
    let cancel = CancelToken::new();
    let limits = || RequestLimits::with_timeout(&cancel, Duration::from_secs(10));
    let api_root = format!("{}/api/v0", server.url());
    let key = Some("fixture-key");
    assert!(matches!(
        fetch_lm_studio_models(&SystemHttp, &api_root, key, true, limits()),
        Ok(None)
    ));
    assert!(fetch_lm_studio_model_info(&SystemHttp, &api_root, "other", key, limits()).is_none());
    let mut options = UnslothConnectionOptions::new(Env::default(), platform());
    options.base_url = Some(server.url().to_string());
    options.api_key = Some("fixture-key".to_string());
    let refused = resolve_unsloth_connection(&SystemHttp, &options, limits());
    assert_eq!(
        refused.err().as_deref(),
        Some("Unsloth inference status returned HTTP 302.")
    );
    assert_eq!(server.requests().len(), 3);
    assert!(target.requests().is_empty());
}

// ─── localConnections.test.ts ───────────────────────────────────────────────────────────────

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

#[test]
fn an_exact_model_must_be_loaded_before_inference_even_in_a_cold_process() {
    let fixture = fixture(&[], no_server());
    let route = |model: &str| json!({ "providerId": "local", "modelId": model, "backendKind": "local-openai-compatible" });
    let local_config = json!({ "baseUrl": "https://local.test/v1" });
    let urls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&urls);
    let http = move |request: Request, _: &CancelToken| {
        assert_eq!(request.method, "GET");
        seen.lock().unwrap().push(request.url.clone());
        json_body(&modern())
    };
    let cancel = CancelToken::new();
    for model in ["not-loaded", "download-key"] {
        let request = chat_request(route(model), local_config.clone());
        let error = fixture
            .runtime
            .resolve_local_agent_config(&request, &cancel, Some(&http))
            .unwrap_err();
        assert!(
            error.contains("not available") || error.contains("not loaded"),
            "{error}"
        );
    }
    let request = chat_request(route("exact-instance"), local_config.clone());
    let resolved = fixture
        .runtime
        .resolve_local_agent_config(&request, &cancel, Some(&http))
        .unwrap();
    assert_eq!(resolved.model_id, "exact-instance");
    assert_eq!(resolved.context_window, 8192);
    assert_eq!(resolved.supports_tool_calls, Some(true));
    assert_eq!(
        *urls.lock().unwrap(),
        vec!["https://local.test/api/v1/models".to_string(); 3]
    );
    let listing: Arc<dyn HttpClient> = Arc::new(|request: Request, _: &CancelToken| {
        if request.url.contains("/api/") {
            json_body(&modern())
        } else {
            json_body(&json!({ "data": [{ "id": "download-key" }, { "id": "exact-instance" }] }))
        }
    });
    check(&fixture, &overrides(local_config.clone()), listing);
    let refuse = |_: Request, _: &CancelToken| -> Result<Response, HttpError> {
        panic!("a warm cache must not send another request for an unverified alias")
    };
    let request = chat_request(route("download-key"), local_config);
    let error = fixture
        .runtime
        .resolve_local_agent_config(&request, &cancel, Some(&refuse))
        .unwrap_err();
    assert!(error.contains("not loaded"), "{error}");
}

#[test]
fn backend_settings_and_inference_evidence_stay_independent_for_equal_model_ids() {
    let settings = overrides(json!({
        "localBackend": "lm-studio",
        "baseUrl": "https://old/v1",
        "apiKey": "old",
        "backends": { "unsloth": { "baseUrl": "https://unsloth/v1", "apiKey": "new" } },
    }));
    let host = Host::new(platform(), Env::new(platform()), "", "/workspace");
    assert_eq!(
        resolve_local_provider_config(Some(&settings), &host, Some(LocalBackendId::Unsloth))
            .base_url,
        "https://unsloth/v1"
    );
    assert_eq!(
        resolve_local_provider_config(Some(&settings), &host, Some(LocalBackendId::LmStudio))
            .base_url,
        "https://old/v1"
    );
    let capabilities = ModelCapabilityCache::new();
    let profile = |key: &str, tools: bool| {
        let raw = json!({ "supports_tool_calls": tools });
        capabilities
            .resolve(&ResolveModelCapabilityProfileOptions {
                provider_id: ProviderId::Local,
                model_id: "same",
                provider_config: None,
                raw_metadata: Some(&raw),
                connection_key: Some(key),
            })
            .supports_tool_calls
    };
    assert_eq!(profile("a", true), Some(true));
    assert_eq!(profile("b", false), Some(false));
    let contexts = ContextMetadataCache::new();
    for context in [32768u64, 4096] {
        let raw = json!({ "loaded_context_length": context });
        let found = contexts.resolve_cached(&ResolveModelContextLengthOptions {
            provider_id: ProviderId::Local,
            model_id: "same",
            provider_config: None,
            raw_metadata: Some(&raw),
            connection_key: Some("a"),
        });
        assert_eq!(found.context_length, Some(context));
    }
}

// ─── unslothDiscovery.test.ts ───────────────────────────────────────────────────────────────

#[test]
fn unsloth_readiness_reads_the_live_status_without_waiting_for_a_stalled_catalogue() {
    let live = Arc::new(Mutex::new(json!({
        "active_model": "small",
        "loaded": ["small"],
        "serving": ["small"],
        "supports_tools": true,
        "context_length": 8192,
        "loading": [],
    })));
    let server = {
        let live = Arc::clone(&live);
        LoopbackServer::start(move |request: &LoopbackRequest| {
            if request.path == "/v1/models" {
                return LoopbackResponse::status(200).then_stall();
            }
            assert_eq!(request.header("authorization"), Some("Bearer fixture-key"));
            LoopbackResponse::json(200, &live.lock().unwrap())
        })
    };
    let fixture = fixture(&[], Arc::new(SystemHttp));
    let settings = overrides(json!({
        "localBackend": "unsloth",
        "baseUrl": format!("{}/v1", server.url()),
        "apiKey": "fixture-key",
    }));
    let options = LocalCheckOptions {
        override_config: Some(settings.clone()),
        local_backend: Some(LocalBackendId::Unsloth),
        fetch: None,
        timeout_ms: Some(500.0),
    };
    let status_calls = || {
        paths(&server)
            .iter()
            .filter(|path| *path == "/api/inference/status")
            .count()
    };
    let loaded = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(loaded.status, RouteReadiness::Ready);
    assert_eq!(diagnostic(&loaded, "selectedModel"), Some("small"));
    assert_eq!(picker_state(&loaded), "ready");
    let discovery = fixture
        .runtime
        .discover_local_models(&Tri::Value(settings.clone()), Some(LocalBackendId::Unsloth));
    assert_eq!(
        discovery.models[0]
            .capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.tools),
        Some(true)
    );
    assert_eq!(status_calls(), 1, "the authenticated snapshot is reused");

    *live.lock().unwrap() =
        json!({ "active_model": "stale", "loaded": [], "serving": [], "loading": [] });
    let empty = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(empty.status, RouteReadiness::NotConfigured);
    assert_eq!(picker_state(&empty), "no-model");
    assert!(discovered_ids(&fixture, &settings).is_empty());

    *live.lock().unwrap() = json!({ "active_model": null, "loaded": [], "loading": ["small"] });
    let loading = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(picker_state(&loading), "loading");
    assert_eq!(
        loading.message.as_deref(),
        Some("Unsloth Studio is loading small. No model is ready yet.")
    );

    *live.lock().unwrap() = json!({ "active_model": "small", "loaded": ["small"], "loading": [] });
    let ready = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(ready.status, RouteReadiness::Ready);
    assert!(!paths(&server).contains(&"/v1/models".to_string()));
}

#[test]
fn a_slow_live_status_times_out_distinctly_and_a_later_probe_recovers() {
    let stalled = Arc::new(Mutex::new(true));
    let flag = Arc::clone(&stalled);
    let http: Arc<dyn HttpClient> = Arc::new(move |request: Request, cancel: &CancelToken| {
        if !*flag.lock().unwrap() {
            return json_body(&json!({ "active_model": null, "loaded": [], "loading": [] }));
        }
        let limit = request.timeout.expect("a check has a time limit");
        let ended = Latch::new();
        let wake = ended.clone();
        cancel.on_cancel(move || wake.set());
        if ended.wait_timeout(limit) {
            Err(HttpError::aborted())
        } else {
            Err(HttpError::timeout())
        }
    });
    let fixture = fixture(&[], no_server());
    let options = LocalCheckOptions {
        override_config: Some(overrides(json!({
            "localBackend": "unsloth",
            "baseUrl": "http://localhost:9988/v1",
            "apiKey": "test",
        }))),
        local_backend: Some(LocalBackendId::Unsloth),
        fetch: Some(http),
        timeout_ms: Some(20.0),
    };
    let started = Instant::now();
    let timed_out = fixture.runtime.check_local_provider(&options, None);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(picker_state(&timed_out), "timeout");
    assert_eq!(
        timed_out.message.as_deref(),
        Some(
            "Unsloth provider unavailable\nEndpoint: http://127.0.0.1:9988/v1\nStart Unsloth Studio and load a model.\nLocal backend check timed out."
        )
    );
    *stalled.lock().unwrap() = false;
    let recovered = fixture.runtime.check_local_provider(&options, None);
    assert_eq!(picker_state(&recovered), "no-model");
}

// ─── localSelectionIsolation.test.ts ────────────────────────────────────────────────────────

/// The saved Unsloth settings inside Local's settings.
fn saved_unsloth(local: &mut ProviderWorkspaceOverride) -> &mut LocalBackendSettings {
    local
        .backends
        .as_mut()
        .and_then(|backends| backends.get_mut(&LocalBackendId::Unsloth))
        .unwrap()
}

#[test]
fn a_local_connection_identity_ignores_model_preferences_other_backends_and_equal_urls() {
    let host = Host::new(platform(), Env::new(platform()), "", "/workspace");
    let config: ProviderWorkspaceConfig = serde_json::from_value(json!({
        "providers": {
            "local": {
                "localBackend": "lm-studio",
                "baseUrl": "https://lm.test/v1",
                "backends": { "unsloth": settings("localhost:8888") },
            },
        },
    }))
    .unwrap();
    let key = |config: &ProviderWorkspaceConfig, cwd: &str| {
        provider_connection_key(
            &host,
            ProviderId::Local,
            cwd,
            config,
            Some(LocalBackendId::Unsloth),
        )
    };
    let edit = |change: &dyn Fn(&mut ProviderWorkspaceOverride)| {
        let mut edited = config.clone();
        let providers = edited.providers.as_mut().unwrap();
        change(providers.get_mut(&ProviderId::Local).unwrap());
        edited
    };
    let base = key(&config, "/workspace");
    let model = edit(&|local| {
        let saved = saved_unsloth(local);
        saved.current_model = Some("another".to_string());
        saved.models =
            Some(serde_json::from_value(json!({ "another": { "contextLength": 4096 } })).unwrap());
    });
    assert_eq!(key(&model, "/workspace"), base);
    let other = edit(&|local| local.base_url = Some("https://lm-changed.test/v1".to_string()));
    assert_eq!(key(&other, "/workspace"), base);
    let alias = |local: &mut ProviderWorkspaceOverride| {
        saved_unsloth(local).base_url = Some("http://127.0.0.1:8888/v1/".to_string());
    };
    assert_eq!(key(&edit(&alias), "/workspace"), base);
    let rekeyed = edit(&|local| {
        alias(local);
        saved_unsloth(local).api_key = Some("changed".to_string());
    });
    assert_ne!(key(&rekeyed, "/workspace"), base);
    assert_ne!(key(&config, "/other-workspace"), base);
}

#[test]
fn late_discovery_keeps_both_inventories_and_cannot_replace_newer_evidence() {
    for same_endpoint in [false, true] {
        let fixture = fixture(&[], no_server());
        let entered = Latch::new();
        let gate = Latch::new();
        let older_settings = settings("older.test");
        let slow: Arc<dyn HttpClient> = {
            let (entered, gate) = (entered.clone(), gate.clone());
            Arc::new(move |_: Request, _: &CancelToken| {
                entered.set();
                gate.wait();
                status("older")
            })
        };
        std::thread::scope(|scope| {
            let older = scope.spawn(|| check(&fixture, &older_settings, slow));
            assert!(entered.wait_timeout(Duration::from_secs(10)));
            let newer_settings = settings(if same_endpoint {
                "older.test"
            } else {
                "newer.test"
            });
            let quick: Arc<dyn HttpClient> =
                Arc::new(|_: Request, _: &CancelToken| status("newer"));
            check(&fixture, &newer_settings, quick);
            gate.set();
            older.join().unwrap();
            assert_eq!(discovered_ids(&fixture, &newer_settings), ["newer"]);
            if !same_endpoint {
                assert_eq!(discovered_ids(&fixture, &older_settings), ["older"]);
            }
        });
    }
}

#[test]
fn an_aborted_validation_cannot_publish_over_valid_evidence() {
    let fixture = fixture(&[], no_server());
    let host_settings = settings("host.test");
    check(
        &fixture,
        &host_settings,
        Arc::new(|_: Request, _: &CancelToken| status("valid")),
    );
    let cancel = CancelToken::new();
    cancel.cancel();
    let options = LocalCheckOptions {
        override_config: Some(host_settings.clone()),
        local_backend: Some(LocalBackendId::Unsloth),
        fetch: Some(Arc::new(|_: Request, _: &CancelToken| status("obsolete"))),
        timeout_ms: None,
    };
    fixture
        .runtime
        .check_local_provider(&options, Some(&cancel));
    assert_eq!(discovered_ids(&fixture, &host_settings), ["valid"]);
}

#[test]
fn a_served_unsloth_model_stays_routable_when_another_is_active() {
    let fixture = fixture(&[], no_server());
    let mut local_config = ubume_json::to_value(&settings("host.test")).unwrap();
    local_config["models"] =
        json!({ "second": { "contextLength": 24576, "supportsToolCalls": true } });
    let request = chat_request(
        json!({
            "providerId": "local",
            "localBackend": "unsloth",
            "modelId": "second",
            "backendKind": "local-openai-compatible",
        }),
        local_config,
    );
    let http = |_: Request, _: &CancelToken| {
        json_body(&json!({
            "active_model": "first",
            "loaded": ["first", "second"],
            "serving": ["first", "second"],
            "loading": [],
            "context_length": 8192,
            "supports_tools": false,
        }))
    };
    let resolved = fixture
        .runtime
        .resolve_local_agent_config(&request, &CancelToken::new(), Some(&http))
        .unwrap();
    assert_eq!(resolved.model_id, "second");
    assert_eq!(resolved.context_window, 24576);
    assert_eq!(resolved.supports_tool_calls, Some(true));
}

/// The Local runtime with its catalogue refresh replaced by a fixed one-model answer.
struct FixedRefresh {
    inner: LocalRuntime,
    model: &'static str,
}

impl ProviderRuntime for FixedRefresh {
    fn provider_id(&self) -> ProviderId {
        self.inner.provider_id()
    }
    fn label(&self) -> String {
        self.inner.label()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.inner.backend_kind()
    }
    fn route_available(&self) -> bool {
        self.inner.route_available()
    }
    fn route_status(&self) -> String {
        self.inner.route_status()
    }
    fn launch_available(&self) -> bool {
        self.inner.launch_available()
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.inner.discover_models()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some(Ok(serde_json::from_value(json!({
            "providerId": "local",
            "status": "ready",
            "backendKind": "local-openai-compatible",
            "models": [{
                "id": self.model,
                "modelId": self.model,
                "label": self.model,
                "description": null,
                "defaultReasoningLevel": null,
                "supportedReasoningLevels": null,
                "source": "discovered",
            }],
        }))
        .unwrap()))
    }
}

#[test]
fn a_catalog_refresh_of_another_local_connection_keeps_each_inventory() {
    let fixture = fixture(&[], no_server());
    let catalog = ModelCatalog::new(Arc::new(ManualClock::new(1_000_000.0)));
    let a = CatalogContext {
        local_backend: Some(LocalBackendId::LmStudio),
        provider_config: Some(overrides(json!({ "baseUrl": "https://lm.test/v1" }))),
        ..CatalogContext::new("/workspace")
    };
    let b = CatalogContext {
        local_backend: Some(LocalBackendId::Unsloth),
        provider_config: Some(settings("unsloth.test")),
        ..CatalogContext::new("/workspace")
    };
    for (context, model) in [(&a, "lm"), (&b, "unsloth")] {
        let runtime = Arc::new(FixedRefresh {
            inner: fixture.runtime.clone(),
            model,
        });
        catalog.refresh(runtime, &fixture.host, context);
    }
    let first = |context: &CatalogContext| {
        catalog
            .get_for_context(ProviderId::Local, &fixture.host, context)
            .map(|snapshot| snapshot.result().models[0].model_id.clone())
    };
    assert_eq!(first(&a).as_deref(), Some("lm"));
    assert_eq!(first(&b).as_deref(), Some("unsloth"));
    catalog.dispose();
}

#[test]
fn backend_discovery_model_picking_and_validation_share_one_cancellable_generation() {
    let mut coordinator = SelectionCoordinator::new(Arc::new(ManualClock::new(1_000_000.0)));
    let first = coordinator.begin_local(
        LocalBackendId::LmStudio,
        "lm",
        &ProviderWorkspaceOverride::default(),
    );
    let second =
        coordinator.begin_local(LocalBackendId::Unsloth, "unsloth", &settings("host.test"));
    assert!(first.signal().is_cancelled());
    let mut route = second.route();
    route.model_id = "second".to_string();
    coordinator.bind_local_model(&second, route);
    assert_eq!(
        coordinator
            .candidate
            .as_ref()
            .map(|candidate| candidate.id()),
        Some(second.id())
    );
    assert!(!coordinator.commit(&first));
    assert!(coordinator.commit(&second));
    coordinator.cancel();
    assert!(second.signal().is_cancelled());
}

/// A loopback server whose every answer waits for `gate`, counting requests and setting
/// `entered` on the first.
fn gated_server(entered: &Latch, gate: &Latch, answer: Value) -> LoopbackServer {
    let (entered, gate) = (entered.clone(), gate.clone());
    LoopbackServer::start(move |_: &LoopbackRequest| {
        entered.set();
        gate.wait();
        LoopbackResponse::json(200, &answer)
    })
}

#[test]
fn cancelling_one_selection_does_not_cancel_a_refresh_sharing_its_request() {
    let entered = Latch::new();
    let gate = Latch::new();
    let server = gated_server(
        &entered,
        &gate,
        json!({ "active_model": "shared", "loaded": ["shared"], "serving": ["shared"] }),
    );
    let fixture = fixture(&[], Arc::new(SystemHttp));
    let mut config = settings("unused.test");
    config.base_url = Some(format!("{}/v1", server.url()));
    let options = LocalCheckOptions {
        override_config: Some(config),
        ..LocalCheckOptions::default()
    };
    let cancel = CancelToken::new();
    std::thread::scope(|scope| {
        let cancelled = scope.spawn(|| {
            fixture
                .runtime
                .validate_local_provider(&options, false, Some(&cancel))
        });
        assert!(entered.wait_timeout(Duration::from_secs(10)));
        let refresh = scope.spawn(|| {
            fixture
                .runtime
                .validate_local_provider(&options, true, None)
        });
        // The refresh joins the request in flight before the selection gives up on it.
        std::thread::sleep(Duration::from_millis(250));
        cancel.cancel();
        assert!(
            cancelled.join().unwrap().is_err(),
            "the selection is cancelled"
        );
        gate.set();
        let result = refresh.join().unwrap().unwrap();
        assert_eq!(result.status, RouteReadiness::Ready);
        assert_eq!(
            result.discovery.unwrap().models[0].model_id,
            "shared",
            "the shared request finished"
        );
    });
    gate.set();
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn an_explicit_refresh_bypasses_a_warm_success_and_reports_authentication_changes() {
    let authorized = Arc::new(Mutex::new(true));
    let server = {
        let authorized = Arc::clone(&authorized);
        LoopbackServer::start(move |_: &LoopbackRequest| {
            if *authorized.lock().unwrap() {
                LoopbackResponse::json(
                    200,
                    &json!({ "active_model": "shared", "loaded": ["shared"], "serving": ["shared"] }),
                )
            } else {
                LoopbackResponse::json(401, &json!({ "error": "rejected" }))
            }
        })
    };
    let fixture = fixture(&[], Arc::new(SystemHttp));
    let mut config = settings("unused.test");
    config.base_url = Some(format!("{}/v1", server.url()));
    let options = LocalCheckOptions {
        override_config: Some(config),
        ..LocalCheckOptions::default()
    };
    let first = fixture
        .runtime
        .validate_local_provider(&options, false, None)
        .unwrap();
    assert_eq!(first.status, RouteReadiness::Ready);
    *authorized.lock().unwrap() = false;
    let refreshed = fixture
        .runtime
        .validate_local_provider(&options, true, None)
        .unwrap();
    assert_eq!(refreshed.status, RouteReadiness::NotConfigured);
    assert!(
        refreshed
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("authentication failed"),
        "{:?}",
        refreshed.message
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn selecting_unsloth_cancels_startup_lm_discovery_before_management_requests() {
    let entered = Latch::new();
    let gate = Latch::new();
    let lm = gated_server(&entered, &gate, json!({ "data": [{ "id": "old" }] }));
    let unsloth = LoopbackServer::start(|_: &LoopbackRequest| {
        LoopbackResponse::json(
            200,
            &json!({ "active_model": "new", "loaded": ["new"], "serving": ["new"] }),
        )
    });
    let fixture = fixture(&[], Arc::new(SystemHttp));
    let runtime: Arc<dyn ProviderRuntime> = Arc::new(fixture.runtime.clone());
    let catalog = ModelCatalog::new(Arc::new(ManualClock::new(1_000_000.0)));
    let old_context = CatalogContext {
        local_backend: Some(LocalBackendId::LmStudio),
        local_config: Tri::Value(overrides(json!({ "baseUrl": format!("{}/v1", lm.url()) }))),
        ..CatalogContext::new("/workspace")
    };
    let old = catalog.start_refresh(Arc::clone(&runtime), &fixture.host, &old_context);
    assert!(entered.wait_timeout(Duration::from_secs(10)));
    let mut target_settings = settings("unused.test");
    target_settings.base_url = Some(format!("{}/v1", unsloth.url()));
    let target = CatalogContext {
        local_backend: Some(LocalBackendId::Unsloth),
        local_config: Tri::Value(target_settings),
        ..CatalogContext::new("/workspace")
    };
    catalog.cancel_pending(ProviderId::Local, &fixture.host, Some(&target));
    let selected = catalog.refresh(Arc::clone(&runtime), &fixture.host, &target);
    gate.set();
    old.wait();
    assert_eq!(selected.result().models[0].model_id, "new");
    assert_eq!(paths(&unsloth), ["/api/inference/status"]);
    assert_eq!(paths(&lm), ["/v1/models"]);
    catalog.dispose();
}

// ─── Over real HTTP ─────────────────────────────────────────────────────────────────────────

#[test]
fn an_lm_studio_check_over_http_sends_the_reference_requests() {
    let server = LoopbackServer::start(|request: &LoopbackRequest| match request.path.as_str() {
        "/v1/models" => {
            LoopbackResponse::json(200, &json!({ "data": [{ "id": "qwen/qwen3-8b" }] }))
        }
        "/api/v1/models" => LoopbackResponse::text(404, "missing"),
        _ => LoopbackResponse::json(
            200,
            &json!({ "data": [{ "id": "qwen/qwen3-8b", "state": "loaded", "loaded_context_length": 4096 }] }),
        ),
    });
    let fixture = fixture(&[], Arc::new(SystemHttp));
    // A blank key falls back to LM Studio's own placeholder key.
    for (key, authorization) in [
        ("token", "Bearer token"),
        ("  ", "Bearer lm-studio"),
        ("", "Bearer lm-studio"),
    ] {
        let options = LocalCheckOptions {
            override_config: Some(overrides(json!({
                "baseUrl": format!("{}/v1/", server.url()),
                "apiKey": key,
            }))),
            ..LocalCheckOptions::default()
        };
        let before = server.requests().len();
        let result = fixture.runtime.check_local_provider(&options, None);
        assert_eq!(result.status, RouteReadiness::Ready, "{:?}", result.message);
        assert_eq!(
            diagnostic(&result, "contextRawField"),
            Some("loaded_context_length")
        );
        let sent: Vec<(String, String, Option<String>)> = server.requests()[before..]
            .iter()
            .map(|request| {
                (
                    request.method.clone(),
                    request.path.clone(),
                    request.header("authorization").map(str::to_string),
                )
            })
            .collect();
        let token = Some(authorization.to_string());
        assert_eq!(
            sent,
            [
                ("GET".into(), "/v1/models".into(), token.clone()),
                ("GET".into(), "/api/v1/models".into(), token.clone()),
                ("GET".into(), "/api/v0/models".into(), token),
            ],
            "key {key:?}"
        );
        for request in &server.requests()[before..] {
            assert!(request.body.is_empty());
            assert_eq!(request.header("content-type"), None);
        }
    }
}

#[test]
fn failed_lm_studio_checks_over_http_say_what_went_wrong() {
    let long = format!("\u{1b}[31mbroken\u{1b}[0m {}", "x".repeat(400));
    let cases: Vec<(&str, LoopbackResponse, String)> = vec![
        (
            "status",
            LoopbackResponse::text(503, &long),
            format!(
                "Local provider unavailable\nCould not reach {{BASE}}\nHTTP 503: {}",
                &format!("broken {}", "x".repeat(400))[..300]
            ),
        ),
        (
            "blank status",
            LoopbackResponse::text(500, "  \n "),
            "Local provider unavailable\nCould not reach {BASE}\nHTTP 500".to_string(),
        ),
        (
            "malformed",
            LoopbackResponse::text(200, "{\"data\":"),
            "Local provider unavailable\n/v1/models returned invalid JSON.".to_string(),
        ),
        (
            "dropped",
            LoopbackResponse::status(200)
                .header("content-type", "application/json")
                .body("{\"data\":[")
                .then_drop(),
            format!("Local provider unavailable\nCould not reach {{BASE}}\n{RESET}\nStart LM Studio, load a model, and enable the local server."),
        ),
        (
            "stalled",
            LoopbackResponse::status(200)
                .header("content-type", "application/json")
                .body("{\"data\":[")
                .then_stall(),
            "Local backend check timed out.\nCould not reach {BASE}\nLocal backend check timed out.\nStart LM Studio, load a model, and enable the local server.".to_string(),
        ),
    ];
    for (name, answer, expected) in cases {
        let server = LoopbackServer::start(move |_: &LoopbackRequest| answer.clone());
        let fixture = fixture(&[], Arc::new(SystemHttp));
        let base = format!("{}/v1", server.url());
        let options = LocalCheckOptions {
            override_config: Some(overrides(json!({ "baseUrl": base }))),
            timeout_ms: Some(300.0),
            ..LocalCheckOptions::default()
        };
        let started = Instant::now();
        let result = fixture.runtime.check_local_provider(&options, None);
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        assert_eq!(result.status, RouteReadiness::NotConfigured, "{name}");
        assert_eq!(
            result.message.as_deref(),
            Some(expected.replace("{BASE}", &base).as_str()),
            "{name}"
        );
        assert_eq!(paths(&server), ["/v1/models"], "{name}");
    }
}

/// What the reference's runtime says when a server drops the connection mid-body.
const RESET: &str = "ECONNRESET: The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()";

// ─── A real harness child ───────────────────────────────────────────────────────────────────

#[cfg(unix)]
mod harness_child {
    use std::path::Path;

    use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
    use ubume_testkit::{FAKE_STDIO_READER, FakeExecutable};

    use super::*;

    /// Stands in for the harness: logs its process id and each request, never answers
    /// `initialize`, and exits when asked to shut down.
    const STALLED_HARNESS: &str = r#"
log({ pid: process.pid });
onLine((message) => {
  if (message.method === undefined) return;
  log({ method: message.method });
  if (message.method === "initialize") return;
  if (message.method === "shutdown") {
    send({ jsonrpc: "2.0", id: message.id, result: { ok: true } });
    setTimeout(() => process.exit(0), 0);
    return;
  }
  send({ jsonrpc: "2.0", id: message.id, result: {} });
});
"#;

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn alive(pid: u64) -> bool {
        std::process::Command::new("sh")
            .args(["-c", &format!("kill -0 {pid} 2>/dev/null")])
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn a_cancelled_run_leaves_no_harness_child_behind() {
        let root_guard = tempfile::tempdir().unwrap();
        let root = root_guard.path().canonicalize().unwrap();
        for dir in ["home", "data", "workspace"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fake = FakeExecutable::new(
            "harness",
            &format!("{FAKE_STDIO_READER}\n{STALLED_HARNESS}"),
            &json!({}),
        );
        let server = LoopbackServer::start(|request: &LoopbackRequest| {
            if request.path == "/v1/models" {
                LoopbackResponse::json(200, &json!({ "data": [{ "id": "fixture" }] }))
            } else {
                LoopbackResponse::text(404, "missing")
            }
        });
        let base_url = format!("{}/v1", server.url());
        let env = Env::from_pairs(
            platform(),
            [
                ("PATH", std::env::var("PATH").unwrap_or_default()),
                ("HOME", text(&root.join("home"))),
                ("USERPROFILE", text(&root.join("home"))),
                ("UBUME_DATA_DIR", text(&root.join("data"))),
                ("CODEXA_DATA_DIR", text(&root.join("legacy-data"))),
                ("UBUME_RELAUNCH_EXECUTABLE", text(fake.path())),
                ("UBUME_BROWSER_ENABLED", "0".to_string()),
            ],
        );
        let workspace = text(&root.join("workspace"));
        let host = Host::new(platform(), env, &text(&root.join("home")), &workspace);
        let harness = LazyLocalHarness::for_host(host.clone());
        let runtime = LocalRuntime::new(LocalRuntimeOptions {
            host,
            http: Arc::new(SystemHttp),
            clock: Arc::new(ManualClock::new(1_000_000.0)),
            harness: Arc::new(harness),
            capabilities: Arc::new(ModelCapabilityCache::new()),
            contexts: Arc::new(ContextMetadataCache::new()),
        });
        let mut request = chat_request(
            json!({ "providerId": "local", "modelId": "fixture", "backendKind": "local-openai-compatible" }),
            json!({
                "baseUrl": base_url,
                "models": { "fixture": { "contextLength": 65536, "maxOutputTokens": 4096, "supportsToolCalls": true } },
            }),
        );
        request.workspace_root = workspace;
        let handlers = RecordingHandlers::new();
        let token = runtime.run(request, handlers.clone()).unwrap();
        let logged = |key: &str| {
            fake.read_log()
                .into_iter()
                .find_map(|entry| entry.get(key).cloned())
        };
        wait_until("the harness child to ask nothing back", || {
            fake.read_log()
                .iter()
                .any(|entry| entry["method"] == "initialize")
        });
        let pid = logged("pid").and_then(|pid| pid.as_u64()).unwrap();
        assert!(alive(pid));
        let before = handlers.events().len();
        token.cancel();
        assert!(
            handlers
                .stopped()
                .unwrap()
                .wait_timeout(Duration::from_secs(20)),
            "the run stops"
        );
        wait_until("the harness child to exit", || !alive(pid));
        let after: Vec<ProviderEvent> = handlers.events()[before..].to_vec();
        assert!(
            after.is_empty(),
            "nothing is reported after cancelling: {after:?}"
        );
        let progress: Vec<String> = handlers.events()[..before]
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::Progress(update) => Some(update.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            progress,
            [
                "Connecting to Local model",
                "Local lm-studio · fixture · loaded context 65,536 tokens · streaming.",
            ]
        );
    }
}
