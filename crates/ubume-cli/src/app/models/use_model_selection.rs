//! Port of `src/app/models/useModelSelection.ts`: mode, plan mode, reasoning and model
//! selection.
//!
//! [`set_model_and_reasoning_with_notice`] is the **single activation path** for a provider
//! route: the model picker, `/model`, provider "Use in Ubume" and the Local backend probe all
//! end here. It runs one selection *transition* owned by the session's
//! [`SelectionCoordinator`](ubume_core::models::selection_coordinator::SelectionCoordinator):
//!
//! 1. Build the candidate route and begin a transition. Beginning a transition cancels any
//!    older one, so only the newest selection can commit.
//! 2. Bring the picked reasoning to what the model offers. No selection fails because of it.
//! 3. Validate the route with the provider (on another thread; cancellable).
//! 4. Save it to `providers.json`, with the reasoning as it was picked. A failed save commits
//!    nothing.
//! 5. Publish: commit the transition and update the session's model.
//!
//! Any failure "recovers" instead of committing: the previous route and saved preferences stay
//! in place, a model rejection is recorded against the provider connection, and (if this
//! selection still owns navigation) the failing provider's model picker opens so the user can
//! choose another model. Stale transitions are ignored at every step, so an older validation
//! cannot report errors, steal focus or clear a newer selection's busy state.

use ubume_core::config::persistence::save_runtime_mode_preference;
use ubume_core::config::settings::{Mode, format_mode_label, next_rotating_mode};
use ubume_core::models::codex_model_capabilities::{CodexModelCapabilities, find_model_capability};
use ubume_core::models::model_catalog::provider_connection_key;
use ubume_core::models::reasoning_control::{KnownReasoning, ReasoningTool};
use ubume_core::models::selection_coordinator::{
    LocalSelectionChanges, LocalSelectionPhase, SelectionTransition,
};
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::saved_model_reasoning;
use ubume_core::provider_runtime::context_metadata::ResolveModelContextLengthOptions;
use ubume_core::provider_runtime::failures::classify_provider_failure;
use ubume_core::provider_runtime::models::route_models_to_codex_capabilities;
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderModelDiscoveryResult, ProviderRoute,
    ProviderRouteValidationRequest, ProviderRouteValidationResult, RouteReadiness,
    RuntimeAvailability,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::UiStateAction;
use ubume_core::session::plan_flow::reset_plan_flow;
use ubume_core::session::types::Screen;
use ubume_json::{Tri, Value, json};

use super::selection_logic::{
    CONNECTION_CHANGED_MESSAGE, SELECTION_SAVE_FAILED_MESSAGE, build_candidate_route,
    classify_validation_failure, google_reasoning_models,
};
use super::use_model_catalog::ensure_provider_models;
use crate::app::lifecycle::use_focus_routing::return_to_chat_mode;
use crate::app::providers::use_active_provider_route::mark_provider_availability;
use crate::app::settings::use_runtime_settings::{
    persist_active_route, persist_model_reasoning, update_runtime_config,
};
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ModelSelectionHook {}

impl ModelSelectionHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them. This module's
/// only effect is a cleanup that runs when the application ends: see [`ended`].
pub fn effects(_app: &mut App, _cx: &mut Cx<App>) {}

/// Cancels any selection still being validated. Called when the application ends.
pub fn ended(app: &mut App) {
    app.state.selection_coordinator.cancel();
}

/// Changes the permission mode and says so.
pub fn set_mode_with_notice(app: &mut App, _cx: &mut Cx<App>, next: Mode) {
    update_runtime_config(app, |runtime| {
        runtime.mode = next;
        runtime.plan_mode = false;
    });
    save_runtime_mode_preference(&app.services.host, next, false);
    app.state.screen.set(Screen::Main);
    app.append_event(
        Notice::System,
        "Mode updated",
        &format!(
            "Execution mode switched to {}.",
            format_mode_label(next.id())
        ),
    );
}

/// Goes to the next permission mode.
pub fn cycle_mode_with_notice(app: &mut App, _cx: &mut Cx<App>) {
    let runtime = app.derived.runtime();
    let next = next_rotating_mode(runtime.mode, runtime.plan_mode);
    update_runtime_config(app, |runtime| {
        runtime.mode = next.mode;
        runtime.plan_mode = next.plan_mode;
    });
    save_runtime_mode_preference(&app.services.host, next.mode, next.plan_mode);
    if !next.plan_mode {
        app.state.plan_flow.set(reset_plan_flow());
    }
}

/// Turns planning on or off and says so.
pub fn set_plan_mode_with_notice(app: &mut App, _cx: &mut Cx<App>, enabled: bool) {
    update_runtime_config(app, |runtime| runtime.plan_mode = enabled);
    save_runtime_mode_preference(&app.services.host, app.derived.runtime().mode, enabled);
    if !enabled {
        app.state.plan_flow.set(reset_plan_flow());
    }
    app.append_event(
        Notice::System,
        "Plan mode",
        &format!(
            "Plan mode {}.",
            if enabled { "enabled" } else { "disabled" }
        ),
    );
}

/// Turns planning on when it is off, and off when it is on.
pub fn toggle_plan_mode_with_notice(app: &mut App, cx: &mut Cx<App>) {
    let enabled = !app.derived.runtime().plan_mode;
    set_plan_mode_with_notice(app, cx, enabled);
}

/// Changes the reasoning of the active route's model and saves it as the one picked for that
/// model. An empty level, or `default`, is Default. On Google the level is part of the model's
/// name, so another level is another model.
///
/// With `--model` on the command line, and while no route was ever saved, only the pick for the
/// model is saved: neither must become the workspace's model because its reasoning changed.
pub fn set_reasoning_with_notice(app: &mut App, _cx: &mut Cx<App>, level: &str) {
    if let Some(message) = app.state.route_choice_required.clone() {
        app.append_event(Notice::Error, "Select a route first", &message);
        return;
    }
    let level = if level == "default" { "" } else { level };
    let route = app.derived.active_route.clone();
    let known = KnownReasoning::from(app.derived.model_capability());
    let label = known.label(level);
    let tool = app.derived.reasoning_tool;
    // The Claude API is sent no level for a model nobody described: say that, not "is now".
    if tool == ReasoningTool::AnthropicApi
        && known.is_unknown()
        && !level.is_empty()
        && let Some(unsent) = known.no_choice(tool, &route.model_id, "")
    {
        app.append_event(Notice::Error, "Reasoning unavailable", &unsent);
        return;
    }
    if let Some(refusal) = known.refusal(tool, &route.model_id, level) {
        app.append_event(Notice::Error, "Reasoning unavailable", &refusal);
        return;
    }

    let as_launched = app.services.launch_args.model_override.is_some()
        && !app.state.selection_coordinator.interactive_selection;
    let saved = if route.provider_id == ProviderId::Google {
        set_google_reasoning(app, &route, level, as_launched)
    } else if as_launched || !has_saved_route(app, &route) {
        persist_model_reasoning(
            app,
            route.provider_id,
            &route.model_id,
            route.local_backend,
            level,
        )
    } else {
        persist_active_route(
            app,
            route.provider_id,
            &route.model_id,
            level,
            Some(route.backend_kind),
            route.local_backend,
        )
    };
    app.state.screen.set(Screen::Main);
    if !saved {
        return;
    }
    app.state.reasoning_picked = true;
    app.append_event(
        Notice::System,
        "Reasoning updated",
        &format!("Reasoning level is now {label}."),
    );
}

/// Whether the route on screen is one that was saved: a resumed conversation's, or the
/// workspace's.
fn has_saved_route(app: &App, route: &ProviderRoute) -> bool {
    app.state.conversation_route_override.get().is_some()
        || app
            .state
            .provider_workspace_config
            .latest()
            .active_route
            .as_ref()
            .is_some_and(|saved| {
                saved.provider_id == route.provider_id && saved.model_id == route.model_id
            })
}

/// Moves to the Google model with this level in its name. Returns whether it was saved, which
/// a model from the command line does not need.
fn set_google_reasoning(
    app: &mut App,
    route: &ProviderRoute,
    level: &str,
    as_launched: bool,
) -> bool {
    let catalog = app
        .services
        .registry
        .discover_provider_models(ProviderId::Google, None)
        .into_result()
        .models;
    let models = google_reasoning_models(&route.model_id, &route.model_id, level, &catalog);
    if let Some(model) = models.runtime_model {
        update_runtime_config(app, |runtime| runtime.model = model);
    }
    as_launched
        || persist_active_route(
            app,
            ProviderId::Google,
            &models.model_to_persist,
            level,
            Some(route.backend_kind),
            None,
        )
}

/// Switches to a model, with the reasoning last picked for it.
pub fn set_model_with_notice(app: &mut App, cx: &mut Cx<App>, model: &str) {
    let provider = selection_provider(app);
    let server = (provider == ProviderId::Local)
        .then_some(app.derived.active_route.local_backend)
        .flatten();
    let reasoning = saved_model_reasoning(
        app.state.provider_workspace_config.get(),
        provider,
        model,
        server,
    )
    .unwrap_or_default();
    set_model_and_reasoning_with_notice(app, cx, model, &reasoning, None, None);
}

/// The provider whose models are being chosen from: the one the picker shows, else the active
/// one.
fn selection_provider(app: &App) -> ProviderId {
    app.state
        .pending_route_provider_id
        .get()
        .unwrap_or(app.derived.active_route.provider_id)
}

/// One selection in progress: what it was started with and what it found out.
struct Selection {
    transition: SelectionTransition,
    /// The Local selection already under way that this one continues, if any.
    pending: Option<SelectionTransition>,
    /// How many local models were bound to the transition when it began.
    model_generation: Option<u64>,
    provider: ProviderId,
    model: String,
    /// The reasoning picked for the model. It is saved as it is, also when the model offers
    /// less.
    picked: String,
    /// The route being tried, with the reasoning the model really takes.
    route: ProviderRoute,
    connection: String,
    /// The saved provider settings the selection began with.
    config: ProviderWorkspaceConfig,
    provider_config: Option<ProviderWorkspaceOverride>,
    /// Set when this selection hands the user back to the model picker; the end of the
    /// selection then leaves the keys on the picker instead of the chat.
    opened_recovery_picker: bool,
}

/// Checks a model, switches to it and says so: the only way a model becomes active. `None` is
/// the provider whose models the picker shows, else the active one.
pub fn set_model_and_reasoning_with_notice(
    app: &mut App,
    cx: &mut Cx<App>,
    model: &str,
    reasoning: &str,
    provider: Option<ProviderId>,
    local_backend: Option<LocalBackendId>,
) {
    // Step 1: candidate route and transition. The settings are those drawn now, not the
    // ones a caller started with before a backend probe changed them.
    let config = app.state.provider_workspace_config.get().clone();
    let provider = provider.unwrap_or_else(|| selection_provider(app));
    let coordinator = &mut app.state.selection_coordinator;
    let pending = coordinator.candidate.clone().filter(|candidate| {
        provider == ProviderId::Local
            && candidate.local().is_some()
            && coordinator.is_current(candidate)
    });
    let local_backend = local_backend.or_else(|| {
        pending
            .as_ref()
            .and_then(|pending| pending.route().local_backend)
    });
    let provider_config = pending
        .as_ref()
        .and_then(|pending| pending.local())
        .map(|local| local.config)
        .or_else(|| {
            config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&provider))
                .cloned()
        });
    let route = build_candidate_route(
        provider,
        model,
        reasoning,
        app.services
            .registry
            .get_provider_runtime(provider)
            .backend_kind(),
        &config,
        local_backend,
    );
    let connection = pending.as_ref().map_or_else(
        || connection_for(app, provider, &config, route.local_backend),
        |pending| pending.connection().to_string(),
    );
    let coordinator = &mut app.state.selection_coordinator;
    let transition = pending.clone().unwrap_or_else(|| {
        if provider == ProviderId::Local {
            coordinator.begin_local(
                route.local_backend.unwrap_or(LocalBackendId::LmStudio),
                &connection,
                &provider_config.clone().unwrap_or_default(),
            )
        } else {
            coordinator.begin(route.clone(), &connection)
        }
    });
    if transition.local().is_some() {
        coordinator.bind_local_model(&transition, route.clone());
    }
    let selection = Selection {
        model_generation: transition.model_generation(),
        transition,
        pending,
        provider,
        model: model.to_string(),
        picked: reasoning.to_string(),
        route,
        connection,
        config,
        provider_config,
        opened_recovery_picker: false,
    };
    app.state.model_selection_in_flight = true;
    app.state.pending_route_provider_id.set(Some(provider));
    start(app, cx, selection);
}

fn connection_for(
    app: &App,
    provider: ProviderId,
    config: &ProviderWorkspaceConfig,
    local_backend: Option<LocalBackendId>,
) -> String {
    provider_connection_key(
        &app.services.host,
        provider,
        &app.services.workspace_root,
        config,
        local_backend,
    )
}

fn is_current(app: &App, selection: &Selection) -> bool {
    app.state
        .selection_coordinator
        .is_current(&selection.transition)
        && selection.transition.model_generation() == selection.model_generation
}

fn connection_unchanged(app: &App, selection: &Selection) -> bool {
    connection_for(
        app,
        selection.provider,
        app.state.provider_workspace_config.get(),
        selection.route.local_backend,
    ) == selection.connection
}

fn trace_selection(app: &App, selection: &Selection, event: &str) {
    super::use_model_catalog::trace_input(
        app,
        event,
        json!({
            "model": selection.model,
            "providerId": selection.provider.id(),
            "transition": selection.transition.id(),
        }),
    );
}

/// Records why the selection failed and, if it still owns the picker it came from, opens the
/// failing provider's model picker so the user can choose another model.
fn recover(app: &mut App, cx: &mut Cx<App>, selection: &mut Selection, message: &str) {
    if !is_current(app, selection) {
        return;
    }
    let server = if selection.route.local_backend == Some(LocalBackendId::Unsloth) {
        "Unsloth"
    } else {
        "LM Studio"
    };
    let local = selection.transition.local().is_some();
    if local {
        app.state.selection_coordinator.update_local(
            &selection.transition,
            LocalSelectionChanges {
                phase: Some(LocalSelectionPhase::Failed),
                message: Some(Some(message.to_string())),
                discovery: Some(Some(ProviderModelDiscoveryResult {
                    complete: None,
                    status: RouteReadiness::NotConfigured,
                    provider_id: ProviderId::Local,
                    backend_kind: ProviderBackendKind::Unavailable,
                    models: Vec::new(),
                    message: Some(message.to_string()),
                    diagnostics: None,
                    local_backend: None,
                    freshness: None,
                    refresh_state: None,
                    verified_at: None,
                })),
                ..LocalSelectionChanges::default()
            },
        );
    }
    let title = if local {
        format!("{server} selection failed")
    } else {
        "Selection unavailable".to_string()
    };
    app.append_event(Notice::Error, &title, message);
    if app
        .state
        .selection_coordinator
        .owns_navigation(&selection.transition)
    {
        selection.opened_recovery_picker = true;
        app.state.model_picker_open = true;
        app.state
            .pending_route_provider_id
            .set(Some(selection.provider));
        app.state.screen.set(Screen::ModelPicker);
        if selection.provider != ProviderId::Local {
            ensure_provider_models(app, cx, selection.provider, false);
        }
    }
}

fn tri<T: Clone>(value: Option<&T>) -> Tri<T> {
    value.cloned().map_or(Tri::Absent, Tri::Value)
}

/// Steps 2 and 3 up to the check itself: reasoning is settled, then the route is validated
/// with the provider, which may take a while.
fn start(app: &mut App, cx: &mut Cx<App>, mut selection: Selection) {
    let provider = selection.provider;
    let model = selection.model.clone();
    // Step 2: what the model makes of the picked reasoning.
    let discovery = (provider != ProviderId::Openai).then(|| {
        if provider == ProviderId::Local {
            selection
                .pending
                .as_ref()
                .and_then(|pending| pending.local())
                .and_then(|local| local.discovery)
                .unwrap_or_else(|| discover_local(app, &selection))
        } else {
            app.services
                .registry
                .discover_provider_models(provider, None)
                .into_result()
        }
    });
    let backend_kind = discovery
        .as_ref()
        .map_or(selection.route.backend_kind, |found| found.backend_kind);
    let tool = app.services.registry.reasoning_tool(
        &ProviderRoute {
            backend_kind,
            ..selection.route.clone()
        },
        selection.provider_config.as_ref(),
    );
    let route_capabilities: Option<CodexModelCapabilities> = match &discovery {
        None => app.state.model_capabilities.get().clone(),
        Some(found) => Some(route_models_to_codex_capabilities(
            &found.models,
            &model,
            tool,
            &*app.services.clock,
        )),
    };
    let capability = find_model_capability(route_capabilities.as_ref(), &model);
    let level = KnownReasoning::from(capability).settle(tool, &selection.picked);
    selection.route.reasoning = Some(level);

    // Step 3: validate with the provider.
    trace_selection(app, &selection, "model_selection_app_start");
    if provider == ProviderId::Local {
        mark_provider_availability(
            app,
            ProviderId::Local,
            RuntimeAvailability::Checking,
            "provider-validation",
        );
    }
    let evidence = selection
        .pending
        .as_ref()
        .and_then(|pending| pending.local());
    let chosen = evidence
        .as_ref()
        .and_then(|local| local.discovery.as_ref())
        .is_some_and(|discovery| {
            discovery
                .models
                .iter()
                .any(|item| item.model_id == model && item.available != Tri::Value(false))
        });
    let reusable = evidence.as_ref().and_then(|local| {
        let fresh = app.services.clock.now_ms() - local.checked_at.unwrap_or(0.0) < 5000.0;
        local
            .validation
            .clone()
            .filter(|validation| validation.status == RouteReadiness::Ready && chosen && fresh)
    });
    if let Some(validation) = reusable {
        checked(app, cx, selection, Ok(validation));
        return;
    }

    let providers = selection.config.providers.as_ref();
    let request = ProviderRouteValidationRequest {
        force_refresh: None,
        provider_config: selection.provider_config.clone(),
        route: selection.route.clone(),
        workspace_root: app.services.workspace_root.clone(),
        claude_command_path: tri(providers
            .and_then(|providers| providers.get(&ProviderId::Anthropic))
            .and_then(|anthropic| anthropic.claude_command_path.as_ref())),
        antigravity_command_path: tri(providers
            .and_then(|providers| providers.get(&ProviderId::Google))
            .and_then(|google| google.antigravity_command_path.as_ref())),
        local_config: if provider == ProviderId::Local {
            tri(selection.provider_config.as_ref())
        } else {
            tri(providers.and_then(|providers| providers.get(&ProviderId::Local)))
        },
        local_backend: None,
    };
    let registry = app.services.registry.clone();
    let signal = selection.transition.signal().clone();
    cx.spawn(
        "route-validation",
        move || registry.validate_provider_route_activation(&request, &signal),
        move |app, cx, validation| checked(app, cx, selection, validation),
    );
}

fn discover_local(app: &App, selection: &Selection) -> ProviderModelDiscoveryResult {
    app.services.registry.local().discover_local_models(
        &tri(selection.provider_config.as_ref()),
        selection.route.local_backend,
    )
}

/// The rest of the selection once the provider has answered, and its end.
fn checked(
    app: &mut App,
    cx: &mut Cx<App>,
    mut selection: Selection,
    validation: Result<ProviderRouteValidationResult, String>,
) {
    match validation {
        Ok(validation) => publish(app, cx, &mut selection, validation),
        Err(message) => {
            if is_current(app, &selection) {
                if connection_unchanged(app, &selection) {
                    app.state.selection_coordinator.reject(
                        &selection.connection,
                        &selection.model,
                        classify_provider_failure(&message, None),
                        None,
                    );
                    recover(app, cx, &mut selection, &message);
                } else {
                    recover(app, cx, &mut selection, CONNECTION_CHANGED_MESSAGE);
                }
            }
        }
    }
    finish(app, &selection);
}

/// Steps 3 (what the answer means), 4 and 5.
fn publish(
    app: &mut App,
    cx: &mut Cx<App>,
    selection: &mut Selection,
    validation: ProviderRouteValidationResult,
) {
    if !is_current(app, selection) {
        return;
    }
    if !connection_unchanged(app, selection) {
        recover(app, cx, selection, CONNECTION_CHANGED_MESSAGE);
        return;
    }
    let provider = selection.provider;
    let model = selection.model.clone();
    if let Some(mut diagnostics) = validation.diagnostics.clone() {
        if provider == ProviderId::Local {
            diagnostics.insert(
                "selectedModel".to_string(),
                ubume_core::provider_runtime::types::DiagnosticValue::Text(model.clone()),
            );
        }
        app.state
            .provider_diagnostics
            .insert(provider.id().to_string(), diagnostics);
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);

    if validation.status != RouteReadiness::Ready {
        let setup = app
            .services
            .registry
            .get_provider_route_setup_message(provider);
        let outcome = classify_validation_failure(
            validation.failure.as_ref(),
            validation.message.as_deref(),
            &model,
            &setup,
        );
        app.state.selection_coordinator.reject(
            &selection.connection,
            &model,
            outcome.failure,
            None,
        );
        if let Some(route_error) = outcome.route_error {
            app.state
                .provider_route_errors
                .insert(provider.id().to_string(), route_error);
        }
        recover(app, cx, selection, &outcome.user_message);
        return;
    }

    // Step 4: save before publishing, so a failed save cannot partly commit a route.
    let saved = persist_active_route(
        app,
        provider,
        &model,
        &selection.picked,
        Some(validation.backend_kind),
        selection.route.local_backend,
    );
    if !saved {
        recover(app, cx, selection, SELECTION_SAVE_FAILED_MESSAGE);
        return;
    }

    // Step 5: publish.
    if provider == ProviderId::Local {
        publish_local_context(app, selection);
    }
    app.state
        .selection_coordinator
        .commit(&selection.transition);
    // A successful replacement clears the stale error from the failed attempt without
    // touching the failed turn or a pending question.
    app.dispatch(SessionAction::UiAction(UiStateAction::DismissTransient {
        only_error: true,
    }));
    app.state.reasoning_picked = true;
    update_runtime_config(app, |runtime| runtime.model.clone_from(&model));
    app.state.provider_route_errors.shift_remove(provider.id());
    if app
        .state
        .selection_coordinator
        .owns_navigation(&selection.transition)
    {
        app.state.model_picker_open = false;
        app.state.screen.set(Screen::Main);
        app.state.pending_route_provider_id.set(None);
    }
    trace_selection(app, selection, "model_selection_app_success");
}

/// Shows the context length of the Local model that was just selected.
fn publish_local_context(app: &mut App, selection: &Selection) {
    static NULL: Value = Value::Null;
    let discovery = selection
        .pending
        .as_ref()
        .and_then(|pending| pending.local())
        .and_then(|local| local.discovery)
        .unwrap_or_else(|| discover_local(app, selection));
    let settings = local_backend_settings(
        selection.provider_config.as_ref(),
        selection
            .route
            .local_backend
            .unwrap_or(LocalBackendId::LmStudio),
    );
    let raw = discovery
        .models
        .iter()
        .find(|item| item.model_id == selection.model)
        .and_then(|item| match &item.raw {
            Tri::Absent => None,
            Tri::Null => Some(&NULL),
            Tri::Value(raw) => Some(raw),
        });
    let metadata =
        app.services
            .registry
            .context_cache()
            .resolve_cached(&ResolveModelContextLengthOptions {
                provider_id: selection.provider,
                model_id: &selection.model,
                provider_config: Some(&settings),
                raw_metadata: raw,
                connection_key: Some(&selection.connection),
            });
    if raw.is_some() {
        app.state.active_context_metadata.replace(Some(metadata));
    } else {
        app.state.active_context_metadata.set(Some(metadata));
    }
}

/// What ends every selection, whichever way it went. Only the current transition may clear
/// the busy state or move the keys.
fn finish(app: &mut App, selection: &Selection) {
    if !is_current(app, selection) {
        return;
    }
    if !selection.opened_recovery_picker || selection.transition.local().is_none() {
        app.state
            .selection_coordinator
            .finish(&selection.transition);
    }
    app.state.model_selection_in_flight = false;
    if !selection.opened_recovery_picker
        && app
            .state
            .selection_coordinator
            .owns_navigation(&selection.transition)
    {
        return_to_chat_mode(app, "selection");
    }
}
