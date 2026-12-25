//! Port of `src/app/models/useOpenAiModelReconcile.ts`: keeps the OpenAI route consistent with
//! a verified Codex model inventory.
//!
//! - When the configured model is missing, unavailable or hidden, prompts are blocked
//!   (`route_choice_required`) until the user selects a model; Ubume never silently switches
//!   to another model.
//! - When the model is available, its reasoning level is normalized to one the model
//!   supports.
//!
//! Only a verified inventory is trusted, and a resumed conversation keeping its saved route
//! is left alone.

use ubume_core::config::settings::format_reasoning_label;
use ubume_core::models::codex_model_capabilities::{
    ModelCapabilityStatus, find_model_capability, normalize_reasoning_for_model_capabilities,
};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::InventoryFreshness;

use crate::app::settings::use_runtime_settings::update_runtime_config;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// What the effect last ran for: the provider, the model and reasoning, and which snapshot of
/// the model list was drawn.
type Dependencies = (ProviderId, String, String, u64);

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct OpenAiModelReconcileHook {
    reconcile: Effect<Dependencies>,
}

impl OpenAiModelReconcileHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// The prompt-blocking message for a configured model that is not offered.
pub fn unavailable_configured_model_message(model: &str) -> String {
    format!("Configured model {model} is unavailable. Select a model explicitly before sending.")
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, _cx: &mut Cx<App>) {
    let route_provider = app.derived.active_route.provider_id;
    let model = app.derived.runtime().model.clone();
    let reasoning = app.derived.runtime().reasoning_level.clone();
    let known = app.state.model_capabilities.version();
    let due = app.hooks.open_ai_model_reconcile.reconcile.due((
        route_provider,
        model.clone(),
        reasoning.clone(),
        known,
    ));
    if !due {
        return;
    }
    reconcile(app, &model, &reasoning);
}

fn reconcile(app: &mut App, model: &str, reasoning: &str) {
    let Some(capabilities) = app.state.model_capabilities.get().clone() else {
        return;
    };
    let applies = app.services.provider_override.is_none()
        && !app.state.preserve_saved_route
        && app.derived.active_route.provider_id == ProviderId::Openai
        && capabilities.status == ModelCapabilityStatus::Ready
        && app
            .services
            .registry
            .discover_provider_models(ProviderId::Openai, None)
            .freshness
            == Some(InventoryFreshness::Verified);
    if !applies {
        return;
    }

    let message = unavailable_configured_model_message(model);
    let selected = find_model_capability(Some(&capabilities), model);
    if selected.is_none_or(|selected| !selected.available || selected.hidden) {
        if app.state.route_choice_required.as_deref() != Some(message.as_str()) {
            app.append_event(Notice::Error, "Selected model unavailable", &message);
        }
        app.state.route_choice_required = Some(message);
        return;
    }
    // The model is offered again: lift a block this effect set earlier.
    if app.state.route_choice_required.as_deref() == Some(message.as_str()) {
        app.state.route_choice_required = None;
    }

    let next = normalize_reasoning_for_model_capabilities(model, reasoning, Some(&capabilities));
    if next == reasoning {
        return;
    }
    update_runtime_config(app, |runtime| runtime.reasoning_level.clone_from(&next));
    app.append_event(
        Notice::System,
        "Reasoning updated",
        &format!(
            "Reasoning level is now {} for {model}.",
            format_reasoning_label(&next)
        ),
    );
}
