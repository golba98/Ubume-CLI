//! The cases of the reference's provider runtime `registry.test.ts`, ported: activation checks
//! and dispatch against a foreign catalog, Mistral's unverified API routes, Claude effort
//! checks, active-route resolution, default models and the setup gates.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value as Json, json};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::SystemClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::http::SystemHttp;
use ubume_core::models::model_catalog::CatalogContext;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::registry::{ProviderRegistry, ResolveActiveRouteOptions};
use ubume_core::provider_runtime::types::{
    ApprovalSurface, ProviderBackendKind, ProviderChatRequest, ProviderModel,
    ProviderModelDiscoveryResult, ProviderRoute, ProviderRouteValidationRequest,
    ProviderRouteValidationResult, ProviderRuntime, RefreshModelsOptions, RouteReadiness,
};
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, RecordingHandlers,
    SharedRunHandlers,
};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};

/// A runtime whose answers a test sets and whose calls it can count.
struct Fake {
    id: ProviderId,
    kind: ProviderBackendKind,
    discovery: Mutex<ProviderModelDiscoveryResult>,
    refresh: Mutex<Option<ProviderModelDiscoveryResult>>,
    validated: AtomicUsize,
    refreshes: AtomicUsize,
    handlers: Mutex<Option<SharedRunHandlers>>,
    requests: Mutex<Vec<(ProviderRoute, Option<ProviderModel>)>>,
    /// The level in each run's runtime configuration.
    runtime_levels: Mutex<Vec<String>>,
}

impl Fake {
    fn new(id: ProviderId, kind: ProviderBackendKind, models: Vec<ProviderModel>) -> Arc<Fake> {
        Arc::new(Fake {
            id,
            kind,
            discovery: Mutex::new(result(id, kind, models)),
            refresh: Mutex::new(None),
            validated: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            handlers: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
            runtime_levels: Mutex::new(Vec::new()),
        })
    }

    fn sent(&self) -> Vec<(ProviderRoute, Option<ProviderModel>)> {
        self.requests.lock().expect("lock").clone()
    }
}

fn result(
    id: ProviderId,
    kind: ProviderBackendKind,
    models: Vec<ProviderModel>,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::Ready,
        provider_id: id,
        backend_kind: kind,
        models,
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

impl ProviderRuntime for Fake {
    fn provider_id(&self) -> ProviderId {
        self.id
    }
    fn label(&self) -> String {
        "Fake".into()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        self.kind
    }
    fn route_available(&self) -> bool {
        true
    }
    fn route_status(&self) -> String {
        "fake".into()
    }
    fn launch_available(&self) -> bool {
        true
    }
    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        self.validated.fetch_add(1, Ordering::SeqCst);
        Some(Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::Ready,
            provider_id: self.id,
            backend_kind: request.route.backend_kind,
            message: None,
            diagnostics: None,
        }))
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.discovery.lock().expect("lock").clone()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        self.refresh.lock().expect("lock").clone().map(Ok)
    }
    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        *self.handlers.lock().expect("lock") = Some(handlers);
        self.requests
            .lock()
            .expect("lock")
            .push((request.route, request.model_descriptor));
        self.runtime_levels
            .lock()
            .expect("lock")
            .push(request.runtime.reasoning_level);
        Some(CancelToken::new())
    }
}

struct Fixture;

impl BackendProvider for Fixture {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Fixture".into()
    }
    fn description(&self) -> String {
        "Fixture".into()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "Fixture".into()
    }
    fn status_message(&self) -> String {
        "Fixture".into()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        _prompt: &str,
        _options: BackendRunOptions,
        _handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        None
    }
}

fn model(value: Json) -> ProviderModel {
    let mut base = json!({ "description": null, "defaultReasoningLevel": null, "supportedReasoningLevels": null });
    base.as_object_mut()
        .expect("object")
        .extend(value.as_object().expect("object").clone());
    serde_json::from_value(base).expect("a model")
}

fn plain(id: &str) -> ProviderModel {
    model(json!({ "id": id, "modelId": id, "label": id, "supportedReasoningLevels": [] }))
}

fn setup() -> (IsolatedEnv, Host, ProviderRegistry) {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let host = Host::new(
        Platform::current(),
        Env::from_pairs(
            Platform::current(),
            [
                ("PATH", String::new()),
                ("HOME", home.clone()),
                ("USERPROFILE", home.clone()),
                ("UBUME_DATA_DIR", format!("{root}/data")),
                ("CODEX_HOME", format!("{root}/codex")),
                ("CLAUDE_CONFIG_DIR", format!("{root}/claude")),
                ("VIBE_HOME", format!("{root}/vibe")),
                ("CODEX_EXECUTABLE", format!("{root}/missing")),
                ("CLAUDE_EXECUTABLE", format!("{root}/missing")),
            ],
        ),
        &home,
        &format!("{root}/project"),
    );
    let registry = ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::new(SystemClock));
    (sandbox, host, registry)
}

fn run_options() -> BackendRunOptions {
    BackendRunOptions {
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::current()),
        workspace_root: "/tmp".into(),
        project_instructions: None,
        prompt_policy: None,
        run_intent: None,
        approval_surface: None,
        conversation_history: None,
        native_sessions: None,
        local_context_checkpoint: None,
        image_attachments: None,
    }
}

fn errors(handlers: &RecordingHandlers) -> Vec<String> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::Error { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

fn route(provider_id: ProviderId, model_id: &str, kind: ProviderBackendKind) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: model_id.into(),
        backend_kind: kind,
        reasoning: None,
        local_backend: None,
    }
}

fn lm_config() -> ProviderWorkspaceOverride {
    ProviderWorkspaceOverride {
        base_url: Some("http://lm-fixture/v1".into()),
        local_backend: Some(LocalBackendId::LmStudio),
        ..ProviderWorkspaceOverride::default()
    }
}

#[test]
fn local_activation_and_dispatch_never_reject_another_backend_using_a_foreign_catalog() {
    let (_sandbox, host, registry) = setup();
    let fake = Fake::new(
        ProviderId::Local,
        ProviderBackendKind::LocalOpenaiCompatible,
        vec![],
    );
    let config = lm_config();
    *fake.refresh.lock().expect("lock") = Some(ProviderModelDiscoveryResult {
        freshness: Some(ubume_core::provider_runtime::types::InventoryFreshness::Verified),
        verified_at: Some(1.0),
        complete: Some(true),
        ..result(
            ProviderId::Local,
            ProviderBackendKind::LocalOpenaiCompatible,
            vec![plain("lm-only")],
        )
    });
    registry.replace_runtime(fake.clone());
    registry.catalog().invalidate(ProviderId::Local);
    registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext {
            cwd: "/tmp".into(),
            provider_config: Some(config.clone()),
            local_backend: Some(LocalBackendId::LmStudio),
            ..CatalogContext::default()
        },
    );
    let unsloth = ProviderRoute {
        local_backend: Some(LocalBackendId::Unsloth),
        ..route(
            ProviderId::Local,
            "unsloth-only",
            ProviderBackendKind::LocalOpenaiCompatible,
        )
    };
    let request = |route: ProviderRoute| ProviderRouteValidationRequest {
        force_refresh: None,
        provider_config: Some(config.clone()),
        route,
        workspace_root: "/tmp".into(),
        claude_command_path: Default::default(),
        antigravity_command_path: Default::default(),
        local_config: Default::default(),
        local_backend: None,
    };
    let ready = registry
        .validate_provider_route_activation(&request(unsloth.clone()), &CancelToken::new())
        .expect("a result");
    assert_eq!(ready.status, RouteReadiness::Ready);
    assert_eq!(fake.validated.load(Ordering::SeqCst), 1);
    let lm = ProviderRoute {
        local_backend: Some(LocalBackendId::LmStudio),
        ..unsloth.clone()
    };
    let rejected = registry
        .validate_provider_route_activation(&request(lm), &CancelToken::new())
        .expect("a result");
    assert_eq!(
        rejected.status,
        RouteReadiness::NotConfigured,
        "An authoritative matching catalog must still reject a missing model"
    );
    assert_eq!(fake.validated.load(Ordering::SeqCst), 1);

    let handlers = RecordingHandlers::new();
    let provider = registry.create_routed_provider(
        unsloth,
        Arc::new(Fixture),
        ProviderWorkspaceConfig {
            providers: Some([(ProviderId::Local, config)].into_iter().collect()),
            ..ProviderWorkspaceConfig::default()
        },
        None,
        None,
    );
    provider.run("task", run_options(), handlers.clone());
    assert!(errors(&handlers).is_empty());
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.local_backend, Some(LocalBackendId::Unsloth));
    assert!(
        sent[0].1.is_none(),
        "LM metadata cannot describe an Unsloth model"
    );
}

#[test]
fn mistral_failed_refresh_permits_configured_routes_but_blocks_api_routes_and_aliases() {
    let (_sandbox, host, registry) = setup();
    let models = vec![
        model(
            json!({ "id": "native", "modelId": "native", "label": "Native", "source": "config", "mistralExecutionClass": "native-vibe", "raw": { "aliases": ["native-api-version"] } }),
        ),
        model(
            json!({ "id": "local", "modelId": "local", "label": "Local", "source": "config", "mistralExecutionClass": "local-vibe" }),
        ),
        model(
            json!({ "id": "third-party", "modelId": "third-party", "label": "Third party", "source": "config", "mistralExecutionClass": "custom-vibe" }),
        ),
        model(
            json!({ "id": "api", "modelId": "api", "label": "API", "source": "discovered", "mistralExecutionClass": "custom-vibe" }),
        ),
    ];
    let fake = Fake::new(
        ProviderId::Mistral,
        ProviderBackendKind::MistralVibeCliAuth,
        models.clone(),
    );
    *fake.refresh.lock().expect("lock") = Some(ProviderModelDiscoveryResult {
        freshness: Some(ubume_core::provider_runtime::types::InventoryFreshness::Unverified),
        refresh_state: Some(ubume_core::provider_runtime::types::ModelRefreshState::Failed),
        ..result(
            ProviderId::Mistral,
            ProviderBackendKind::MistralVibeCliAuth,
            models,
        )
    });
    let catalog = ubume_core::models::model_catalog::ModelCatalog::new(Arc::new(SystemClock));
    let snapshot = catalog.refresh(
        fake.clone(),
        &host,
        &CatalogContext::new("/tmp/no-vibe-project"),
    );
    assert_eq!(
        snapshot.result().freshness,
        Some(ubume_core::provider_runtime::types::InventoryFreshness::Unverified)
    );
    registry.catalog().invalidate(ProviderId::Mistral);
    *fake.discovery.lock().expect("lock") = snapshot.result().clone();
    registry.replace_runtime(fake.clone());
    for model_id in [
        "native",
        "local",
        "third-party",
        "api",
        "native-api-version",
    ] {
        let before = fake.sent().len();
        let handlers = RecordingHandlers::new();
        registry
            .create_routed_provider(
                route(
                    ProviderId::Mistral,
                    model_id,
                    ProviderBackendKind::MistralVibeCliAuth,
                ),
                Arc::new(Fixture),
                ProviderWorkspaceConfig::default(),
                None,
                None,
            )
            .run("fixture", run_options(), handlers.clone());
        let failed = errors(&handlers);
        if model_id == "api" || model_id == "native-api-version" {
            let message = failed.first().expect("an error").to_lowercase();
            assert!(
                message.contains("unverified") && message.contains("refresh models"),
                "{message}"
            );
            assert_eq!(fake.sent().len(), before);
        } else {
            assert!(failed.is_empty());
            assert_eq!(
                fake.sent().last().map(|sent| sent.0.model_id.clone()),
                Some(model_id.to_string())
            );
        }
    }
    fake.discovery.lock().expect("lock").freshness =
        Some(ubume_core::provider_runtime::types::InventoryFreshness::Verified);
    for model_id in ["api", "native-api-version"] {
        let handlers = RecordingHandlers::new();
        registry
            .create_routed_provider(
                route(
                    ProviderId::Mistral,
                    model_id,
                    ProviderBackendKind::MistralVibeCliAuth,
                ),
                Arc::new(Fixture),
                ProviderWorkspaceConfig::default(),
                None,
                None,
            )
            .run("fixture", run_options(), handlers.clone());
        assert!(errors(&handlers).is_empty());
        assert_eq!(
            fake.sent().last().map(|sent| sent.0.model_id.clone()),
            Some(model_id.to_string())
        );
    }
    catalog.dispose();
}

#[test]
fn every_supported_external_provider_exposes_the_shared_planning_run_path() {
    let (_sandbox, _host, registry) = setup();
    for id in [
        ProviderId::Openai,
        ProviderId::Anthropic,
        ProviderId::Mistral,
        ProviderId::Local,
        ProviderId::Google,
    ] {
        assert!(
            registry.get_provider_runtime(id).route_available(),
            "{id:?} must remain routable for plan mode"
        );
    }
}

#[test]
fn runtimes_describe_themselves() {
    let (_sandbox, _host, registry) = setup();
    let google = registry.get_provider_runtime(ProviderId::Google);
    assert!(google.route_available());
    assert_eq!(
        google.backend_kind(),
        ProviderBackendKind::AntigravityCliAuth
    );
    let anthropic = registry.get_provider_runtime(ProviderId::Anthropic);
    assert!(anthropic.route_available());
    assert_eq!(
        anthropic.backend_kind(),
        ProviderBackendKind::ClaudeCodeAuth
    );
    let discovery = registry.discover_provider_models(ProviderId::Anthropic, None);
    assert_eq!(discovery.status, RouteReadiness::Ready);
    assert!(!discovery.models.is_empty());
    let mistral = registry.get_provider_runtime(ProviderId::Mistral);
    assert_eq!(mistral.label(), "Mistral Vibe CLI");
    assert_eq!(
        mistral.backend_kind(),
        ProviderBackendKind::MistralVibeCliAuth
    );
    assert!(mistral.route_available() && mistral.launch_available());
    let discovery = registry.discover_provider_models(ProviderId::Mistral, None);
    assert_eq!(discovery.provider_id, ProviderId::Mistral);
    assert_eq!(
        discovery.backend_kind,
        ProviderBackendKind::MistralVibeCliAuth
    );
    assert!(
        discovery
            .models
            .first()
            .is_some_and(|model| !model.model_id.is_empty())
    );
}

fn resolve(
    registry: &ProviderRegistry,
    saved: ProviderRoute,
    current_model: &str,
    reasoning: &str,
) -> ProviderRoute {
    registry.resolve_active_provider_route(&ResolveActiveRouteOptions {
        workspace_config_active_route: Some(saved),
        google_migration_required: false,
        current_model: current_model.into(),
        current_reasoning: reasoning.into(),
    })
}

#[test]
fn google_routes_keep_their_saved_model_ids() {
    let (_sandbox, _host, registry) = setup();
    let mut saved = route(
        ProviderId::Google,
        "gemini-3.5-flash",
        ProviderBackendKind::AntigravityCliAuth,
    );
    saved.reasoning = Some("medium".into());
    let resolved = resolve(&registry, saved, "gpt-5.4", "high");
    assert_eq!(resolved.provider_id, ProviderId::Google);
    assert_eq!(resolved.model_id, "gemini-3.5-flash");
    assert_eq!(resolved.reasoning.as_deref(), Some("medium"));
    let resolved = resolve(
        &registry,
        route(
            ProviderId::Google,
            "gemini-3.5-flash-high",
            ProviderBackendKind::AntigravityCliAuth,
        ),
        "gpt-5.4",
        "high",
    );
    assert_eq!(resolved.model_id, "gemini-3.5-flash-high");
    assert_eq!(resolved.reasoning, None);
}

#[test]
fn active_route_resolution_preserves_routable_routes() {
    let (_sandbox, _host, registry) = setup();
    let mut anthropic = route(
        ProviderId::Anthropic,
        "claude-sonnet-4-20250514",
        ProviderBackendKind::AnthropicApiKey,
    );
    anthropic.reasoning = Some("high".into());
    assert_eq!(
        resolve(&registry, anthropic.clone(), "gpt-5.4", "medium"),
        anthropic
    );

    let local = route(
        ProviderId::Local,
        "llama-local",
        ProviderBackendKind::LocalOpenaiCompatible,
    );
    assert_eq!(
        resolve(&registry, local.clone(), "gpt-5.4", "high"),
        ProviderRoute {
            local_backend: Some(LocalBackendId::LmStudio),
            ..local
        }
    );
    let unsloth = ProviderRoute {
        local_backend: Some(LocalBackendId::Unsloth),
        ..route(
            ProviderId::Local,
            "Qwen3.8-27B-UD-Q3_K_XL",
            ProviderBackendKind::LocalOpenaiCompatible,
        )
    };
    assert_eq!(
        resolve(&registry, unsloth.clone(), "gpt-5.4", "low"),
        unsloth
    );
}

#[test]
fn cli_model_override_precedence() {
    let (_sandbox, _host, registry) = setup();
    let mut saved = route(
        ProviderId::Openai,
        "gpt-5.4-mini",
        ProviderBackendKind::CodexCliAuth,
    );
    saved.reasoning = Some("low".into());
    let overridden = ProviderRoute {
        model_id: "gpt-5.5".into(),
        ..saved.clone()
    };
    let resolved = resolve(&registry, overridden, "gpt-5.5", "low");
    assert_eq!(resolved.model_id, "gpt-5.5");
    assert_eq!(resolved.provider_id, ProviderId::Openai);
    assert_eq!(
        resolve(&registry, saved.clone(), "gpt-5.4", "high").model_id,
        "gpt-5.4-mini"
    );
    let preserved = resolve(
        &registry,
        ProviderRoute {
            model_id: "gpt-5.5".into(),
            ..saved
        },
        "gpt-5.5",
        "low",
    );
    assert_eq!(preserved.provider_id, ProviderId::Openai);
    assert_eq!(preserved.reasoning.as_deref(), Some("low"));
}

#[test]
fn setup_gates() {
    let (_sandbox, _host, registry) = setup();
    let env = registry.host().env.clone();
    assert!(!registry.is_provider_route_configured(ProviderId::Anthropic, &env));
    assert!(
        registry
            .get_provider_route_setup_message(ProviderId::Anthropic)
            .contains("set ANTHROPIC_API_KEY")
    );
    assert!(
        registry
            .get_provider_route_setup_message(ProviderId::Google)
            .contains("agy")
    );
    assert!(!registry.is_provider_route_configured(ProviderId::Local, &env));
}

#[test]
fn openai_discovery_is_isolated_from_other_providers() {
    let (_sandbox, _host, registry) = setup();
    assert!(
        registry
            .discover_provider_models(ProviderId::Openai, None)
            .models
            .is_empty()
    );
    let anthropic = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![plain("claude-sonnet-4-98")],
    );
    registry.replace_runtime(anthropic);
    let discovery = registry.discover_provider_models(ProviderId::Anthropic, None);
    assert_eq!(discovery.models[0].model_id, "claude-sonnet-4-98");
    assert!(
        registry
            .discover_provider_models(ProviderId::Openai, None)
            .models
            .is_empty()
    );
}

#[test]
fn default_route_model_prefers_discovered_anthropic_models() {
    let (_sandbox, _host, registry) = setup();
    assert_eq!(
        registry.get_default_route_model(ProviderId::Anthropic, "gpt-5.4"),
        "fable"
    );
    let anthropic = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![plain("claude-sonnet-4-99")],
    );
    registry.replace_runtime(anthropic);
    assert_eq!(
        registry.get_default_route_model(ProviderId::Anthropic, "gpt-5.4"),
        "claude-sonnet-4-99"
    );
    assert_eq!(
        registry.get_default_route_model(ProviderId::Openai, "gpt-5.4"),
        "gpt-5.4"
    );
}

#[test]
fn stale_anthropic_selection_is_preserved_for_explicit_reconciliation() {
    let (_sandbox, _host, registry) = setup();
    let anthropic = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![plain("claude-opus-4-8"), plain("claude-sonnet-4-6")],
    );
    registry.replace_runtime(anthropic);
    let mut saved = route(
        ProviderId::Anthropic,
        "opus",
        ProviderBackendKind::ClaudeCodeAuth,
    );
    saved.reasoning = Some("high".into());
    assert_eq!(
        resolve(&registry, saved, "gpt-5.4", "medium").model_id,
        "opus"
    );
}

#[test]
fn anthropic_routing_brings_a_level_to_what_the_model_offers_now() {
    let (_sandbox, _host, registry) = setup();
    let levels: Vec<Json> = ["high", "xhigh", "max"]
        .iter()
        .map(|id| json!({ "id": id, "label": id, "description": null }))
        .collect();
    let claude = |control: Json| {
        model(json!({
            "id": "claude-test", "modelId": "claude-test", "label": "Claude Test", "source": "discovered",
            "defaultReasoningLevel": "high", "supportedReasoningLevels": levels, "reasoningControl": control
        }))
    };
    let fake = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![claude(
            json!({ "kind": "levels", "levels": levels, "default": "high", "transport": "parameter" }),
        )],
    );
    registry.catalog().invalidate(ProviderId::Anthropic);
    registry.replace_runtime(fake.clone());
    let send = |reasoning: &str, approval_surface| {
        let handlers = RecordingHandlers::new();
        let options = BackendRunOptions {
            approval_surface,
            ..run_options()
        };
        registry
            .create_routed_provider(
                ProviderRoute {
                    reasoning: Some(reasoning.into()),
                    ..route(
                        ProviderId::Anthropic,
                        "claude-test",
                        ProviderBackendKind::ClaudeCodeAuth,
                    )
                },
                Arc::new(Fixture),
                ProviderWorkspaceConfig::default(),
                None,
                None,
            )
            .run("Task", options, handlers.clone());
        let notices = handlers
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::Progress(update) if update.id == "reasoning-level" => {
                    Some(update.text)
                }
                _ => None,
            });
        (errors(&handlers), notices.collect::<Vec<_>>())
    };
    let sent = || {
        let sent = fake.sent();
        (
            sent.len(),
            sent.last().and_then(|sent| sent.0.reasoning.clone()),
        )
    };
    let quiet = (Vec::new(), Vec::new());
    let moved = |text: &str| {
        (
            Vec::new(),
            vec![format!("claude-test does not offer {text}")],
        )
    };

    assert_eq!(send("max", None), quiet);
    assert_eq!(sent(), (1, Some("max".to_string())));
    assert_eq!(send("xhigh", None), quiet);
    assert_eq!(sent(), (2, Some("xhigh".to_string())));
    // What it does not offer becomes the nearest level.
    let max_instead = moved("Ultra reasoning, so Max is used.");
    assert_eq!(send("ultra", None), max_instead);
    assert_eq!(sent(), (3, Some("max".to_string())));
    let high_instead = moved("Low reasoning, so High is used.");
    assert_eq!(send("low", None), high_instead);
    assert_eq!(sent(), (4, Some("high".to_string())));
    // The app has its own notice.
    assert_eq!(send("low", Some(ApprovalSurface::Interactive)), quiet);
    assert_eq!(sent(), (5, Some("high".to_string())));

    // A name no provider uses is a mistake.
    let (refused, _) = send("ludicrous", None);
    assert!(refused[0].contains("does not advertise effort \"ludicrous\""));
    assert_eq!(sent().0, 5);

    let without = moved("Max reasoning, so its default is used.");
    for (control, answer, level) in [
        (
            json!({ "kind": "fixed", "label": "Provider managed" }),
            &without,
            None,
        ),
        (json!({ "kind": "unsupported" }), &without, None),
        // The levels it lists still count.
        (json!({ "kind": "unknown" }), &quiet, Some("max")),
    ] {
        fake.discovery.lock().expect("lock").models = vec![claude(control)];
        assert_eq!(&send("max", None), answer);
        assert_eq!(sent().1.as_deref(), level);
    }
    assert_eq!(send("", None), quiet);
    assert_eq!(sent(), (9, None));
}

/// The level a local run gets in its route and in its runtime configuration, on a model
/// with the levels `low` and `medium`, while Codex's own configuration says `high`.
fn local_run_levels(picked: Option<&str>) -> (Option<String>, String) {
    let (_sandbox, host, registry) = setup();
    let levels: Vec<Json> = ["low", "medium"]
        .iter()
        .map(|id| json!({ "id": id, "label": id, "description": null }))
        .collect();
    let fake = Fake::new(
        ProviderId::Local,
        ProviderBackendKind::LocalOpenaiCompatible,
        vec![model(json!({
            "id": "local-test", "modelId": "local-test", "label": "Local Test",
            "reasoningControl": { "kind": "levels", "levels": levels, "default": "low", "transport": "parameter" }
        }))],
    );
    let mut options = run_options();
    options.runtime.reasoning_level = "high".into();
    registry.catalog().invalidate(ProviderId::Local);
    registry.replace_runtime(fake.clone());
    registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext {
            cwd: options.workspace_root.clone(),
            local_backend: Some(LocalBackendId::LmStudio),
            ..CatalogContext::default()
        },
    );
    registry
        .create_routed_provider(
            ProviderRoute {
                reasoning: picked.map(str::to_string),
                ..ProviderRoute {
                    local_backend: Some(LocalBackendId::LmStudio),
                    ..route(
                        ProviderId::Local,
                        "local-test",
                        ProviderBackendKind::LocalOpenaiCompatible,
                    )
                }
            },
            Arc::new(Fixture),
            ProviderWorkspaceConfig::default(),
            None,
            None,
        )
        .run("Task", options, RecordingHandlers::new());
    let route = fake.sent()[0].0.reasoning.clone();
    let runtime = fake.runtime_levels.lock().expect("lock")[0].clone();
    (route, runtime)
}

#[test]
fn a_local_run_is_configured_with_the_settled_level_not_the_requested_one() {
    let (route, runtime) = local_run_levels(Some("max"));
    assert_eq!(route.as_deref(), Some("medium"));
    assert_eq!(runtime, "medium");
}

#[test]
fn a_local_run_without_a_level_does_not_take_codex_s_own() {
    assert_eq!(local_run_levels(None), (None, String::new()));
}

fn verified_empty(
    id: ProviderId,
    kind: ProviderBackendKind,
    models: Vec<ProviderModel>,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        freshness: Some(ubume_core::provider_runtime::types::InventoryFreshness::Verified),
        complete: Some(true),
        ..result(id, kind, models)
    }
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    for _ in 0..200 {
        if condition() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{what}");
}

#[test]
fn a_late_model_error_cannot_refresh_over_a_newer_connection_catalog() {
    let (_sandbox, host, registry) = setup();
    let snapshot = verified_empty(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![plain("working")],
    );
    let fake = Fake::new(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![plain("working")],
    );
    *fake.discovery.lock().expect("lock") = snapshot.clone();
    *fake.refresh.lock().expect("lock") = Some(snapshot);
    registry.replace_runtime(fake.clone());
    registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext::new("/tmp/selection-fixture"),
    );
    let handlers = RecordingHandlers::new();
    let mut options = run_options();
    options.workspace_root = "/tmp/selection-fixture".into();
    registry
        .create_routed_provider(
            route(
                ProviderId::Google,
                "working",
                ProviderBackendKind::AntigravityCliAuth,
            ),
            Arc::new(Fixture),
            ProviderWorkspaceConfig::default(),
            None,
            None,
        )
        .run("hello", options, handlers.clone());
    assert_eq!(errors(&handlers), Vec::<String>::new());
    let pending = fake
        .handlers
        .lock()
        .expect("lock")
        .clone()
        .expect("the run started");
    let next = registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext {
            cwd: "/tmp/selection-fixture".into(),
            provider_config: Some(ProviderWorkspaceOverride {
                antigravity_command_path: Some("/new-account/agy".into()),
                ..ProviderWorkspaceOverride::default()
            }),
            ..CatalogContext::default()
        },
    );
    let before = fake.refreshes.load(Ordering::SeqCst);
    pending.event(ProviderEvent::Error {
        message: "Model working is unavailable".into(),
        raw_output: Some("original diagnostic".into()),
        failure: None,
    });
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(fake.refreshes.load(Ordering::SeqCst), before);
    assert!(
        registry
            .catalog()
            .get(ProviderId::Google)
            .is_some_and(|current| current.same(&next))
    );
    let seen = handlers.events();
    let ProviderEvent::Error {
        raw_output,
        failure,
        ..
    } = &seen[0]
    else {
        panic!("an error")
    };
    assert_eq!(raw_output.as_deref(), Some("original diagnostic"));
    assert_eq!(
        failure.as_ref().map(|failure| failure.kind),
        Some(ubume_core::provider_runtime::failures::ProviderFailureKind::ModelUnavailable)
    );
}

#[test]
fn a_model_error_on_an_unchanged_catalog_refreshes_it_once() {
    let (_sandbox, host, registry) = setup();
    let snapshot = verified_empty(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![plain("working")],
    );
    let fake = Fake::new(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        vec![plain("working")],
    );
    *fake.discovery.lock().expect("lock") = snapshot.clone();
    *fake.refresh.lock().expect("lock") = Some(snapshot);
    registry.replace_runtime(fake.clone());
    registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext::new("/tmp/selection-fixture"),
    );
    let handlers = RecordingHandlers::new();
    let mut options = run_options();
    options.workspace_root = "/tmp/selection-fixture".into();
    registry
        .create_routed_provider(
            route(
                ProviderId::Google,
                "working",
                ProviderBackendKind::AntigravityCliAuth,
            ),
            Arc::new(Fixture),
            ProviderWorkspaceConfig::default(),
            None,
            None,
        )
        .run("hello", options, handlers);
    let pending = fake
        .handlers
        .lock()
        .expect("lock")
        .clone()
        .expect("the run started");
    let before = fake.refreshes.load(Ordering::SeqCst);
    for _ in 0..2 {
        pending.event(ProviderEvent::Error {
            message: "Model working is unavailable".into(),
            raw_output: None,
            failure: None,
        });
    }
    wait_for("the model list was refreshed", || {
        fake.refreshes.load(Ordering::SeqCst) > before
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    // Two model errors cost exactly what one forced refresh costs (the catalog may ask the
    // provider more than once for a single refresh).
    let after_errors = fake.refreshes.load(Ordering::SeqCst);
    registry.refresh_provider_models(
        ProviderId::Google,
        CatalogContext {
            cwd: "/tmp/selection-fixture".into(),
            force_refresh: Some(true),
            ..CatalogContext::default()
        },
    );
    assert_eq!(
        after_errors - before,
        fake.refreshes.load(Ordering::SeqCst) - after_errors
    );
}

#[test]
fn every_provider_refuses_a_withdrawn_persisted_model_without_substituting_another() {
    for id in [
        ProviderId::Openai,
        ProviderId::Anthropic,
        ProviderId::Google,
        ProviderId::Mistral,
        ProviderId::Local,
    ] {
        let (_sandbox, host, registry) = setup();
        let kind = registry.get_provider_runtime(id).backend_kind();
        let fake = Fake::new(id, kind, vec![]);
        let snapshot = verified_empty(id, kind, vec![]);
        *fake.discovery.lock().expect("lock") = snapshot.clone();
        *fake.refresh.lock().expect("lock") = Some(snapshot);
        registry.replace_runtime(fake.clone());
        registry.catalog().refresh(
            fake.clone(),
            &host,
            &CatalogContext {
                cwd: "/tmp/selection-fixture".into(),
                force_refresh: Some(true),
                ..CatalogContext::default()
            },
        );
        let handlers = RecordingHandlers::new();
        let mut options = run_options();
        options.workspace_root = "/tmp/selection-fixture".into();
        let routed = ProviderRoute {
            local_backend: (id == ProviderId::Local).then_some(LocalBackendId::LmStudio),
            ..route(id, "withdrawn", kind)
        };
        registry
            .create_routed_provider(
                routed.clone(),
                Arc::new(Fixture),
                ProviderWorkspaceConfig::default(),
                None,
                None,
            )
            .run("hello", options, handlers.clone());
        assert!(fake.sent().is_empty(), "{id:?} must not run");
        assert!(
            errors(&handlers)[0].contains("Select a model explicitly"),
            "{id:?}"
        );
        assert_eq!(routed.model_id, "withdrawn");
    }
}

#[test]
fn native_ids_take_precedence_over_colliding_advertised_aliases() {
    let models = vec![
        model(
            json!({ "id": "other", "modelId": "other", "label": "Other", "raw": { "aliases": ["native"] } }),
        ),
        plain("native"),
    ];
    let found = ubume_core::models::model_selection::resolve_catalog_model(&models, "native");
    assert_eq!(found.map(|model| model.model_id.as_str()), Some("native"));
}

#[test]
fn an_ambiguous_historical_vibe_alias_requires_explicit_reselection() {
    let (_sandbox, host, registry) = setup();
    let models = vec![
        model(
            json!({ "id": "old-target", "modelId": "old-target", "label": "Original Vibe target", "raw": { "vibeAliases": ["colliding-id"] } }),
        ),
        model(
            json!({ "id": "colliding-id", "modelId": "colliding-id", "label": "New API target" }),
        ),
    ];
    let fake = Fake::new(
        ProviderId::Mistral,
        ProviderBackendKind::MistralVibeCliAuth,
        models.clone(),
    );
    let snapshot = verified_empty(
        ProviderId::Mistral,
        ProviderBackendKind::MistralVibeCliAuth,
        models,
    );
    *fake.discovery.lock().expect("lock") = snapshot.clone();
    *fake.refresh.lock().expect("lock") = Some(snapshot);
    registry.replace_runtime(fake.clone());
    registry.catalog().refresh(
        fake.clone(),
        &host,
        &CatalogContext {
            cwd: "/tmp/selection-fixture".into(),
            force_refresh: Some(true),
            ..CatalogContext::default()
        },
    );
    let handlers = RecordingHandlers::new();
    let mut options = run_options();
    options.workspace_root = "/tmp/selection-fixture".into();
    let saved: ProviderWorkspaceConfig = serde_json::from_value(
        json!({ "providers": { "mistral": { "currentModel": "colliding-id" } } }),
    )
    .expect("a configuration");
    registry
        .create_routed_provider(
            route(
                ProviderId::Mistral,
                "colliding-id",
                ProviderBackendKind::MistralVibeCliAuth,
            ),
            Arc::new(Fixture),
            saved,
            None,
            None,
        )
        .run("hello", options, handlers.clone());
    assert!(fake.sent().is_empty());
    assert!(errors(&handlers)[0].contains("ambiguous"));
}

/// The notices about reasoning among the events of a run.
fn reasoning_notices(handlers: &RecordingHandlers) -> Vec<String> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::Progress(update) if update.id == "reasoning-level" => Some(update.text),
            _ => None,
        })
        .collect()
}

#[test]
fn exec_says_that_the_claude_api_gets_no_level_for_a_model_nobody_described() {
    let (_sandbox, _host, registry) = setup();
    let fake = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![plain("claude-custom")],
    );
    registry.catalog().invalidate(ProviderId::Anthropic);
    registry.replace_runtime(fake.clone());
    let key = ProviderWorkspaceOverride {
        api_key: Some("test-key".into()),
        ..ProviderWorkspaceOverride::default()
    };
    let provider = registry.create_routed_provider(
        ProviderRoute {
            reasoning: Some("high".into()),
            ..route(
                ProviderId::Anthropic,
                "claude-custom",
                ProviderBackendKind::ClaudeCodeAuth,
            )
        },
        Arc::new(Fixture),
        ProviderWorkspaceConfig {
            providers: Some([(ProviderId::Anthropic, key)].into_iter().collect()),
            ..ProviderWorkspaceConfig::default()
        },
        None,
        None,
    );
    let handlers = RecordingHandlers::new();
    provider.run("task", run_options(), handlers.clone());
    assert_eq!(
        reasoning_notices(&handlers),
        [
            "Anthropic's API has not said which reasoning levels claude-custom offers, so its default is used."
        ]
    );
    assert_eq!(fake.sent()[0].0.reasoning, None);
}

/// Codex, keeping the level of each run it is given.
#[derive(Default)]
struct Levels(Mutex<Vec<String>>);

impl BackendProvider for Levels {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Levels".into()
    }
    fn description(&self) -> String {
        "Levels".into()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "Levels".into()
    }
    fn status_message(&self) -> String {
        "Levels".into()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        _prompt: &str,
        options: BackendRunOptions,
        _handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        self.0
            .lock()
            .expect("lock")
            .push(options.runtime.reasoning_level);
        None
    }
}

#[test]
fn a_codex_run_gets_a_level_the_model_offers_and_exec_says_so() {
    let (_sandbox, _host, registry) = setup();
    let levels = json!([{ "id": "low", "label": "Low" }, { "id": "high", "label": "High" }]);
    let offered = model(json!({
        "id": "gpt-test", "modelId": "gpt-test", "label": "gpt-test",
        "reasoningControl": { "kind": "levels", "levels": levels, "default": "low", "transport": "parameter" }
    }));
    let fake = Fake::new(
        ProviderId::Openai,
        ProviderBackendKind::CodexCliAuth,
        vec![offered],
    );
    registry.catalog().invalidate(ProviderId::Openai);
    registry.replace_runtime(fake);
    let codex = Arc::new(Levels::default());
    let provider = registry.create_routed_provider(
        ProviderRoute {
            reasoning: Some("xhigh".into()),
            ..route(
                ProviderId::Openai,
                "gpt-test",
                ProviderBackendKind::CodexCliAuth,
            )
        },
        codex.clone(),
        ProviderWorkspaceConfig::default(),
        None,
        None,
    );
    let notices = |approval_surface| {
        let mut options = run_options();
        options.approval_surface = approval_surface;
        options.runtime.reasoning_level = "xhigh".into();
        let handlers = RecordingHandlers::new();
        provider.run("task", options, handlers.clone());
        reasoning_notices(&handlers)
    };
    assert_eq!(
        notices(None),
        ["gpt-test does not offer XHigh reasoning, so High is used."]
    );
    // The app says it itself.
    assert!(notices(Some(ApprovalSurface::Interactive)).is_empty());
    assert_eq!(*codex.0.lock().expect("lock"), ["high", "high"]);
}

/// What `exec` says and sends for `model` when only Claude Code's table knows it.
#[test]
fn exec_lowers_a_level_for_a_claude_model_that_only_the_table_knows() {
    let (_sandbox, _host, registry) = setup();
    let fake = Fake::new(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        vec![plain("claude-opus-5-6")],
    );
    registry.catalog().invalidate(ProviderId::Anthropic);
    registry.replace_runtime(fake.clone());
    let provider = registry.create_routed_provider(
        ProviderRoute {
            reasoning: Some("xhigh".into()),
            ..route(
                ProviderId::Anthropic,
                "claude-sonnet-4-6",
                ProviderBackendKind::ClaudeCodeAuth,
            )
        },
        Arc::new(Fixture),
        ProviderWorkspaceConfig::default(),
        None,
        None,
    );
    let handlers = RecordingHandlers::new();
    provider.run("task", run_options(), handlers.clone());
    assert_eq!(
        reasoning_notices(&handlers),
        ["claude-sonnet-4-6 does not offer XHigh reasoning, so High is used."]
    );
    assert_eq!(fake.sent()[0].0.reasoning.as_deref(), Some("high"));
}

/// `ubume exec` with an API key: it asks for the list, then sends.
#[test]
fn exec_sends_the_claude_api_a_level_only_for_a_model_in_its_list() {
    for (list, level) in [
        (None, None),
        (Some("claude-opus-5-6"), None),
        (Some("claude-sonnet-4-6-20250929"), None),
        (Some("claude-sonnet-4-6"), Some("high")),
    ] {
        let server = LoopbackServer::start(move |request| {
            if request.path.starts_with("/v1/messages") {
                let reply = json!({"content": [{"type": "text", "text": "Fine."}]});
                return LoopbackResponse::json(200, &reply);
            }
            let Some(id) = list else {
                return LoopbackResponse::text(500, "no list");
            };
            let effort = json!({"supported": true, "high": {"supported": true}});
            LoopbackResponse::json(
                200,
                &json!({"data": [{"id": id, "capabilities": {"effort": effort}}], "has_more": false}),
            )
        });
        let (_sandbox, mut host, _) = setup();
        host.env.set("ANTHROPIC_API_KEY", "test-key");
        host.env.set("ANTHROPIC_BASE_URL", server.url());
        let registry = ProviderRegistry::new(host, Arc::new(SystemHttp), Arc::new(SystemClock));
        registry.refresh_provider_models(ProviderId::Anthropic, CatalogContext::new("/tmp"));
        let provider = registry.create_routed_provider(
            ProviderRoute {
                reasoning: Some("high".into()),
                ..route(
                    ProviderId::Anthropic,
                    "claude-sonnet-4-6",
                    ProviderBackendKind::ClaudeCodeAuth,
                )
            },
            Arc::new(Fixture),
            ProviderWorkspaceConfig::default(),
            None,
            None,
        );
        let handlers = RecordingHandlers::new();
        provider.run("task", run_options(), handlers.clone());
        let ended = |events: &[ProviderEvent]| {
            !errors(&handlers).is_empty()
                || events
                    .iter()
                    .any(|event| matches!(event, ProviderEvent::Response(_)))
        };
        for _ in 0..1000 {
            if ended(&handlers.events()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ended(&handlers.events()), "{list:?}");
        let sent: Vec<Option<String>> = server
            .requests()
            .into_iter()
            .filter(|request| request.path.starts_with("/v1/messages"))
            .map(|request| {
                request.json()["output_config"]["effort"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        if level.is_some() {
            assert_eq!(sent.len(), 1, "{list:?}: {:?}", errors(&handlers));
        }
        for effort in sent {
            assert_eq!(effort.as_deref(), level, "{list:?}");
        }
    }
}
