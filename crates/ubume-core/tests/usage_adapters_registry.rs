//! Which usage reader serves a route, compared with the reference
//! (`parity/core/usage_adapters_registry.ts`), and the reference's `registry.test.ts`.

use std::collections::HashSet;

use serde::Deserialize;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::anthropic::{AnthropicRuntime, AnthropicRuntimeOptions};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::usage::local_usage_tracker::LocalUsageTracker;
use ubume_core::usage::registry::{UsageRegistry, UsageTarget};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json, to_value};
use ubume_testkit::{Report, load_golden};

/// A registry on a host whose only variables are `vars`.
fn registry(vars: &[(&str, &str)]) -> UsageRegistry {
    let platform = Platform::current();
    let host = Host::new(
        platform,
        Env::from_pairs(platform, vars.iter().copied()),
        "/home/user",
        "/work",
    );
    let anthropic = AnthropicRuntime::new(AnthropicRuntimeOptions::new(host.clone()));
    UsageRegistry::new(host, anthropic, LocalUsageTracker::default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryCase {
    anthropic_api_key: Option<String>,
    route: ProviderRoute,
    config: Option<ProviderWorkspaceOverride>,
    adapter: String,
    passive: bool,
    effective: Value,
    scope_key: String,
}

#[derive(Deserialize)]
struct RegistryGolden {
    cases: Vec<RegistryCase>,
}

#[test]
fn usage_targets_match_the_reference() {
    let golden: RegistryGolden = load_golden("core", "usage_adapters_registry.json");
    let without_key = registry(&[]);
    let mut with_keys = std::collections::HashMap::new();
    let mut report = Report::default();
    for case in &golden.cases {
        let registry = match &case.anthropic_api_key {
            None => &without_key,
            Some(key) => with_keys
                .entry(key.clone())
                .or_insert_with(|| registry(&[("ANTHROPIC_API_KEY", key.as_str())])),
        };
        let target = registry.resolve_usage_target(&case.route, case.config.as_ref());
        let got = json!({
            "adapter": target.adapter.id(),
            "passive": target.adapter.passive(),
            "effective": to_value(&target.route).unwrap(),
            "scopeKey": target.scope_key,
        });
        let want = json!({
            "adapter": case.adapter,
            "passive": case.passive,
            "effective": case.effective,
            "scopeKey": case.scope_key,
        });
        report.check(
            || {
                format!(
                    "{:?} with {:?} and ANTHROPIC_API_KEY {:?}",
                    case.route, case.config, case.anthropic_api_key
                )
            },
            got,
            want,
        );
    }
    report.finish("usage targets");
}

// ─── The reference's tests ───────────────────────────────────────────────────────────────

fn route(provider_id: ProviderId, backend_kind: ProviderBackendKind) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: "m".into(),
        backend_kind,
        reasoning: None,
        local_backend: None,
    }
}

fn adapter_id(target: &UsageTarget) -> String {
    target.adapter.id().to_string()
}

#[test]
fn every_provider_maps_to_its_own_usage_adapter() {
    let registry = registry(&[]);
    let resolve = |provider_id, backend_kind| {
        adapter_id(&registry.resolve_usage_target(&route(provider_id, backend_kind), None))
    };
    assert_eq!(
        resolve(ProviderId::Openai, ProviderBackendKind::CodexCliAuth),
        "codex"
    );
    assert_eq!(
        resolve(ProviderId::Google, ProviderBackendKind::AntigravityCliAuth),
        "antigravity"
    );
    assert_eq!(
        resolve(ProviderId::Mistral, ProviderBackendKind::MistralVibeCliAuth),
        "mistral-vibe"
    );
    assert_eq!(
        resolve(
            ProviderId::Local,
            ProviderBackendKind::LocalOpenaiCompatible
        ),
        "local"
    );
    assert_eq!(
        resolve(
            ProviderId::CodexaNative,
            ProviderBackendKind::CodexaNativePytorch
        ),
        "local"
    );
}

#[test]
fn anthropic_routes_resolve_to_the_account_the_run_will_actually_use() {
    // No ANTHROPIC_API_KEY on this host.
    let registry = registry(&[]);
    let cli = registry.resolve_usage_target(
        &route(ProviderId::Anthropic, ProviderBackendKind::ClaudeCodeAuth),
        None,
    );
    assert_eq!(adapter_id(&cli), "claude-code");
    assert_eq!(cli.route.backend_kind, ProviderBackendKind::ClaudeCodeAuth);

    let config = ProviderWorkspaceOverride {
        api_key: Some("sk-ant-test".into()),
        ..ProviderWorkspaceOverride::default()
    };
    let configured_key = registry.resolve_usage_target(
        &route(ProviderId::Anthropic, ProviderBackendKind::ClaudeCodeAuth),
        Some(&config),
    );
    assert_eq!(adapter_id(&configured_key), "anthropic-api");
    assert_eq!(
        configured_key.route.backend_kind,
        ProviderBackendKind::AnthropicApiKey
    );
    assert_ne!(configured_key.scope_key, cli.scope_key);
    assert!(!configured_key.scope_key.contains("sk-ant-test"));
}

#[test]
fn switching_provider_changes_the_scope_so_cached_usage_cannot_leak() {
    let registry = registry(&[]);
    let keys: HashSet<String> = [
        (ProviderId::Openai, ProviderBackendKind::CodexCliAuth),
        (ProviderId::Anthropic, ProviderBackendKind::ClaudeCodeAuth),
        (ProviderId::Google, ProviderBackendKind::AntigravityCliAuth),
        (ProviderId::Mistral, ProviderBackendKind::MistralVibeCliAuth),
        (
            ProviderId::Local,
            ProviderBackendKind::LocalOpenaiCompatible,
        ),
    ]
    .into_iter()
    .map(|(provider_id, backend_kind)| {
        registry
            .resolve_usage_target(&route(provider_id, backend_kind), None)
            .scope_key
    })
    .collect();
    assert_eq!(keys.len(), 5);
}

#[test]
fn a_different_configured_executable_is_a_different_usage_scope() {
    let registry = registry(&[]);
    let resolve = |path: &str| {
        let config = ProviderWorkspaceOverride {
            codex_command_path: Some(path.into()),
            ..ProviderWorkspaceOverride::default()
        };
        registry
            .resolve_usage_target(
                &route(ProviderId::Openai, ProviderBackendKind::CodexCliAuth),
                Some(&config),
            )
            .scope_key
    };
    assert_ne!(resolve("/a/codex"), resolve("/b/codex"));
}

#[test]
fn readers_are_shared_by_every_target_of_a_registry() {
    let registry = registry(&[]);
    let local =
        |backend_kind| registry.resolve_usage_target(&route(ProviderId::Local, backend_kind), None);
    let first = local(ProviderBackendKind::LocalOpenaiCompatible);
    let second = local(ProviderBackendKind::CodexaCupy);
    assert!(std::sync::Arc::ptr_eq(&first.adapter, &second.adapter));
    assert_eq!(
        format!("{first:?}"),
        format!(
            "UsageTarget {{ adapter: \"local\", route: {:?}, scope_key: {:?} }}",
            first.route, first.scope_key
        )
    );
}
