//! Registers the provider runtimes and turns a route into something that can run: model
//! discovery, activation checks, the active route, provider labels and setup commands.
//!
//! In the reference the runtimes, the model catalog and the caches are module state. Here
//! they are values owned by one [`ProviderRegistry`], built once and shared by clones, so
//! every part of the app that asks sees the same lists and the same sessions.

use std::borrow::Cow;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ubume_json::{Object, Tri, Value};

use super::anthropic::{AnthropicRuntime, AnthropicRuntimeOptions};
use super::antigravity::{AntigravityRuntime, get_agy_model_selector};
use super::capability_profile::ModelCapabilityCache;
use super::claude_code_discovery::model_supports_claude_effort;
use super::codexa_native::{
    CODEXA_NATIVE_MODEL_ID, CodexaCupyRuntime, CodexaNativeRuntime, discover_codexa_cupy_models,
    discover_codexa_native_models, resolve_codexa_cupy_config, resolve_codexa_native_config_value,
};
use super::context_metadata::ContextMetadataCache;
use super::failures::{
    ProviderFailure, ProviderFailureKind, classify_provider_failure, is_model_failure,
};
use super::local::{LocalRuntime, LocalRuntimeOptions};
use super::local_harness::lazy_runtime::LazyLocalHarness;
use super::mistral_vibe::MistralVibeRuntime;
use super::models::anthropic_fallback_models;
use super::models::known_claude_model;
use super::types::{
    ActiveProviderRoute, InventoryFreshness, ModelRefreshState, ProviderBackendKind,
    ProviderChatRequest, ProviderModel, ProviderModelDiscoveryResult, ProviderModelSource,
    ProviderRoute, ProviderRouteValidationRequest, ProviderRouteValidationResult, ProviderRuntime,
    RefreshModelsOptions, ResolvedRuntimeConfig, RouteReadiness,
};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::env::Env;
use crate::executables::codex_executable::resolve_codex_executable;
use crate::executables::executable_resolver::CachedExecutableOptions;
use crate::host::Host;
use crate::http::HttpClient;
use crate::models::codex_model_capabilities::{
    CodexModelCapabilityCache, GetCodexModelCapabilitiesOptions,
};
use crate::models::model_cache::{
    CachedProviderModels, SeedOptions, load_cached_provider_models_for, load_seeded_open_ai_models,
    save_cached_provider_models,
};
use crate::models::model_catalog::{CatalogContext, CatalogSnapshot, ModelCatalog};
use crate::models::model_selection::{is_catalog_model_unavailable, resolve_catalog_model};
use crate::models::reasoning_control::{KnownReasoning, ReasoningTool, is_common_reasoning_level};
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::provider_identity::LEGACY_GOOGLE_MESSAGE;
use crate::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use crate::providers::codex_subprocess::CodexSubprocessProvider;
use crate::providers::types::{
    BackendAuthState, BackendProgressUpdate, BackendProvider, BackendRunOptions, ProviderEvent,
    ProviderEventKind, RunHandlers, SharedRunHandlers, ToolApprovalRequest, ToolApprovalResult,
};
use crate::session::types::RunProgressSource;
use crate::usage::local_usage_tracker::LocalUsageTracker;
use crate::version::channel::is_local_dev_channel;
use crate::workspace::conversation_store::{LocalHarnessSessionMetadata, NativeSessionReference};

/// How a provider is reached and signed in to. This is a fixed fact of each provider, so the
/// answer needs no runtime.
pub fn provider_backend_kind(provider_id: ProviderId) -> ProviderBackendKind {
    match provider_id {
        ProviderId::Openai => ProviderBackendKind::CodexCliAuth,
        ProviderId::Anthropic => ProviderBackendKind::ClaudeCodeAuth,
        ProviderId::Google => ProviderBackendKind::AntigravityCliAuth,
        ProviderId::Mistral => ProviderBackendKind::MistralVibeCliAuth,
        ProviderId::Local => ProviderBackendKind::LocalOpenaiCompatible,
        ProviderId::CodexaNative => ProviderBackendKind::CodexaNativePytorch,
        ProviderId::CodexaCupy => ProviderBackendKind::CodexaCupy,
    }
}

/// Whether prompts can be routed to the provider: every provider can, except that the two
/// native development providers need the development channel. Authentication and model
/// readiness are separate questions.
pub fn is_provider_routable_in_ubume(provider_id: ProviderId, env: &Env) -> bool {
    !matches!(
        provider_id,
        ProviderId::CodexaNative | ProviderId::CodexaCupy
    ) || is_local_dev_channel(env)
}

/// The name shown for a route's provider.
pub fn format_runtime_provider_label(provider_id: ProviderId) -> &'static str {
    match provider_id {
        ProviderId::Local => "Local",
        ProviderId::CodexaNative | ProviderId::CodexaCupy => "Codexa Native",
        ProviderId::Google => "Google",
        ProviderId::Anthropic => "Anthropic",
        ProviderId::Mistral => "Mistral Vibe CLI",
        ProviderId::Openai => "OpenAI",
    }
}

/// The commands that install and set up a provider's tool by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetupPlan {
    /// The command that installs the tool; `None` when there is nothing to install.
    pub install_command: Option<String>,
    /// The command that signs in or finishes setup; empty when there is none.
    pub setup_command: String,
}

/// The manual install and setup commands for a provider on Windows or elsewhere. Nothing is
/// run.
pub fn get_provider_setup_plan(provider_id: ProviderId, windows: bool) -> ProviderSetupPlan {
    let plan = |install: Option<&str>, setup: &str| ProviderSetupPlan {
        install_command: install.map(str::to_string),
        setup_command: setup.to_string(),
    };
    match provider_id {
        ProviderId::Openai => plan(Some("npm install -g @openai/codex"), "codex login"),
        ProviderId::Anthropic => plan(Some("npm install -g @anthropic-ai/claude-code"), "claude"),
        ProviderId::Google if windows => plan(
            Some("irm https://antigravity.google/cli/install.ps1 | iex"),
            "agy",
        ),
        ProviderId::Google => plan(
            Some("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            "agy",
        ),
        ProviderId::Mistral if windows => plan(
            Some(
                "if (Get-Command uv -ErrorAction SilentlyContinue) { uv tool install mistral-vibe } else { irm https://astral.sh/uv/install.ps1 | iex; uv tool install mistral-vibe }",
            ),
            "vibe --setup",
        ),
        ProviderId::Mistral => plan(
            Some("curl -LsSf https://mistral.ai/vibe/install.sh | bash"),
            "vibe --setup",
        ),
        _ => plan(None, ""),
    }
}

/// The run configuration with the route's model and reasoning, and the provider's own
/// executable paths when the workspace saved some. The level in `runtime` comes from Codex's
/// configuration, so it stands in for a missing one only on OpenAI.
pub fn effective_provider_runtime(
    runtime: &ResolvedRuntimeConfig,
    config: &ProviderWorkspaceConfig,
    route: &ProviderRoute,
) -> ResolvedRuntimeConfig {
    let provider = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&route.provider_id));
    let mut effective = runtime.clone();
    effective.model = route.model_id.clone();
    effective.reasoning_level = match &route.reasoning {
        Some(level) => level.clone(),
        None if route.provider_id == ProviderId::Openai => runtime.reasoning_level.clone(),
        None => String::new(),
    };
    if let Some(path) = provider
        .and_then(|provider| provider.antigravity_command_path.clone())
        .filter(|path| !path.is_empty())
    {
        effective.antigravity_command_path = Some(path);
    }
    if let Some(path) = provider
        .and_then(|provider| provider.codex_command_path.clone())
        .filter(|path| !path.is_empty())
    {
        effective.codex_command_path = Some(path);
    }
    effective
}

/// What [`ProviderRegistry::resolve_active_provider_route`] works from.
#[derive(Debug, Clone)]
pub struct ResolveActiveRouteOptions {
    /// The route saved for the workspace.
    pub workspace_config_active_route: Option<ProviderRoute>,
    /// Whether a saved Google selection still has to be moved to the Antigravity tool.
    pub google_migration_required: bool,
    /// The OpenAI model to fall back to.
    pub current_model: String,
    /// The OpenAI reasoning level to fall back to.
    pub current_reasoning: String,
}

/// A provider's model list: the catalog's publication, or a result made for this call.
/// Either way it reads as the list itself.
#[derive(Debug, Clone)]
pub enum ModelDiscovery {
    /// The list the catalog published; its identity is kept so it is saved only once.
    Snapshot(CatalogSnapshot),
    /// A list made for this call.
    Fresh(Box<ProviderModelDiscoveryResult>),
}

impl ModelDiscovery {
    /// The list, owned.
    pub fn into_result(self) -> ProviderModelDiscoveryResult {
        match self {
            ModelDiscovery::Snapshot(snapshot) => snapshot.result().clone(),
            ModelDiscovery::Fresh(result) => *result,
        }
    }
}

impl Deref for ModelDiscovery {
    type Target = ProviderModelDiscoveryResult;

    fn deref(&self) -> &ProviderModelDiscoveryResult {
        match self {
            ModelDiscovery::Snapshot(snapshot) => snapshot.result(),
            ModelDiscovery::Fresh(result) => result,
        }
    }
}

/// How many saved publications are remembered, so a list is saved once however often it is
/// asked for.
const PERSISTED_MEMORY: usize = 64;

/// How often a waiting process looks whether its background refreshes have finished.
const BACKGROUND_POLL: std::time::Duration = std::time::Duration::from_millis(5);

/// The shared, replaceable reader of the active conversation's local harness session.
pub type LocalHarnessSessionGetter =
    Arc<dyn Fn() -> Option<LocalHarnessSessionMetadata> + Send + Sync>;

/// The shared reader of the active conversation's native sessions.
pub type NativeSessionsGetter = Arc<dyn Fn() -> Option<Vec<NativeSessionReference>> + Send + Sync>;

// ─── The OpenAI/Codex runtime ────────────────────────────────────────────────────────────

/// The OpenAI route: models come from Codex's own list, and runs go to the Codex backend.
struct OpenAiRuntime {
    host: Host,
    clock: Arc<dyn Clock>,
    backend: Arc<CodexSubprocessProvider>,
    capabilities: CodexModelCapabilityCache,
}

impl ProviderRuntime for OpenAiRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Openai
    }

    fn label(&self) -> String {
        "OpenAI/Codex".to_string()
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::CodexCliAuth
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Uses the configured Codex/OpenAI backend inside Ubume.".to_string()
    }

    fn launch_available(&self) -> bool {
        true
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Openai,
            backend_kind: ProviderBackendKind::CodexCliAuth,
            models: load_seeded_open_ai_models(&self.host, &SeedOptions::default())
                .map(|seeded| seeded.models)
                .unwrap_or_default(),
            message: None,
            diagnostics: None,
            local_backend: None,
            freshness: None,
            refresh_state: None,
            verified_at: None,
        }
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        let configured = options
            .provider_config
            .as_ref()
            .and_then(|config| config.codex_command_path.as_deref());
        let executable = match resolve_codex_executable(
            CachedExecutableOptions {
                run_command: None,
                cwd: Some(&options.cwd),
                configured_path: configured,
            },
            &self.host,
            &RealFiles,
        ) {
            Ok(executable) => executable,
            Err(error) => return Some(Err(error)),
        };
        let lookup = self.capabilities.get(
            &GetCodexModelCapabilitiesOptions {
                cwd: Some(options.cwd.clone()),
                executable: Some(executable),
                signal: Some(cancel.clone()),
                force_refresh: Some(true),
                ..GetCodexModelCapabilitiesOptions::default()
            },
            &self.host,
            self.clock.as_ref(),
        );
        let verified = lookup.verified;
        let capabilities = lookup.capabilities;
        let models = capabilities
            .models
            .iter()
            .filter(|model| !model.hidden)
            .map(|model| ProviderModel {
                id: model.id.clone(),
                model_id: model.model.clone(),
                label: model.label.clone(),
                description: model.description.clone(),
                default_reasoning_level: model.default_reasoning_level.clone(),
                supported_reasoning_levels: model.supported_reasoning_levels.clone(),
                source: Some(if verified {
                    ProviderModelSource::Discovered
                } else {
                    ProviderModelSource::Fallback
                }),
                ..bare_model()
            })
            .collect();
        Some(Ok(ProviderModelDiscoveryResult {
            complete: Some(verified),
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Openai,
            backend_kind: ProviderBackendKind::CodexCliAuth,
            models,
            message: capabilities.error.clone().or_else(|| {
                (!verified).then(|| {
                    "Cached Codex inventory is unverified after live discovery failed.".to_string()
                })
            }),
            diagnostics: None,
            local_backend: None,
            freshness: Some(if verified {
                InventoryFreshness::Verified
            } else {
                InventoryFreshness::Unverified
            }),
            refresh_state: None,
            verified_at: None,
        }))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
            id: "openai-route".to_string(),
            source: RunProgressSource::Stdout,
            text: "Starting Codex CLI".to_string(),
        }));
        self.backend.run(
            &request.prompt,
            BackendRunOptions {
                runtime: request.runtime,
                workspace_root: request.workspace_root,
                project_instructions: request.project_instructions.into_value(),
                prompt_policy: request.prompt_policy,
                run_intent: request.run_intent,
                approval_surface: None,
                conversation_history: request.conversation_history,
                native_sessions: None,
                local_context_checkpoint: None,
                image_attachments: request.image_attachments,
            },
            handlers,
        )
    }
}

/// A model with only its required fields; everything the provider did not say is absent.
fn bare_model() -> ProviderModel {
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: None,
        id: String::new(),
        model_id: String::new(),
        label: String::new(),
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: None,
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: Tri::Absent,
    }
}

// ─── The registry ────────────────────────────────────────────────────────────────────────

struct Parts {
    host: Host,
    clock: Arc<dyn Clock>,
    catalog: ModelCatalog,
    anthropic: AnthropicRuntime,
    antigravity: Arc<AntigravityRuntime>,
    mistral: MistralVibeRuntime,
    local: LocalRuntime,
    native: Arc<CodexaNativeRuntime>,
    cupy: Arc<CodexaCupyRuntime>,
    codex_backend: Arc<CodexSubprocessProvider>,
    codex_capabilities: CodexModelCapabilityCache,
    capability_cache: Arc<ModelCapabilityCache>,
    context_cache: Arc<ContextMetadataCache>,
    local_usage: LocalUsageTracker,
    harness: Arc<LazyLocalHarness>,
    runtimes: Mutex<[Arc<dyn ProviderRuntime>; 7]>,
    native_options: Mutex<Option<Object>>,
    persisted: Mutex<Vec<CatalogSnapshot>>,
    /// Refreshes started after a model failure, which the reference's event loop lets finish
    /// before the process ends.
    background: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// What a run says on standard error about the reasoning it is sent with.
pub(super) fn reasoning_notice(text: String) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate {
        id: "reasoning-level".to_string(),
        source: RunProgressSource::Stderr,
        text,
    })
}

/// Every provider runtime of the app, with the model catalog and caches they share. Clones
/// share everything.
#[derive(Clone)]
pub struct ProviderRegistry {
    parts: Arc<Parts>,
}

/// Where a provider's runtime sits in the registry's table.
fn runtime_slot(provider_id: ProviderId) -> usize {
    match provider_id {
        ProviderId::Openai => 0,
        ProviderId::Anthropic => 1,
        ProviderId::Google => 2,
        ProviderId::Mistral => 3,
        ProviderId::Local => 4,
        ProviderId::CodexaNative => 5,
        ProviderId::CodexaCupy => 6,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProviderRegistry {
    /// Builds every runtime for `host`: the Codex backend, Claude Code and the Messages API,
    /// Antigravity, Mistral Vibe, Local with its runtime (this program again, started on first
    /// use) and the two native development routes.
    /// `http` carries every network request; `clock` stamps what they find.
    pub fn new(host: Host, http: Arc<dyn HttpClient>, clock: Arc<dyn Clock>) -> ProviderRegistry {
        ProviderRegistry::with_harness(
            host.clone(),
            http,
            clock,
            Arc::new(LazyLocalHarness::for_host(host)),
        )
    }

    /// [`ProviderRegistry::new`] with another local harness, for tests and for callers that
    /// own the harness.
    pub fn with_harness(
        host: Host,
        http: Arc<dyn HttpClient>,
        clock: Arc<dyn Clock>,
        harness: Arc<LazyLocalHarness>,
    ) -> ProviderRegistry {
        let catalog = ModelCatalog::new(Arc::clone(&clock));
        let capability_cache = Arc::new(ModelCapabilityCache::new());
        let context_cache = Arc::new(ContextMetadataCache::new());
        let codex_backend = Arc::new(CodexSubprocessProvider::with_clock(
            host.clone(),
            Arc::clone(&clock),
        ));
        let codex_capabilities = CodexModelCapabilityCache::new();
        let harness_for_anthropic = Arc::clone(&harness);
        let anthropic = AnthropicRuntime::new(AnthropicRuntimeOptions {
            catalog: Some(catalog.clone()),
            http: Some(Arc::clone(&http)),
            clock: Some(Arc::clone(&clock)),
            local_harness: Some(Arc::new(move |request, handlers, cancel| {
                harness_for_anthropic
                    .run_local_harness(request, handlers, &cancel)
                    .map_err(|error| error.to_string())
            })),
            ..AnthropicRuntimeOptions::new(host.clone())
        });
        let antigravity = Arc::new(AntigravityRuntime::new(
            host.clone(),
            catalog.clone(),
            Arc::clone(&clock),
        ));
        let mistral = MistralVibeRuntime::new(host.clone());
        let local = LocalRuntime::new(LocalRuntimeOptions {
            host: host.clone(),
            http,
            clock: Arc::clone(&clock),
            harness: Arc::clone(&harness),
            capabilities: Arc::clone(&capability_cache),
            contexts: Arc::clone(&context_cache),
        });
        let native = Arc::new(CodexaNativeRuntime::new(host.clone(), Arc::clone(&clock)));
        let cupy = Arc::new(CodexaCupyRuntime::new(host.clone(), Arc::clone(&clock)));
        let openai = OpenAiRuntime {
            host: host.clone(),
            clock: Arc::clone(&clock),
            backend: Arc::clone(&codex_backend),
            capabilities: codex_capabilities.clone(),
        };
        let runtimes: [Arc<dyn ProviderRuntime>; 7] = [
            Arc::new(openai),
            Arc::new(anthropic.clone()),
            antigravity.clone(),
            Arc::new(mistral.clone()),
            Arc::new(local.clone()),
            native.clone(),
            cupy.clone(),
        ];
        ProviderRegistry {
            parts: Arc::new(Parts {
                host,
                clock,
                catalog,
                anthropic,
                antigravity,
                mistral,
                local,
                native,
                cupy,
                codex_backend,
                codex_capabilities,
                capability_cache,
                context_cache,
                local_usage: LocalUsageTracker::new(),
                harness,
                runtimes: Mutex::new(runtimes),
                native_options: Mutex::new(None),
                persisted: Mutex::new(Vec::new()),
                background: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Keeps a background refresh to wait for later, forgetting the ones that have finished so
    /// a long interactive session does not collect a handle for every failure.
    fn track_background(&self, handle: std::thread::JoinHandle<()>) {
        let mut handles = lock(&self.parts.background);
        handles.retain(|running| !running.is_finished());
        handles.push(handle);
    }

    /// Waits for the refreshes that model failures started in the background, as the
    /// reference's process does before it exits, so their results are saved. Gives up when
    /// `cancel` is cancelled, and returns whether every refresh has finished.
    pub fn wait_for_background(&self, cancel: Option<&CancelToken>) -> bool {
        loop {
            {
                let mut handles = lock(&self.parts.background);
                handles.retain(|running| !running.is_finished());
                if handles.is_empty() {
                    return true;
                }
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return false;
            }
            std::thread::sleep(BACKGROUND_POLL);
        }
    }

    /// The host every runtime runs on.
    pub fn host(&self) -> &Host {
        &self.parts.host
    }

    /// The model catalog every refresh goes through.
    pub fn catalog(&self) -> &ModelCatalog {
        &self.parts.catalog
    }

    /// The Claude Code and Messages API runtime.
    pub fn anthropic(&self) -> &AnthropicRuntime {
        &self.parts.anthropic
    }

    /// The Google runtime, which the header and the composer read the active models from.
    pub fn antigravity(&self) -> &AntigravityRuntime {
        &self.parts.antigravity
    }

    /// The Mistral Vibe runtime.
    pub fn mistral(&self) -> &MistralVibeRuntime {
        &self.parts.mistral
    }

    /// The Local runtime.
    pub fn local(&self) -> &LocalRuntime {
        &self.parts.local
    }

    /// The PyTorch development runtime.
    pub fn codexa_native(&self) -> &CodexaNativeRuntime {
        &self.parts.native
    }

    /// The CuPy development runtime.
    pub fn codexa_cupy(&self) -> &CodexaCupyRuntime {
        &self.parts.cupy
    }

    /// The Codex backend runs of the OpenAI route go to.
    pub fn codex_backend(&self) -> Arc<CodexSubprocessProvider> {
        Arc::clone(&self.parts.codex_backend)
    }

    /// The shared Codex model list cache.
    pub fn codex_model_capabilities(&self) -> &CodexModelCapabilityCache {
        &self.parts.codex_capabilities
    }

    /// The shared capability profiles of models.
    pub fn capability_cache(&self) -> &ModelCapabilityCache {
        &self.parts.capability_cache
    }

    /// The shared context lengths of models.
    pub fn context_cache(&self) -> &ContextMetadataCache {
        &self.parts.context_cache
    }

    /// The Local token counts of the current conversation, shared with the usage readers.
    pub fn local_usage(&self) -> &LocalUsageTracker {
        &self.parts.local_usage
    }

    /// The local agent harness, started on the first local run.
    pub fn local_harness(&self) -> &Arc<LazyLocalHarness> {
        &self.parts.harness
    }

    /// The clock the registry stamps results with.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.parts.clock
    }

    /// The registered implementation of a provider, without probing or launching it.
    pub fn get_provider_runtime(&self, provider_id: ProviderId) -> Arc<dyn ProviderRuntime> {
        Arc::clone(&lock(&self.parts.runtimes)[runtime_slot(provider_id)])
    }

    /// Registers `runtime` for its provider and returns the one it replaced, so a test can
    /// stand in a fake and put the real one back.
    pub fn replace_runtime(&self, runtime: Arc<dyn ProviderRuntime>) -> Arc<dyn ProviderRuntime> {
        let slot = runtime_slot(runtime.provider_id());
        std::mem::replace(&mut lock(&self.parts.runtimes)[slot], runtime)
    }

    /// Hands the Local runtime the settings of the selected workspace.
    pub fn set_local_provider_config(&self, config: Option<ProviderWorkspaceOverride>) {
        self.parts.local.set_local_provider_config(config);
    }

    /// Hands the PyTorch route the settings of the selected workspace.
    pub fn set_codexa_native_config(&self, options: Option<Object>) {
        *lock(&self.parts.native_options) = options.clone();
        self.parts.native.set_codexa_native_config(options);
    }

    /// The PyTorch checkpoints the saved settings offer, read under `env`.
    pub fn discover_codexa_native_models(&self, env: &Env) -> ProviderModelDiscoveryResult {
        let host = &self.parts.host;
        let options = lock(&self.parts.native_options).clone().map(Value::Object);
        let config = resolve_codexa_native_config_value(host, env, options.as_ref());
        discover_codexa_native_models(host, &config, env, self.parts.native.loaded())
    }

    /// The CuPy model, read under `env`.
    pub fn discover_codexa_cupy_models(&self, env: &Env) -> ProviderModelDiscoveryResult {
        let host = &self.parts.host;
        let config = resolve_codexa_cupy_config(host, env);
        discover_codexa_cupy_models(host, &config, env, self.parts.cupy.loaded())
    }

    /// Whether prompts can be routed to the provider; see [`is_provider_routable_in_ubume`].
    pub fn is_provider_routable_in_ubume(&self, provider_id: ProviderId, env: &Env) -> bool {
        is_provider_routable_in_ubume(provider_id, env)
            && self.get_provider_runtime(provider_id).route_available()
    }

    /// Routable, and the provider reports itself set up. The selected model is not checked.
    pub fn is_provider_route_configured(&self, provider_id: ProviderId, env: &Env) -> bool {
        self.is_provider_routable_in_ubume(provider_id, env)
            && self
                .get_provider_runtime(provider_id)
                .is_route_configured()
                .unwrap_or(true)
    }

    /// The provider's setup guidance; nothing is set up.
    pub fn get_provider_route_setup_message(&self, provider_id: ProviderId) -> String {
        let runtime = self.get_provider_runtime(provider_id);
        runtime
            .route_setup_message()
            .unwrap_or_else(|| runtime.route_status())
    }

    /// The models known now, with no live lookup. A list the catalog published wins. Else the
    /// provider's own list, which, when it holds nothing but fallbacks, is replaced by the
    /// last good list saved on disk and marked unverified. Local answers from the catalog
    /// entry of `context`'s connection, else from its own last check.
    pub fn discover_provider_models(
        &self,
        provider_id: ProviderId,
        context: Option<&CatalogContext>,
    ) -> ModelDiscovery {
        let parts = &self.parts;
        if provider_id == ProviderId::Local {
            let published = context.and_then(|context| {
                parts
                    .catalog
                    .get_for_context(provider_id, &parts.host, context)
            });
            if let Some(snapshot) = published {
                return ModelDiscovery::Snapshot(snapshot);
            }
            let (config, backend) = match context {
                Some(context) => (
                    match (&context.local_config, &context.provider_config) {
                        (Tri::Value(config), _) => Tri::Value(config.clone()),
                        (_, Some(config)) => Tri::Value(config.clone()),
                        _ => Tri::Absent,
                    },
                    context.local_backend,
                ),
                None => (Tri::Absent, None),
            };
            return ModelDiscovery::Fresh(Box::new(
                parts.local.discover_local_models(&config, backend),
            ));
        }
        if provider_id == ProviderId::CodexaNative {
            return ModelDiscovery::Fresh(Box::new(
                self.get_provider_runtime(provider_id).discover_models(),
            ));
        }
        if let Some(snapshot) = parts.catalog.get(provider_id) {
            return ModelDiscovery::Snapshot(snapshot);
        }
        let result = self.get_provider_runtime(provider_id).discover_models();
        let has_runtime_models = result.models.iter().any(|model| {
            model
                .source
                .is_some_and(|source| source != ProviderModelSource::Fallback)
        });
        if result.status == RouteReadiness::Ready
            && !has_runtime_models
            && let Some(cached) = load_cached_provider_models_for(&parts.host, provider_id.id())
        {
            return ModelDiscovery::Fresh(Box::new(ProviderModelDiscoveryResult {
                models: cached.models,
                freshness: Some(InventoryFreshness::Unverified),
                refresh_state: Some(ModelRefreshState::Cached),
                verified_at: Some(cached.discovered_at),
                ..result
            }));
        }
        ModelDiscovery::Fresh(Box::new(result))
    }

    /// Saves a successful inventory to the disk cache, once per published list. Failed,
    /// unverified and fallback-only lists, and Local's, are never saved.
    pub fn persist_provider_discovery(&self, discovery: &ModelDiscovery) {
        if discovery.provider_id == ProviderId::Local {
            return;
        }
        if let ModelDiscovery::Snapshot(snapshot) = discovery
            && lock(&self.parts.persisted)
                .iter()
                .any(|saved| saved.same(snapshot))
        {
            return;
        }
        let runtime_models: Vec<ProviderModel> = discovery
            .models
            .iter()
            .filter(|model| {
                model
                    .source
                    .is_some_and(|source| source != ProviderModelSource::Fallback)
            })
            .cloned()
            .collect();
        let refresh_failed = discovery
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.get("refreshFailed"))
            .is_some_and(|value| matches!(value, super::types::DiagnosticValue::Bool(true)));
        if discovery.status != RouteReadiness::Ready
            || discovery.freshness == Some(InventoryFreshness::Unverified)
            || refresh_failed
        {
            return;
        }
        if runtime_models.is_empty() && discovery.freshness != Some(InventoryFreshness::Verified) {
            return;
        }
        save_cached_provider_models(
            &self.parts.host,
            discovery.provider_id,
            &CachedProviderModels {
                discovered_at: discovery
                    .verified_at
                    .unwrap_or_else(|| self.parts.clock.now_ms()),
                backend_kind: None,
                models: runtime_models,
            }
            .discovered(discovery.provider_id),
            None,
        );
        if let ModelDiscovery::Snapshot(snapshot) = discovery {
            let mut saved = lock(&self.parts.persisted);
            saved.push(snapshot.clone());
            if saved.len() > PERSISTED_MEMORY {
                saved.remove(0);
            }
        }
    }

    /// Refreshes a provider's models through the shared catalog and saves the result when it
    /// is still the published one.
    pub fn refresh_provider_models(
        &self,
        provider_id: ProviderId,
        context: CatalogContext,
    ) -> CatalogSnapshot {
        let result = self.parts.catalog.refresh(
            self.get_provider_runtime(provider_id),
            &self.parts.host,
            &context,
        );
        if self
            .parts
            .catalog
            .get(provider_id)
            .is_some_and(|current| current.same(&result))
        {
            self.persist_provider_discovery(&ModelDiscovery::Snapshot(result.clone()));
        }
        result
    }

    /// Checks setup and the selected model's evidence without running a prompt. A model the
    /// catalog proves unavailable, an unconfigured route and a provider's own failure come
    /// back as `not-configured` with structured evidence. An error means the provider's
    /// check itself failed to run or was cancelled.
    pub fn validate_provider_route_activation(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Result<ProviderRouteValidationResult, String> {
        let route = &request.route;
        let runtime = self.get_provider_runtime(route.provider_id);
        let not_configured =
            |backend_kind: ProviderBackendKind, message: String| ProviderRouteValidationResult {
                discovery: None,
                failure: None,
                status: RouteReadiness::NotConfigured,
                provider_id: route.provider_id,
                backend_kind,
                message: Some(message),
                diagnostics: None,
            };
        if !runtime.route_available() {
            return Ok(not_configured(
                ProviderBackendKind::Unavailable,
                self.get_provider_route_setup_message(route.provider_id),
            ));
        }
        let catalog = if route.provider_id == ProviderId::Local {
            self.parts
                .catalog
                .get_for_context(
                    ProviderId::Local,
                    &self.parts.host,
                    &CatalogContext {
                        cwd: request.workspace_root.clone(),
                        provider_config: request
                            .provider_config
                            .clone()
                            .or_else(|| request.local_config.value().cloned()),
                        local_backend: route.local_backend,
                        ..CatalogContext::default()
                    },
                )
                .map(ModelDiscovery::Snapshot)
        } else {
            Some(self.discover_provider_models(route.provider_id, None))
        };
        if let Some(catalog) = &catalog
            && is_catalog_model_unavailable(catalog, &route.model_id)
        {
            let message = format!(
                "The selected model {} is unavailable. Select a model explicitly before sending.",
                route.model_id
            );
            return Ok(ProviderRouteValidationResult {
                failure: Some(ProviderFailure {
                    kind: ProviderFailureKind::ModelUnavailable,
                    message: message.clone(),
                    retryable: false,
                    retry_after_ms: None,
                    elapsed_ms: None,
                    timeout_phase: None,
                }),
                ..not_configured(runtime.backend_kind(), message)
            });
        }
        if let Some(result) = runtime.validate_route(request, cancel) {
            let mut result = result?;
            if result.status != RouteReadiness::Ready
                && result.failure.is_none()
                && let Some(message) = result
                    .message
                    .as_deref()
                    .filter(|message| !message.is_empty())
            {
                result.failure = Some(classify_provider_failure(message, None));
            }
            return Ok(result);
        }
        if !self.is_provider_route_configured(route.provider_id, &self.parts.host.env) {
            return Ok(not_configured(
                ProviderBackendKind::Unavailable,
                self.get_provider_route_setup_message(route.provider_id),
            ));
        }
        Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::Ready,
            provider_id: route.provider_id,
            backend_kind: runtime.backend_kind(),
            message: None,
            diagnostics: None,
        })
    }

    /// The saved active route when its provider can be routed to, else the OpenAI fallback.
    /// A saved Google selection that still needs migrating stays blocked.
    pub fn resolve_active_provider_route(
        &self,
        options: &ResolveActiveRouteOptions,
    ) -> ActiveProviderRoute {
        if options.google_migration_required {
            return ProviderRoute {
                provider_id: ProviderId::Google,
                model_id: "Model selection required".to_string(),
                backend_kind: ProviderBackendKind::AntigravityCliAuth,
                reasoning: None,
                local_backend: None,
            };
        }
        if let Some(configured) = &options.workspace_config_active_route
            && self.is_provider_routable_in_ubume(configured.provider_id, &self.parts.host.env)
        {
            let mut route = ProviderRoute {
                provider_id: configured.provider_id,
                model_id: configured.model_id.clone(),
                backend_kind: configured.backend_kind,
                reasoning: configured.reasoning.clone().filter(|text| !text.is_empty()),
                local_backend: (configured.provider_id == ProviderId::Local)
                    .then(|| configured.local_backend.unwrap_or(LocalBackendId::LmStudio)),
            };
            if route.provider_id == ProviderId::Google {
                let discovery = self.discover_provider_models(ProviderId::Google, None);
                let selector = get_agy_model_selector(
                    &route.model_id,
                    route.reasoning.as_deref(),
                    &discovery.models,
                );
                if let Some(native) = selector.and_then(|selector| {
                    discovery
                        .models
                        .iter()
                        .find(|model| model.model_id == selector)
                }) {
                    route.model_id = native.model_id.clone();
                }
            }
            return route;
        }
        ProviderRoute {
            provider_id: ProviderId::Openai,
            model_id: options.current_model.clone(),
            backend_kind: ProviderBackendKind::CodexCliAuth,
            reasoning: Some(options.current_reasoning.clone()),
            local_backend: None,
        }
    }

    /// What the prompts of `route` go to, with the settings saved for its provider. For Claude
    /// it is what [`AnthropicRuntime::resolve_anthropic_execution_backend`] says `run` will do.
    pub fn reasoning_tool(
        &self,
        route: &ProviderRoute,
        provider_config: Option<&ProviderWorkspaceOverride>,
    ) -> ReasoningTool {
        match route.provider_id {
            ProviderId::Openai => ReasoningTool::Codex,
            ProviderId::Anthropic => match self
                .anthropic()
                .resolve_anthropic_execution_backend(route.backend_kind, provider_config)
            {
                ProviderBackendKind::AnthropicApiKey => ReasoningTool::AnthropicApi,
                _ => ReasoningTool::ClaudeCode,
            },
            ProviderId::Google => ReasoningTool::Antigravity,
            ProviderId::Mistral => ReasoningTool::MistralVibe,
            ProviderId::Local if route.local_backend == Some(LocalBackendId::Unsloth) => {
                ReasoningTool::Unsloth
            }
            ProviderId::Local => ReasoningTool::LmStudio,
            ProviderId::CodexaNative | ProviderId::CodexaCupy => ReasoningTool::CodexaNative,
        }
    }

    /// The model a provider starts from when nothing was chosen. This is a candidate, not
    /// proof that it can run.
    pub fn get_default_route_model(
        &self,
        provider_id: ProviderId,
        current_open_ai_model: &str,
    ) -> String {
        match provider_id {
            ProviderId::Anthropic => {
                let discovered = self.discover_provider_models(ProviderId::Anthropic, None);
                if discovered.status == RouteReadiness::Ready
                    && let Some(first) = discovered.models.first()
                {
                    return first.model_id.clone();
                }
                anthropic_fallback_models()
                    .first()
                    .map_or_else(|| "sonnet".to_string(), |model| model.model_id.clone())
            }
            ProviderId::Google => {
                let discovered = self.discover_provider_models(ProviderId::Google, None);
                if discovered.status == RouteReadiness::Ready
                    && let Some(first) = discovered.models.first()
                {
                    return first.model_id.clone();
                }
                "Google default".to_string()
            }
            ProviderId::Local => self
                .discover_provider_models(ProviderId::Local, None)
                .models
                .first()
                .map_or_else(
                    || "Local default".to_string(),
                    |model| model.model_id.clone(),
                ),
            ProviderId::CodexaNative => CODEXA_NATIVE_MODEL_ID.to_string(),
            ProviderId::Mistral => self
                .discover_provider_models(ProviderId::Mistral, None)
                .models
                .first()
                .map_or_else(
                    || "Vibe default".to_string(),
                    |model| model.model_id.clone(),
                ),
            _ => current_open_ai_model.to_string(),
        }
    }

    /// The provider a run uses for `route`, built on `backend`.
    ///
    /// `local_harness_session` and `native_sessions` read the active conversation's saved
    /// sessions when a run starts; the application owns the conversation.
    pub fn create_routed_provider(
        &self,
        route: ProviderRoute,
        backend: Arc<dyn BackendProvider>,
        config: ProviderWorkspaceConfig,
        local_harness_session: Option<LocalHarnessSessionGetter>,
        native_sessions: Option<NativeSessionsGetter>,
    ) -> Arc<dyn BackendProvider> {
        let kind = if config.google_migration_required == Some(true) {
            RoutedKind::GoogleBlocked
        } else if route.provider_id == ProviderId::Openai {
            RoutedKind::Codex
        } else {
            RoutedKind::Runtime(self.get_provider_runtime(route.provider_id))
        };
        Arc::new(RoutedProvider {
            registry: self.clone(),
            route,
            backend,
            config,
            local_harness_session,
            native_sessions,
            kind,
        })
    }
}

// ─── Routed providers ────────────────────────────────────────────────────────────────────

enum RoutedKind {
    /// A saved Google selection that must be migrated: nothing runs.
    GoogleBlocked,
    /// The OpenAI route, run by the backend that was handed in.
    Codex,
    /// Any other route, run by its runtime.
    Runtime(Arc<dyn ProviderRuntime>),
}

/// The provider a run uses for one route: the backend's own shape, or the route's runtime
/// behind the shared contract.
struct RoutedProvider {
    registry: ProviderRegistry,
    route: ProviderRoute,
    backend: Arc<dyn BackendProvider>,
    config: ProviderWorkspaceConfig,
    local_harness_session: Option<LocalHarnessSessionGetter>,
    native_sessions: Option<NativeSessionsGetter>,
    kind: RoutedKind,
}

/// Classifies a failure once, at the routing boundary, and never discards the provider's own
/// evidence. A model failure refreshes the model list once, unless a newer connection has
/// published since the request began.
struct FailureHandlers {
    inner: SharedRunHandlers,
    registry: ProviderRegistry,
    route: ProviderRoute,
    cwd: String,
    provider_config: Option<ProviderWorkspaceOverride>,
    request_catalog: Option<CatalogSnapshot>,
    refreshed: AtomicBool,
}

impl FailureHandlers {
    fn new(
        inner: SharedRunHandlers,
        registry: &ProviderRegistry,
        route: &ProviderRoute,
        cwd: &str,
        provider_config: Option<&ProviderWorkspaceOverride>,
    ) -> Arc<FailureHandlers> {
        Arc::new(FailureHandlers {
            inner,
            request_catalog: registry.parts.catalog.get(route.provider_id),
            registry: registry.clone(),
            route: route.clone(),
            cwd: cwd.to_string(),
            provider_config: provider_config.cloned(),
            refreshed: AtomicBool::new(false),
        })
    }

    fn catalog_unchanged(&self) -> bool {
        match (
            self.registry.parts.catalog.get(self.route.provider_id),
            &self.request_catalog,
        ) {
            (None, None) => true,
            (Some(current), Some(requested)) => current.same(requested),
            _ => false,
        }
    }

    fn refresh_in_background(&self) {
        let registry = self.registry.clone();
        let provider_id = self.route.provider_id;
        let local = provider_id == ProviderId::Local;
        let context = CatalogContext {
            cwd: self.cwd.clone(),
            provider_config: self.provider_config.clone(),
            local_config: if local {
                Tri::from(self.provider_config.clone())
            } else {
                Tri::Absent
            },
            local_backend: if local {
                self.route.local_backend
            } else {
                None
            },
            signal: None,
            force_refresh: Some(true),
        };
        let handle = std::thread::spawn({
            let registry = registry.clone();
            move || {
                registry.refresh_provider_models(provider_id, context);
            }
        });
        registry.track_background(handle);
    }
}

impl RunHandlers for FailureHandlers {
    fn event(&self, event: ProviderEvent) {
        let ProviderEvent::Error {
            message,
            raw_output,
            failure,
        } = event
        else {
            self.inner.event(event);
            return;
        };
        let failure =
            failure.map_or_else(|| classify_provider_failure(&message, None), |boxed| *boxed);
        let model_failure = is_model_failure(&failure);
        self.inner.event(ProviderEvent::Error {
            message,
            raw_output,
            failure: Some(Box::new(failure)),
        });
        if model_failure && !self.refreshed.load(Ordering::SeqCst) && self.catalog_unchanged() {
            self.refreshed.store(true, Ordering::SeqCst);
            self.refresh_in_background();
        }
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        self.inner.handles(kind)
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.inner.tool_approval(request, withdrawn)
    }
}

/// A token for a run that never started: cancelling it does nothing.
fn finished() -> Option<CancelToken> {
    Some(CancelToken::new())
}

fn unavailable_model_message(model_id: &str) -> String {
    format!(
        "The selected model {model_id} is unavailable. Select a model explicitly before sending."
    )
}

fn report_unavailable_model(handlers: &SharedRunHandlers, model_id: &str) {
    handlers.event(ProviderEvent::Error {
        message: unavailable_model_message(model_id),
        raw_output: None,
        failure: Some(Box::new(ProviderFailure {
            kind: ProviderFailureKind::ModelUnavailable,
            message: format!("Model {model_id} is unavailable."),
            retryable: false,
            retry_after_ms: None,
            elapsed_ms: None,
            timeout_phase: None,
        })),
    });
}

impl RoutedProvider {
    fn provider_config(&self) -> Option<&ProviderWorkspaceOverride> {
        self.config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&self.route.provider_id))
    }

    fn run_codex(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let route = &self.route;
        let catalog = self
            .registry
            .discover_provider_models(ProviderId::Openai, None);
        if is_catalog_model_unavailable(&catalog, &route.model_id) {
            report_unavailable_model(&handlers, &route.model_id);
            return finished();
        }
        let provider_config = self.provider_config();
        let mut runtime = options.runtime.clone();
        if let Some(path) = provider_config
            .and_then(|config| config.codex_command_path.clone())
            .filter(|path| !path.is_empty())
        {
            runtime.codex_command_path = Some(path);
        }
        // As for the other providers: what is sent is a level the model offers.
        if !runtime.reasoning_level.is_empty() {
            let known =
                KnownReasoning::from(resolve_catalog_model(&catalog.models, &route.model_id));
            let requested = std::mem::take(&mut runtime.reasoning_level);
            runtime.reasoning_level = known.settle(ReasoningTool::Codex, &requested);
            // The app shows this itself.
            if options.approval_surface.is_none()
                && let Some(notice) =
                    known.moved_notice(&route.model_id, &requested, &runtime.reasoning_level)
            {
                handlers.event(reasoning_notice(notice));
            }
        }
        let wrapped = FailureHandlers::new(
            handlers,
            &self.registry,
            route,
            &options.workspace_root,
            provider_config,
        );
        self.backend.run(
            prompt,
            BackendRunOptions {
                native_sessions: self.native_sessions.as_ref().and_then(|read| read()),
                runtime,
                ..options
            },
            wrapped,
        )
    }

    fn run_runtime(
        &self,
        runtime: &Arc<dyn ProviderRuntime>,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let route = &self.route;
        let provider_config = self.provider_config();
        let registry = &self.registry;
        let local = route.provider_id == ProviderId::Local;
        let catalog: Option<ModelDiscovery> = if local {
            registry
                .parts
                .catalog
                .get_for_context(
                    ProviderId::Local,
                    &registry.parts.host,
                    &CatalogContext {
                        cwd: options.workspace_root.clone(),
                        provider_config: provider_config.cloned(),
                        local_backend: route.local_backend,
                        ..CatalogContext::default()
                    },
                )
                .map(ModelDiscovery::Snapshot)
        } else {
            Some(registry.discover_provider_models(route.provider_id, None))
        };
        if let Some(catalog) = &catalog
            && is_catalog_model_unavailable(catalog, &route.model_id)
        {
            report_unavailable_model(&handlers, &route.model_id);
            return finished();
        }
        let models: &[ProviderModel] = catalog.as_ref().map_or(&[], |catalog| &catalog.models);
        let tool = registry.reasoning_tool(route, provider_config);
        // A Claude model is looked up as it is for what the app shows.
        let claude = (route.provider_id == ProviderId::Anthropic)
            .then(|| known_claude_model(models, &route.model_id, tool))
            .flatten();
        let descriptor = match (route.provider_id, &claude) {
            (ProviderId::Anthropic, Some(Cow::Borrowed(listed))) => Some(*listed),
            (ProviderId::Anthropic, _) => None,
            _ => resolve_catalog_model(models, &route.model_id),
        };
        let freshness = catalog.as_ref().and_then(|catalog| catalog.freshness);
        if route.provider_id == ProviderId::Mistral
            && let Some(descriptor) = descriptor
            && (descriptor.source != Some(ProviderModelSource::Config)
                || descriptor.model_id != route.model_id)
            && freshness != Some(InventoryFreshness::Verified)
        {
            handlers.event(ProviderEvent::error(format!(
                "The Mistral API catalogue for {} is unverified. Refresh models before running this custom Vibe model.",
                route.model_id
            )));
            return finished();
        }
        // Old Vibe aliases can collide with newer API ids. Require an explicit native
        // selection before changing their historical execution target.
        if route.provider_id == ProviderId::Mistral
            && let Some(config) = provider_config
            && config.current_model.as_deref() == Some(route.model_id.as_str())
            && config
                .models
                .as_ref()
                .and_then(|models| models.get(&route.model_id))
                .is_none_or(|entry| entry.reasoning_preference.is_none())
            && models.iter().any(|model| {
                model.model_id != route.model_id
                    && matches!(&model.raw, Tri::Value(Value::Object(raw))
                        if matches!(raw.get("vibeAliases"), Some(Value::Array(aliases))
                            if aliases.iter().any(|alias| alias.as_str() == Some(route.model_id.as_str()))))
            })
            && models.iter().any(|model| model.model_id == route.model_id)
        {
            handlers.event(ProviderEvent::error(format!(
                "The saved Vibe alias {} is ambiguous with an API model ID. Select a model explicitly before sending.",
                route.model_id
            )));
            return finished();
        }
        // The level was settled when it was picked. This list of models may be newer. A name
        // that no provider uses can only be a mistake.
        let requested = route.reasoning.clone().unwrap_or_default();
        if route.provider_id == ProviderId::Anthropic
            && !requested.is_empty()
            && !is_common_reasoning_level(&requested)
            && !model_supports_claude_effort(
                &route.model_id,
                Some(&requested),
                descriptor.map(std::slice::from_ref).unwrap_or(&[]),
            )
        {
            handlers.event(ProviderEvent::error(format!(
                "Claude model {} does not advertise effort \"{requested}\". Refresh models and select a supported effort or provider-managed reasoning.",
                route.model_id
            )));
            return finished();
        }
        let known = KnownReasoning::from(claude.as_deref().or(descriptor));
        let level = if requested.is_empty() {
            String::new()
        } else {
            known.settle(tool, &requested)
        };
        // The app shows this itself, as soon as it has the new list.
        let notice = known
            .moved_notice(&route.model_id, &requested, &level)
            .or_else(|| {
                // `ubume exec` has just asked for the list, so nothing more is on its way.
                // Only the Claude API: the others are as silent as before.
                let unsent = tool == ReasoningTool::AnthropicApi
                    && known.is_unknown()
                    && !requested.is_empty();
                unsent
                    .then(|| known.no_choice(tool, &route.model_id, ""))
                    .flatten()
            });
        if options.approval_surface.is_none()
            && let Some(notice) = notice
        {
            handlers.event(reasoning_notice(notice));
        }
        let settled = ProviderRoute {
            reasoning: Some(level).filter(|level| !level.is_empty()),
            ..route.clone()
        };
        let wrapped = FailureHandlers::new(
            handlers,
            registry,
            route,
            &options.workspace_root,
            provider_config,
        );
        runtime.run(
            ProviderChatRequest {
                model_descriptor: descriptor.cloned(),
                prompt: prompt.to_string(),
                prompt_policy: options.prompt_policy,
                claude_command_path: provider_config
                    .and_then(|config| config.claude_command_path.clone()),
                antigravity_command_path: provider_config
                    .and_then(|config| config.antigravity_command_path.clone()),
                image_attachments: options.image_attachments,
                runtime: effective_provider_runtime(&options.runtime, &self.config, &settled),
                route: settled,
                workspace_root: options.workspace_root,
                project_instructions: Tri::from(options.project_instructions),
                local_config: if local {
                    Tri::from(provider_config.cloned())
                } else {
                    Tri::Absent
                },
                resolved_local_agent_config: None,
                run_intent: options.run_intent,
                approval_surface: options.approval_surface,
                conversation_history: options.conversation_history,
                local_context_checkpoint: options.local_context_checkpoint,
                local_harness_session: if local {
                    self.local_harness_session.as_ref().and_then(|read| read())
                } else {
                    None
                },
                native_sessions: self.native_sessions.as_ref().and_then(|read| read()),
                provider_config: provider_config.cloned(),
            },
            wrapped,
        )
    }
}

impl BackendProvider for RoutedProvider {
    fn id(&self) -> &'static str {
        self.backend.id()
    }

    fn label(&self) -> String {
        match &self.kind {
            RoutedKind::GoogleBlocked => "Google".to_string(),
            RoutedKind::Codex => self.backend.label(),
            RoutedKind::Runtime(runtime) => runtime.label(),
        }
    }

    fn description(&self) -> String {
        match &self.kind {
            RoutedKind::Runtime(runtime) => runtime.route_status(),
            _ => self.backend.description(),
        }
    }

    fn auth_state(&self) -> BackendAuthState {
        match &self.kind {
            RoutedKind::Runtime(runtime) if runtime.route_available() => {
                BackendAuthState::Delegated
            }
            RoutedKind::Runtime(_) => BackendAuthState::ComingSoon,
            _ => self.backend.auth_state(),
        }
    }

    fn auth_label(&self) -> String {
        match &self.kind {
            RoutedKind::Runtime(runtime) if runtime.route_available() => "Configured".to_string(),
            RoutedKind::Runtime(_) => "Not configured".to_string(),
            _ => self.backend.auth_label(),
        }
    }

    fn status_message(&self) -> String {
        match &self.kind {
            RoutedKind::Runtime(runtime) => runtime.route_status(),
            _ => self.backend.status_message(),
        }
    }

    fn supports_models(&self, model: &str) -> bool {
        match &self.kind {
            RoutedKind::Runtime(_) => model == self.route.model_id,
            _ => self.backend.supports_models(model),
        }
    }

    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        match &self.kind {
            RoutedKind::GoogleBlocked => {
                handlers.event(ProviderEvent::error(LEGACY_GOOGLE_MESSAGE));
                finished()
            }
            RoutedKind::Codex => self.run_codex(prompt, options, handlers),
            RoutedKind::Runtime(runtime) => self.run_runtime(runtime, prompt, options, handlers),
        }
    }
}

#[cfg(test)]
mod background_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::clock::SystemClock;
    use crate::env::{Env, Platform};
    use crate::http::SystemHttp;

    fn registry() -> ProviderRegistry {
        let host = Host::new(
            Platform::current(),
            Env::from_pairs(Platform::current(), Vec::<(String, String)>::new()),
            "/home",
            "/project",
        );
        ProviderRegistry::new(host, Arc::new(SystemHttp), Arc::new(SystemClock))
    }

    #[test]
    fn waiting_returns_once_a_slow_refresh_has_finished_and_saved() {
        let registry = registry();
        let saved = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&saved);
        registry.track_background(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        }));
        assert!(registry.wait_for_background(None));
        assert!(saved.load(Ordering::SeqCst), "the refresh finished");
        assert!(lock(&registry.parts.background).is_empty());
    }

    #[test]
    fn a_cancelled_wait_returns_while_the_refresh_still_runs() {
        let registry = registry();
        let (release, held) = std::sync::mpsc::channel::<()>();
        registry.track_background(std::thread::spawn(move || {
            let _ = held.recv();
        }));
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(!registry.wait_for_background(Some(&cancel)));
        drop(release);
        assert!(registry.wait_for_background(None));
    }

    #[test]
    fn finished_refreshes_are_dropped_when_the_next_one_is_tracked() {
        let registry = registry();
        for _ in 0..3 {
            let handle = std::thread::spawn(|| {});
            let started = Instant::now();
            while !handle.is_finished() {
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "the thread ends"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            registry.track_background(handle);
        }
        assert_eq!(lock(&registry.parts.background).len(), 1);
        assert!(registry.wait_for_background(None));
    }
}
