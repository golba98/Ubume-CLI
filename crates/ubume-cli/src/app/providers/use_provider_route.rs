//! Port of `src/app/providers/useProviderRoute.ts`: provider picker actions. Choosing which
//! provider Ubume talks to, probing the two local servers, running diagnostics, and launching
//! or setting up a provider's own command-line tool.
//!
//! State ownership:
//! - Which provider the picker is acting on is tracked by the selection coordinator. Every
//!   action that changes it cancels any model check in flight first.
//! - Activating a model is handed to `set_model_and_reasoning_with_notice`, the one path that
//!   validates, saves and commits a route. Nothing here commits a route.
//! - Provider settings are written through `update_provider_workspace_config`, which merges
//!   with the latest saved choices.
//!
//! Recovery: selecting a provider whose saved model is known to be unusable (rejected this
//! session, or missing from an authoritative catalog) opens that provider's model picker
//! instead of retrying the model. Moving between providers never depends on a model starting.
//!
//! Every answer that arrives later is checked, as in the reference, by an owner, a connection
//! key or the navigation token:
//! - a server probe shows its result only while it still owns the server's badge and the
//!   connection is the one it started with;
//! - a local selection goes on only while it still owns the navigation, and fails when the
//!   server settings changed in the meantime;
//! - the Mistral lookup, diagnostics and launches write where the application is now.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ubume_core::executables::antigravity_executable::{VerifyAgyOptions, verify_agy_executable};
use ubume_core::executables::executable_resolver::{VibeResolveOptions, resolve_vibe_executable};
use ubume_core::models::model_catalog::{CatalogContext, provider_connection_key};
use ubume_core::models::model_selection::is_catalog_model_unavailable;
use ubume_core::models::selection_coordinator::{
    LocalSelectionChanges, LocalSelectionPhase, SelectedModelStatus, SelectionTransition,
};
use ubume_core::process::process_validation::RealFiles;
use ubume_core::provider_launcher::launcher::{
    CliSpawner, LaunchCliOptions, ProviderLaunchResult, ProviderLaunchSpec,
    build_provider_launch_spec, command_exists_on_path, launch_cli_command,
};
use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::local_connection::{
    local_backend_settings, resolve_local_connection,
};
use ubume_core::provider_launcher::registry::find_provider;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderConfig, ProviderId, ProviderLaunchCommand, ProviderPickerAction,
    ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::set_provider_workspace_default;
use ubume_core::provider_runtime::antigravity::ValidateAgyOptions;
use ubume_core::provider_runtime::local::{LocalCheckOptions, LocalDiagnosticsOptions};
use ubume_core::provider_runtime::mistral_vibe::{
    MISTRAL_VIBE_MISSING_MESSAGE, detect_vibe_active_model,
};
use ubume_core::provider_runtime::registry::get_provider_setup_plan;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, ProviderBackendKind,
    ProviderRouteValidationResult, RouteReadiness,
};
use ubume_core::session::types::Screen;
use ubume_core::{Env, Host};
use ubume_json::Tri;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses,
};

use super::provider_actions::{
    ActivationInput, ProviderActivation, SetupSpawn, build_setup_spawn,
    local_backend_status_from_error, local_backend_status_from_validation,
    resolve_provider_activation, route_unavailable_message, workspace_default_notice,
};
use crate::app::models::use_model_catalog::{ensure_provider_models, refresh_model_capabilities};
use crate::app::models::use_model_selection::set_model_and_reasoning_with_notice;
use crate::app::settings::use_runtime_settings::update_provider_workspace_config;
use crate::app::state::app_state::InputMode;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::later::Later;

/// What a server probe ends with: the check, or why it could not be made.
type ProbeOutcome = Result<ProviderRouteValidationResult, String>;

/// How long a failed local selection waits before trying again by itself.
const RETRY_AFTER: Duration = Duration::from_millis(3000);

const CONNECTION_CHANGED: &str =
    "This backend connection was changed. Press Enter to retry with its new settings.";

/// Who may show the result of a server's check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// A background probe, by number.
    Probe(u64),
    /// An explicit selection, by the number of its transaction.
    Selection(u64),
}

/// What a local server selection does again when its retry timer fires, with what it
/// captured when it began.
#[derive(Clone)]
struct LocalProbe {
    transaction: SelectionTransition,
    backend: LocalBackendId,
    connection: String,
    config: ProviderWorkspaceConfig,
    snapshot: ProviderWorkspaceOverride,
    base_url: String,
    always_pick: bool,
}

struct RetryAttempt {
    /// Tells this attempt from its replacements.
    id: u64,
    probe: LocalProbe,
    timer: Option<TimerId>,
}

/// Replacements for the parts of the picker that start programs, for tests.
#[derive(Default, Clone)]
pub struct LaunchSeams {
    /// Starts a provider's tool instead of the terminal spawner.
    pub spawner: Option<Arc<dyn CliSpawner + Send + Sync>>,
    /// Answers whether an executable exists instead of looking on the path.
    pub command_exists: Option<Arc<CommandExists>>,
    /// Runs a setup command instead of starting it, and gives its end.
    pub setup: Option<Arc<SetupRunner>>,
}

/// Whether an executable can be started.
pub type CommandExists = dyn Fn(&str) -> bool + Send + Sync;

/// Runs a setup invocation in a folder.
pub type SetupRunner = dyn Fn(&SetupSpawn, &str) -> SetupEnd + Send + Sync;

/// How a setup process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupEnd {
    /// It could not be started; the message is the system's.
    NotStarted(String),
    /// It ran to its end with this code, or was ended by a signal (no code).
    Exited(Option<i64>),
}

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ProviderRoutingHook {
    /// Server checks in progress, by connection: concurrent probes of one server share one.
    health_checks: HashMap<String, Later<App, ProbeOutcome>>,
    /// Who may show each server's badge.
    health_owners: HashMap<LocalBackendId, Owner>,
    next_owner: u64,
    retry: Option<RetryAttempt>,
    next_retry: u64,
    selection_effect: Effect<u64>,
    codexa_effect: Effect<(ProviderId, String)>,
    codexa_ran: bool,
    /// Replacements for what starts programs; empty in the application.
    pub seams: LaunchSeams,
}

impl ProviderRoutingHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    // The retry timer follows the selection: a failed local selection that may be retried
    // starts one, anything else stops it.
    let snapshot = app.state.selection_coordinator.snapshot();
    if app.hooks.provider_route.selection_effect.due(snapshot) {
        update_retry_timer(app, cx);
    }
    // The Codexa native runtime holds a model in memory; release it whenever the active
    // route changes.
    let route = &app.derived.active_route;
    let key = (route.provider_id, route.model_id.clone());
    if app.hooks.provider_route.codexa_effect.due(key) {
        let codexa = app.services.registry.codexa_native();
        if std::mem::replace(&mut app.hooks.provider_route.codexa_ran, true) {
            drop(codexa.unload(Some("Ubume closed or checkpoint changed.")));
        }
        drop(codexa.unload(Some("Active provider or checkpoint changed.")));
    }
}

/// What the application does when it ends: gives up the selection and releases the Codexa
/// native runtime.
pub fn ended(app: &mut App, _cx: &mut Cx<App>) {
    app.state.selection_coordinator.cancel();
    drop(
        app.services
            .registry
            .codexa_native()
            .unload(Some("Ubume closed or checkpoint changed.")),
    );
}

fn update_retry_timer(app: &mut App, cx: &mut Cx<App>) {
    let candidate = app.state.selection_coordinator.candidate.clone();
    let Some(retry) = app.hooks.provider_route.retry.as_mut() else {
        return;
    };
    let local = candidate
        .as_ref()
        .filter(|candidate| candidate.ptr_eq(&retry.probe.transaction))
        .and_then(|candidate| candidate.local())
        .filter(|local| local.phase == LocalSelectionPhase::Failed);
    let Some(local) = local else {
        cx.clear_timer_in(&mut retry.timer);
        return;
    };
    if retry.timer.is_none() && local.retryable != Some(false) {
        let id = retry.id;
        retry.timer = Some(cx.set_timeout(RETRY_AFTER, move |app, cx| {
            let Some(retry) = app.hooks.provider_route.retry.as_mut() else {
                return;
            };
            if retry.id != id {
                return;
            }
            retry.timer = None;
            let probe = retry.probe.clone();
            local_probe(app, cx, probe);
        }));
    }
}

// ─── Local server probes ─────────────────────────────────────────────────────────────────

fn set_backend_status(app: &mut App, backend: LocalBackendId, status: LocalBackendStatus) {
    let mut next: LocalBackendStatuses = app.state.local_backend_statuses.latest().clone();
    match backend {
        LocalBackendId::LmStudio => next.lm_studio = Some(status),
        LocalBackendId::Unsloth => next.unsloth = Some(status),
    }
    app.state.local_backend_statuses.replace(next);
}

fn bump_registry(app: &mut App) {
    app.state.registry_nonce.update(|nonce| nonce + 1);
}

fn local_connection_key(app: &App, backend: LocalBackendId) -> String {
    provider_connection_key(
        &app.services.host,
        ProviderId::Local,
        &app.services.workspace_root,
        app.state.provider_workspace_config.get(),
        Some(backend),
    )
}

/// Checks whether a local server is reachable and has a model loaded, and updates its picker
/// badge. Concurrent probes of the same server share one request. The outcome is an error
/// when the check itself could not be made.
fn probe_local_backend(
    app: &mut App,
    cx: &mut Cx<App>,
    backend: LocalBackendId,
) -> Later<App, ProbeOutcome> {
    let config = app.state.provider_workspace_config.get().clone();
    let connection = local_connection_key(app, backend);
    if let Some(existing) = app.hooks.provider_route.health_checks.get(&connection) {
        return existing.clone();
    }
    let hook = &mut app.hooks.provider_route;
    hook.next_owner += 1;
    let owner = Owner::Probe(hook.next_owner);
    hook.health_owners.insert(backend, owner);

    let current = app
        .state
        .local_backend_statuses
        .latest()
        .get(backend)
        .cloned();
    let label = match current {
        Some(status) if status.state == LocalBackendState::Ready => {
            format!("Refreshing · {}", status.label)
        }
        _ => "Checking…".to_string(),
    };
    set_backend_status(
        app,
        backend,
        LocalBackendStatus {
            state: LocalBackendState::Checking,
            label,
        },
    );

    let promise: Later<App, ProbeOutcome> = Later::new();
    app.hooks
        .provider_route
        .health_checks
        .insert(connection.clone(), promise.clone());
    let registry = app.services.registry.clone();
    let options = LocalCheckOptions {
        override_config: config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local))
            .cloned(),
        local_backend: Some(backend),
        ..LocalCheckOptions::default()
    };
    let settle = promise.clone();
    cx.spawn(
        "local-probe",
        move || {
            registry
                .local()
                .validate_local_provider(&options, true, None)
        },
        move |app, cx, outcome| {
            let status = match &outcome {
                Ok(validation) => local_backend_status_from_validation(
                    validation.status,
                    validation.message.as_deref(),
                    validation.diagnostics.as_ref(),
                ),
                Err(message) => local_backend_status_from_error(message),
            };
            // Only the probe that still owns the badge, on the connection it started on.
            let owns = app.hooks.provider_route.health_owners.get(&backend) == Some(&owner)
                && local_connection_key(app, backend) == connection;
            if owns {
                set_backend_status(app, backend, status);
            }
            if app
                .hooks
                .provider_route
                .health_checks
                .get(&connection)
                .is_some_and(|held| held.same(&settle))
            {
                app.hooks.provider_route.health_checks.remove(&connection);
            }
            settle.settle(cx, outcome);
        },
    );
    promise
}

/// Checks which local servers answer.
pub fn probe_local_backends(app: &mut App, cx: &mut Cx<App>) {
    let _ = probe_local_backend(app, cx, LocalBackendId::LmStudio);
    let _ = probe_local_backend(app, cx, LocalBackendId::Unsloth);
}

// ─── Picker navigation ───────────────────────────────────────────────────────────────────

/// Opens the provider picker. Mistral's active Vibe model is refreshed in the background
/// because it lives in Vibe's own config, not Ubume's.
pub fn open_provider_picker(app: &mut App, cx: &mut Cx<App>) {
    app.state.model_picker_open = false;
    app.state.selection_coordinator.navigate(None);
    app.state.screen.set(Screen::ProviderPicker);

    let workspace = app.services.workspace_root.clone();
    let host = Arc::clone(&app.services.host);
    let detected = detect_vibe_active_model(&workspace, &host);
    let mut mistral = app
        .state
        .provider_diagnostics
        .get("mistral")
        .cloned()
        .unwrap_or_default();
    mistral.insert(
        "selectedModel".to_string(),
        DiagnosticValue::Text(detected.model_id),
    );
    mistral.insert(
        "availabilityStatus".to_string(),
        DiagnosticValue::Text("checking".to_string()),
    );
    app.state
        .provider_diagnostics
        .insert("mistral".to_string(), mistral);

    let (lookup_workspace, lookup_host) = (workspace.clone(), Arc::clone(&host));
    cx.spawn(
        "vibe-lookup",
        move || {
            resolve_vibe_executable(
                VibeResolveOptions {
                    cwd: Some(&lookup_workspace),
                    platform: None,
                    run_shell_command: None,
                    run_command: None,
                },
                &lookup_host,
                &RealFiles,
            )
        },
        move |app, _cx, resolved| {
            let detected = detect_vibe_active_model(&workspace, &host);
            let mut record = Diagnostics::new();
            let selected = DiagnosticValue::Text(detected.model_id);
            let text = |value: &str| DiagnosticValue::Text(value.to_string());
            match resolved {
                Ok(command) => {
                    let available = command.as_ref().is_some_and(|command| !command.is_empty());
                    record.insert(
                        "resolvedCommand".to_string(),
                        command.map_or(DiagnosticValue::Null, DiagnosticValue::Text),
                    );
                    record.insert("selectedModel".to_string(), selected);
                    record.insert("modelSource".to_string(), text(detected.source.id()));
                    if let Some(path) = detected.config_path {
                        record.insert("configPath".to_string(), DiagnosticValue::Text(path));
                    }
                    record.insert(
                        "availabilityStatus".to_string(),
                        text(if available {
                            "available"
                        } else {
                            "unavailable"
                        }),
                    );
                }
                Err(_) => {
                    record.insert("selectedModel".to_string(), selected);
                    record.insert("resolvedCommand".to_string(), DiagnosticValue::Null);
                    record.insert("availabilityStatus".to_string(), text("unavailable"));
                }
            }
            app.state
                .provider_diagnostics
                .insert("mistral".to_string(), record);
            bump_registry(app);
        },
    );
}

fn show_model_picker(app: &mut App) {
    app.state.model_picker_open = true;
    app.state.intended_input_mode = InputMode::ModelPicker;
    app.state.intended_focus_target = FocusTargetId::ModelPicker;
    app.state.screen.set(Screen::ModelPicker);
}

/// Opens the model picker scoped to `provider` (the "pending" provider).
fn open_model_picker_for(app: &mut App, cx: &mut Cx<App>, provider: ProviderId) {
    let _ = ensure_provider_models(app, cx, provider, false);
    app.state.pending_route_provider_id.set(Some(provider));
    show_model_picker(app);
}

/// Returns to chat and hands the chosen model to the shared activation path.
fn activate_model(
    app: &mut App,
    cx: &mut Cx<App>,
    provider: ProviderId,
    model: &str,
    reasoning: &str,
    local_backend: Option<LocalBackendId>,
) {
    app.state.intended_input_mode = InputMode::Chat;
    app.state.intended_focus_target = FocusTargetId::Composer;
    app.state.screen.set(Screen::Main);
    set_model_and_reasoning_with_notice(app, cx, model, reasoning, Some(provider), local_backend);
}

/// Reports (once per distinct message) that a provider cannot be routed in Ubume.
fn report_route_unavailable(app: &mut App, provider: &ProviderConfig) {
    let message = route_unavailable_message(provider);
    if app
        .state
        .provider_route_errors
        .get(provider.id.id())
        .map(String::as_str)
        != Some(message.as_str())
    {
        app.append_event(Notice::System, "Provider route unavailable", &message);
        app.state
            .provider_route_errors
            .insert(provider.id.id().to_string(), message);
    }
}

// ─── Picker actions ──────────────────────────────────────────────────────────────────────

fn set_workspace_default_with_notice(app: &mut App, provider_id: ProviderId) {
    let Some(provider) = find_provider(&app.derived.providers, provider_id).cloned() else {
        app.append_event(
            Notice::Error,
            "Provider unavailable",
            &format!("Unknown provider: {}", provider_id.id()),
        );
        return;
    };
    match update_provider_workspace_config(app, |latest| {
        set_provider_workspace_default(latest, provider_id)
    }) {
        Ok(()) => {
            app.state.screen.set(Screen::Main);
            let active = app
                .derived
                .active_provider()
                .map_or("OpenAI", |provider| provider.display_name.as_str());
            let label = format!("{active} / {}", app.derived.runtime().model);
            let configured = app
                .services
                .registry
                .is_provider_route_configured(provider_id, &app.services.host.env);
            let notice = workspace_default_notice(&provider, configured, &label);
            app.append_event(Notice::System, "Provider default updated", &notice);
        }
        Err(message) => app.append_event(Notice::Error, "Provider default failed", &message),
    }
}

/// "Use in Ubume" for Local: remember the chosen server, check it, and if a model is loaded
/// activate it. The check's result is ignored when the user went elsewhere in the meantime.
fn route_to_local_provider(
    app: &mut App,
    cx: &mut Cx<App>,
    selected: Option<LocalBackendId>,
    always_pick: bool,
) {
    let config = app.state.provider_workspace_config.get().clone();
    let backend = resolve_local_backend(&config, selected);
    let connection = local_connection_key(app, backend);
    let local_settings = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Local));
    let resolved = resolve_local_connection(local_settings, backend, &app.services.host);
    let snapshot = ProviderWorkspaceOverride {
        base_url: Some(resolved.base_url.clone()),
        api_key: Some(resolved.api_key.clone()),
        ..resolved.settings.clone()
    };
    app.services.registry.catalog().cancel_pending(
        ProviderId::Local,
        &app.services.host,
        Some(&CatalogContext {
            provider_config: Some(snapshot.clone()),
            local_backend: Some(backend),
            ..CatalogContext::new(&app.services.workspace_root)
        }),
    );
    let transaction = app
        .state
        .selection_coordinator
        .begin_local(backend, &connection, &snapshot);
    // An older health request may finish after this explicit selection.
    app.hooks
        .provider_route
        .health_owners
        .insert(backend, Owner::Selection(transaction.id()));
    app.state
        .pending_route_provider_id
        .set(Some(ProviderId::Local));
    app.state.model_selection_in_flight = true;
    // The backend page stays visible during the check; it provides cancel and retry.
    let probe = LocalProbe {
        transaction,
        backend,
        connection,
        config,
        snapshot,
        base_url: resolved.base_url,
        always_pick,
    };
    let hook = &mut app.hooks.provider_route;
    hook.next_retry += 1;
    let id = hook.next_retry;
    let replaced = hook.retry.replace(RetryAttempt {
        id,
        probe: probe.clone(),
        timer: None,
    });
    if let Some(mut old) = replaced {
        // The old attempt can no longer own the selection, so its timer would do nothing.
        cx.clear_timer_in(&mut old.timer);
    }
    local_probe(app, cx, probe);
}

fn connection_changed(app: &mut App, probe: &LocalProbe) {
    app.state.selection_coordinator.update_local(
        &probe.transaction,
        LocalSelectionChanges {
            phase: Some(LocalSelectionPhase::Failed),
            retryable: Some(Some(false)),
            message: Some(Some(CONNECTION_CHANGED.to_string())),
            ..LocalSelectionChanges::default()
        },
    );
    app.state.model_selection_in_flight = false;
}

fn owns_selection(app: &App, probe: &LocalProbe) -> bool {
    app.state
        .selection_coordinator
        .owns_navigation(&probe.transaction)
}

/// One go at a local server selection: check the server and, when a model is loaded, go on.
fn local_probe(app: &mut App, cx: &mut Cx<App>, probe: LocalProbe) {
    if !owns_selection(app, &probe) {
        return;
    }
    if local_connection_key(app, probe.backend) != probe.connection {
        connection_changed(app, &probe);
        return;
    }
    app.state.selection_coordinator.update_local(
        &probe.transaction,
        LocalSelectionChanges::phase(LocalSelectionPhase::Checking),
    );
    set_backend_status(
        app,
        probe.backend,
        LocalBackendStatus {
            state: LocalBackendState::Checking,
            label: "Connecting…".to_string(),
        },
    );
    let registry = app.services.registry.clone();
    let options = LocalCheckOptions {
        override_config: Some(probe.snapshot.clone()),
        local_backend: Some(probe.backend),
        ..LocalCheckOptions::default()
    };
    let signal = probe.transaction.signal().clone();
    cx.spawn(
        "local-selection",
        move || {
            registry
                .local()
                .validate_local_provider(&options, true, Some(&signal))
        },
        move |app, cx, outcome| local_probe_answered(app, cx, &probe, outcome),
    );
}

/// What a local selection does with the server's answer, if it is still wanted.
fn local_probe_answered(
    app: &mut App,
    cx: &mut Cx<App>,
    probe: &LocalProbe,
    outcome: ProbeOutcome,
) {
    let validation = match outcome {
        Ok(validation) => validation,
        Err(message) => {
            if !owns_selection(app, probe) {
                return;
            }
            ProviderRouteValidationResult {
                discovery: None,
                failure: None,
                status: RouteReadiness::NotConfigured,
                provider_id: ProviderId::Local,
                backend_kind: ProviderBackendKind::Unavailable,
                message: Some(message),
                diagnostics: None,
            }
        }
    };
    if !owns_selection(app, probe) {
        return;
    }
    if local_connection_key(app, probe.backend) != probe.connection {
        connection_changed(app, probe);
        return;
    }
    let badge = local_backend_status_from_validation(
        validation.status,
        validation.message.as_deref(),
        validation.diagnostics.as_ref(),
    );
    set_backend_status(app, probe.backend, badge.clone());
    let discovery = validation.discovery.clone().unwrap_or_else(|| {
        app.services
            .registry
            .local()
            .discover_local_models(&Tri::Value(probe.snapshot.clone()), Some(probe.backend))
    });
    let now = app.services.clock.now_ms();
    app.state.selection_coordinator.update_local(
        &probe.transaction,
        LocalSelectionChanges {
            validation: Some(Some(validation.clone())),
            discovery: Some(Some(discovery.clone())),
            checked_at: Some(Some(now)),
            ..LocalSelectionChanges::default()
        },
    );
    if validation.status != RouteReadiness::Ready {
        let reason = validation.message.clone().unwrap_or_else(|| {
            format!(
                "{} is unavailable at {}.",
                probe.backend.id(),
                probe.base_url
            )
        });
        app.state.selection_coordinator.update_local(
            &probe.transaction,
            LocalSelectionChanges {
                phase: Some(LocalSelectionPhase::Failed),
                message: Some(Some(format!(
                    "{reason} Previous connection unchanged. Press Enter to retry or Escape to cancel."
                ))),
                ..LocalSelectionChanges::default()
            },
        );
        set_backend_status(
            app,
            probe.backend,
            LocalBackendStatus {
                state: badge.state,
                label: format!("{} · selection unchanged", badge.label),
            },
        );
        app.state.model_selection_in_flight = false;
        return;
    }
    let models: Vec<_> = discovery
        .models
        .iter()
        .filter(|model| model.available != Tri::Value(false))
        .collect();
    let reasoning = local_backend_settings(
        probe
            .config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local)),
        probe.backend,
    )
    .current_reasoning
    .unwrap_or_default();
    let previous = probe.transaction.route().model_id;
    let previous_choice_missing =
        !previous.is_empty() && !models.iter().any(|model| model.model_id == previous);
    if models.len() != 1 || probe.always_pick || previous_choice_missing {
        app.state.selection_coordinator.update_local(
            &probe.transaction,
            LocalSelectionChanges {
                phase: Some(LocalSelectionPhase::Picking),
                message: Some(None),
                ..LocalSelectionChanges::default()
            },
        );
        app.state.model_selection_in_flight = false;
        show_model_picker(app);
        bump_registry(app);
    } else {
        app.state.model_picker_open = false;
        let model = models[0].model_id.clone();
        activate_model(
            app,
            cx,
            ProviderId::Local,
            &model,
            &reasoning,
            Some(probe.backend),
        );
    }
}

/// "Use in Ubume" for every provider except Local: activate the saved model when it is known
/// to be usable, otherwise open this provider's picker.
fn route_to_provider(app: &mut App, cx: &mut Cx<App>, provider: &ProviderConfig) {
    let discovery = app
        .services
        .registry
        .discover_provider_models(provider.id, None)
        .into_result();
    let config = app.state.provider_workspace_config.get();
    let saved_model = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider.id))
        .and_then(|saved| saved.current_model.clone())
        .unwrap_or_else(|| provider.current_model.clone());
    let connection = provider_connection_key(
        &app.services.host,
        provider.id,
        &app.services.workspace_root,
        config,
        None,
    );
    let rejected = app
        .state
        .selection_coordinator
        .state(&connection, &saved_model)
        .is_some_and(|state| state.status == SelectedModelStatus::Unavailable);
    let activation = resolve_provider_activation(&ActivationInput {
        provider,
        config,
        discovery: &discovery,
        rejected,
        catalog_marks_unavailable: is_catalog_model_unavailable(&discovery, &saved_model),
        session_reasoning_level: &app.derived.runtime().reasoning_level,
    });
    match activation {
        ProviderActivation::Activate { model, reasoning } => {
            activate_model(app, cx, provider.id, &model, &reasoning, None);
        }
        ProviderActivation::PickModel => open_model_picker_for(app, cx, provider.id),
    }
}

fn select_model_for(app: &mut App, cx: &mut Cx<App>, provider: ProviderId) {
    if provider == ProviderId::Openai && app.state.model_capabilities.get().is_none() {
        let _ = refresh_model_capabilities(app, cx, false, false);
    }
    open_model_picker_for(app, cx, provider);
}

fn refresh_models_for(app: &mut App, cx: &mut Cx<App>, provider: &ProviderConfig) {
    let name = provider.display_name.clone();
    let id = provider.id;
    app.append_event(
        Notice::System,
        "Model discovery",
        &format!("Refreshing models for {name}..."),
    );
    ensure_provider_models(app, cx, id, true).then(cx, move |app, _cx, ()| {
        let discovery = app.services.registry.discover_provider_models(id, None);
        let notice = if discovery.freshness == Some(InventoryFreshness::Unverified) {
            Notice::Error
        } else {
            Notice::System
        };
        let message = discovery
            .message
            .clone()
            .unwrap_or_else(|| format!("Loaded {} models for {name}.", discovery.models.len()));
        app.append_event(notice, "Model discovery", &message);
        bump_registry(app);
    });
}

fn run_local_provider_diagnostics(app: &mut App, cx: &mut Cx<App>) {
    app.append_event(
        Notice::System,
        "Local diagnostics",
        "Running Local provider diagnostics...",
    );
    let registry = app.services.registry.clone();
    let options = LocalDiagnosticsOptions {
        local_config: app
            .state
            .provider_workspace_config
            .get()
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local))
            .cloned(),
        ..LocalDiagnosticsOptions::default()
    };
    cx.spawn(
        "local-diagnostics",
        move || registry.local().run_local_diagnostics(&options),
        |app, _cx, message| {
            let discovery = app
                .services
                .registry
                .discover_provider_models(ProviderId::Local, None);
            if let Some(diagnostics) = &discovery.diagnostics {
                app.state
                    .provider_diagnostics
                    .insert("local".to_string(), diagnostics.clone());
            }
            if discovery.status == RouteReadiness::Ready {
                app.state.provider_route_errors.shift_remove("local");
            } else if let Some(reason) = discovery.message.as_deref().filter(|m| !m.is_empty()) {
                app.state
                    .provider_route_errors
                    .insert("local".to_string(), reason.to_string());
            }
            app.append_event(Notice::System, "Local diagnostics", &message);
            bump_registry(app);
        },
    );
}

fn run_google_provider_diagnostics(app: &mut App, cx: &mut Cx<App>) {
    app.append_event(
        Notice::System,
        "Google diagnostics",
        "Running Google provider diagnostics...",
    );
    let registry = app.services.registry.clone();
    let workspace = app.services.workspace_root.clone();
    let configured = app
        .state
        .provider_workspace_config
        .get()
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Google))
        .and_then(|google| google.antigravity_command_path.clone());
    cx.spawn(
        "google-diagnostics",
        move || {
            registry
                .antigravity()
                .validate_antigravity_route(&ValidateAgyOptions {
                    cwd: Some(&workspace),
                    configured_path: configured.as_deref(),
                    run_command: None,
                    platform: None,
                    signal: None,
                    force_refresh: false,
                })
        },
        |app, _cx, outcome| {
            let validation = match outcome {
                Ok(validation) => validation,
                Err(message) => {
                    app.append_event(Notice::Error, "Google diagnostics failed", &message);
                    return;
                }
            };
            if let Some(diagnostics) = &validation.diagnostics {
                app.state
                    .provider_diagnostics
                    .insert("google".to_string(), diagnostics.clone());
            }
            if validation.status == RouteReadiness::Ready {
                app.state.provider_route_errors.shift_remove("google");
                let discovery = app
                    .services
                    .registry
                    .discover_provider_models(ProviderId::Google, None);
                let message = validation.message.clone().unwrap_or_else(|| {
                    format!(
                        "Google Antigravity CLI is ready ({} models available).",
                        discovery.models.len()
                    )
                });
                app.append_event(Notice::System, "Google diagnostics", &message);
            } else {
                let message = validation
                    .message
                    .clone()
                    .unwrap_or_else(|| "Google Antigravity CLI is unavailable.".to_string());
                app.state
                    .provider_route_errors
                    .insert("google".to_string(), message.clone());
                app.append_event(Notice::Error, "Google diagnostics failed", &message);
            }
            bump_registry(app);
        },
    );
}

// ─── Launching a provider's own tool ─────────────────────────────────────────────────────

/// What the checks before the terminal is handed over found.
enum Prepared {
    /// The tool can be started: its name and the launch.
    Ready(String, ProviderLaunchSpec),
    /// Nothing to start: the launch ended before it began.
    Done(ProviderLaunchResult),
    /// The launch could not even be prepared.
    Failed(String),
}

/// Everything the reference's launch does before it touches the terminal: Mistral finds
/// `vibe`, the command is checked, Google's is verified, and the executable must exist.
fn prepare_launch(
    provider: &ProviderConfig,
    cwd: &str,
    host: &Host,
    command_exists: Option<&CommandExists>,
) -> Prepared {
    let mut provider = provider.clone();
    if provider.id == ProviderId::Mistral {
        let resolved = resolve_vibe_executable(
            VibeResolveOptions {
                cwd: Some(cwd),
                platform: None,
                run_shell_command: None,
                run_command: None,
            },
            host,
            &RealFiles,
        );
        match resolved {
            Err(message) => return Prepared::Failed(message),
            Ok(executable) => match executable.filter(|executable| !executable.is_empty()) {
                None => {
                    return Prepared::Done(ProviderLaunchResult::MissingCommand {
                        message: MISTRAL_VIBE_MISSING_MESSAGE.to_string(),
                    });
                }
                Some(executable) => {
                    provider.launch_command = Some(ProviderLaunchCommand {
                        executable,
                        args: Vec::new(),
                    });
                }
            },
        }
    }
    let spec = match build_provider_launch_spec(&provider, cwd, host) {
        Ok(spec) => spec,
        Err(result) => return Prepared::Done(result),
    };
    if provider.id == ProviderId::Google
        && let Err(message) = verify_agy_executable(
            &spec.executable,
            &VerifyAgyOptions {
                cwd: cwd.to_string(),
                ..VerifyAgyOptions::default()
            },
            host,
        )
    {
        return Prepared::Done(ProviderLaunchResult::MissingCommand { message });
    }
    let available = match command_exists {
        Some(command_exists) => command_exists(&spec.executable),
        None => command_exists_on_path(&spec.executable, host, &RealFiles),
    };
    if !available {
        return Prepared::Done(ProviderLaunchResult::MissingCommand {
            message: format!(
                "{} could not be launched because `{}` is not installed or not available on PATH.",
                provider.display_name, spec.executable
            ),
        });
    }
    Prepared::Ready(provider.display_name.clone(), spec)
}

/// What happens after a provider's tool has run, or could not.
fn finish_launch(
    app: &mut App,
    cx: &mut Cx<App>,
    provider: ProviderId,
    result: ProviderLaunchResult,
) {
    // The external CLI may have changed its own model or login state.
    let _ = ensure_provider_models(app, cx, provider, true);
    let mistral_failed = provider == ProviderId::Mistral
        && matches!(
            result,
            ProviderLaunchResult::MissingCommand { .. } | ProviderLaunchResult::SpawnError { .. }
        );
    if mistral_failed {
        app.append_event(
            Notice::Error,
            "Mistral Vibe launch failed",
            result.message(),
        );
    } else {
        app.append_event(Notice::System, "Provider launch", result.message());
    }
}

/// Launches a provider's own CLI in place of Ubume's UI.
///
/// A real executable check runs first: a missing CLI is a setup state, not a launch error
/// the user should have to decode after Ubume has already handed over the terminal. When the
/// check passes, the action is run again with the bypass flag set, so the launch uses the
/// registry and run state of that moment.
fn launch_provider(app: &mut App, cx: &mut Cx<App>, provider: &ProviderConfig) {
    let provider_id = provider.id;
    if let Some(command) = provider
        .launch_command
        .as_ref()
        .filter(|command| !command.executable.is_empty())
        && !app.state.provider_launch_bypass
    {
        let executable = command.executable.clone();
        let host = Arc::clone(&app.services.host);
        let seam = app.hooks.provider_route.seams.command_exists.clone();
        cx.spawn(
            "command-exists",
            move || match seam {
                Some(command_exists) => command_exists(&executable),
                None => command_exists_on_path(&executable, &host, &RealFiles),
            },
            move |app, cx, available| {
                if !available {
                    app.state.provider_setup.set(Some(provider_id));
                    app.state.screen.set(Screen::ProviderSetup);
                    return;
                }
                app.state.provider_launch_bypass = true;
                handle_provider_action(app, cx, provider_id, ProviderPickerAction::Launch, None);
            },
        );
        return;
    }
    app.state.provider_launch_bypass = false;

    if app.busy() {
        app.append_event(
            Notice::System,
            "Busy",
            "Finish the current run before launching a provider CLI.",
        );
        return;
    }

    app.state.screen.set(Screen::Main);
    let suffix = if provider_id == ProviderId::Mistral {
        format!(" / {}", provider.current_model)
    } else {
        String::new()
    };
    app.append_event(
        Notice::System,
        "Provider launch",
        &format!(
            "Suspending Ubume and launching {}{suffix}. Ubume will resume when the external CLI exits.",
            provider.display_name
        ),
    );

    let provider = provider.clone();
    let host = Arc::clone(&app.services.host);
    let cwd = app.services.workspace_root.clone();
    let seams = app.hooks.provider_route.seams.clone();
    let command_exists = seams.command_exists.clone();
    cx.spawn(
        "provider-prepare",
        move || prepare_launch(&provider, &cwd, &host, command_exists.as_deref()),
        move |app, cx, prepared| match prepared {
            Prepared::Done(result) => finish_launch(app, cx, provider_id, result),
            Prepared::Failed(message) => {
                app.append_event(Notice::Error, "Provider launch failed", &message);
            }
            Prepared::Ready(name, spec) => {
                hand_over_terminal(app, cx, provider_id, name, spec, seams);
            }
        },
    );
}

/// Hands the terminal to the provider's tool until it exits. Mouse reporting is off for the
/// tool and stays off afterwards (the terminal does that when it is lent), and the tool
/// starts on a line of its own.
fn hand_over_terminal(
    app: &mut App,
    cx: &mut Cx<App>,
    provider: ProviderId,
    name: String,
    spec: ProviderLaunchSpec,
    seams: LaunchSeams,
) {
    let host = Arc::clone(&app.services.host);
    let _ = cx.terminal.write("\n");
    let lent = cx.lend_terminal(
        "provider-cli",
        move || {
            launch_cli_command(
                &name,
                &spec,
                LaunchCliOptions {
                    spawn: seams
                        .spawner
                        .as_deref()
                        .map(|spawner| spawner as &dyn CliSpawner),
                    command_exists: seams
                        .command_exists
                        .as_deref()
                        .map(|exists| exists as &dyn Fn(&str) -> bool),
                    ..LaunchCliOptions::default()
                },
                &host,
            )
        },
        move |app, cx, result| finish_launch(app, cx, provider, result),
    );
    if let Err(error) = lent {
        app.append_event(Notice::Error, "Provider launch failed", &error.to_string());
    }
}

// ─── The single entry point ──────────────────────────────────────────────────────────────

/// Does what was chosen for a provider in the picker.
///
/// Actions that change which provider the user is working with (`use-in-ubume`,
/// `select-model`, `cancel`) first take navigation ownership and cancel any model check in
/// flight, so a late result from the previous provider cannot commit, steal focus or clear
/// the busy state.
pub fn handle_provider_action(
    app: &mut App,
    cx: &mut Cx<App>,
    provider_id: ProviderId,
    action: ProviderPickerAction,
    selected_local_backend: Option<LocalBackendId>,
) {
    if matches!(
        action,
        ProviderPickerAction::UseInUbume
            | ProviderPickerAction::SelectModel
            | ProviderPickerAction::Cancel
    ) {
        let coordinator = &mut app.state.selection_coordinator;
        coordinator.navigate(Some(provider_id));
        coordinator.cancel();
        app.state.model_selection_in_flight = false;
    }

    if action == ProviderPickerAction::Cancel {
        app.state.pending_route_provider_id.set(None);
        app.state.model_picker_open = false;
        app.state.screen.set(Screen::Main);
        return;
    }
    if action == ProviderPickerAction::SetDefault {
        set_workspace_default_with_notice(app, provider_id);
        return;
    }

    let Some(provider) = find_provider(&app.derived.providers, provider_id).cloned() else {
        app.state.screen.set(Screen::Main);
        app.append_event(
            Notice::Error,
            "Provider unavailable",
            &format!("Unknown provider: {}", provider_id.id()),
        );
        return;
    };
    let routable = |app: &App| {
        app.services
            .registry
            .is_provider_routable_in_ubume(provider_id, &app.services.host.env)
    };

    match action {
        ProviderPickerAction::UseInUbume => {
            if !routable(app) {
                report_route_unavailable(app, &provider);
            } else if provider_id == ProviderId::Local {
                route_to_local_provider(app, cx, selected_local_backend, false);
            } else {
                route_to_provider(app, cx, &provider);
            }
        }
        ProviderPickerAction::SelectModel => {
            if provider_id == ProviderId::Local {
                let backend = selected_local_backend.or(app.derived.active_route.local_backend);
                route_to_local_provider(app, cx, backend, true);
            } else {
                select_model_for(app, cx, provider_id);
            }
        }
        ProviderPickerAction::RefreshModels => {
            let candidate = app.state.selection_coordinator.candidate.clone();
            if provider_id == ProviderId::Local
                && let Some(candidate) = candidate.filter(|candidate| candidate.local().is_some())
            {
                route_to_local_provider(app, cx, candidate.route().local_backend, true);
            } else if routable(app) {
                refresh_models_for(app, cx, &provider);
            } else {
                report_route_unavailable(app, &provider);
            }
        }
        ProviderPickerAction::RunDiagnostics => match provider_id {
            ProviderId::Local => {
                app.state.screen.set(Screen::Main);
                run_local_provider_diagnostics(app, cx);
            }
            ProviderId::Google => {
                app.state.screen.set(Screen::Main);
                run_google_provider_diagnostics(app, cx);
            }
            _ => app.append_event(
                Notice::Error,
                "Provider diagnostics unavailable",
                &format!(
                    "Diagnostics are not implemented for {}.",
                    provider.display_name
                ),
            ),
        },
        ProviderPickerAction::Launch => launch_provider(app, cx, &provider),
        ProviderPickerAction::Cancel | ProviderPickerAction::SetDefault => {}
    }
}

// ─── Provider CLI setup ──────────────────────────────────────────────────────────────────

/// What a setup would run for `provider` on this platform, and the name it is reported under.
/// `None` when the provider has nothing to install and its launch is tried directly instead.
pub fn setup_command(app: &App, provider: ProviderId) -> Option<(String, SetupSpawn)> {
    let windows = app.services.host.platform.is_windows();
    let plan = get_provider_setup_plan(provider, windows);
    let install = plan.install_command.filter(|command| !command.is_empty())?;
    let label = find_provider(&app.derived.providers, provider)
        .map_or(provider.id(), |provider| provider.display_name.as_str())
        .to_string();
    Some((
        label,
        build_setup_spawn(&install, &plan.setup_command, windows),
    ))
}

fn start_setup(setup: &SetupSpawn, cwd: &str, env: &Env) -> SetupEnd {
    let started = std::process::Command::new(&setup.command)
        .args(&setup.args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter())
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status();
    match started {
        Ok(status) => SetupEnd::Exited(status.code().map(i64::from)),
        Err(error) => {
            SetupEnd::NotStarted(match ubume_core::node_error::code_and_description(&error) {
                Some((code, _)) => format!("spawn {} {code}", setup.command),
                None => format!("spawn {} failed: {error}", setup.command),
            })
        }
    }
}

/// Installs and sets up a provider CLI in the foreground terminal.
///
/// Providers with user-supplied commands cannot be safely installed by Ubume; for those the
/// launch is tried directly so the user still has a path forward after manual setup.
pub fn run_provider_setup(app: &mut App, cx: &mut Cx<App>, provider: ProviderId) {
    let Some((label, setup)) = setup_command(app, provider) else {
        app.state.provider_launch_bypass = true;
        app.state.provider_setup.set(None);
        app.state.screen.set(Screen::ProviderPicker);
        handle_provider_action(app, cx, provider, ProviderPickerAction::Launch, None);
        return;
    };
    app.state.provider_setup.set(None);
    app.state.screen.set(Screen::Main);
    // The sign-in helper never runs inside the workspace: it could pick up files from it.
    let cwd = ubume_core::terminal::external_editor::temp_dir(&app.services.host);
    let env = app.services.host.env.clone();
    let runner = app.hooks.provider_route.seams.setup.clone();
    let lent = cx.lend_terminal(
        "provider-setup",
        move || match runner {
            Some(runner) => runner(&setup, &cwd),
            None => start_setup(&setup, &cwd, &env),
        },
        move |app, cx, end| match end {
            SetupEnd::NotStarted(message) => {
                app.append_event(Notice::Error, &format!("{label} setup failed"), &message);
            }
            SetupEnd::Exited(Some(0)) => {
                let _ = ensure_provider_models(app, cx, provider, true);
                app.append_event(
                    Notice::System,
                    &format!("{label} setup"),
                    "Installation and setup finished. Reopen the provider picker to launch it.",
                );
            }
            SetupEnd::Exited(Some(code)) => app.append_event(
                Notice::Error,
                &format!("{label} setup failed"),
                &format!("The setup process exited with code {code}."),
            ),
            SetupEnd::Exited(None) => {}
        },
    );
    if let Err(error) = lent {
        app.append_event(Notice::Error, "Provider setup failed", &error.to_string());
    }
}

/// Gives up choosing a local server.
pub fn cancel_local_selection(app: &mut App, _cx: &mut Cx<App>) {
    let local = app
        .state
        .selection_coordinator
        .candidate
        .as_ref()
        .is_some_and(|candidate| candidate.local().is_some());
    if local {
        app.state.selection_coordinator.cancel();
    }
    app.state.pending_route_provider_id.set(None);
    app.state.model_selection_in_flight = false;
}
