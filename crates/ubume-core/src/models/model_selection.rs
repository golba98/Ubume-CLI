//! Finding a selected model in a provider's catalog, and deciding when the catalog proves the
//! provider no longer offers it.

use ubume_json::{Tri, Value};

use crate::provider_runtime::types::{
    InventoryFreshness, ProviderModel, ProviderModelDiscoveryResult,
};

/// Whether `aliases` is an array holding the string `id`.
fn lists_alias(aliases: Option<&Value>, id: &str) -> bool {
    matches!(aliases, Some(Value::Array(items)) if items.iter().any(|item| item.as_str() == Some(id)))
}

/// The catalog entry for `id`: one whose model id or id matches exactly, else one that names
/// `id` as its canonical id or among the aliases the provider or the Vibe configuration
/// advertised in its raw record. Aliases are never guessed from labels.
pub fn resolve_catalog_model<'a>(
    models: &'a [ProviderModel],
    id: &str,
) -> Option<&'a ProviderModel> {
    if let Some(exact) = models
        .iter()
        .find(|model| model.model_id == id || model.id == id)
    {
        return Some(exact);
    }
    models.iter().find(|model| {
        model.canonical_id.as_deref() == Some(id)
            || match &model.raw {
                Tri::Value(Value::Object(raw)) => {
                    lists_alias(raw.get("aliases"), id) || lists_alias(raw.get("vibeAliases"), id)
                }
                _ => false,
            }
    })
}

/// Whether the catalog proves `id` is unavailable: only a list the provider confirmed in this
/// process can, either by marking the model unavailable or, when the list is complete, by
/// leaving it out. A failed refresh or a partial list proves nothing.
pub fn is_catalog_model_unavailable(catalog: &ProviderModelDiscoveryResult, id: &str) -> bool {
    if catalog.freshness != Some(InventoryFreshness::Verified) {
        return false;
    }
    match resolve_catalog_model(&catalog.models, id) {
        Some(model) => model.available == Tri::Value(false),
        None => catalog.complete == Some(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_runtime::types::{ProviderBackendKind, ProviderId, RouteReadiness};

    fn catalog() -> ProviderModelDiscoveryResult {
        ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Google,
            backend_kind: ProviderBackendKind::AntigravityCliAuth,
            models: Vec::new(),
            message: None,
            diagnostics: None,
            local_backend: None,
            freshness: None,
            refresh_state: None,
            verified_at: None,
        }
    }

    fn model(id: &str) -> ProviderModel {
        ubume_json::from_str(&format!(
            r#"{{"id":"{id}","modelId":"{id}","label":"{id}","description":null,"defaultReasoningLevel":null,"supportedReasoningLevels":null}}"#
        ))
        .unwrap()
    }

    #[test]
    fn only_complete_verified_discovery_can_establish_rejection_through_absence() {
        let base = catalog();
        assert!(!is_catalog_model_unavailable(&base, "new-model"));
        let partial = ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Verified),
            complete: Some(false),
            ..catalog()
        };
        assert!(!is_catalog_model_unavailable(&partial, "new-model"));
        let unverified = ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Unverified),
            complete: Some(true),
            ..catalog()
        };
        assert!(!is_catalog_model_unavailable(&unverified, "new-model"));
        let complete = ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Verified),
            complete: Some(true),
            ..catalog()
        };
        assert!(is_catalog_model_unavailable(&complete, "retired"));
    }

    #[test]
    fn authoritative_per_model_availability_can_reject_a_listed_model_without_rejecting_its_provider()
     {
        let mut denied_model = model("denied");
        denied_model.label = "Denied".into();
        denied_model.available = Tri::Value(false);
        let denied = ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Verified),
            complete: Some(false),
            models: vec![denied_model],
            ..catalog()
        };
        assert!(is_catalog_model_unavailable(&denied, "denied"));
        assert_eq!(denied.status, RouteReadiness::Ready);
        let unverified = ProviderModelDiscoveryResult {
            freshness: Some(InventoryFreshness::Unverified),
            ..denied
        };
        assert!(!is_catalog_model_unavailable(&unverified, "denied"));
    }

    #[test]
    fn aliases_come_only_from_advertised_lists() {
        let mut aliased = model("vendor/model-2");
        aliased.raw = Tri::Value(ubume_json::json!({"aliases": ["short", 3], "vibeAliases": "x"}));
        let mut canonical = model("other");
        canonical.canonical_id = Some("canon".into());
        let models = vec![aliased, canonical];
        assert_eq!(
            resolve_catalog_model(&models, "short").map(|m| m.id.as_str()),
            Some("vendor/model-2")
        );
        assert_eq!(
            resolve_catalog_model(&models, "canon").map(|m| m.id.as_str()),
            Some("other")
        );
        assert!(resolve_catalog_model(&models, "x").is_none());
        assert!(resolve_catalog_model(&models, "3").is_none());
    }
}
