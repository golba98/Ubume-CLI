//! Port of `src/app/models/selectionLogic.ts`: the pure decisions behind model and reasoning
//! selection. Nothing here touches state, the disk or the network, so the rules for "which
//! route are we trying", "is this reasoning allowed" and "what went wrong" can be tested
//! without the application.

use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::antigravity::get_agy_model_selector;
use ubume_core::provider_runtime::failures::{
    ProviderFailure, classify_provider_failure, is_model_failure, model_recovery_message,
};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModel, ProviderRoute};

/// Shown when the provider's connection settings changed while a model was being validated.
pub const CONNECTION_CHANGED_MESSAGE: &str = "The provider connection changed during validation. Choose a model again using the current connection.";

/// Shown when a validated route could not be written to `providers.json`.
pub const SELECTION_SAVE_FAILED_MESSAGE: &str =
    "Unable to save the selection. The previous active route and preferences were preserved.";

/// The route a model selection is trying to activate, before validation. Only a Local route
/// names its server.
pub fn build_candidate_route(
    provider: ProviderId,
    model: &str,
    reasoning: &str,
    backend_kind: ProviderBackendKind,
    config: &ProviderWorkspaceConfig,
    local_backend: Option<LocalBackendId>,
) -> ProviderRoute {
    ProviderRoute {
        provider_id: provider,
        model_id: model.to_string(),
        reasoning: Some(reasoning.to_string()),
        backend_kind,
        local_backend: (provider == ProviderId::Local)
            .then(|| resolve_local_backend(config, local_backend)),
    }
}

/// What a failed route validation means for the selection.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationFailure {
    pub failure: ProviderFailure,
    /// The model itself was rejected (as opposed to sign-in, network, setup, ...).
    pub is_model_failure: bool,
    /// The message for the recovery notice.
    pub user_message: String,
    /// The message to remember as the provider's route error, when it is not a model
    /// problem.
    pub route_error: Option<String>,
}

/// Classifies a validation that was not ready.
///
/// Only an explicit model rejection is reported as "this model is unavailable"; sign-in,
/// quota, network and setup problems keep the provider's own message and are remembered as a
/// provider-level route error instead.
pub fn classify_validation_failure(
    failure: Option<&ProviderFailure>,
    message: Option<&str>,
    model_id: &str,
    setup_message: &str,
) -> ValidationFailure {
    let message = message.unwrap_or(setup_message);
    let failure = failure
        .cloned()
        .unwrap_or_else(|| classify_provider_failure(message, None));
    let model_problem = is_model_failure(&failure);
    ValidationFailure {
        failure,
        is_model_failure: model_problem,
        user_message: if model_problem {
            model_recovery_message(model_id)
        } else {
            message.to_string()
        },
        route_error: (!model_problem).then(|| message.to_string()),
    }
}

/// Which models a reasoning change on Google moves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleReasoningModels {
    /// The model id to save.
    pub model_to_persist: String,
    /// The model to switch the session to, when the active model has a selector for the new
    /// level.
    pub runtime_model: Option<String>,
}

/// Google exposes reasoning as distinct model selectors (for example a "-thinking" variant).
/// When the reasoning level changes, the model to save and the model to run may both move to
/// the selector for that level.
pub fn google_reasoning_models(
    persisted_model_id: &str,
    active_model_id: &str,
    reasoning: &str,
    catalog: &[ProviderModel],
) -> GoogleReasoningModels {
    let persisted_selector = get_agy_model_selector(persisted_model_id, Some(reasoning), catalog);
    let native_persisted = persisted_selector
        .as_ref()
        .and_then(|selector| catalog.iter().find(|model| model.model_id == *selector));
    let active_selector = get_agy_model_selector(active_model_id, Some(reasoning), catalog);
    let active_listed = active_selector
        .as_ref()
        .is_some_and(|selector| catalog.iter().any(|model| model.model_id == *selector));
    GoogleReasoningModels {
        model_to_persist: native_persisted.map_or_else(
            || persisted_model_id.to_string(),
            |model| model.model_id.clone(),
        ),
        runtime_model: active_selector.filter(|selector| active_listed && !selector.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::provider_runtime::failures::ProviderFailureKind;

    fn failure(kind: ProviderFailureKind, message: &str) -> ProviderFailure {
        ProviderFailure {
            kind,
            message: message.to_string(),
            retryable: false,
            retry_after_ms: None,
            elapsed_ms: None,
            timeout_phase: None,
        }
    }

    #[test]
    fn candidate_local_routes_resolve_their_backend_other_providers_carry_none() {
        let config: ProviderWorkspaceConfig =
            ubume_json::from_str(r#"{"providers":{"local":{"localBackend":"unsloth"}}}"#).unwrap();
        let local = ProviderBackendKind::LocalOpenaiCompatible;
        let route = |provider, backend_kind, backend| {
            build_candidate_route(provider, "m", "", backend_kind, &config, backend)
        };
        assert_eq!(
            route(ProviderId::Local, local, None).local_backend,
            Some(LocalBackendId::Unsloth)
        );
        assert_eq!(
            route(ProviderId::Local, local, Some(LocalBackendId::LmStudio)).local_backend,
            Some(LocalBackendId::LmStudio)
        );
        let google = route(
            ProviderId::Google,
            ProviderBackendKind::AntigravityCliAuth,
            None,
        );
        assert_eq!(google.local_backend, None);
        assert_eq!(google.reasoning.as_deref(), Some(""));
    }

    #[test]
    fn a_model_rejection_becomes_a_recovery_prompt_not_a_provider_route_error() {
        let rejected = failure(ProviderFailureKind::ModelUnavailable, "model not found");
        let outcome = classify_validation_failure(
            Some(&rejected),
            Some("model not found"),
            "gemini-old",
            "setup",
        );
        assert!(outcome.is_model_failure);
        assert_eq!(outcome.route_error, None);
        assert!(outcome.user_message.contains("gemini-old"));
    }

    #[test]
    fn authentication_and_setup_failures_keep_the_providers_message_as_a_route_error() {
        let auth = failure(ProviderFailureKind::Authentication, "Please log in");
        let outcome = classify_validation_failure(Some(&auth), Some("Please log in"), "m", "setup");
        assert!(!outcome.is_model_failure);
        assert_eq!(outcome.user_message, "Please log in");
        assert_eq!(outcome.route_error.as_deref(), Some("Please log in"));

        let no_message = classify_validation_failure(None, None, "m", "Install the CLI first.");
        assert_eq!(no_message.user_message, "Install the CLI first.");
    }
}
