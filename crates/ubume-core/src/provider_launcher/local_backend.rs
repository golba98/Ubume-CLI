//! Which local server a route targets.

use super::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};

/// The local server a route targets: the route's own, then the saved local preference, then
/// LM Studio. Route saving, model discovery and connection keys all use this one rule, so
/// they agree on which server a model belongs to.
pub fn resolve_local_backend(
    config: &ProviderWorkspaceConfig,
    route_local_backend: Option<LocalBackendId>,
) -> LocalBackendId {
    route_local_backend
        .or_else(|| {
            config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Local))
                .and_then(|local| local.local_backend)
        })
        .unwrap_or(LocalBackendId::LmStudio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_routes_backend_wins_then_the_saved_local_preference_then_lm_studio() {
        let saved_unsloth: ProviderWorkspaceConfig =
            ubume_json::from_str(r#"{"providers":{"local":{"localBackend":"unsloth"}}}"#).unwrap();
        assert_eq!(
            resolve_local_backend(&saved_unsloth, Some(LocalBackendId::LmStudio)),
            LocalBackendId::LmStudio
        );
        assert_eq!(
            resolve_local_backend(&saved_unsloth, None),
            LocalBackendId::Unsloth
        );
        assert_eq!(
            resolve_local_backend(&ProviderWorkspaceConfig::default(), None),
            LocalBackendId::LmStudio
        );
    }
}
