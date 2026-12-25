//! Switching Local servers keeps each server's own settings: ports of the reference's
//! `localConnections` and `localSelectionIsolation` cases that exercise the workspace
//! configuration.

use serde_json::{Value as Json, json};
use ubume_core::provider_launcher::local_connection::local_backend_settings;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_launcher::workspace_config::{
    parse_provider_workspace_config, serialize_provider_workspace_config,
    set_local_backend_preference, set_provider_default_model, set_provider_default_reasoning,
};
use ubume_core::{Env, Platform};
use ubume_json::parse_slice;

fn parse(value: Json) -> ProviderWorkspaceConfig {
    let data = parse_slice(value.to_string().as_bytes()).expect("parses");
    parse_provider_workspace_config(&data, &Env::from_pairs(Platform::current(), [("PATH", "")]))
}

fn reload(config: &ProviderWorkspaceConfig) -> ProviderWorkspaceConfig {
    let text = ubume_json::stringify_pretty(&serialize_provider_workspace_config(config));
    parse(serde_json::from_str(&text).expect("JSON"))
}

fn config(value: Json) -> ProviderWorkspaceConfig {
    serde_json::from_value(value).expect("a configuration")
}

fn local(
    config: &ProviderWorkspaceConfig,
) -> Option<&ubume_core::provider_launcher::types::ProviderWorkspaceOverride> {
    config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Local))
}

#[test]
fn switching_a_legacy_local_connection_cannot_move_its_lm_studio_endpoint_into_unsloth() {
    let original = config(json!({ "providers": { "local": {
        "localBackend": "lm-studio", "baseUrl": "https://lm/v1", "apiKey": "lm-key",
        "currentModel": "lm-model",
        "backends": { "unsloth": { "baseUrl": "https://unsloth/v1", "apiKey": "unsloth-key" } }
    } } }));
    let switched = set_local_backend_preference(&original, LocalBackendId::Unsloth);
    assert_eq!(
        local(&switched).and_then(|l| l.base_url.as_deref()),
        Some("https://unsloth/v1")
    );
    let returned = set_local_backend_preference(&switched, LocalBackendId::LmStudio);
    assert_eq!(
        local(&returned).and_then(|l| l.base_url.as_deref()),
        Some("https://lm/v1")
    );
    assert_eq!(
        local(&returned).and_then(|l| l.current_model.as_deref()),
        Some("lm-model")
    );
    assert_eq!(reload(&returned), returned);
    assert_eq!(
        local(&original).and_then(|l| l.base_url.as_deref()),
        Some("https://lm/v1")
    );
}

#[test]
fn local_preferences_reasoning_and_model_capacity_survive_repeated_switches_and_reload() {
    let mut current = config(json!({ "providers": { "local": {
        "localBackend": "lm-studio", "baseUrl": "https://lm.test/v1", "apiKey": "lm-token",
        "currentModel": "shared", "models": { "shared": { "contextLength": 8192 } },
        "backends": { "unsloth": {
            "baseUrl": "https://unsloth.test/v1", "apiKey": "unsloth-token",
            "models": { "shared": { "contextLength": 32768 } }
        } }
    } } }));
    let context = |config: &ProviderWorkspaceConfig, backend| {
        local_backend_settings(local(config), backend)
            .models
            .and_then(|models| models.get("shared").cloned())
            .and_then(|model| model.context_length)
    };
    for _ in 0..3 {
        current = set_local_backend_preference(&current, LocalBackendId::Unsloth);
        current = set_provider_default_model(&current, ProviderId::Local, "shared");
        current = set_provider_default_reasoning(&current, ProviderId::Local, "");
        current = reload(&current);
        assert_eq!(context(&current, LocalBackendId::Unsloth), Some(32768));
        current = set_local_backend_preference(&current, LocalBackendId::LmStudio);
        assert_eq!(
            local_backend_settings(local(&current), LocalBackendId::LmStudio)
                .api_key
                .as_deref(),
            Some("lm-token")
        );
        assert_eq!(context(&current, LocalBackendId::LmStudio), Some(8192));
    }
}

#[test]
fn a_legacy_local_route_without_backend_identity_preserves_the_configured_backend() {
    let parsed = parse(json!({
        "activeRoute": { "providerId": "local", "modelId": "older" },
        "providers": { "local": {
            "localBackend": "unsloth", "baseUrl": "https://unsloth.test/v1",
            "apiKey": "synthetic-token", "currentModel": "older"
        } }
    }));
    assert_eq!(
        parsed
            .active_route
            .as_ref()
            .and_then(|route| route.local_backend),
        Some(LocalBackendId::Unsloth)
    );
    assert!(
        local_backend_settings(local(&parsed), LocalBackendId::LmStudio)
            .base_url
            .is_none()
    );
    assert_eq!(
        local_backend_settings(local(&parsed), LocalBackendId::Unsloth)
            .base_url
            .as_deref(),
        Some("https://unsloth.test/v1")
    );
}
