//! Port of `src/app/models/catalogLogic.ts`: pure conversions from a model catalog snapshot
//! to what the model picker and `/models` read, kept free of state and I/O.

use ubume_core::clock::Clock;
use ubume_core::models::codex_model_capabilities::{CodexModelCapabilities, ModelCapabilityStatus};
use ubume_core::provider_runtime::models::provider_models_to_codex_capabilities;
use ubume_core::provider_runtime::types::{InventoryFreshness, ProviderModelDiscoveryResult};

/// What an OpenAI catalog snapshot with no explanation says when it is not verified.
const UNVERIFIED_MESSAGE: &str = "Cached Codex inventory is unverified.";

/// Converts an OpenAI catalog snapshot into the Codex capability shape the model picker and
/// `/models` use.
///
/// A verified snapshot is `ready`. Anything else (cached or failed discovery) is a `fallback`
/// that carries the catalog's explanation, so the picker can still offer the listed models
/// while saying they are unconfirmed. `clock` stamps when the capabilities were made.
pub fn open_ai_capabilities_from_discovery(
    discovery: &ProviderModelDiscoveryResult,
    active_model_id: &str,
    clock: &dyn Clock,
) -> CodexModelCapabilities {
    let verified = discovery.freshness == Some(InventoryFreshness::Verified);
    CodexModelCapabilities {
        status: if verified {
            ModelCapabilityStatus::Ready
        } else {
            ModelCapabilityStatus::Fallback
        },
        error: if verified {
            None
        } else {
            Some(
                discovery
                    .message
                    .clone()
                    .unwrap_or_else(|| UNVERIFIED_MESSAGE.to_string()),
            )
        },
        ..provider_models_to_codex_capabilities(&discovery.models, active_model_id, clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::clock::ManualClock;
    use ubume_core::provider_runtime::types::{
        ProviderBackendKind, ProviderId, ProviderModel, RouteReadiness,
    };
    use ubume_json::Tri;

    fn model(id: &str) -> ProviderModel {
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
            id: id.to_string(),
            model_id: id.to_string(),
            label: "GPT A".to_string(),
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

    fn discovery(
        freshness: InventoryFreshness,
        message: Option<&str>,
    ) -> ProviderModelDiscoveryResult {
        ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Openai,
            backend_kind: ProviderBackendKind::CodexCliAuth,
            models: vec![model("gpt-a")],
            message: message.map(str::to_string),
            diagnostics: None,
            local_backend: None,
            freshness: Some(freshness),
            refresh_state: None,
            verified_at: None,
        }
    }

    #[test]
    fn a_verified_open_ai_catalog_is_ready_with_no_error() {
        let clock = ManualClock::new(5.0);
        let verified = discovery(InventoryFreshness::Verified, None);
        let capabilities = open_ai_capabilities_from_discovery(&verified, "gpt-a", &clock);
        assert_eq!(capabilities.status, ModelCapabilityStatus::Ready);
        assert_eq!(capabilities.error, None);
        assert!(capabilities.models.iter().any(|model| model.id == "gpt-a"));
    }

    #[test]
    fn an_unverified_open_ai_catalog_is_a_fallback_that_explains_why() {
        let clock = ManualClock::new(5.0);
        let unverified = discovery(InventoryFreshness::Unverified, None);
        assert_eq!(
            open_ai_capabilities_from_discovery(&unverified, "gpt-a", &clock)
                .error
                .as_deref(),
            Some("Cached Codex inventory is unverified.")
        );
        let failed = discovery(InventoryFreshness::Unverified, Some("codex not found"));
        let capabilities = open_ai_capabilities_from_discovery(&failed, "gpt-a", &clock);
        assert_eq!(capabilities.status, ModelCapabilityStatus::Fallback);
        assert_eq!(capabilities.error.as_deref(), Some("codex not found"));
    }
}
