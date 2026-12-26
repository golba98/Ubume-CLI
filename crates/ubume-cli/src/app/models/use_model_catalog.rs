//! Port of `src/app/models/useModelCatalog.ts`: model lists for every provider, and the
//! startup availability probes.
//!
//! - The shared catalog (`ubume_core::models::model_catalog`) owns freshness and request
//!   order. This module subscribes to it, mirrors loading and error state into the drawn
//!   state, and keeps the OpenAI capability snapshot in sync.
//! - [`refresh_model_capabilities`] discovers Codex (OpenAI) models; concurrent calls for the
//!   same connection share one request.
//! - [`ensure_provider_models`] refreshes any other provider's catalog. When an authoritative
//!   catalog no longer lists the active model, the model is recorded as unavailable for that
//!   connection (once), which the prompt gate and the provider picker then respect.
//! - At startup it probes Codex sign-in, Claude Code, and (when Local is active) the Local
//!   server, so the provider picker shows real availability.
//!
//! Results that arrive after the connection changed, or after the application ended
//! ([`ended`]), are discarded. Discovery runs on other threads; what they find is applied on
//! the application's thread, where each continuation checks again that it is still wanted.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;
use ubume_core::cancel::CancelToken;
use ubume_core::codex::codex_auth::{
    CodexAuthProbeOptions, CodexAuthProbeResult, CodexAuthState, get_auth_status_message,
    probe_codex_auth_status,
};
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, ModelCapabilityStatus, create_fallback_model_capabilities,
    get_selectable_model_capabilities,
};
use ubume_core::models::model_catalog::{CatalogContext, CatalogSnapshot, provider_connection_key};
use ubume_core::models::model_selection::is_catalog_model_unavailable;
use ubume_core::models::selection_coordinator::SelectedModelStatus;
use ubume_core::perf::{Channel, bench_trace, trace};
use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderActiveRoute, ProviderId, ProviderWorkspaceConfig,
    ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::{
    set_provider_active_route, set_provider_default_model,
};
use ubume_core::provider_runtime::anthropic::{
    ANTHROPIC_ROUTE_SETUP_MESSAGE, ValidateAnthropicRouteOptions,
};
use ubume_core::provider_runtime::failures::{
    ProviderFailure, ProviderFailureKind, model_recovery_message,
};
use ubume_core::provider_runtime::types::{
    DiagnosticValue, InventoryFreshness, ModelRefreshState, RouteReadiness,
};
use ubume_json::{Object, Value, json};

use super::catalog_logic::open_ai_capabilities_from_discovery;
use crate::app::providers::provider_actions::selected_local_model;
use crate::app::settings::use_runtime_settings::{
    update_provider_workspace_config, update_runtime_config,
};
use crate::app::state::app_state::InputMode;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

type Providers = Option<IndexMap<ProviderId, ProviderWorkspaceOverride>>;

/// What the provider list effect last ran for: the provider, the saved provider settings,
/// the Local server, the active model, and the Codex executable the configuration names.
type EnsureDependencies = (
    ProviderId,
    Providers,
    Option<LocalBackendId>,
    String,
    Option<String>,
);

/// What only this module remembers: what its effects last ran for, and work under way.
pub struct ModelCatalogRefreshHook {
    subscribed: Effect<()>,
    ensure: Effect<EnsureDependencies>,
    auth_probed: Effect<()>,
    claude_probed: Effect<()>,
    /// The catalog listener, while subscribed.
    subscription: Option<u64>,
    /// Cancelled when the application ends; every discovery request is tied to it.
    lifetime: CancelToken,
    /// The connection of the Codex discovery under way.
    discovery_connection: String,
    /// Counts Codex discoveries, so only the newest one clears the busy flag.
    discovery_generation: u64,
    /// The newest refresh of each provider's models.
    refreshes: HashMap<ProviderId, Later<App, ()>>,
}

impl Default for ModelCatalogRefreshHook {
    fn default() -> Self {
        Self {
            subscribed: Effect::new(),
            ensure: Effect::new(),
            auth_probed: Effect::new(),
            claude_probed: Effect::new(),
            subscription: None,
            lifetime: CancelToken::new(),
            discovery_connection: String::new(),
            discovery_generation: 0,
            refreshes: HashMap::new(),
        }
    }
}

impl ModelCatalogRefreshHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// The state of the screen and the keys that the reference attaches to its input
/// diagnostics, with `extra` after it.
pub fn input_debug_snapshot(app: &App, extra: Value) -> Object {
    let screen = app.state.screen.get();
    let mut snapshot = Object::new();
    let mut put = |key: &str, value: Value| {
        snapshot.insert(key.to_string(), value);
    };
    put("screen", json!(screen.id()));
    put(
        "mode",
        json!(match app.state.intended_input_mode {
            InputMode::Chat => "chat/input",
            InputMode::ModelPicker => "model-picker",
        }),
    );
    put(
        "modelPickerOpen",
        json!(*screen == ubume_core::session::types::Screen::ModelPicker),
    );
    put(
        "composerEnabled",
        json!(*screen == ubume_core::session::types::Screen::Main),
    );
    put("inputLocked", json!(false));
    put("busy", json!(app.busy()));
    put(
        "modelLoading",
        json!(*app.state.model_capabilities_busy.get()),
    );
    put("modelSelection", json!(app.state.model_selection_in_flight));
    put("focusTarget", json!(app.state.intended_focus_target.id()));
    put(
        "stdin",
        json!({
            "isTTY": null,
            "isRaw": null,
            "readable": null,
            "destroyed": null,
            "paused": null,
        }),
    );
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            snapshot.insert(key, value);
        }
    }
    snapshot
}

pub(crate) fn trace_input(app: &App, event: &str, extra: Value) {
    trace(Channel::Input, event, || input_debug_snapshot(app, extra));
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    subscribe_to_catalog(app, cx);
    keep_active_provider_models_fresh(app, cx);
    if app.hooks.model_catalog.auth_probed.due(()) {
        refresh_auth_status(app, cx, false);
    }
    if app.hooks.model_catalog.claude_probed.due(()) {
        probe_claude_code(app, cx);
    }
}

/// Gives up what the application started: stops every discovery and forgets the catalog.
/// Called when the application ends.
pub fn ended(app: &mut App) {
    let hook = &mut app.hooks.model_catalog;
    if let Some(subscription) = hook.subscription.take() {
        app.services.registry.catalog().unsubscribe(subscription);
    }
    hook.lifetime.cancel();
    app.services.registry.catalog().dispose();
}

/// Mirrors the catalog's snapshots into the drawn state.
fn subscribe_to_catalog(app: &mut App, cx: &mut Cx<App>) {
    if !app.hooks.model_catalog.subscribed.due(()) {
        return;
    }
    let hook = &mut app.hooks.model_catalog;
    if hook.lifetime.is_cancelled() {
        hook.lifetime = CancelToken::new();
    }
    let poster = cx.poster();
    let id = app
        .services
        .registry
        .catalog()
        .subscribe(move |provider, snapshot| {
            let snapshot = snapshot.clone();
            poster.post(move |app, _| catalog_published(app, provider, &snapshot));
        });
    app.hooks.model_catalog.subscription = Some(id);
}

/// What a published list changes in the drawn state.
fn catalog_published(app: &mut App, provider: ProviderId, snapshot: &CatalogSnapshot) {
    let loading = snapshot.refresh_state == Some(ModelRefreshState::Loading);
    let mut next = app.state.provider_model_loading.latest().clone();
    next.insert(provider, loading);
    app.state.provider_model_loading.replace(next);

    let mut errors = app.state.provider_model_errors.latest().clone();
    if snapshot.freshness == Some(InventoryFreshness::Unverified) && !loading {
        errors.insert(
            provider,
            snapshot
                .message
                .clone()
                .unwrap_or_else(|| "Cached model inventory is unverified.".to_string()),
        );
    } else {
        errors.remove(&provider);
    }
    app.state.provider_model_errors.replace(errors);

    if provider == ProviderId::Openai && !loading {
        let capabilities = open_ai_capabilities_from_discovery(
            snapshot.result(),
            &app.derived.active_route.model_id,
            &*app.services.clock,
        );
        app.state.model_capabilities.replace(Some(capabilities));
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);
}

/// Keeps the active provider's catalog fresh when the provider changes, and when anything the
/// request depends on does.
fn keep_active_provider_models_fresh(app: &mut App, cx: &mut Cx<App>) {
    let route = app.derived.active_route.clone();
    let due = app.hooks.model_catalog.ensure.due((
        route.provider_id,
        app.state.provider_workspace_config.get().providers.clone(),
        route.local_backend,
        route.model_id,
        app.derived.runtime().codex_command_path.clone(),
    ));
    if due {
        ensure_provider_models(app, cx, route.provider_id, false);
    }
}

/// The identity of the Codex discovery: the executable it would run and the OpenAI connection.
fn open_ai_connection(app: &App, config: &ProviderWorkspaceConfig) -> String {
    let executable = open_ai_executable(app, config);
    format!(
        "{}{}",
        executable.as_deref().unwrap_or("undefined"),
        provider_connection_key(
            &app.services.host,
            ProviderId::Openai,
            &app.services.workspace_root,
            config,
            None
        )
    )
}

/// The Codex executable the configuration names: the OpenAI route's own, else the session's.
fn open_ai_executable(app: &App, config: &ProviderWorkspaceConfig) -> Option<String> {
    config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Openai))
        .and_then(|openai| openai.codex_command_path.clone())
        .or_else(|| app.derived.runtime().codex_command_path.clone())
}

/// Asks Codex for its models. Requests under way are shared.
///
/// With `announce`, the result is reported in the transcript (used by `/models`). An embedded
/// test provider gets the fallback list without spawning Codex. Concurrent requests for the
/// same connection share one discovery, so no duplicate job starts and no transcript message
/// repeats.
pub fn refresh_model_capabilities(
    app: &mut App,
    cx: &mut Cx<App>,
    force_refresh: bool,
    announce: bool,
) -> Later<App, Arc<CodexModelCapabilities>> {
    if app.services.provider_override.is_some() {
        let capabilities =
            create_fallback_model_capabilities(None, app.services.clock.now_ms(), None);
        app.state
            .model_capabilities
            .replace(Some(capabilities.clone()));
        return Later::settled(Arc::new(capabilities));
    }
    let config = app.state.provider_workspace_config.get().clone();
    let connection = open_ai_connection(app, &config);
    let flags = move || json!({"forceRefresh": force_refresh, "announce": announce});
    if let Some(running) = app.state.model_discovery.clone()
        && app.hooks.model_catalog.discovery_connection == connection
    {
        trace_input(app, "model_loading_inflight", flags());
        if announce {
            app.state.model_discovery_announce = true;
        }
        return running;
    }
    if announce {
        app.state.model_discovery_announce = true;
    }

    app.hooks.model_catalog.discovery_generation += 1;
    let generation = app.hooks.model_catalog.discovery_generation;
    app.hooks
        .model_catalog
        .discovery_connection
        .clone_from(&connection);
    app.state.model_capabilities_busy.set(true);
    trace_input(app, "model_loading_start", flags());

    let outcome = Later::new();
    let running = outcome.clone();
    app.state.model_discovery = Some(outcome.clone());
    let active_model = app.derived.active_route.model_id.clone();
    let lifetime = app.hooks.model_catalog.lifetime.clone();
    let registry = app.services.registry.clone();
    let context = CatalogContext {
        provider_config: Some(ProviderWorkspaceOverride {
            codex_command_path: open_ai_executable(app, &config),
            ..config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Openai))
                .cloned()
                .unwrap_or_default()
        }),
        force_refresh: Some(force_refresh),
        signal: Some(lifetime.clone()),
        ..CatalogContext::new(&app.services.workspace_root)
    };
    cx.spawn(
        "codex-model-discovery",
        move || registry.refresh_provider_models(ProviderId::Openai, context),
        move |app, cx, discovery| {
            let capabilities = open_ai_capabilities_from_discovery(
                &discovery,
                &active_model,
                &*app.services.clock,
            );
            // A newer discovery or connection owns the snapshot now.
            let current = app.state.provider_workspace_config.get().clone();
            let stale = lifetime.is_cancelled()
                || open_ai_connection(app, &current) != connection
                || !app
                    .services
                    .registry
                    .catalog()
                    .get(ProviderId::Openai)
                    .is_some_and(|published| published.same(&discovery));
            if !stale {
                codex_models_found(app, &capabilities);
            }
            if app.hooks.model_catalog.discovery_generation == generation {
                app.state.model_capabilities_busy.set(false);
                app.state.model_discovery = None;
                app.state.model_discovery_announce = false;
                trace_input(app, "model_loading_finished", flags());
            }
            outcome.settle(cx, Arc::new(capabilities));
        },
    );
    running
}

/// Shows a Codex discovery that is still wanted.
fn codex_models_found(app: &mut App, capabilities: &CodexModelCapabilities) {
    app.state
        .model_capabilities
        .replace(Some(capabilities.clone()));
    let count = get_selectable_model_capabilities(capabilities).len();
    trace_input(
        app,
        "model_loading_success",
        json!({
            "status": capabilities.status.id(),
            "source": capabilities.source.id(),
            "modelCount": count,
        }),
    );
    if capabilities.status == ModelCapabilityStatus::Fallback {
        trace_input(
            app,
            "model_loading_failure",
            json!({"status": capabilities.status.id(), "error": capabilities.error}),
        );
    }
    if app.state.model_discovery_announce {
        let source = if capabilities.status == ModelCapabilityStatus::Ready {
            "Codex runtime"
        } else {
            "fallback compatibility list"
        };
        app.append_event(
            Notice::System,
            "Model discovery",
            &format!("Loaded {count} models from {source}."),
        );
    }
}

/// What a provider refresh remembers while it runs.
struct ProviderRefresh {
    provider: ProviderId,
    /// The Local server the request was made for.
    selected_backend: Option<LocalBackendId>,
    /// The saved settings the request was made with.
    config: ProviderWorkspaceConfig,
    connection: String,
    /// The revision of the active model on this connection when the request began.
    revision: u64,
    /// The active route's model when the request began.
    active_model: String,
    outcome: Later<App, ()>,
    lifetime: CancelToken,
}

/// Asks a provider for its models unless they are known. Known once the answer is shown.
///
/// Also rejects the active model for this connection when the refreshed catalog explicitly
/// marks it unavailable; the selection revision captured here keeps a late result from
/// rejecting a model the user chose again since.
pub fn ensure_provider_models(
    app: &mut App,
    cx: &mut Cx<App>,
    provider: ProviderId,
    force_refresh: bool,
) -> Later<App, ()> {
    if provider == ProviderId::Openai {
        return refresh_model_capabilities(app, cx, force_refresh, false).map(cx, |_, _, _| ());
    }
    if provider == ProviderId::Local
        && app
            .state
            .selection_coordinator
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.local().is_some())
    {
        return Later::settled(());
    }
    let route = app.derived.active_route.clone();
    let selected_backend = if provider == ProviderId::Local {
        route.local_backend
    } else {
        None
    };
    let config = app.state.provider_workspace_config.get().clone();
    let saved = |id| {
        config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&id))
            .cloned()
    };

    let mut loading = app.state.provider_model_loading.latest().clone();
    loading.insert(provider, true);
    app.state.provider_model_loading.replace(loading);
    let mut errors = app.state.provider_model_errors.latest().clone();
    errors.remove(&provider);
    app.state.provider_model_errors.replace(errors);

    let connection = provider_connection_key(
        &app.services.host,
        provider,
        &app.services.workspace_root,
        &config,
        selected_backend,
    );
    let revision = app
        .state
        .selection_coordinator
        .revision(&connection, &route.model_id);
    let lifetime = app.hooks.model_catalog.lifetime.clone();
    let registry = app.services.registry.clone();
    let context = CatalogContext {
        provider_config: saved(provider),
        local_config: if provider == ProviderId::Local {
            saved(ProviderId::Local).map_or(ubume_json::Tri::Absent, ubume_json::Tri::Value)
        } else {
            ubume_json::Tri::Absent
        },
        local_backend: (provider == ProviderId::Local)
            .then(|| resolve_local_backend(&config, selected_backend)),
        signal: Some(lifetime.clone()),
        force_refresh: Some(force_refresh),
        ..CatalogContext::new(&app.services.workspace_root)
    };
    let outcome = Later::new();
    app.hooks
        .model_catalog
        .refreshes
        .insert(provider, outcome.clone());
    let job = ProviderRefresh {
        provider,
        selected_backend,
        config,
        connection,
        revision,
        active_model: route.model_id,
        outcome: outcome.clone(),
        lifetime,
    };
    cx.spawn(
        "provider-model-refresh",
        move || registry.refresh_provider_models(provider, context),
        move |app, cx, discovery| refreshed(app, cx, job, &discovery),
    );
    outcome
}

/// Applies a provider's refreshed list, if it is still wanted, then ends the refresh.
fn refreshed(app: &mut App, cx: &mut Cx<App>, job: ProviderRefresh, discovery: &CatalogSnapshot) {
    let provider = job.provider;
    if let Err(message) = apply_refreshed_list(app, cx, &job, discovery) {
        let mut errors = app.state.provider_model_errors.latest().clone();
        errors.insert(provider, message);
        app.state.provider_model_errors.replace(errors);
        app.state.registry_nonce.update(|nonce| nonce + 1);
    }
    // A newer refresh owns the in-flight marker; leave it registered.
    let owns_marker = app
        .hooks
        .model_catalog
        .refreshes
        .get(&provider)
        .is_some_and(|newest| newest.same(&job.outcome));
    if !job.lifetime.is_cancelled() && owns_marker {
        app.hooks.model_catalog.refreshes.remove(&provider);
        let mut loading = app.state.provider_model_loading.latest().clone();
        loading.insert(provider, false);
        app.state.provider_model_loading.replace(loading);
    }
    job.outcome.settle(cx, ());
}

/// What the reference does in the `then` of a provider refresh. An error is what its `catch`
/// shows.
fn apply_refreshed_list(
    app: &mut App,
    _cx: &mut Cx<App>,
    job: &ProviderRefresh,
    discovery: &CatalogSnapshot,
) -> Result<(), String> {
    let provider = job.provider;
    app.state.provider_models_loaded.insert(provider);

    // A newer refresh (or the end of the application) owns the catalog now; leave it alone.
    let registry = &app.services.registry;
    let published = if provider == ProviderId::Local {
        registry.catalog().get_for_context(
            provider,
            &app.services.host,
            &CatalogContext {
                provider_config: job
                    .config
                    .providers
                    .as_ref()
                    .and_then(|providers| providers.get(&ProviderId::Local))
                    .cloned(),
                local_backend: job.selected_backend,
                ..CatalogContext::new(&app.services.workspace_root)
            },
        )
    } else {
        registry.catalog().get(provider)
    };
    let latest_route = app.derived.active_route.clone();
    let current_connection = provider_connection_key(
        &app.services.host,
        provider,
        &app.services.workspace_root,
        app.state.provider_workspace_config.get(),
        latest_route.local_backend,
    );
    if job.lifetime.is_cancelled()
        || !published.is_some_and(|published| published.same(discovery))
        || current_connection != job.connection
        || (provider == ProviderId::Local
            && app
                .state
                .selection_coordinator
                .candidate
                .as_ref()
                .is_some_and(|candidate| candidate.local().is_some()))
    {
        return Ok(());
    }

    if discovery.status != RouteReadiness::Ready
        || discovery.freshness == Some(InventoryFreshness::Unverified)
        || discovery.models.is_empty()
    {
        let message = discovery.message.clone().unwrap_or_else(|| {
            format!(
                "Unable to load {} models.",
                app.services.registry.get_provider_runtime(provider).label()
            )
        });
        let mut errors = app.state.provider_model_errors.latest().clone();
        errors.insert(provider, message);
        app.state.provider_model_errors.replace(errors);
    }

    if provider == ProviderId::Local {
        local_server_checked(app, job, discovery)?;
    }

    // Reject the active selection when its model left the catalog.
    let still_selected =
        provider == latest_route.provider_id && latest_route.model_id == job.active_model;
    if still_selected && is_catalog_model_unavailable(discovery, &job.active_model) {
        let message = model_recovery_message(&job.active_model);
        let already_rejected = app
            .state
            .selection_coordinator
            .state(&job.connection, &job.active_model)
            .is_some_and(|state| state.status == SelectedModelStatus::Unavailable);
        app.state.selection_coordinator.reject(
            &job.connection,
            &job.active_model,
            ProviderFailure {
                kind: ProviderFailureKind::ModelUnavailable,
                message: message.clone(),
                retryable: false,
                retry_after_ms: None,
                elapsed_ms: None,
                timeout_phase: None,
            },
            Some(job.revision),
        );
        if !already_rejected {
            app.append_event(Notice::Error, "Selected model unavailable", &message);
        }
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);
    Ok(())
}

/// What a refreshed list of the Local server says about the connection and the model it has
/// loaded.
fn local_server_checked(
    app: &mut App,
    job: &ProviderRefresh,
    discovery: &CatalogSnapshot,
) -> Result<(), String> {
    if let Some(diagnostics) = &discovery.diagnostics {
        let mut record = diagnostics.clone();
        if discovery
            .models
            .iter()
            .any(|item| item.model_id == job.active_model)
        {
            record.insert(
                "selectedModel".to_string(),
                DiagnosticValue::Text(job.active_model.clone()),
            );
        }
        app.state
            .provider_diagnostics
            .insert(ProviderId::Local.id().to_string(), record);
    }
    if discovery.status == RouteReadiness::Ready {
        app.state
            .provider_route_errors
            .shift_remove(ProviderId::Local.id());
    } else {
        app.state.provider_route_errors.insert(
            ProviderId::Local.id().to_string(),
            discovery
                .message
                .clone()
                .unwrap_or_else(|| "Local connection unavailable.".to_string()),
        );
    }
    let detected = selected_local_model(discovery.diagnostics.as_ref(), "");
    if discovery.status == RouteReadiness::Ready
        && !detected.is_empty()
        && ["Local default", "default"].contains(&job.active_model.as_str())
    {
        let env = app.services.host.env.clone();
        let backend_kind = discovery.backend_kind;
        let selected_backend = job.selected_backend;
        update_provider_workspace_config(app, |latest| {
            set_provider_default_model(
                &set_provider_active_route(
                    latest,
                    &ProviderActiveRoute {
                        provider_id: ProviderId::Local,
                        model_id: detected.clone(),
                        backend_kind: Some(backend_kind),
                        reasoning: None,
                        local_backend: selected_backend,
                    },
                    &env,
                ),
                ProviderId::Local,
                &detected,
            )
        })?;
        update_runtime_config(app, |runtime| runtime.model.clone_from(&detected));
    }
    Ok(())
}

/// Checks whether Codex is signed in. With `announce` the result is posted and the models
/// are refreshed.
pub fn refresh_auth_status(app: &mut App, cx: &mut Cx<App>, announce: bool) {
    if app.services.provider_override.is_some() {
        app.state.auth_status.replace(CodexAuthProbeResult {
            state: CodexAuthState::Authenticated,
            checked_at: app.services.clock.now_ms(),
            raw_summary: "Embedded runtime".to_string(),
            recommended_action: String::new(),
        });
        return;
    }
    app.state.auth_status_busy.set(true);
    let mut checking = app.state.auth_status.latest().clone();
    checking.state = CodexAuthState::Checking;
    app.state.auth_status.replace(checking);
    bench_trace::startup_mark_once("auth-probe-start", None);

    // Probe the same binary the OpenAI route runs, not whatever `codex` PATH resolves.
    let config = app.state.provider_workspace_config.get();
    let options = CodexAuthProbeOptions {
        codex_command_path: open_ai_executable(app, config),
        cwd: Some(app.services.workspace_root.clone()),
        signal: Some(app.hooks.model_catalog.lifetime.clone()),
    };
    let lifetime = app.hooks.model_catalog.lifetime.clone();
    let route_provider = app.derived.active_route.provider_id;
    let host = Arc::clone(&app.services.host);
    let clock = Arc::clone(&app.services.clock);
    cx.spawn(
        "codex-auth-probe",
        move || probe_codex_auth_status(&options, &host, clock),
        move |app, cx, result| {
            if !lifetime.is_cancelled() {
                app.state.auth_status.replace(result.clone());
                if announce {
                    app.append_event(
                        Notice::System,
                        "Auth status",
                        &get_auth_status_message(&result),
                    );
                    ensure_provider_models(app, cx, route_provider, true);
                }
                app.state.auth_status_busy.set(false);
            }
            bench_trace::startup_mark_once("auth-probe-end", None);
        },
    );
}

/// Probes Claude Code's sign-in at startup so the provider picker shows the right route
/// availability without waiting for the user to activate the route.
fn probe_claude_code(app: &mut App, cx: &mut Cx<App>) {
    let options = ValidateAnthropicRouteOptions {
        cwd: app.services.workspace_root.clone(),
        configured_path: app
            .state
            .provider_workspace_config
            .get()
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Anthropic))
            .and_then(|anthropic| anthropic.claude_command_path.clone()),
        ..ValidateAnthropicRouteOptions::default()
    };
    let registry = app.services.registry.clone();
    cx.spawn(
        "claude-code-probe",
        move || {
            let result = registry.anthropic().validate_anthropic_route(&options);
            if result.status == RouteReadiness::Ready {
                // Persist the freshly discovered catalog so newly released Claude models
                // replace the stale on-disk cache without a manual refresh.
                let discovery = registry.discover_provider_models(ProviderId::Anthropic, None);
                registry.persist_provider_discovery(&discovery);
            }
            result
        },
        |app, _, result| {
            let anthropic = ProviderId::Anthropic.id();
            if let Some(diagnostics) = result.diagnostics {
                app.state
                    .provider_diagnostics
                    .insert(anthropic.to_string(), diagnostics);
            }
            if result.status == RouteReadiness::Ready {
                app.state.provider_route_errors.shift_remove(anthropic);
            } else {
                app.state.provider_route_errors.insert(
                    anthropic.to_string(),
                    result
                        .message
                        .unwrap_or_else(|| ANTHROPIC_ROUTE_SETUP_MESSAGE.to_string()),
                );
            }
            app.state.registry_nonce.update(|nonce| nonce + 1);
        },
    );
}
