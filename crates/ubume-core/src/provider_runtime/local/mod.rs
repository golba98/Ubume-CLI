//! The Local provider: OpenAI-compatible servers run by LM Studio or Unsloth Studio. It
//! checks that the configured server is ready and which model is loaded, keeps what each
//! check discovered, shares checks between the callers that ask at once, resolves the
//! connection and model limits for a run, hands runs to the local harness, and writes a
//! readiness report.
//!
//! Every check and run happens on the caller's thread or one this module starts; the
//! reference's module state lives in [`LocalRuntime`].

mod agent;
mod check;
mod models;
mod report;
mod validation;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use ubume_json::{Tri, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::computer_use::capability::resolve_browser_capability;
use crate::host::Host;
use crate::http::HttpClient;
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::provider_launcher::local_connection::{
    local_backend_settings, local_connection_identity, resolve_local_connection,
};
use crate::provider_launcher::types::{
    LocalBackendId, ProviderEndpointType, ProviderId, ProviderWorkspaceOverride,
};
use crate::provider_runtime::capability_profile::ModelCapabilityCache;
use crate::provider_runtime::context_metadata::ContextMetadataCache;
use crate::provider_runtime::local_harness::config::sanitized_endpoint;
use crate::provider_runtime::local_harness::lazy_runtime::LazyLocalHarness;
use crate::provider_runtime::types::{
    ActiveProviderRoute, DiagnosticValue, Diagnostics, InventoryFreshness, ProviderBackendKind,
    ProviderChatRequest, ProviderModel, ProviderModelDiscoveryResult,
    ProviderRouteValidationRequest, ProviderRouteValidationResult, ProviderRuntime,
    ReasoningControl, ReasoningTransport, RefreshModelsOptions, ResolvedLocalAgentConfig,
    RouteReadiness,
};
use crate::providers::types::SharedRunHandlers;

/// The LM Studio address used when nothing else is configured.
pub const DEFAULT_LOCAL_BASE_URL: &str = "http://localhost:1234/v1";

/// What the route picker shows when the Local provider cannot be reached.
pub const LOCAL_ROUTE_SETUP_MESSAGE: &str = "Local provider unavailable\nCould not reach http://localhost:1234/v1\nStart LM Studio, load a model, and enable the local server.";

/// What the route picker says the Local route does.
pub const LOCAL_ROUTE_STATUS: &str =
    "Uses the DeepSeek Harness agent runtime with the configured Local OpenAI-compatible server.";

/// The time limit of checks and run setup when `UBUME_LOCAL_TIMEOUT_MS` does not set one.
const DEFAULT_LOCAL_TIMEOUT_MS: f64 = 15_000.0;

/// How long a discovery or a ready validation counts as fresh.
const FRESH_MS: Millis = 5_000.0;

/// The message of a check or validation abandoned by its caller.
pub(crate) const ABORTED: &str = "The operation was aborted.";

/// The Local settings in effect for one server after saved settings and the environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProviderConfig {
    /// The server these settings are for.
    pub local_backend: LocalBackendId,
    /// Whether the Local provider is switched on.
    pub enabled: bool,
    /// The API the server speaks.
    pub r#type: ProviderEndpointType,
    /// The API address: https, or http on loopback, without credentials or trailing slashes.
    pub base_url: String,
    /// The key sent as a bearer token; empty when none is set.
    pub api_key: String,
    /// The model the user pinned, if any.
    pub pinned_model: Option<String>,
    /// The model last selected, if any.
    pub current_model: Option<String>,
    /// The model to prefer when nothing else is selected, if any.
    pub default_model: Option<String>,
}

/// `value` trimmed, when that leaves something.
fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(js::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Resolves a Local server's address, key and model preferences from `override_config` and
/// `host`'s environment. `local_backend` defaults to the server the settings name, else LM
/// Studio. `UBUME_LOCAL_MODEL` is LM Studio's default model when the settings name none.
pub fn resolve_local_provider_config(
    override_config: Option<&ProviderWorkspaceOverride>,
    host: &Host,
    local_backend: Option<LocalBackendId>,
) -> LocalProviderConfig {
    let backend = local_backend
        .or_else(|| override_config.and_then(|config| config.local_backend))
        .unwrap_or(LocalBackendId::LmStudio);
    let resolved = resolve_local_connection(override_config, backend, host);
    let settings = &resolved.settings;
    let default_model = non_empty(settings.default_model.as_deref()).or_else(|| {
        if backend == LocalBackendId::LmStudio {
            non_empty(host.env.get("UBUME_LOCAL_MODEL"))
        } else {
            None
        }
    });
    LocalProviderConfig {
        local_backend: backend,
        enabled: settings.enabled != Some(false),
        r#type: settings
            .r#type
            .unwrap_or(ProviderEndpointType::OpenaiCompatible),
        base_url: resolved.base_url.clone(),
        api_key: resolved.api_key.clone(),
        pinned_model: non_empty(settings.pinned_model.as_deref()),
        current_model: non_empty(settings.current_model.as_deref()),
        default_model,
    }
}

/// The identity of the connection `config` describes, which keys every cache here.
fn local_config_key(config: &LocalProviderConfig, host: &Host) -> String {
    let settings = ProviderWorkspaceOverride {
        base_url: Some(config.base_url.clone()),
        api_key: Some(config.api_key.clone()),
        enabled: Some(config.enabled),
        r#type: Some(config.r#type),
        local_backend: Some(config.local_backend),
        ..ProviderWorkspaceOverride::default()
    };
    local_connection_identity(Some(&settings), config.local_backend, host)
}

/// The key under which a model's tool evidence is kept.
fn hash_local_evidence(base_url: &str, model_id: &str) -> String {
    let text = ubume_json::stringify(&Value::Array(vec![
        Value::String(base_url.to_string()),
        Value::String(model_id.to_string()),
    ]));
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A timer delay of `ms` milliseconds; values outside 1 to 2³¹−1 become 1, as timers do.
fn timer_delay(ms: f64) -> Duration {
    if (1.0..=2_147_483_647.0).contains(&ms) {
        Duration::from_secs_f64(ms / 1000.0)
    } else {
        Duration::from_millis(1)
    }
}

/// The result of a check, as a validation result.
fn validation_from(result: &ProviderModelDiscoveryResult) -> ProviderRouteValidationResult {
    ProviderRouteValidationResult {
        discovery: Some(result.clone()),
        failure: None,
        status: result.status,
        provider_id: ProviderId::Local,
        backend_kind: result.backend_kind,
        message: result.message.clone(),
        diagnostics: result.diagnostics.clone(),
    }
}

// ─── State ──────────────────────────────────────────────────────────────────────────────────

/// What one check discovered for one connection.
#[derive(Debug)]
struct DiscoveryCache {
    config_key: String,
    /// The connection the check was asked about, when it resolved to another one.
    requested_config_key: Option<String>,
    result: ProviderModelDiscoveryResult,
    selected_model: Option<String>,
    checked_at: Millis,
}

/// A validation in progress, shared by every caller that asks while it runs.
#[derive(Debug, Default)]
struct ValidationWork {
    /// Cancelled when the last subscriber leaves and nobody waits in the background.
    controller: CancelToken,
    done: crate::latch::Latch,
    result: Mutex<Option<ProviderRouteValidationResult>>,
    subscribers: Mutex<Subscribers>,
}

#[derive(Debug, Default)]
struct Subscribers {
    count: usize,
    /// Set once a caller waits without a cancel token; the work then always runs to the end.
    background: bool,
}

#[derive(Debug, Default)]
struct State {
    configured: Option<ProviderWorkspaceOverride>,
    discovery: HashMap<String, Arc<DiscoveryCache>>,
    generations: HashMap<String, u64>,
    tool_evidence: HashMap<String, Millis>,
    in_flight: HashMap<String, Arc<ValidationWork>>,
    warm: HashMap<String, (Millis, ProviderRouteValidationResult)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Everything the runtime's threads share.
struct Shared {
    host: Host,
    http: Arc<dyn HttpClient>,
    clock: Arc<dyn Clock>,
    harness: Arc<LazyLocalHarness>,
    capabilities: Arc<ModelCapabilityCache>,
    contexts: Arc<ContextMetadataCache>,
    /// `UBUME_LOCAL_TIMEOUT_MS` when it is a non-zero number, else 15 seconds.
    local_timeout_ms: f64,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn configured(&self) -> Option<ProviderWorkspaceOverride> {
        self.state().configured.clone()
    }

    fn now(&self) -> Millis {
        self.clock.now_ms()
    }

    fn key(&self, config: &LocalProviderConfig) -> String {
        local_config_key(config, &self.host)
    }

    fn resolve(
        &self,
        override_config: Option<&ProviderWorkspaceOverride>,
        backend: Option<LocalBackendId>,
    ) -> LocalProviderConfig {
        resolve_local_provider_config(override_config, &self.host, backend)
    }

    /// Stores what a check discovered, unless its caller gave up or a newer check of the
    /// same connection has started since.
    fn publish(&self, cache: &Arc<DiscoveryCache>, signal: Option<&CancelToken>, generation: u64) {
        let requested = cache
            .requested_config_key
            .clone()
            .unwrap_or_else(|| cache.config_key.clone());
        let mut state = self.state();
        if signal.is_some_and(CancelToken::is_cancelled)
            || state.generations.get(&requested) != Some(&generation)
        {
            return;
        }
        state.discovery.insert(requested, Arc::clone(cache));
        state
            .discovery
            .insert(cache.config_key.clone(), Arc::clone(cache));
    }

    /// The last discovery for `override_config`, or a result saying the server has not been
    /// checked yet.
    fn discover(
        &self,
        override_config: &Tri<ProviderWorkspaceOverride>,
        local_backend: Option<LocalBackendId>,
    ) -> ProviderModelDiscoveryResult {
        let configured = self.configured();
        let effective = match override_config {
            Tri::Absent => configured.as_ref(),
            Tri::Null => None,
            Tri::Value(config) => Some(config),
        };
        let backend = local_backend
            .or_else(|| effective.and_then(|config| config.local_backend))
            .unwrap_or(LocalBackendId::LmStudio);
        let config = self.resolve(effective, Some(backend));
        let key = self.key(&config);
        if let Some(cache) = self.state().discovery.get(&key)
            && (cache.config_key == key || cache.requested_config_key.as_deref() == Some(&key))
        {
            return cache.result.clone();
        }
        let name = if backend == LocalBackendId::Unsloth {
            "Unsloth"
        } else {
            "LM Studio"
        };
        self.not_configured_result(
            &config,
            &format!(
                "{name} has not been checked at {}. Press Refresh models to retry.",
                config.base_url
            ),
            EndpointCheck::Unavailable,
            None,
        )
    }

    /// The facts every check reports, in the reference's order.
    fn diagnostics_for(&self, input: DiagnosticsInput<'_>) -> Diagnostics {
        let browser = resolve_browser_capability(&self.host.env, &self.host);
        let text = |value: &str| DiagnosticValue::Text(value.to_string());
        let optional = |value: Option<&str>| value.map_or(DiagnosticValue::Null, text);
        let config = input.config;
        let mut diagnostics = Diagnostics::new();
        let mut put = |key: &str, value: DiagnosticValue| {
            diagnostics.insert(key.to_string(), value);
        };
        put("browserComputerUse", text(browser.status.id()));
        put("browserReason", text(&browser.reason));
        put("browserMode", text(browser.mode.id()));
        put("localBackend", text(config.local_backend.id()));
        put("enabled", DiagnosticValue::Bool(config.enabled));
        put("type", text(config.r#type.id()));
        put("baseUrl", text(&sanitized_endpoint(&config.base_url)));
        put(
            "lmStudioModelsEndpoint",
            input
                .lm_studio_endpoint
                .map_or(DiagnosticValue::Null, |endpoint| {
                    text(&sanitized_endpoint(endpoint))
                }),
        );
        put("pinnedModel", optional(config.pinned_model.as_deref()));
        put("previousModel", optional(input.previous_model));
        put("selectedModel", optional(input.selected_model));
        put("discoveredModels", text(&input.models.join(", ")));
        put(
            "loadedModels",
            optional(input.loaded_models.map(|ids| ids.join(", ")).as_deref()),
        );
        put(
            "modelCount",
            DiagnosticValue::Number(input.models.len() as f64),
        );
        put("endpointCheckResult", text(input.status.id()));
        put("selectionReason", optional(input.selection_reason));
        let source = if config.local_backend == LocalBackendId::Unsloth {
            "unsloth-api"
        } else {
            "lmstudio-api"
        };
        put(
            "contextSource",
            optional(input.context_field.map(|_| source)),
        );
        put("contextRawField", optional(input.context_field));
        put("errorMessage", optional(input.error));
        diagnostics
    }

    /// A discovery that found nothing usable, with `message` and the configured preferences
    /// as the selected model.
    fn not_configured_result(
        &self,
        config: &LocalProviderConfig,
        message: &str,
        status: EndpointCheck,
        error: Option<&str>,
    ) -> ProviderModelDiscoveryResult {
        let selected = preferred_model(config);
        ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::NotConfigured,
            provider_id: ProviderId::Local,
            backend_kind: ProviderBackendKind::Unavailable,
            models: Vec::new(),
            message: Some(message.to_string()),
            diagnostics: Some(self.diagnostics_for(DiagnosticsInput {
                selected_model: selected.as_deref(),
                error,
                ..DiagnosticsInput::new(config, status)
            })),
            local_backend: Some(config.local_backend),
            freshness: None,
            refresh_state: None,
            verified_at: None,
        }
    }
}

/// The pinned, else default, else current model of `config`.
fn preferred_model(config: &LocalProviderConfig) -> Option<String> {
    config
        .pinned_model
        .clone()
        .or_else(|| config.default_model.clone())
        .or_else(|| config.current_model.clone())
}

/// What a check found at the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointCheck {
    Available,
    Unavailable,
    NoModels,
    Loading,
}

impl EndpointCheck {
    /// The name diagnostics record.
    fn id(self) -> &'static str {
        match self {
            EndpointCheck::Available => "available",
            EndpointCheck::Unavailable => "unavailable",
            EndpointCheck::NoModels => "no-models",
            EndpointCheck::Loading => "loading",
        }
    }
}

/// The inputs of [`Shared::diagnostics_for`].
#[derive(Clone, Copy)]
struct DiagnosticsInput<'a> {
    config: &'a LocalProviderConfig,
    status: EndpointCheck,
    models: &'a [String],
    selected_model: Option<&'a str>,
    lm_studio_endpoint: Option<&'a str>,
    loaded_models: Option<&'a [String]>,
    previous_model: Option<&'a str>,
    selection_reason: Option<&'a str>,
    context_field: Option<&'a str>,
    error: Option<&'a str>,
}

impl<'a> DiagnosticsInput<'a> {
    fn new(config: &'a LocalProviderConfig, status: EndpointCheck) -> DiagnosticsInput<'a> {
        DiagnosticsInput {
            config,
            status,
            models: &[],
            selected_model: None,
            lm_studio_endpoint: None,
            loaded_models: None,
            previous_model: None,
            selection_reason: None,
            context_field: None,
            error: None,
        }
    }
}

// ─── Public interface ───────────────────────────────────────────────────────────────────────

/// What a readiness check is asked about.
#[derive(Clone, Default)]
pub struct LocalCheckOptions {
    /// The settings to check; absent uses the configured ones.
    pub override_config: Option<ProviderWorkspaceOverride>,
    /// The server to check; absent uses the one the settings name, else LM Studio.
    pub local_backend: Option<LocalBackendId>,
    /// A client for this check alone. A validation given one is neither shared nor cached.
    pub fetch: Option<Arc<dyn HttpClient>>,
    /// The time limit in milliseconds; absent uses the runtime's.
    pub timeout_ms: Option<f64>,
}

/// What a diagnostics report is asked about.
#[derive(Clone, Default)]
pub struct LocalDiagnosticsOptions {
    /// The settings to report on; absent uses the configured ones.
    pub local_config: Option<ProviderWorkspaceOverride>,
    /// The server to report on; absent uses the one the settings name, else LM Studio.
    pub local_backend: Option<LocalBackendId>,
    /// A client for this report alone.
    pub fetch: Option<Arc<dyn HttpClient>>,
}

/// What a [`LocalRuntime`] is made from.
pub struct LocalRuntimeOptions {
    /// The environment read for addresses, keys and `UBUME_LOCAL_TIMEOUT_MS`.
    pub host: Host,
    /// The client every request goes through unless a call brings its own.
    pub http: Arc<dyn HttpClient>,
    /// The time stamped on discoveries and tool evidence.
    pub clock: Arc<dyn Clock>,
    /// The harness runs are handed to.
    pub harness: Arc<LazyLocalHarness>,
    /// The shared capability profiles; cleared by [`LocalRuntime::reset_local_provider_state_for_tests`].
    pub capabilities: Arc<ModelCapabilityCache>,
    /// The shared context lengths; cleared with the profiles.
    pub contexts: Arc<ContextMetadataCache>,
}

/// The Local provider runtime. Holds the configured settings, the discoveries of recent
/// checks, the validations in progress and the tool evidence of this process.
#[derive(Clone)]
pub struct LocalRuntime {
    shared: Arc<Shared>,
}

impl LocalRuntime {
    /// A runtime with nothing configured or discovered yet.
    pub fn new(options: LocalRuntimeOptions) -> LocalRuntime {
        let configured_timeout = options
            .host
            .env
            .get("UBUME_LOCAL_TIMEOUT_MS")
            .map(crate::provider_runtime::local_backends::js_number_from_text)
            .filter(|ms| *ms != 0.0 && !ms.is_nan());
        LocalRuntime {
            shared: Arc::new(Shared {
                local_timeout_ms: configured_timeout.unwrap_or(DEFAULT_LOCAL_TIMEOUT_MS),
                host: options.host,
                http: options.http,
                clock: options.clock,
                harness: options.harness,
                capabilities: options.capabilities,
                contexts: options.contexts,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// Replaces the Local settings of the selected workspace, which every call without its
    /// own settings uses.
    pub fn set_local_provider_config(&self, config: Option<ProviderWorkspaceOverride>) {
        self.shared.state().configured = config;
    }

    /// The Local settings last set.
    pub fn configured_local_provider_config(&self) -> Option<ProviderWorkspaceOverride> {
        self.shared.configured()
    }

    /// Forgets the settings, discoveries, validations (cancelling those in progress), tool
    /// evidence and cached model metadata, so tests start clean.
    pub fn reset_local_provider_state_for_tests(&self) {
        let mut state = self.shared.state();
        for work in state.in_flight.values() {
            work.controller.cancel();
        }
        *state = State::default();
        drop(state);
        self.shared.capabilities.clear();
        self.shared.contexts.clear();
    }

    /// The last discovery for these settings (absent uses the configured ones, null none),
    /// or a result saying the server has not been checked yet. Never contacts the server.
    pub fn discover_local_models(
        &self,
        override_config: &Tri<ProviderWorkspaceOverride>,
        local_backend: Option<LocalBackendId>,
    ) -> ProviderModelDiscoveryResult {
        self.shared.discover(override_config, local_backend)
    }

    /// Checks the server now and stores what it found. Failures are results, not errors.
    /// `signal` cancels the requests; a cancelled check stores nothing.
    pub fn check_local_provider(
        &self,
        options: &LocalCheckOptions,
        signal: Option<&CancelToken>,
    ) -> ProviderRouteValidationResult {
        check::check_local_provider(&self.shared, options, signal).0
    }

    /// A validation shared by everyone who asks about the same connection while it runs; a
    /// ready result stays fresh for five seconds unless `force` is set. A caller with a
    /// `cancel` token stops waiting when it is cancelled, and the check itself stops when no
    /// caller is left waiting; one without a token waits for the end. Fails only when the
    /// caller cancelled.
    pub fn validate_local_provider(
        &self,
        options: &LocalCheckOptions,
        force: bool,
        cancel: Option<&CancelToken>,
    ) -> Result<ProviderRouteValidationResult, String> {
        validation::validate_local_provider(&self.shared, options, force, cancel)
    }

    /// The readiness report of the configured or given server, checked now.
    pub fn run_local_diagnostics(&self, options: &LocalDiagnosticsOptions) -> String {
        report::run_local_diagnostics(&self.shared, options)
    }

    /// The connection, model limits and capabilities a run of `request` uses, checked
    /// against the live server: the exact model must be loaded, and none is loaded or
    /// substituted for it. `fetch` replaces the runtime's client for this call.
    pub fn resolve_local_agent_config(
        &self,
        request: &ProviderChatRequest,
        cancel: &CancelToken,
        fetch: Option<&dyn HttpClient>,
    ) -> Result<ResolvedLocalAgentConfig, String> {
        agent::resolve_local_agent_config(&self.shared, request, cancel, fetch)
    }

    /// Whether `route` runs on this machine (see [`super::deployment::is_local_runtime`]);
    /// without `config` the configured settings give the address.
    pub fn is_local_runtime(
        &self,
        route: &ActiveProviderRoute,
        config: Option<&ProviderWorkspaceOverride>,
    ) -> bool {
        let configured = self.shared.configured();
        super::deployment::is_local_runtime(route, config, configured.as_ref(), &self.shared.host)
    }
}

/// The levels offered for a model whose settings opt in to `reasoning_effort`.
fn reasoning_levels() -> Vec<ReasoningEffortCapability> {
    ["low", "medium", "high"]
        .iter()
        .map(|id| ReasoningEffortCapability {
            id: (*id).to_string(),
            label: (*id).to_string(),
            description: None,
        })
        .collect()
}

/// `model` with the reasoning levels its settings opt in to.
fn with_reasoning_levels(
    model: ProviderModel,
    settings: &ProviderWorkspaceOverride,
) -> ProviderModel {
    let opted_in = settings
        .models
        .as_ref()
        .and_then(|models| models.get(&model.model_id))
        .and_then(|entry| entry.supports_reasoning_effort)
        == Some(true);
    if !opted_in {
        return model;
    }
    let levels = reasoning_levels();
    ProviderModel {
        supported_reasoning_levels: Some(levels.clone()),
        // No server says which level it uses when none is sent.
        default_reasoning_level: None,
        reasoning_control: Some(ReasoningControl::Levels {
            levels,
            r#default: String::new(),
            transport: ReasoningTransport::Parameter,
        }),
        ..model
    }
}

impl ProviderRuntime for LocalRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Local
    }

    fn label(&self) -> String {
        "Local".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("Local".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::LocalOpenaiCompatible
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        LOCAL_ROUTE_STATUS.to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some(LOCAL_ROUTE_SETUP_MESSAGE.to_string())
    }

    fn launch_available(&self) -> bool {
        false
    }

    fn is_route_configured(&self) -> Option<bool> {
        Some(self.shared.discover(&Tri::Absent, None).status == RouteReadiness::Ready)
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        let configured = self.shared.configured();
        let local_config = request.local_config.value();
        let backend = request
            .local_backend
            .or(request.route.local_backend)
            .or_else(|| local_config.and_then(|config| config.local_backend))
            .unwrap_or(LocalBackendId::LmStudio);
        let effective = local_config.or(configured.as_ref()).cloned();
        let options = LocalCheckOptions {
            override_config: effective.clone(),
            local_backend: Some(backend),
            ..LocalCheckOptions::default()
        };
        let result = match self.validate_local_provider(&options, true, Some(cancel)) {
            Ok(result) => result,
            Err(message) => return Some(Err(message)),
        };
        if result.status != RouteReadiness::Ready {
            return Some(Ok(result));
        }
        let discovery = result.discovery.clone().unwrap_or_else(|| {
            let fallback = effective.map_or(Tri::Null, Tri::Value);
            self.shared.discover(&fallback, Some(backend))
        });
        let model = discovery
            .models
            .iter()
            .find(|model| model.model_id == request.route.model_id);
        if model.is_none_or(|model| models::raw_state(&model.raw) == Some("not-loaded")) {
            return Some(Ok(ProviderRouteValidationResult {
                status: RouteReadiness::NotConfigured,
                backend_kind: ProviderBackendKind::Unavailable,
                message: Some(format!(
                    "Selected Local model \"{}\" is not loaded or available. Load that exact model yourself; Ubume will not load or substitute a model.",
                    request.route.model_id
                )),
                ..result
            }));
        }
        Some(Ok(result))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.shared.discover(&Tri::Absent, None)
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        let configured = self.shared.configured();
        let local_config = options.local_config.value();
        let backend = options
            .local_backend
            .or_else(|| local_config.and_then(|config| config.local_backend))
            .or_else(|| configured.as_ref().and_then(|config| config.local_backend))
            .unwrap_or(LocalBackendId::LmStudio);
        let effective = local_config.or(configured.as_ref());
        let check = LocalCheckOptions {
            override_config: effective.cloned(),
            local_backend: Some(backend),
            ..LocalCheckOptions::default()
        };
        let force = options.force_refresh == Some(true);
        let validation = match self.validate_local_provider(&check, force, Some(cancel)) {
            Ok(validation) => validation,
            Err(message) => return Some(Err(message)),
        };
        let no_models = validation
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.get("endpointCheckResult"))
            == Some(&DiagnosticValue::Text("no-models".to_string()));
        let models = if validation.status == RouteReadiness::Ready {
            let settings = local_backend_settings(effective, backend);
            let discovery = validation
                .discovery
                .clone()
                .unwrap_or_else(|| self.shared.discover(&options.local_config, Some(backend)));
            discovery
                .models
                .into_iter()
                .map(|model| with_reasoning_levels(model, &settings))
                .collect()
        } else {
            let key = self
                .shared
                .key(&self.shared.resolve(effective, Some(backend)));
            self.shared
                .state()
                .discovery
                .get(&key)
                .map(|cache| cache.result.models.clone())
                .unwrap_or_default()
        };
        Some(Ok(ProviderModelDiscoveryResult {
            complete: Some(true),
            status: if no_models {
                RouteReadiness::Ready
            } else {
                validation.status
            },
            provider_id: ProviderId::Local,
            backend_kind: validation.backend_kind,
            models,
            message: validation.message,
            diagnostics: validation.diagnostics,
            local_backend: Some(backend),
            freshness: no_models.then_some(InventoryFreshness::Verified),
            refresh_state: None,
            verified_at: None,
        }))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        Some(agent::run(&self.shared, request, handlers))
    }
}
