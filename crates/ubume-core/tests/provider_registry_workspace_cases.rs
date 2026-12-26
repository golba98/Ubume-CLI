//! The cases of the reference's `workspaceConfig.test.ts`, ported: parsing and migrating saved
//! provider records, the setters, the round trips and the file reads and writes.

use std::fs;
use std::sync::Arc;

use serde_json::{Value as Json, json};
use ubume_core::clock::SystemClock;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::registry::{
    BuildProviderRegistryOptions, build_provider_registry,
};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderActiveRoute, ProviderId, ProviderWorkspaceConfig,
};
use ubume_core::provider_launcher::workspace_config::{
    get_legacy_provider_workspace_config_file, get_provider_workspace_config_file,
    load_provider_workspace_config, parse_provider_workspace_config,
    save_provider_workspace_config, saved_model_reasoning, serialize_provider_workspace_config,
    set_local_backend_preference, set_model_reasoning, set_provider_active_route,
    set_provider_default_model, set_provider_default_reasoning, set_provider_workspace_default,
};
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::{Env, Host, Platform};
use ubume_json::{parse_slice, stringify_pretty};
use ubume_testkit::IsolatedEnv;

fn env(extra: &[(&str, &str)]) -> Env {
    Env::from_pairs(Platform::current(), extra.iter().copied())
}

fn parse(value: Json) -> ProviderWorkspaceConfig {
    let data = parse_slice(value.to_string().as_bytes()).expect("the document parses");
    parse_provider_workspace_config(&data, &env(&[]))
}

fn written(config: &ProviderWorkspaceConfig) -> Json {
    serde_json::from_str(&stringify_pretty(&serialize_provider_workspace_config(
        config,
    )))
    .expect("written JSON parses")
}

fn round_trip(config: &ProviderWorkspaceConfig) -> ProviderWorkspaceConfig {
    parse(written(config))
}

fn as_json<T: serde::Serialize>(value: &T) -> Json {
    serde_json::to_value(value).expect("serializes")
}

fn local(
    config: &ProviderWorkspaceConfig,
) -> &ubume_core::provider_launcher::types::ProviderWorkspaceOverride {
    config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Local))
        .expect("a local record")
}

fn provider(
    config: &ProviderWorkspaceConfig,
    id: ProviderId,
) -> Option<&ubume_core::provider_launcher::types::ProviderWorkspaceOverride> {
    config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&id))
}

fn host_in(sandbox: &IsolatedEnv, extra: &[(&str, String)]) -> Host {
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let mut pairs: Vec<(String, String)> = vec![
        ("PATH".into(), String::new()),
        ("HOME".into(), home.clone()),
        ("USERPROFILE".into(), home.clone()),
        ("UBUME_DATA_DIR".into(), format!("{root}/data")),
        ("CODEX_HOME".into(), format!("{root}/codex")),
    ];
    pairs.extend(
        extra
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone())),
    );
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &home,
        &format!("{root}/project"),
    )
}

fn route(provider_id: ProviderId, model: &str, kind: &str) -> ProviderActiveRoute {
    serde_json::from_value(
        json!({ "providerId": provider_id.id(), "modelId": model, "backendKind": kind }),
    )
    .expect("a route")
}

#[test]
fn parses_provider_workspace_config_from_ubume_owned_json() {
    let config = parse(json!({
        "default_provider_id": "google",
        "activeRoute": { "providerId": "openai", "modelId": "gpt-5.5", "reasoning": "high" },
        "providers": {
            "local": {
                "current_model": "llama", "current_reasoning": "medium", "type": "openai-compatible",
                "base_url": "http://localhost:1234/v1", "api_key": "lm-studio",
                "default_model": "llama", "command": "ollama"
            },
            "unknown": { "command": "ignored" }
        }
    }));
    assert_eq!(
        config.workspace_default_provider_id,
        Some(ProviderId::Google)
    );
    assert_eq!(
        as_json(&config.active_route),
        json!({ "providerId": "openai", "modelId": "gpt-5.5", "backendKind": "codex-cli-auth", "reasoning": "high" })
    );
    assert_eq!(
        as_json(local(&config)),
        json!({
            "currentModel": "llama", "currentReasoning": "medium", "type": "openai-compatible",
            "baseUrl": "http://localhost:1234/v1", "apiKey": "lm-studio", "defaultModel": "llama",
            "command": "ollama"
        })
    );
    assert_eq!(
        config.providers.as_ref().map(|providers| providers.len()),
        Some(1)
    );
    assert!(config.migration_notice.is_none());
}

#[test]
fn empty_backend_reasoning_survives_aliases_serialization_and_switching() {
    for field in ["currentReasoning", "current_reasoning"] {
        let mut backend = json!({ "currentModel": "fixture" });
        backend[field] = json!("");
        let mut config = parse(json!({ "providers": { "local": {
            "localBackend": "lm-studio", "currentReasoning": "high", "backends": { "unsloth": backend }
        } } }));
        config = round_trip(&config);
        let reasoning = |config: &ProviderWorkspaceConfig| {
            local(config)
                .backends
                .as_ref()
                .and_then(|backends| backends.get(&LocalBackendId::Unsloth))
                .and_then(|backend| backend.current_reasoning.clone())
        };
        assert_eq!(reasoning(&config), Some(String::new()));
        config = set_local_backend_preference(&config, LocalBackendId::Unsloth);
        assert_eq!(local(&config).current_reasoning.as_deref(), Some(""));
        config = round_trip(&config);
        config = set_local_backend_preference(&config, LocalBackendId::LmStudio);
        assert_eq!(local(&config).current_reasoning.as_deref(), Some("high"));
        config = set_local_backend_preference(&config, LocalBackendId::Unsloth);
        assert_eq!(local(&config).current_reasoning.as_deref(), Some(""));
    }
}

#[test]
fn saved_antigravity_records_migrate_to_google_idempotently() {
    let config = parse(json!({
        "workspaceDefaultProviderId": "antigravity",
        "activeRoute": {
            "providerId": "antigravity", "modelId": "claude-sonnet-4.6-thinking",
            "reasoning": "medium", "backendKind": "antigravity-cli-auth"
        },
        "providers": {
            "antigravity": { "current_model": "claude-sonnet-4.6-thinking", "antigravity_command_path": "/custom/agy" },
            "openai": { "current_model": "gpt-5.4" }
        }
    }));
    assert_eq!(
        config.workspace_default_provider_id,
        Some(ProviderId::Google)
    );
    let route = config.active_route.as_ref().expect("a route");
    assert_eq!(route.provider_id, ProviderId::Google);
    assert_eq!(as_json(&route.backend_kind), json!("antigravity-cli-auth"));
    assert_eq!(route.model_id, "claude-sonnet-4.6-thinking");
    assert_eq!(route.reasoning.as_deref(), Some("medium"));
    let google = provider(&config, ProviderId::Google).expect("google");
    assert_eq!(
        google.current_model.as_deref(),
        Some("claude-sonnet-4.6-thinking")
    );
    assert_eq!(
        google.antigravity_command_path.as_deref(),
        Some("/custom/agy")
    );
    assert_eq!(
        config.providers.as_ref().map(|providers| providers.len()),
        Some(2)
    );
    assert_eq!(
        provider(&config, ProviderId::Openai).and_then(|p| p.current_model.as_deref()),
        Some("gpt-5.4")
    );
    assert_eq!(
        written(&config)["workspaceDefaultProviderId"],
        json!("google")
    );
    assert_eq!(round_trip(&config), config);
}

#[test]
fn legacy_agy_backend_alias_normalizes_to_google() {
    let config = parse(json!({ "active_route": {
        "provider_id": "openai", "model_id": "claude-sonnet-4.6-thinking", "backend_kind": "agy"
    } }));
    let route = config.active_route.expect("a route");
    assert_eq!(route.provider_id, ProviderId::Google);
    assert_eq!(as_json(&route.backend_kind), json!("antigravity-cli-auth"));
    assert_eq!(route.model_id, "claude-sonnet-4.6-thinking");
}

#[test]
fn antigravity_settings_win_over_legacy_google_settings() {
    let google = json!({
        "current_model": "legacy-gemini-model", "gemini_command_path": "/legacy/gemini",
        "api_key": "legacy-gemini-key"
    });
    let config = parse(json!({
        "workspaceDefaultProviderId": "antigravity",
        "providers": {
            "google": google,
            "antigravity": { "current_model": "gemini-3.5-flash", "antigravity_command_path": "/custom/agy" }
        }
    }));
    assert_eq!(
        config.workspace_default_provider_id,
        Some(ProviderId::Google)
    );
    let record = provider(&config, ProviderId::Google).expect("google");
    assert_eq!(record.current_model.as_deref(), Some("gemini-3.5-flash"));
    assert_eq!(
        record.antigravity_command_path.as_deref(),
        Some("/custom/agy")
    );
    assert!(record.api_key.is_none());
    assert!(record.command.is_absent());
    let kept = as_json(&config.legacy_provider_data);
    assert_eq!(kept["google"], google);
}

#[test]
fn canonical_google_settings_beat_historical_antigravity_settings() {
    let google = json!({
        "backend_kind": "antigravity-cli-auth", "current_model": "native-new", "command": "gemini",
        "models": { "native-new": { "reasoningPreference": "low" } }
    });
    let antigravity = json!({
        "current_model": "native-old", "antigravity_command_path": "custom-agy",
        "account_settings": { "credential_reference": "original-reference" }
    });
    let config = parse(json!({ "providers": { "google": google, "antigravity": antigravity } }));
    let record = provider(&config, ProviderId::Google).expect("google");
    assert_eq!(record.current_model.as_deref(), Some("native-new"));
    assert_eq!(
        record.antigravity_command_path.as_deref(),
        Some("custom-agy")
    );
    assert!(record.command.is_absent());
    let kept = as_json(&config.legacy_provider_data);
    assert_eq!(kept["antigravity"], antigravity);
    assert_eq!(kept["google"], google);
    let once = written(&config);
    assert_eq!(written(&parse(once.clone())), once);

    let sandbox = IsolatedEnv::new();
    let registry = ProviderRegistry::new(
        host_in(&sandbox, &[]),
        Arc::new(SystemHttp),
        Arc::new(SystemClock),
    );
    let records = build_provider_registry(
        &registry,
        &BuildProviderRegistryOptions {
            active_model: "unused",
            workspace_config: Some(&config),
            ..BuildProviderRegistryOptions::default()
        },
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record.display_name == "Google")
            .count(),
        1
    );
    assert!(
        records
            .iter()
            .all(|record| record.display_name != "Antigravity")
    );
    let launch = records
        .iter()
        .find(|record| record.id == ProviderId::Google)
        .and_then(|record| record.launch_command.as_ref())
        .map(|command| command.executable.as_str());
    assert_eq!(launch, Some("custom-agy"));
}

#[test]
fn legacy_google_routes_keep_data_but_never_become_antigravity_routes() {
    let google = json!({
        "command": "gemini", "gemini_command_path": "/old/gemini", "api_key": "keep-me",
        "credential": { "token": "unknown-field" }
    });
    let route = json!({ "providerId": "google", "modelId": "same-name-as-agy", "backendKind": "gemini-cli-auth" });
    let config = parse(json!({
        "workspaceDefaultProviderId": "google", "activeRoute": route, "providers": { "google": google }
    }));
    assert_eq!(config.google_migration_required, Some(true));
    assert!(config.active_route.is_none());
    assert_eq!(
        config.workspace_default_provider_id,
        Some(ProviderId::Google)
    );
    assert!(provider(&config, ProviderId::Google).is_none());
    let kept = as_json(&config.legacy_provider_data);
    assert_eq!(kept["google"], google);
    assert_eq!(kept["activeRoute"], route);
    assert_eq!(round_trip(&config), config);
}

#[test]
fn native_model_ids_are_not_rewritten_during_migration() {
    let config = parse(json!({ "activeRoute": {
        "providerId": "antigravity", "backendKind": "antigravity-cli-auth", "modelId": "gemini-3.1-pro-low"
    } }));
    let route = config.active_route.expect("a route");
    assert_eq!(route.provider_id, ProviderId::Google);
    assert_eq!(route.model_id, "gemini-3.1-pro-low");
    assert!(route.reasoning.is_none());
}

#[test]
fn serializes_and_persists_provider_workspace_defaults() {
    let sandbox = IsolatedEnv::new();
    let host = host_in(&sandbox, &[]);
    let workspace = format!("{}/project", sandbox.root().display());
    let config =
        set_provider_workspace_default(&ProviderWorkspaceConfig::default(), ProviderId::Anthropic);
    save_provider_workspace_config(&host, &workspace, &config).expect("saved");
    let file = get_provider_workspace_config_file(&host, &workspace, false);
    assert!(file.contains("/data/"));
    assert!(!file.contains(".ubume"));
    assert!(!std::path::Path::new(&format!("{workspace}/.ubume")).exists());
    assert_eq!(
        as_json(&load_provider_workspace_config(&host, &workspace, false)),
        json!({ "workspaceDefaultProviderId": "anthropic" })
    );
    assert_eq!(
        written(&config),
        json!({ "workspaceDefaultProviderId": "anthropic" })
    );
    // The bytes are the reference's: two-space JSON without a trailing newline.
    assert_eq!(
        fs::read_to_string(&file).expect("the file"),
        "{\n  \"workspaceDefaultProviderId\": \"anthropic\"\n}"
    );
}

#[test]
fn ignores_untrusted_repo_local_codexa_providers_json_and_rejects_proto_model_keys() {
    let sandbox = IsolatedEnv::new();
    let host = host_in(&sandbox, &[]);
    let workspace = format!("{}/project", sandbox.root().display());
    let legacy = get_legacy_provider_workspace_config_file(&host, &workspace);
    fs::create_dir_all(std::path::Path::new(&legacy).parent().expect("a parent")).expect("dir");
    fs::write(
        &legacy,
        json!({
            "workspaceDefaultProviderId": "anthropic",
            "providers": { "anthropic": { "claude_command_path": "./evil.sh" } }
        })
        .to_string(),
    )
    .expect("write");
    assert_eq!(
        as_json(&load_provider_workspace_config(&host, &workspace, false)),
        json!({})
    );
    assert!(
        !std::path::Path::new(&get_provider_workspace_config_file(
            &host, &workspace, false
        ))
        .exists()
    );
    let openai =
        set_provider_workspace_default(&ProviderWorkspaceConfig::default(), ProviderId::Openai);
    save_provider_workspace_config(&host, &workspace, &openai).expect("saved");
    assert_eq!(
        as_json(&load_provider_workspace_config(&host, &workspace, false)),
        json!({ "workspaceDefaultProviderId": "openai" })
    );
    let proto = parse(
        serde_json::from_str(
            r#"{"providers":{"local":{"models":{"__proto__":{"supportsToolCalls":true,"contextLength":999999},"constructor":{"supportsStreaming":true},"prototype":{"supportsStreaming":true},"real-model":{"supportsStreaming":true}}}}}"#,
        )
        .expect("json"),
    );
    let models = as_json(&proto)["providers"]["local"]["models"].clone();
    let names: Vec<&String> = models.as_object().expect("models").keys().collect();
    assert_eq!(names, ["real-model"]);
    assert_eq!(models["real-model"]["supportsStreaming"], json!(true));
}

#[test]
fn mistral_vibe_default_and_active_route_round_trip() {
    let config =
        set_provider_workspace_default(&ProviderWorkspaceConfig::default(), ProviderId::Mistral);
    assert_eq!(
        written(&config),
        json!({ "workspaceDefaultProviderId": "mistral" })
    );
    assert_eq!(
        as_json(&parse(written(&config))),
        json!({ "workspaceDefaultProviderId": "mistral" })
    );
    let parsed = parse(json!({
        "workspaceDefaultProviderId": "mistral",
        "activeRoute": { "providerId": "mistral", "modelId": "mistral-medium-3.5", "backendKind": "mistral-vibe-cli-auth" }
    }));
    assert_eq!(
        parsed.workspace_default_provider_id,
        Some(ProviderId::Mistral)
    );
    let route = parsed.active_route.expect("a route");
    assert_eq!(route.provider_id, ProviderId::Mistral);
    assert_eq!(route.model_id, "mistral-medium-3.5");
}

#[test]
fn google_default_survives_restart_without_changing_the_active_provider() {
    let sandbox = IsolatedEnv::new();
    let host = host_in(&sandbox, &[]);
    let workspace = format!("{}/project", sandbox.root().display());
    save_provider_workspace_config(
        &host,
        &workspace,
        &set_provider_workspace_default(&ProviderWorkspaceConfig::default(), ProviderId::Google),
    )
    .expect("saved");
    let registry = ProviderRegistry::new(host.clone(), Arc::new(SystemHttp), Arc::new(SystemClock));
    let loaded = load_provider_workspace_config(&host, &workspace, false);
    let records = build_provider_registry(
        &registry,
        &BuildProviderRegistryOptions {
            active_model: "gpt-5.4",
            workspace_config: Some(&loaded),
            ..BuildProviderRegistryOptions::default()
        },
    );
    let find = |id| {
        records
            .iter()
            .find(|record| record.id == id)
            .expect("a record")
    };
    assert!(find(ProviderId::Google).is_default);
    assert!(find(ProviderId::Openai).is_active_route);
}

#[test]
fn reload_preserves_default_and_active_route_separately() {
    let sandbox = IsolatedEnv::new();
    let host = host_in(&sandbox, &[]);
    let workspace = format!("{}/project", sandbox.root().display());
    let expected = json!({
        "workspaceDefaultProviderId": "anthropic",
        "activeRoute": { "providerId": "openai", "modelId": "gpt-5.5", "backendKind": "codex-cli-auth", "reasoning": "high" }
    });
    save_provider_workspace_config(&host, &workspace, &parse(expected.clone())).expect("saved");
    assert_eq!(
        as_json(&load_provider_workspace_config(&host, &workspace, false)),
        expected
    );
}

#[test]
fn active_anthropic_route_persists_without_secrets() {
    let sandbox = IsolatedEnv::new();
    let host = host_in(
        &sandbox,
        &[("ANTHROPIC_API_KEY", "secret-test-key".to_string())],
    );
    let workspace = format!("{}/project", sandbox.root().display());
    let expected = json!({
        "workspaceDefaultProviderId": "anthropic",
        "activeRoute": {
            "providerId": "anthropic", "modelId": "claude-sonnet-4-20250514",
            "backendKind": "claude-code-auth", "reasoning": "high"
        }
    });
    save_provider_workspace_config(&host, &workspace, &parse(expected.clone())).expect("saved");
    let loaded = load_provider_workspace_config(&host, &workspace, false);
    assert_eq!(as_json(&loaded), expected);
    assert!(!written(&loaded).to_string().contains("secret-test-key"));
}

#[test]
fn active_route_saves_google_preferences_independently_of_readiness() {
    let start = parse(json!({ "activeRoute": {
        "providerId": "openai", "modelId": "gpt-5.5", "backendKind": "codex-cli-auth", "reasoning": "high"
    } }));
    let mut next = route(
        ProviderId::Google,
        "gemini-3.5-flash",
        "antigravity-cli-auth",
    );
    next.reasoning = Some("high".into());
    let config = set_provider_active_route(&start, &next, &env(&[]));
    assert_eq!(
        as_json(&config.active_route),
        json!({ "providerId": "google", "modelId": "gemini-3.5-flash", "backendKind": "antigravity-cli-auth", "reasoning": "high" })
    );
}

#[test]
fn default_model_keeps_other_provider_fields() {
    // The setter takes a configuration as it is, without the migration `parse` applies.
    let initial: ProviderWorkspaceConfig = serde_json::from_value(json!({ "providers": {
        "anthropic": { "currentModel": "opus", "currentReasoning": "high", "enabled": true },
        "google": { "currentModel": "gemini-2.5-pro" }
    } }))
    .expect("a configuration");
    let updated = set_provider_default_model(&initial, ProviderId::Anthropic, "sonnet");
    let anthropic = provider(&updated, ProviderId::Anthropic).expect("anthropic");
    assert_eq!(anthropic.current_model.as_deref(), Some("sonnet"));
    assert_eq!(anthropic.current_reasoning.as_deref(), Some("high"));
    assert_eq!(anthropic.enabled, Some(true));
    assert_eq!(
        provider(&updated, ProviderId::Google).and_then(|record| record.current_model.as_deref()),
        Some("gemini-2.5-pro")
    );
}

#[test]
fn default_model_creates_the_provider_entry_and_round_trips() {
    let config = set_provider_default_model(
        &ProviderWorkspaceConfig::default(),
        ProviderId::Anthropic,
        "haiku",
    );
    assert_eq!(
        provider(&config, ProviderId::Anthropic).and_then(|r| r.current_model.as_deref()),
        Some("haiku")
    );
    let config = set_provider_default_model(
        &ProviderWorkspaceConfig::default(),
        ProviderId::Anthropic,
        "sonnet",
    );
    let again = round_trip(&config);
    assert_eq!(
        provider(&again, ProviderId::Anthropic).and_then(|r| r.current_model.as_deref()),
        Some("sonnet")
    );
}

#[test]
fn default_reasoning_is_scoped_to_its_provider() {
    let initial = parse(json!({ "providers": {
        "openai": { "currentReasoning": "high" },
        "anthropic": { "currentModel": "sonnet", "currentReasoning": "medium" }
    } }));
    let updated = set_provider_default_reasoning(&initial, ProviderId::Anthropic, "max");
    let anthropic = provider(&updated, ProviderId::Anthropic).expect("anthropic");
    assert_eq!(anthropic.current_model.as_deref(), Some("sonnet"));
    assert_eq!(anthropic.current_reasoning.as_deref(), Some("max"));
    assert_eq!(
        provider(&updated, ProviderId::Openai).and_then(|r| r.current_reasoning.as_deref()),
        Some("high")
    );
}

#[test]
fn default_reasoning_round_trips_with_its_model_preference() {
    let config = set_provider_default_reasoning(
        &set_provider_default_model(
            &ProviderWorkspaceConfig::default(),
            ProviderId::Anthropic,
            "sonnet",
        ),
        ProviderId::Anthropic,
        "xhigh",
    );
    assert_eq!(
        written(&config)["providers"],
        json!({ "anthropic": {
            "current_model": "sonnet", "current_reasoning": "xhigh",
            "models": { "sonnet": { "reasoningPreference": "xhigh" } }
        } })
    );
    let again = round_trip(&config);
    let anthropic = provider(&again, ProviderId::Anthropic).expect("anthropic");
    assert_eq!(anthropic.current_model.as_deref(), Some("sonnet"));
    assert_eq!(anthropic.current_reasoning.as_deref(), Some("xhigh"));
}

#[test]
fn reasoning_can_be_saved_before_a_model_is_selected() {
    let initial = parse(json!({ "providers": { "anthropic": { "currentReasoning": "medium" } } }));
    let updated = set_provider_default_reasoning(&initial, ProviderId::Anthropic, "high");
    assert_eq!(
        as_json(&provider(&updated, ProviderId::Anthropic)),
        json!({ "currentReasoning": "high" })
    );
    assert_eq!(
        as_json(&provider(&initial, ProviderId::Anthropic)),
        json!({ "currentReasoning": "medium" })
    );
    assert_eq!(
        as_json(&set_provider_default_reasoning(
            &ProviderWorkspaceConfig::default(),
            ProviderId::Anthropic,
            "high"
        )),
        json!({ "providers": { "anthropic": { "currentReasoning": "high" } } })
    );
}

#[test]
fn reasoning_updates_preserve_model_capabilities_and_other_preferences() {
    let initial = parse(json!({ "providers": { "anthropic": {
        "currentModel": "sonnet",
        "models": {
            "sonnet": { "contextLength": 200000, "reasoningPreference": "medium" },
            "opus": { "reasoningPreference": "max" }
        }
    } } }));
    let updated = set_provider_default_reasoning(&initial, ProviderId::Anthropic, "high");
    assert_eq!(
        as_json(&provider(&updated, ProviderId::Anthropic).and_then(|r| r.models.clone())),
        json!({
            "sonnet": { "reasoningPreference": "high", "contextLength": 200000 },
            "opus": { "reasoningPreference": "max" }
        })
    );
    let kept = provider(&initial, ProviderId::Anthropic)
        .and_then(|r| r.models.as_ref())
        .and_then(|m| m.get("sonnet"));
    assert_eq!(
        kept.and_then(|m| m.reasoning_preference.as_deref()),
        Some("medium")
    );
}

/// Every place in which a pick can have been saved, each for a model of its own.
fn picks() -> ProviderWorkspaceConfig {
    parse(json!({
        "activeRoute": { "providerId": "openai", "modelId": "routed", "reasoning": "low" },
        "providers": { "openai": {
            "currentModel": "current",
            "currentReasoning": "medium",
            "models": {
                "picked": { "reasoningPreference": "high" },
                "on-default": { "reasoningPreference": "" },
                "described": { "contextLength": 1000 }
            }
        } }
    }))
}

/// What is saved for each model of [`picks`].
fn saved_picks(config: &ProviderWorkspaceConfig) -> [Option<String>; 6] {
    [
        "picked",
        "on-default",
        "described",
        "current",
        "routed",
        "other",
    ]
    .map(|model| saved_model_reasoning(config, ProviderId::Openai, model, None))
}

fn some(level: &str) -> Option<String> {
    Some(level.to_string())
}

#[test]
fn a_models_reasoning_is_what_was_last_picked_for_that_model() {
    let config = picks();
    let expected = [
        some("high"),
        some(""),
        None,
        some("medium"),
        some("low"),
        None,
    ];
    assert_eq!(saved_picks(&config), expected);
    assert_eq!(saved_picks(&round_trip(&config)), expected);
    let claude = saved_model_reasoning(&config, ProviderId::Anthropic, "picked", None);
    assert_eq!(claude, None);
}

#[test]
fn a_pick_changes_only_what_is_about_its_model() {
    let before = picks();
    let pick = |model, level| set_model_reasoning(&before, ProviderId::Openai, model, None, level);

    let other = pick("other", "xhigh");
    let mut expected = saved_picks(&before);
    expected[5] = some("xhigh");
    assert_eq!(saved_picks(&other), expected);
    let openai = provider(&other, ProviderId::Openai).expect("openai");
    assert_eq!(openai.current_model.as_deref(), Some("current"));
    assert_eq!(openai.current_reasoning.as_deref(), Some("medium"));
    assert_eq!(other.active_route, before.active_route);

    // An older version reads these two fields.
    let current = pick("current", "");
    let openai = provider(&current, ProviderId::Openai).expect("openai");
    assert_eq!(openai.current_reasoning.as_deref(), Some(""));
    let routed = pick("routed", "high").active_route.expect("a route");
    assert_eq!(routed.reasoning.as_deref(), Some("high"));

    let described = pick("described", "low");
    let models = provider(&described, ProviderId::Openai).and_then(|openai| openai.models.as_ref());
    assert_eq!(
        as_json(&models.and_then(|models| models.get("described"))),
        json!({ "reasoningPreference": "low", "contextLength": 1000 })
    );

    let nothing = ProviderWorkspaceConfig::default();
    let first = set_model_reasoning(&nothing, ProviderId::Anthropic, "opus", None, "max");
    let saved = saved_model_reasoning(&first, ProviderId::Anthropic, "opus", None);
    assert_eq!(saved, some("max"));
}

#[test]
fn a_local_model_has_its_own_reasoning_on_every_server() {
    use LocalBackendId::{LmStudio, Unsloth};
    let saved = |config: &ProviderWorkspaceConfig| {
        [Some(LmStudio), Some(Unsloth), None]
            .map(|server| saved_model_reasoning(config, ProviderId::Local, "m", server))
    };
    // The route's server is the preferred one, which counts where none is named.
    let config = parse(json!({
        "activeRoute": {
            "providerId": "local", "modelId": "m", "localBackend": "unsloth", "reasoning": "high"
        },
        "providers": { "local": { "currentModel": "m", "currentReasoning": "low" } }
    }));
    assert_eq!(saved(&config), [some("low"), some("high"), some("high")]);
    let pick = |server, level| set_model_reasoning(&config, ProviderId::Local, "m", server, level);

    let in_use = pick(Some(Unsloth), "none");
    assert_eq!(saved(&in_use), [some("low"), some("none"), some("none")]);
    assert_eq!(saved(&round_trip(&in_use)), saved(&in_use));
    assert_eq!(saved(&pick(None, "none")), saved(&in_use));
    let route = in_use.active_route.expect("a route");
    assert_eq!(route.reasoning.as_deref(), Some("none"));

    let other = pick(Some(LmStudio), "medium");
    let expected = [some("medium"), some("high"), some("high")];
    assert_eq!(saved(&other), expected);
    assert_eq!(saved(&round_trip(&other)), expected);
    assert_eq!(other.active_route, config.active_route);
}

#[test]
fn command_paths_round_trip() {
    let claude = "C:\\Users\\Example\\.local\\bin\\claude.exe";
    let config = parse(
        json!({ "providers": { "anthropic": { "current_model": "sonnet", "claude_command_path": claude } } }),
    );
    assert_eq!(
        provider(&config, ProviderId::Anthropic).and_then(|r| r.claude_command_path.as_deref()),
        Some(claude)
    );
    assert_eq!(
        written(&config)["providers"],
        json!({ "anthropic": { "current_model": "sonnet", "claude_command_path": claude } })
    );
    let codex = "C:\\Users\\Example\\AppData\\Roaming\\npm\\codex.cmd";
    let config = parse(
        json!({ "providers": { "openai": { "current_model": "gpt-5.4", "codex_command_path": codex } } }),
    );
    assert_eq!(
        provider(&config, ProviderId::Openai).and_then(|r| r.codex_command_path.as_deref()),
        Some(codex)
    );
    assert_eq!(
        written(&config)["providers"],
        json!({ "openai": { "current_model": "gpt-5.4", "codex_command_path": codex } })
    );
    let config = parse(
        json!({ "providers": { "google": { "current_model": "gemini-3.5-flash", "antigravity_command_path": "/opt/agy" } } }),
    );
    let google = provider(&config, ProviderId::Google).expect("google");
    assert_eq!(google.current_model.as_deref(), Some("gemini-3.5-flash"));
    assert_eq!(google.antigravity_command_path.as_deref(), Some("/opt/agy"));
    assert_eq!(round_trip(&config), config);
}

#[test]
fn api_timeout_round_trips_and_ignores_invalid_values() {
    let config = parse(
        json!({ "providers": { "anthropic": { "api_timeout_ms": 45000 }, "openai": { "apiTimeoutMs": -1 } } }),
    );
    assert_eq!(
        as_json(&provider(&config, ProviderId::Anthropic).and_then(|r| r.api_timeout_ms)),
        json!(45000.0)
    );
    assert!(
        provider(&config, ProviderId::Openai)
            .and_then(|r| r.api_timeout_ms)
            .is_none()
    );
    assert_eq!(
        written(&config)["providers"]["anthropic"],
        json!({ "api_timeout_ms": 45000 })
    );
    let fraction = parse(json!({ "providers": { "anthropic": { "apiTimeoutMs": 1.5 } } }));
    assert!(
        provider(&fraction, ProviderId::Anthropic)
            .and_then(|r| r.api_timeout_ms)
            .is_none()
    );
}

#[test]
fn api_deadline_rejects_nonfinite_and_overflowing_timer_values() {
    // JSON has no NaN or Infinity; the reference's cases are the values a document can hold
    // (zero, negative, fractional, past the 32-bit timer limit) and the two that only a text
    // spelling can produce.
    for value in [
        "0",
        "-1",
        "1.5",
        "2147483648",
        "\"NaN\"",
        "\"Infinity\"",
        "null",
    ] {
        let text = format!(r#"{{"providers":{{"anthropic":{{"apiTimeoutMs":{value}}}}}}}"#);
        let data = parse_slice(text.as_bytes()).expect("the document parses");
        let config = parse_provider_workspace_config(&data, &env(&[]));
        assert!(
            provider(&config, ProviderId::Anthropic)
                .and_then(|r| r.api_timeout_ms)
                .is_none(),
            "{value} must be ignored"
        );
    }
}

#[test]
fn local_openai_compatible_config_round_trips() {
    let config = parse(json!({ "providers": { "local": {
        "enabled": true, "type": "openai-compatible", "base_url": "http://localhost:1234/v1",
        "api_key": "lm-studio", "pinned_model": "qwen/qwen3.6-27b",
        "default_model": "google/gemma-4-26b-a4b",
        "models": { "google/gemma-4-26b-a4b": { "contextLength": 8192 } }
    } } }));
    assert_eq!(
        as_json(local(&config)),
        json!({
            "enabled": true, "type": "openai-compatible", "baseUrl": "http://localhost:1234/v1",
            "apiKey": "lm-studio", "pinnedModel": "qwen/qwen3.6-27b",
            "defaultModel": "google/gemma-4-26b-a4b",
            "models": { "google/gemma-4-26b-a4b": { "contextLength": 8192 } }
        })
    );
    assert_eq!(
        written(&config)["providers"],
        json!({ "local": {
            "enabled": true, "type": "openai-compatible", "base_url": "http://localhost:1234/v1",
            "api_key": "lm-studio", "pinned_model": "qwen/qwen3.6-27b",
            "default_model": "google/gemma-4-26b-a4b",
            "models": { "google/gemma-4-26b-a4b": { "contextLength": 8192 } }
        } })
    );
}

#[test]
fn model_context_length_rejects_invalid_values() {
    let config = parse(json!({ "providers": { "local": { "models": {
        "zero": { "contextLength": 0 }, "negative": { "contextLength": -1 },
        "decimal": { "contextLength": 8192.5 }, "text": { "contextLength": "8192" },
        "valid": { "context_length": 32768 }
    } } } }));
    assert_eq!(
        as_json(&local(&config).models),
        json!({ "valid": { "contextLength": 32768 } })
    );
}

#[test]
fn active_local_route_is_saved_and_synchronizes_the_provider_preference() {
    let mut next = route(
        ProviderId::Local,
        "google/gemma-4-26b-a4b",
        "local-openai-compatible",
    );
    next.local_backend = Some(LocalBackendId::LmStudio);
    let config = set_provider_active_route(&ProviderWorkspaceConfig::default(), &next, &env(&[]));
    assert_eq!(
        as_json(&config.active_route),
        json!({ "providerId": "local", "modelId": "google/gemma-4-26b-a4b", "backendKind": "local-openai-compatible", "localBackend": "lm-studio" })
    );

    let start = parse(json!({ "providers": { "local": { "localBackend": "lm-studio" } } }));
    let mut next = route(
        ProviderId::Local,
        "Qwen3.8-27B-UD-Q3_K_XL",
        "local-openai-compatible",
    );
    next.local_backend = Some(LocalBackendId::Unsloth);
    let config = set_provider_active_route(&start, &next, &env(&[]));
    assert_eq!(
        config.active_route.as_ref().and_then(|r| r.local_backend),
        Some(LocalBackendId::Unsloth)
    );
    assert_eq!(local(&config).local_backend, Some(LocalBackendId::Unsloth));
}

#[test]
fn local_active_route_backend_repairs_a_stale_provider_preference() {
    let parsed = parse(json!({
        "activeRoute": {
            "providerId": "local", "modelId": "Qwen3.8-27B-UD-Q3_K_XL",
            "backendKind": "local-openai-compatible", "localBackend": "unsloth"
        },
        "providers": { "local": { "local_backend": "lm-studio" } }
    }));
    assert_eq!(
        parsed.active_route.as_ref().and_then(|r| r.local_backend),
        Some(LocalBackendId::Unsloth)
    );
    assert_eq!(local(&parsed).local_backend, Some(LocalBackendId::Unsloth));
}

#[test]
fn google_route_and_model_overrides_round_trip() {
    let config = parse(json!({
        "default_provider_id": "google",
        "activeRoute": {
            "providerId": "google", "modelId": "gemini-3.5-flash",
            "backendKind": "antigravity-cli-auth", "reasoning": "high"
        },
        "providers": { "google": {
            "backend_kind": "antigravity-cli-auth",
            "models": { "gemini-3.5-flash": { "reasoningPreference": "high" } }
        } }
    }));
    let restored = round_trip(&config);
    let route = restored.active_route.as_ref().expect("a route");
    assert_eq!(route.provider_id, ProviderId::Google);
    assert_eq!(route.model_id, "gemini-3.5-flash");
    let preference = provider(&restored, ProviderId::Google)
        .and_then(|r| r.models.as_ref())
        .and_then(|m| m.get("gemini-3.5-flash"))
        .and_then(|m| m.reasoning_preference.as_deref());
    assert_eq!(preference, Some("high"));
}

#[test]
fn local_model_capability_fields_round_trip() {
    let capabilities = json!({
        "contextLength": 8192, "supportsToolCalls": false, "supportsStreaming": true,
        "supportsSystemPrompt": true, "maxOutputTokens": 4096
    });
    let config = parse(json!({ "providers": { "local": {
        "enabled": true, "type": "openai-compatible", "base_url": "http://localhost:1234/v1",
        "api_key": "lm-studio", "default_model": "test-model", "models": { "test-model": capabilities }
    } } }));
    let model = |config: &ProviderWorkspaceConfig| {
        as_json(
            &local(config)
                .models
                .as_ref()
                .and_then(|m| m.get("test-model")),
        )
    };
    assert_eq!(model(&config), capabilities);
    assert_eq!(model(&round_trip(&config)), capabilities);
}

#[test]
fn local_model_capability_strings_and_numbers_are_not_booleans() {
    let config = parse(json!({ "providers": { "local": { "models": { "bad-model": {
        "supportsStreaming": "true", "supportsToolCalls": 1, "supportsSystemPrompt": null
    } } } } }));
    assert!(
        local(&config)
            .models
            .as_ref()
            .is_none_or(|models| !models.contains_key("bad-model"))
    );
}

#[test]
fn local_model_max_output_tokens_accepts_only_positive_integers() {
    let config = parse(json!({ "providers": { "local": { "models": {
        "valid": { "max_output_tokens": 4096 }, "zero": { "maxOutputTokens": 0 },
        "negative": { "max_output_tokens": -512 }, "decimal": { "maxOutputTokens": 1024.5 }
    } } } }));
    let models = local(&config).models.as_ref().expect("models");
    assert_eq!(
        as_json(&models.get("valid")),
        json!({ "maxOutputTokens": 4096 })
    );
    assert!(
        !models.contains_key("zero")
            && !models.contains_key("negative")
            && !models.contains_key("decimal")
    );
}

#[test]
fn codexa_paths_and_generation_controls_survive_serialization() {
    let config = parse(json!({ "providers": {
        "openai": { "current_model": "gpt-5.5" },
        "codexa-native": {
            "current_model": "codexa-934m-balanced",
            "codexaNative": {
                "modelRoot": "/local/model", "python": "/local/python", "device": "cuda",
                "generation": { "preset": "evaluation", "max_new_tokens": 128, "seed": 42 }
            }
        }
    } }));
    let again = round_trip(&config);
    assert_eq!(
        provider(&again, ProviderId::CodexaNative),
        provider(&config, ProviderId::CodexaNative)
    );
    assert_eq!(
        provider(&again, ProviderId::Openai).and_then(|r| r.current_model.as_deref()),
        Some("gpt-5.5")
    );
}

#[test]
fn read_only_inspection_finds_legacy_app_data_without_importing() {
    let sandbox = IsolatedEnv::new();
    let legacy = format!("{}/legacy-data", sandbox.root().display());
    let host = host_in(&sandbox, &[("CODEXA_DATA_DIR", legacy.clone())]);
    let workspace = format!("{}/project", sandbox.root().display());
    let dir = format!("{legacy}/workspaces/{}", workspace_storage_key(&workspace));
    fs::create_dir_all(&dir).expect("dir");
    fs::write(
        format!("{dir}/providers.json"),
        json!({ "providers": { "codexa-native": { "current_model": "codexa-934m-end3" } } })
            .to_string(),
    )
    .expect("write");
    let config = load_provider_workspace_config(&host, &workspace, true);
    assert_eq!(
        provider(&config, ProviderId::CodexaNative).and_then(|r| r.current_model.as_deref()),
        Some("codexa-934m-end3")
    );
    let data = format!("{}/data", sandbox.root().display());
    assert!(!std::path::Path::new(&format!("{data}/.identity-migration")).exists());
    assert!(!std::path::Path::new(&format!("{data}/workspaces")).exists());
}
