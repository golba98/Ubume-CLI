//! The cases of the reference's provider launcher `registry.test.ts`, ported: the provider
//! list on both channels, defaults against active routes, and Local readiness from a server.

use std::sync::Arc;

use serde_json::json;
use ubume_core::clock::SystemClock;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::registry::{
    BuildProviderRegistryOptions, build_provider_registry, get_default_provider_id,
    is_known_provider_id,
};
use ubume_core::provider_launcher::types::{
    ProviderConfig, ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::{
    parse_provider_workspace_config, set_provider_active_route,
};
use ubume_core::provider_runtime::local::LocalCheckOptions;
use ubume_core::provider_runtime::registry::{ProviderRegistry, ResolveActiveRouteOptions};
use ubume_core::{Env, Host, Platform};
use ubume_json::parse_slice;
use ubume_testkit::{IsolatedEnv, LoopbackRequest, LoopbackResponse, LoopbackServer};

fn setup(channel: Option<&str>) -> (IsolatedEnv, Host, ProviderRegistry) {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let mut pairs: Vec<(String, String)> = vec![
        ("PATH".into(), String::new()),
        ("HOME".into(), home.clone()),
        ("USERPROFILE".into(), home.clone()),
        ("UBUME_DATA_DIR".into(), format!("{root}/data")),
        ("CODEX_HOME".into(), format!("{root}/codex")),
        ("CLAUDE_CONFIG_DIR".into(), format!("{root}/claude")),
        ("VIBE_HOME".into(), format!("{root}/vibe")),
        ("CODEX_EXECUTABLE".into(), format!("{root}/missing")),
        ("CLAUDE_EXECUTABLE".into(), format!("{root}/missing")),
    ];
    if let Some(channel) = channel {
        pairs.push(("UBUME_CHANNEL".into(), channel.into()));
    }
    let host = Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &home,
        &format!("{root}/project"),
    );
    let registry = ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::new(SystemClock));
    (sandbox, host, registry)
}

fn config(value: serde_json::Value) -> ProviderWorkspaceConfig {
    serde_json::from_value(value).expect("a configuration")
}

fn build(
    registry: &ProviderRegistry,
    config: Option<&ProviderWorkspaceConfig>,
) -> Vec<ProviderConfig> {
    build_provider_registry(
        registry,
        &BuildProviderRegistryOptions {
            active_model: "gpt-5.4",
            workspace_config: config,
            ..BuildProviderRegistryOptions::default()
        },
    )
}

fn find(providers: &[ProviderConfig], id: ProviderId) -> Option<&ProviderConfig> {
    providers.iter().find(|provider| provider.id == id)
}

#[test]
fn provider_registry_includes_google_and_gates_native_development_providers() {
    let (_dev_box, _dev_host, dev_registry) = setup(Some("local-dev"));
    let (_prod_box, _prod_host, prod_registry) = setup(Some("published"));
    let dev = build(&dev_registry, None);
    let prod = build(&prod_registry, None);
    assert!(find(&dev, ProviderId::CodexaNative).is_some());
    assert!(find(&dev, ProviderId::CodexaCupy).is_some());
    assert!(find(&prod, ProviderId::CodexaNative).is_none());
    assert!(find(&prod, ProviderId::CodexaCupy).is_none());
    for providers in [&dev, &prod] {
        assert_eq!(
            providers
                .iter()
                .filter(|provider| provider.display_name == "Google")
                .count(),
            1
        );
        let google = find(providers, ProviderId::Google).expect("google");
        assert_eq!(google.backend_type.id(), "antigravity-cli-auth");
        assert!(providers.iter().all(|provider| {
            provider
                .launch_command
                .as_ref()
                .is_none_or(|c| c.executable != "gemini")
        }));
        assert_eq!(
            serde_json::to_value(&google.launch_command).expect("json"),
            json!({ "executable": "agy", "args": [] })
        );
        assert_eq!(
            serde_json::to_value(
                &find(providers, ProviderId::Mistral)
                    .expect("mistral")
                    .launch_command
            )
            .expect("json"),
            json!({ "executable": "vibe", "args": [] })
        );
    }
}

#[test]
fn codexa_native_remains_a_known_provider_id() {
    assert!(is_known_provider_id("codexa-native"));
    let data = parse_slice(
        json!({ "providers": {
            "codexa-native": { "current_model": "codexa-1b-sft-v2-native" },
            "openai": { "current_model": "gpt-5.4" }
        } })
        .to_string()
        .as_bytes(),
    )
    .expect("parses");
    let parsed = parse_provider_workspace_config(
        &data,
        &Env::from_pairs(Platform::current(), [("UBUME_CHANNEL", "local-dev")]),
    );
    let native = parsed
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::CodexaNative));
    assert_eq!(
        native.and_then(|record| record.current_model.as_deref()),
        Some("codexa-1b-sft-v2-native")
    );
}

#[test]
fn mistral_can_be_the_default_without_becoming_the_active_route() {
    let (_sandbox, _host, registry) = setup(None);
    let providers = build(
        &registry,
        Some(&config(json!({
            "workspaceDefaultProviderId": "mistral",
            "activeRoute": { "providerId": "openai", "modelId": "gpt-5.4", "backendKind": "codex-cli-auth" }
        }))),
    );
    let mistral = find(&providers, ProviderId::Mistral).expect("mistral");
    assert!(mistral.is_default && !mistral.is_active_route);
    assert!(
        find(&providers, ProviderId::Openai)
            .expect("openai")
            .is_active_route
    );
}

#[test]
fn antigravity_is_no_longer_known_or_listed() {
    assert!(!is_known_provider_id("antigravity"));
    let (_sandbox, _host, registry) = setup(Some("local-dev"));
    let providers = build(&registry, None);
    assert!(
        providers
            .iter()
            .all(|provider| provider.id.id() != "antigravity")
    );
}

#[test]
fn workspace_config_sets_the_default_provider_apart_from_the_active_route() {
    let (_sandbox, host, registry) = setup(None);
    let anthropic = config(json!({ "workspaceDefaultProviderId": "anthropic" }));
    assert_eq!(
        get_default_provider_id(Some(&anthropic), &host.env),
        ProviderId::Anthropic
    );
    let providers = build(&registry, Some(&anthropic));
    assert!(
        find(&providers, ProviderId::Anthropic)
            .expect("anthropic")
            .is_default
    );
    assert!(
        !find(&providers, ProviderId::Openai)
            .expect("openai")
            .is_default
    );

    let split = config(json!({
        "workspaceDefaultProviderId": "anthropic",
        "activeRoute": { "providerId": "openai", "modelId": "gpt-5.4" }
    }));
    let providers = build(&registry, Some(&split));
    let anthropic = find(&providers, ProviderId::Anthropic).expect("anthropic");
    assert!(anthropic.is_default && !anthropic.is_active_route);
    let openai = find(&providers, ProviderId::Openai).expect("openai");
    assert!(!openai.is_default && openai.is_active_route);
}

#[test]
fn unvalidated_local_provider_remains_disabled_until_endpoint_discovery_succeeds() {
    let (_sandbox, _host, registry) = setup(None);
    let providers = build(
        &registry,
        Some(&config(json!({
            "workspaceDefaultProviderId": "anthropic",
            "activeRoute": { "providerId": "local", "modelId": "llama-local" },
            // A port nothing listens on keeps the check from reaching a real server.
            "providers": { "local": { "baseUrl": "http://127.0.0.1:1/v1" } }
        }))),
    );
    assert!(
        find(&providers, ProviderId::Anthropic)
            .expect("anthropic")
            .is_default
    );
    let local = find(&providers, ProviderId::Local).expect("local");
    assert!(local.is_active_route);
    assert_eq!(local.route_mode.id(), "in-ubume");
    assert!(!local.enabled);
}

#[test]
fn registry_retains_a_google_or_anthropic_active_route_independently_of_openai() {
    let (_sandbox, _host, registry) = setup(None);
    let providers = build(
        &registry,
        Some(&config(json!({ "activeRoute": {
            "providerId": "google", "modelId": "gemini-99.8-flash", "backendKind": "antigravity-cli-auth"
        } }))),
    );
    assert!(
        find(&providers, ProviderId::Google)
            .expect("google")
            .is_active_route
    );
    assert!(
        !find(&providers, ProviderId::Openai)
            .expect("openai")
            .is_active_route
    );

    let providers = build(
        &registry,
        Some(&config(json!({ "activeRoute": {
            "providerId": "anthropic", "modelId": "claude-sonnet-4-20250514", "backendKind": "anthropic-api-key"
        } }))),
    );
    let anthropic = find(&providers, ProviderId::Anthropic).expect("anthropic");
    assert!(anthropic.is_active_route);
    assert_eq!(anthropic.route_mode.id(), "in-ubume");
    assert_eq!(anthropic.current_model, "claude-sonnet-4-20250514");
    assert!(
        !find(&providers, ProviderId::Openai)
            .expect("openai")
            .is_active_route
    );
}

fn models_server(models: &[&str]) -> LoopbackServer {
    let body = json!({ "data": models.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() });
    LoopbackServer::start(move |request: &LoopbackRequest| {
        if request.path.contains("/api/v0/") {
            LoopbackResponse::status(404)
        } else {
            LoopbackResponse::json(200, &body)
        }
    })
}

#[test]
fn discovered_local_models_enable_local_provider_and_display_the_selected_model() {
    let (_sandbox, _host, registry) = setup(None);
    let server = models_server(&["google/gemma-4-26b-a4b"]);
    let local = ProviderWorkspaceOverride {
        current_model: Some("google/gemma-4-26b-a4b".into()),
        base_url: Some(format!("{}/v1", server.url())),
        ..ProviderWorkspaceOverride::default()
    };
    registry.local().check_local_provider(
        &LocalCheckOptions {
            override_config: Some(local.clone()),
            ..LocalCheckOptions::default()
        },
        None,
    );
    let providers = build(
        &registry,
        Some(&ProviderWorkspaceConfig {
            active_route: serde_json::from_value(json!({
                "providerId": "local", "modelId": "google/gemma-4-26b-a4b",
                "backendKind": "local-openai-compatible"
            }))
            .ok(),
            providers: Some([(ProviderId::Local, local)].into_iter().collect()),
            ..ProviderWorkspaceConfig::default()
        }),
    );
    let local = find(&providers, ProviderId::Local).expect("local");
    assert!(local.enabled);
    assert_eq!(local.current_model, "google/gemma-4-26b-a4b");
    assert_eq!(local.backend_type.id(), "local-openai-compatible");
    assert_eq!(local.status_label, "Enabled");
    assert!(local.launch_command.is_none());
}

#[test]
fn loaded_lm_studio_model_replaces_a_stale_active_route() {
    let (_sandbox, _host, registry) = setup(None);
    let server = LoopbackServer::start(|request: &LoopbackRequest| {
        if request.path.contains("/api/v0/") {
            LoopbackResponse::json(
                200,
                &json!({
                    "data": [{
                        "id": "qwen/qwen3.6-27b", "state": "loaded", "loaded_context_length": 32000,
                        "max_context_length": 262144, "capabilities": ["tool_use"]
                    }],
                    "object": "list"
                }),
            )
        } else {
            LoopbackResponse::json(
                200,
                &json!({ "data": [{ "id": "google/gemma-4-26b-a4b" }, { "id": "qwen/qwen3.6-27b" }] }),
            )
        }
    });
    let local = ProviderWorkspaceOverride {
        current_model: Some("google/gemma-4-26b-a4b".into()),
        default_model: Some("google/gemma-4-26b-a4b".into()),
        base_url: Some(format!("{}/v1", server.url())),
        ..ProviderWorkspaceOverride::default()
    };
    registry.local().check_local_provider(
        &LocalCheckOptions {
            override_config: Some(local.clone()),
            ..LocalCheckOptions::default()
        },
        None,
    );
    let providers = build(
        &registry,
        Some(&ProviderWorkspaceConfig {
            active_route: serde_json::from_value(json!({
                "providerId": "local", "modelId": "google/gemma-4-26b-a4b",
                "backendKind": "local-openai-compatible"
            }))
            .ok(),
            providers: Some([(ProviderId::Local, local)].into_iter().collect()),
            ..ProviderWorkspaceConfig::default()
        }),
    );
    let local = find(&providers, ProviderId::Local).expect("local");
    assert_eq!(local.current_model, "qwen/qwen3.6-27b");
    assert_eq!(local.context_length_label.as_deref(), Some("32,000"));
    assert_eq!(local.context_length_source.as_deref(), Some("lmstudio-api"));
    let profile = local.capability_profile.as_ref().expect("a profile");
    assert_eq!(profile.supports_tool_calls, Some(true));
    assert_eq!(profile.supports_vision, None);
}

#[test]
fn google_selection_is_preserved_even_while_access_is_unavailable() {
    let (_sandbox, host, registry) = setup(None);
    let original = config(
        json!({ "activeRoute": { "providerId": "openai", "modelId": "gpt-5.4", "backendKind": "codex-cli-auth" } }),
    );
    let route = serde_json::from_value(json!({
        "providerId": "google", "modelId": "gemini-99.8-pro", "backendKind": "antigravity-cli-auth"
    }))
    .expect("a route");
    let result = set_provider_active_route(&original, &route, &host.env);
    assert_eq!(
        result.active_route.as_ref().map(|route| route.provider_id),
        Some(ProviderId::Google),
        "Provider preferences do not depend on runtime readiness"
    );
    let resolved = registry.resolve_active_provider_route(&ResolveActiveRouteOptions {
        workspace_config_active_route: Some(
            serde_json::from_value(json!({
                "providerId": "google", "modelId": "gemini-99.8-pro", "backendKind": "antigravity-cli-auth"
            }))
            .expect("a route"),
        ),
        google_migration_required: false,
        current_model: "gpt-5.4".into(),
        current_reasoning: "medium".into(),
    });
    assert_eq!(resolved.provider_id, ProviderId::Google);
    assert_eq!(resolved.model_id, "gemini-99.8-pro");
}
