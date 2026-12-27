//! Port of `src/app/settings/useRuntimeSettings.ts`: the configuration of this session, and
//! the provider choices saved for the workspace.
//!
//! - What prompts run with is the configuration files plus what this session changed. Only the
//!   difference is kept, so reading the files again is not hidden by values the user never
//!   touched.
//! - `providers.json` is written only through [`update_provider_workspace_config`], which
//!   starts from the latest choices. A route is saved before anyone sees it, so the screen
//!   never shows a route that is not on disk.

use ubume_core::config::layered_config::{ResolveLayeredConfigOptions, resolve_layered_config};
use ubume_core::config::runtime_config::{diff_runtime_config, merge_runtime_config};
use ubume_core::config::runtime_types::{RuntimeConfig, RuntimePolicyConfig};
use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderActiveRoute, ProviderId, ProviderWorkspaceConfig,
};
use ubume_core::provider_launcher::workspace_config::{
    save_provider_workspace_config, set_model_reasoning, set_provider_active_route,
    set_provider_default_model, set_provider_default_reasoning,
};
use ubume_core::provider_runtime::registry::provider_backend_kind;
use ubume_core::provider_runtime::types::ProviderBackendKind;

use crate::app::{App, Notice};

/// Reads the configuration files again, for example after the project was trusted.
pub fn reload_base_layered_config(app: &mut App) {
    let services = &app.services;
    let next = resolve_layered_config(
        &services.host,
        ResolveLayeredConfigOptions {
            workspace_root: &services.workspace_root,
            launch_args: &services.launch_args,
        },
    );
    app.state.base_layered_config.set(next);
}

/// Changes the configuration of this session. Changes made one after the other add up, also
/// before they are drawn.
pub fn update_runtime_config(app: &mut App, change: impl FnOnce(&mut RuntimeConfig)) {
    let platform = app.services.host.platform;
    let base = &app.state.base_layered_config.latest().runtime;
    let current = app.state.session_runtime_override.latest();
    let mut next = merge_runtime_config(base, current, platform);
    change(&mut next);
    let difference = diff_runtime_config(base, &next, platform);
    app.state.session_runtime_override.set(difference);
}

/// Changes the permissions of this session.
pub fn update_runtime_policy(app: &mut App, change: impl FnOnce(&mut RuntimePolicyConfig)) {
    update_runtime_config(app, |runtime| change(&mut runtime.policy));
}

/// Applies `change` to the latest provider choices and saves them. When saving fails nothing
/// changes, and the caller tells the user.
pub fn update_provider_workspace_config(
    app: &mut App,
    change: impl FnOnce(&ProviderWorkspaceConfig) -> ProviderWorkspaceConfig,
) -> Result<(), String> {
    let next = change(app.state.provider_workspace_config.latest());
    save_provider_workspace_config(&app.services.host, &app.services.workspace_root, &next)?;
    app.state.provider_workspace_config.set(next);
    Ok(())
}

/// Saves a route as the active one, and its model and reasoning as its provider's defaults.
/// A resumed conversation's own route ends here, and the conversation on screen records the
/// new one.
///
/// Returns whether it was saved. A route this channel does not offer and a failed save are
/// reported and change nothing.
pub fn persist_active_route(
    app: &mut App,
    provider: ProviderId,
    model: &str,
    reasoning: &str,
    backend_kind: Option<ProviderBackendKind>,
    local_backend: Option<LocalBackendId>,
) -> bool {
    match try_persist_active_route(app, provider, model, reasoning, backend_kind, local_backend) {
        Ok(()) => true,
        Err(message) => {
            app.append_event(Notice::Error, "Route save failed", &message);
            false
        }
    }
}

fn try_persist_active_route(
    app: &mut App,
    provider: ProviderId,
    model: &str,
    reasoning: &str,
    backend_kind: Option<ProviderBackendKind>,
    local_backend: Option<LocalBackendId>,
) -> Result<(), String> {
    let latest = app.state.provider_workspace_config.latest();
    let route = ProviderActiveRoute {
        provider_id: provider,
        model_id: model.to_string(),
        backend_kind: Some(backend_kind.unwrap_or_else(|| provider_backend_kind(provider))),
        reasoning: Some(reasoning.to_string()),
        local_backend: (provider == ProviderId::Local)
            .then(|| resolve_local_backend(latest, local_backend)),
    };
    let routed = set_provider_active_route(latest, &route, &app.services.host.env);
    let route = routed
        .active_route
        .clone()
        .filter(|saved| saved.provider_id == provider && saved.model_id == model)
        .ok_or("The provider route cannot be selected in this channel.")?;
    let next = set_provider_default_reasoning(
        &set_provider_default_model(&routed, provider, model),
        provider,
        reasoning,
    );
    update_provider_workspace_config(app, |_| next)?;

    app.state.conversation_route_override.set(None);
    app.state.route_choice_required = None;
    if let Some(conversation) = &mut app.state.active_conversation {
        let metadata = &mut conversation.metadata;
        metadata.provider_id = Some(route.provider_id.id().to_string());
        metadata.model_id = route.model_id;
        metadata.backend_kind = route.backend_kind.map(|kind| kind.id().to_string());
        metadata.reasoning = route.reasoning;
        // A route without a local server leaves the one the conversation used before.
        metadata.local_backend = route.local_backend.or(metadata.local_backend);
    }
    Ok(())
}

/// Saves the reasoning picked for the model in use, without making it the workspace's model.
/// The conversation on screen records it. Returns whether it was saved. A failed save is
/// reported and changes nothing.
pub fn persist_model_reasoning(
    app: &mut App,
    provider: ProviderId,
    model: &str,
    local_backend: Option<LocalBackendId>,
    reasoning: &str,
) -> bool {
    let saved = update_provider_workspace_config(app, |latest| {
        set_model_reasoning(latest, provider, model, local_backend, reasoning)
    });
    if let Err(message) = saved {
        app.append_event(Notice::Error, "Reasoning save failed", &message);
        return false;
    }
    if let Some(conversation) = &mut app.state.active_conversation {
        conversation.metadata.reasoning = Some(reasoning.to_string());
    }
    true
}
