//! Port of `src/app/models/useModelPickerModel.ts`: everything the model picker displays,
//! worked out for the provider it is acting on.
//!
//! The picker targets the *pending* provider when one is set (the user chose a provider whose
//! model is not active yet, or a selection failed and is being recovered) and otherwise the
//! active route's provider. This lets the picker show and select another provider's models
//! while the previously committed route stays active.

use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, create_fallback_model_capabilities,
    find_model_capability, get_selectable_model_capabilities,
};
use ubume_core::models::model_catalog::{CatalogContext, provider_connection_key};
use ubume_core::models::selection_coordinator::SelectedModelStatus;
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::registry::find_provider;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::failures::model_recovery_message;
use ubume_core::provider_runtime::models::provider_models_to_codex_capabilities;
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderModelDiscoveryResult, RouteReadiness,
};

use crate::app::App;

/// What the model picker shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPicker {
    /// The provider the picker is acting on.
    pub provider_id: ProviderId,
    /// The models it offers, each with the reasoning level saved for it.
    pub models: Vec<CodexModelCapability>,
    /// The model it highlights.
    pub current_model: String,
    /// The reasoning it starts from.
    pub current_reasoning: String,
    /// The provider's name in the picker.
    pub provider_label: String,
    /// Why the list is empty or failed.
    pub empty_message: String,
}

/// Works out what the model picker shows for the application as last drawn.
///
/// - The model it highlights is the active model for the active provider; otherwise the
///   pending provider's saved model, then its first selectable model.
/// - The reasoning it starts from is the active route's reasoning for the active provider;
///   otherwise the pending provider's saved reasoning, then the highlighted model's default
///   or first supported level.
/// - An empty or failed picker is explained, with a model rejected this session taking
///   priority so the user sees why the picker opened instead of a generic message.
pub fn model_picker(app: &App) -> ModelPicker {
    let services = &app.services;
    let route = &app.derived.active_route;
    let pending = *app.state.pending_route_provider_id.get();
    let coordinator = &app.state.selection_coordinator;
    let config = app.state.provider_workspace_config.get();
    let open_ai_capabilities = app.state.model_capabilities.get().as_ref();
    let model = app.derived.runtime().model.as_str();
    let reasoning_level = app.derived.runtime().reasoning_level.as_str();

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
        provider_models_to_codex_capabilities(&found.models, &route.model_id, &*services.clock)
    });
    let fallback = || create_fallback_model_capabilities(None, services.clock.now_ms(), None);

    let models = {
        let open_ai = (provider == ProviderId::Openai)
            .then(|| open_ai_capabilities.cloned().unwrap_or_else(fallback));
        match provider_capabilities.as_ref().or(open_ai.as_ref()) {
            None => Vec::new(),
            Some(capabilities) => {
                let saved = picker_settings
                    .as_ref()
                    .and_then(|settings| settings.models.as_ref());
                get_selectable_model_capabilities(capabilities)
                    .into_iter()
                    .map(|entry| CodexModelCapability {
                        reasoning_preference: saved
                            .and_then(|saved| saved.get(&entry.model))
                            .and_then(|saved| saved.reasoning_preference.clone()),
                        ..entry.clone()
                    })
                    .collect()
            }
        }
    };

    let current_model = {
        let stored_default = picker_settings
            .as_ref()
            .and_then(|settings| settings.current_model.as_deref());
        if targets_active_provider
            && discovery.as_ref().is_some_and(|found| {
                found
                    .models
                    .iter()
                    .any(|entry| entry.model_id == route.model_id)
            })
        {
            route.model_id.clone()
        } else {
            let capabilities = provider_capabilities.clone().unwrap_or_else(fallback);
            let selectable = get_selectable_model_capabilities(&capabilities);
            match stored_default {
                Some(stored) if selectable.iter().any(|entry| entry.model == stored) => {
                    stored.to_string()
                }
                _ => selectable
                    .first()
                    .map_or_else(|| model.to_string(), |first| first.model.clone()),
            }
        }
    };

    let current_reasoning = if targets_active_provider || pending.is_none() {
        route
            .reasoning
            .clone()
            .unwrap_or_else(|| reasoning_level.to_string())
    } else {
        let stored = picker_settings
            .as_ref()
            .and_then(|settings| settings.current_reasoning.clone())
            .filter(|stored| !stored.is_empty());
        stored.unwrap_or_else(|| {
            let capabilities = if pending == Some(ProviderId::Openai) {
                open_ai_capabilities
            } else {
                provider_capabilities.as_ref()
            };
            let capability = find_model_capability(capabilities, &current_model);
            capability
                .and_then(|capability| capability.default_reasoning_level.clone())
                .or_else(|| {
                    capability
                        .and_then(|capability| capability.supported_reasoning_levels.as_ref())
                        .and_then(|levels| levels.first())
                        .map(|level| level.id.clone())
                })
                .unwrap_or_else(|| reasoning_level.to_string())
        })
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

    ModelPicker {
        provider_id: provider,
        models,
        current_model,
        current_reasoning,
        provider_label,
        empty_message,
    }
}
