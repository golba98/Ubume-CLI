//! Port of `src/app/models/useActiveModelMetadata.ts`: what is known about the model on the
//! active route.
//!
//! The capabilities come from the OpenAI capability snapshot or, for other providers, from
//! their model catalog; [`Derived`](crate::app::state::derived::Derived) holds them. This
//! module adds the reasoning levels and where Claude's options came from, the notice for a
//! model that does not offer the reasoning picked for it, and the effect that resolves the
//! model's context length and publishes it to the session state and the provider's diagnostics.

use indexmap::IndexMap;
use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
use ubume_core::models::reasoning_control::KnownReasoning;
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::context_metadata::{
    ContextLengthSource, ModelContextMetadata, ResolveModelContextLengthOptions,
};
use ubume_core::provider_runtime::types::DiagnosticValue;
use ubume_json::Value;

use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

type Providers = Option<IndexMap<ProviderId, ProviderWorkspaceOverride>>;

/// What the context length effect last ran for: the model, its provider, the content of the
/// model's own record, the connection and the saved provider settings.
type ContextDependencies = (String, ProviderId, String, String, Providers);

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ActiveModelMetadataHook {
    context: Effect<ContextDependencies>,
    /// Counts runs of the context effect. An answer is kept only while its run is the last.
    runs: u64,
    /// The last notice about reasoning a model does not offer, so that it is shown once.
    moved_reasoning: Option<String>,
}

impl ActiveModelMetadataHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// The reasoning levels the active route's model offers.
pub fn current_reasoning_capabilities(app: &App) -> &[ReasoningEffortCapability] {
    app.derived
        .model_capability()
        .and_then(|capability| capability.supported_reasoning_levels.as_deref())
        .unwrap_or_default()
}

/// Where Claude's reasoning options came from, for the reasoning picker. Only the Anthropic
/// route has one.
pub fn current_reasoning_source_label(app: &App) -> Option<&'static str> {
    (app.derived.active_route.provider_id == ProviderId::Anthropic).then(|| {
        claude_reasoning_source_label(
            app.derived
                .model_capability()
                .map(|capability| &capability.raw),
        )
    })
}

/// Label for where Claude's reasoning options came from, from the model's own record.
pub fn claude_reasoning_source_label(raw: Option<&Value>) -> &'static str {
    let record = match raw {
        Some(Value::Object(record)) => Some(record),
        _ => None,
    };
    let field = |name: &str| record.and_then(|record| record.get(name));
    fn present(value: Option<&Value>) -> Option<&Value> {
        value.filter(|value| !matches!(value, Value::Null))
    }
    let source = present(field("effortSource")).or_else(|| present(field("source")));
    if let Some(Value::String(source)) = source {
        match source.as_str() {
            "claude-code" | "discovered" | "claude-code-command" | "claude-code-package" => {
                return "Discovered from Claude Code";
            }
            "settings" | "config" => return "From Claude settings",
            _ => {}
        }
    }
    if field("effortVerified") == Some(&Value::Bool(false)) {
        "Fallback defaults; unverified"
    } else {
        "Fallback defaults"
    }
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    announce_moved_reasoning(app);
    resolve_context_length(app, cx);
}

/// Says once when the active route's model gets other reasoning than was picked for it. What
/// was picked stays saved.
fn announce_moved_reasoning(app: &mut App) {
    let route = &app.derived.active_route;
    let notice = KnownReasoning::from(app.derived.model_capability()).moved_notice(
        &route.model_id,
        &app.derived.picked_reasoning,
        route.reasoning.as_deref().unwrap_or_default(),
    );
    let shown = &mut app.hooks.active_model_metadata.moved_reasoning;
    if notice.is_none() || *shown == notice {
        return;
    }
    shown.clone_from(&notice);
    app.append_event(
        Notice::System,
        "Reasoning adjusted",
        &notice.unwrap_or_default(),
    );
}

/// Resolves the context length of the active model whenever the model, its provider, its
/// record, the connection or the saved provider settings change. The answer is published a
/// turn later, and dropped when another run of this effect began in between.
fn resolve_context_length(app: &mut App, cx: &mut Cx<App>) {
    let route = app.derived.active_route.clone();
    let capability = app.derived.model_capability();
    let raw = capability.map(|capability| capability.raw.clone());
    let raw_key = raw.as_ref().map(ubume_json::stringify).unwrap_or_default();
    let connection = app.derived.route_models.connection.clone();
    let providers = app.state.provider_workspace_config.get().providers.clone();
    let due = app.hooks.active_model_metadata.context.due((
        route.model_id.clone(),
        route.provider_id,
        raw_key,
        connection.clone(),
        providers.clone(),
    ));
    if !due {
        return;
    }
    app.hooks.active_model_metadata.runs += 1;
    let run = app.hooks.active_model_metadata.runs;

    let provider_config = if route.provider_id == ProviderId::Local {
        Some(local_backend_settings(
            providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Local)),
            route.local_backend.unwrap_or(LocalBackendId::LmStudio),
        ))
    } else {
        providers
            .as_ref()
            .and_then(|providers| providers.get(&route.provider_id))
            .cloned()
    };
    let metadata =
        app.services
            .registry
            .context_cache()
            .resolve(&ResolveModelContextLengthOptions {
                provider_id: route.provider_id,
                model_id: &route.model_id,
                provider_config: provider_config.as_ref(),
                raw_metadata: raw.as_ref(),
                connection_key: Some(&connection),
            });
    let fresh_object = raw.is_some();
    cx.next_turn(move |app, _| {
        if app.hooks.active_model_metadata.runs != run {
            return;
        }
        publish(app, route.provider_id, metadata, fresh_object);
    });
}

/// Records a resolved context length in the session state and the provider's diagnostics.
/// `fresh_object` says the answer is a new object in the reference (it was not read from the
/// cache), which counts as a change even when it equals the one shown.
fn publish(
    app: &mut App,
    provider: ProviderId,
    metadata: ModelContextMetadata,
    fresh_object: bool,
) {
    let record = app
        .state
        .provider_diagnostics
        .entry(provider.id().to_string())
        .or_default();
    record.insert(
        "contextLength".to_string(),
        metadata
            .context_length
            .map_or(DiagnosticValue::Null, |length| {
                DiagnosticValue::Number(length as f64)
            }),
    );
    let source = if metadata.source == ContextLengthSource::KnownRegistry {
        "registry"
    } else {
        metadata.source.id()
    };
    record.insert(
        "contextSource".to_string(),
        DiagnosticValue::Text(source.to_string()),
    );
    record.insert(
        "contextConfidence".to_string(),
        DiagnosticValue::Text(metadata.confidence.id().to_string()),
    );
    record.insert(
        "contextRawField".to_string(),
        metadata
            .raw_field
            .clone()
            .map_or(DiagnosticValue::Null, DiagnosticValue::Text),
    );
    record.insert(
        "contextError".to_string(),
        metadata
            .error
            .clone()
            .map_or(DiagnosticValue::Null, DiagnosticValue::Text),
    );
    if fresh_object {
        app.state.active_context_metadata.replace(Some(metadata));
    } else {
        app.state.active_context_metadata.set(Some(metadata));
    }
    app.state.registry_nonce.update(|nonce| nonce + 1);
}
