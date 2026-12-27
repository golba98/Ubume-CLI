//! Port of `src/app/models/useModelPickerModel.ts`: everything the model picker displays,
//! worked out for the provider it is acting on.
//!
//! The picker targets the *pending* provider when one is set (the user chose a provider whose
//! model is not active yet, or a selection failed and is being recovered) and otherwise the
//! active route's provider. This lets the picker show and select another provider's models
//! while the previously committed route stays active.

use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, create_fallback_model_capabilities,
    get_selectable_model_capabilities,
};
use ubume_core::models::model_catalog::{CatalogContext, provider_connection_key};
use ubume_core::models::reasoning_control::ReasoningTool;
use ubume_core::models::selection_coordinator::SelectedModelStatus;
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::registry::find_provider;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::{effort_family, saved_model_reasoning};
use ubume_core::provider_runtime::claude_code_discovery::find_claude_model;
use ubume_core::provider_runtime::failures::model_recovery_message;
use ubume_core::provider_runtime::models::{
    provider_models_to_codex_capabilities, route_models_to_codex_capabilities,
};
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderModelDiscoveryResult, ProviderRoute, RouteReadiness,
};

use crate::app::App;

/// What the model picker shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPicker {
    /// The provider the picker is acting on.
    pub provider_id: ProviderId,
    /// What its prompts would go to.
    pub tool: ReasoningTool,
    /// The models it offers, each with the reasoning picked for it.
    pub models: Vec<CodexModelCapability>,
    /// The model it highlights.
    pub current_model: String,
    /// The reasoning picked for the highlighted model; empty for Default.
    pub current_reasoning: String,
    /// The provider's name in the picker.
    pub provider_label: String,
    /// Why the list is empty or failed.
    pub empty_message: String,
}

/// Works out what the model picker shows for the application as last drawn.
///
/// - The model it highlights is the active model for the active provider; otherwise the
///   pending provider's saved model, then its first selectable model. All of them are looked
///   for in the list that is shown. A Claude alias that is not listed stands on the row of
///   the model it names.
/// - Reasoning belongs to a model: every row has what was last picked for it. The picker starts
///   from what was picked for the model in use, or for the pending provider's model.
/// - An empty or failed picker is explained, with a model rejected this session taking
///   priority so the user sees why the picker opened instead of a generic message.
pub fn model_picker(app: &App) -> ModelPicker {
    let services = &app.services;
    let route = &app.derived.active_route;
    let pending = *app.state.pending_route_provider_id.get();
    let coordinator = &app.state.selection_coordinator;
    let config = app.state.provider_workspace_config.get();
    let open_ai_capabilities = app.derived.codex_models.as_ref();
    let model = app.derived.runtime().model.as_str();

    let provider = pending.unwrap_or(route.provider_id);
    let local_transaction = if provider == ProviderId::Local {
        coordinator.candidate.clone()
    } else {
        None
    };
    let local = local_transaction
        .as_ref()
        .and_then(|transaction| transaction.local());
    let backend = local_transaction
        .as_ref()
        .and_then(|transaction| transaction.route().local_backend)
        .or(route.local_backend);
    let saved_config = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider));
    let picker_config: Option<ProviderWorkspaceOverride> = local
        .as_ref()
        .map(|local| local.config.clone())
        .or_else(|| saved_config.cloned());
    let picker_settings: Option<ProviderWorkspaceOverride> = if provider == ProviderId::Local {
        Some(local_backend_settings(
            picker_config.as_ref(),
            backend.unwrap_or(LocalBackendId::LmStudio),
        ))
    } else {
        picker_config.clone()
    };
    // The settings of a server that is being chosen are not the saved ones yet.
    let being_chosen = local.as_ref().map(|local| ProviderWorkspaceConfig {
        providers: Some([(provider, local.config.clone())].into_iter().collect()),
        ..ProviderWorkspaceConfig::default()
    });
    let picked = |model: &str| {
        saved_model_reasoning(
            being_chosen.as_ref().unwrap_or(config),
            provider,
            model,
            backend,
        )
    };
    let targets_active_provider = (pending.is_none() || pending == Some(route.provider_id))
        && (provider != ProviderId::Local || backend == route.local_backend);

    let runtime = services.registry.get_provider_runtime(provider);

    // OpenAI's inventory comes from the Codex capability snapshot instead.
    let discovery: Option<ProviderModelDiscoveryResult> = if provider == ProviderId::Openai {
        None
    } else if let Some(local) = &local {
        Some(
            local
                .discovery
                .clone()
                .unwrap_or_else(|| ProviderModelDiscoveryResult {
                    complete: None,
                    status: RouteReadiness::NotConfigured,
                    provider_id: ProviderId::Local,
                    backend_kind: ProviderBackendKind::Unavailable,
                    models: Vec::new(),
                    message: local.message.clone(),
                    diagnostics: None,
                    local_backend: None,
                    freshness: None,
                    refresh_state: None,
                    verified_at: None,
                }),
        )
    } else {
        Some(
            services
                .registry
                .discover_provider_models(
                    provider,
                    Some(&CatalogContext {
                        provider_config: picker_config.clone(),
                        local_backend: backend,
                        ..CatalogContext::new(&services.workspace_root)
                    }),
                )
                .into_result(),
        )
    };

    let provider_capabilities: Option<CodexModelCapabilities> = discovery.as_ref().map(|found| {
        // Only the list of the route's own provider gains the model in use.
        if route.provider_id == provider {
            let tool = services.registry.reasoning_tool(
                &ProviderRoute {
                    provider_id: provider,
                    model_id: route.model_id.clone(),
                    backend_kind: route.backend_kind,
                    reasoning: None,
                    local_backend: backend,
                },
                saved_config,
            );
            route_models_to_codex_capabilities(
                &found.models,
                &route.model_id,
                tool,
                &*services.clock,
            )
        } else {
            provider_models_to_codex_capabilities(&found.models, &route.model_id, &*services.clock)
        }
    });
    let fallback = || create_fallback_model_capabilities(None, services.clock.now_ms(), None);

    let mut models: Vec<CodexModelCapability> = {
        let open_ai = (provider == ProviderId::Openai)
            .then(|| open_ai_capabilities.cloned().unwrap_or_else(fallback));
        match provider_capabilities.as_ref().or(open_ai.as_ref()) {
            None => Vec::new(),
            Some(capabilities) => get_selectable_model_capabilities(capabilities)
                .into_iter()
                .map(|entry| CodexModelCapability {
                    reasoning_preference: picked(&entry.model),
                    ..entry.clone()
                })
                .collect(),
        }
    };

    // Antigravity's levels are models of their own, shown as one row. A file from before may
    // hold a pick for several of them: then the one the provider was last on counts.
    let last_used = picker_settings
        .as_ref()
        .and_then(|settings| settings.current_model.as_deref())
        .filter(|_| provider == ProviderId::Google)
        .filter(|model| picked(model).is_some());
    if let Some((family, last)) = last_used.and_then(|model| Some((effort_family(model)?, model))) {
        for entry in &mut models {
            if entry.model != last && effort_family(&entry.model) == Some(family) {
                entry.reasoning_preference = None;
            }
        }
    }

    let listed = |id: &str| models.iter().any(|entry| entry.model == id);
    // The model in use, under the name the list has it by.
    let in_use = || {
        if listed(&route.model_id) {
            return Some(route.model_id.clone());
        }
        let found = &discovery.as_ref()?.models;
        if provider == ProviderId::Anthropic {
            let shown: Vec<_> = found
                .iter()
                .filter(|entry| listed(&entry.model_id))
                .cloned()
                .collect();
            if let Some(named) = find_claude_model(&route.model_id, &shown) {
                return Some(named.model_id.clone());
            }
        }
        found
            .iter()
            .any(|entry| entry.model_id == route.model_id)
            .then(|| route.model_id.clone())
    };
    let found_in_use = targets_active_provider.then(in_use).flatten();
    let in_use_is_shown = found_in_use.as_deref().is_some_and(listed);
    let current_model = found_in_use.unwrap_or_else(|| {
        picker_settings
            .as_ref()
            .and_then(|settings| settings.current_model.as_deref())
            .filter(|stored| listed(stored))
            .map(str::to_string)
            .or_else(|| models.first().map(|first| first.model.clone()))
            .unwrap_or_else(|| model.to_string())
    });

    // A family is one row: where the name fallen back on has no pick, the one that has it
    // stands for the row, so that the row does not take its level from another name.
    let picked_of_family = effort_family(&current_model)
        .filter(|_| provider == ProviderId::Google && !in_use_is_shown)
        .filter(|_| picked(&current_model).is_none())
        .and_then(|family| {
            models.iter().find(|entry| {
                entry.reasoning_preference.is_some() && effort_family(&entry.model) == Some(family)
            })
        });
    let current_model = picked_of_family.map_or(current_model, |entry| entry.model.clone());

    // The pick of the model in use is shown only on that model's own row.
    let current_reasoning = if in_use_is_shown {
        app.derived.picked_reasoning.clone()
    } else {
        picked(&current_model).unwrap_or_default()
    };

    let provider_label = if provider == ProviderId::Local {
        Some(if backend == Some(LocalBackendId::Unsloth) {
            "Unsloth".to_string()
        } else {
            "LM Studio".to_string()
        })
    } else {
        None
    }
    .or_else(|| runtime.model_picker_label())
    .or_else(|| {
        find_provider(&app.derived.providers, provider).map(|found| found.display_name.clone())
    })
    .unwrap_or_else(|| runtime.label());

    let empty_message = 'message: {
        if let Some(message) = local
            .as_ref()
            .and_then(|local| local.message.as_ref())
            .filter(|message| !message.is_empty())
        {
            break 'message message.clone();
        }
        let connection = local_transaction
            .as_ref()
            .map(|transaction| transaction.connection().to_string())
            .unwrap_or_else(|| {
                provider_connection_key(
                    &services.host,
                    provider,
                    &services.workspace_root,
                    config,
                    if route.provider_id == provider {
                        route.local_backend
                    } else {
                        None
                    },
                )
            });
        let highlighted = coordinator.state(&connection, &current_model);
        if highlighted.is_some_and(|state| state.status == SelectedModelStatus::Unavailable) {
            break 'message model_recovery_message(&current_model);
        }
        if provider == ProviderId::Openai {
            break 'message match open_ai_capabilities
                .and_then(|capabilities| capabilities.error.as_deref())
                .filter(|error| !error.is_empty())
            {
                Some(error) => format!("No models available: {error}"),
                None => "No models available.".to_string(),
            };
        }
        if let Some(found) = &discovery
            && found.status == RouteReadiness::Ready
            && found.models.is_empty()
        {
            let setup = services.registry.get_provider_route_setup_message(provider);
            break 'message format!(
                "No {provider_label} models are currently advertised. Refresh models or change provider. {setup}"
            );
        }
        if let Some(error) = app
            .state
            .provider_model_errors
            .get()
            .get(&provider)
            .filter(|error| !error.is_empty())
        {
            break 'message format!("{error} Press Refresh models to retry.");
        }
        discovery
            .as_ref()
            .and_then(|found| found.message.clone())
            .unwrap_or_else(|| "No models available.".to_string())
    };

    // Another provider than the active one goes the way its list of models says.
    let backend_kind = discovery
        .as_ref()
        .filter(|_| route.provider_id != provider)
        .map_or(route.backend_kind, |found| found.backend_kind);
    let tool = services.registry.reasoning_tool(
        &ProviderRoute {
            provider_id: provider,
            model_id: current_model.clone(),
            backend_kind,
            reasoning: None,
            local_backend: backend,
        },
        saved_config,
    );

    ModelPicker {
        provider_id: provider,
        tool,
        models,
        current_model,
        current_reasoning,
        provider_label,
        empty_message,
    }
}
