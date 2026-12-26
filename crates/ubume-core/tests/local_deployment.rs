//! Replays route locality against the reference (`parity/core/local_deployment.ts`): which
//! endpoints count as this machine, and whether a route runs locally given its saved
//! settings, the environment and the Local settings last handed to the runtime. Also ports
//! the reference's `deployment.test.ts`.

use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_launcher::types::{ProviderDeployment, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::deployment::{is_local_endpoint, is_local_runtime};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderId, ProviderRoute};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

fn host(env: &[(&str, &str)]) -> Host {
    let platform = Platform::current();
    Host::new(
        platform,
        Env::from_pairs(platform, env.iter().copied()),
        "",
        "",
    )
}

fn settings(value: &Value) -> Option<ProviderWorkspaceOverride> {
    (!value.is_null()).then(|| serde_json::from_value(value.clone()).unwrap())
}

#[test]
fn endpoint_and_route_locality_match_the_reference() {
    let golden: Value = load_golden("core", "local_deployment.json");
    let mut report = Report::default();
    for case in golden["isLocalEndpoint"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        report.check(
            || format!("isLocalEndpoint {input:?}"),
            is_local_endpoint(input),
            case["output"].as_bool().unwrap(),
        );
    }
    let platform = Platform::current();
    for (index, case) in golden["isLocalRuntime"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let route: ProviderRoute = serde_json::from_value(case["route"].clone()).unwrap();
        let config = settings(&case["config"]);
        let configured = settings(&case["configured"]);
        let env = Env::from_pairs(
            platform,
            case["env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string())),
        );
        let host = Host::new(platform, env, "", "");
        report.check(
            || format!("isLocalRuntime #{index}: {}", ubume_json::stringify(case)),
            is_local_runtime(&route, config.as_ref(), configured.as_ref(), &host),
            case["output"].as_bool().unwrap(),
        );
    }
    report.finish("local deployment");
}

#[test]
fn loopback_endpoints_are_local() {
    for endpoint in [
        "http://localhost:1234/v1",
        "http://127.0.0.1:11434/v1",
        "http://127.12.3.4:8080/v1",
        "http://[::1]:8000/v1",
        "http://server.localhost/v1",
    ] {
        assert!(is_local_endpoint(endpoint), "{endpoint}");
    }
}

#[test]
fn other_endpoints_are_not_implicitly_local() {
    for endpoint in [
        "https://cloud.example/v1",
        "http://192.168.1.2/v1",
        "http://localhost.example/v1",
        "malformed",
    ] {
        assert!(!is_local_endpoint(endpoint), "{endpoint}");
    }
}

fn local_route() -> ProviderRoute {
    ProviderRoute {
        provider_id: ProviderId::Local,
        model_id: "model".into(),
        backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
        reasoning: None,
        local_backend: None,
    }
}

fn with(base_url: &str, deployment: Option<ProviderDeployment>) -> ProviderWorkspaceOverride {
    ProviderWorkspaceOverride {
        base_url: Some(base_url.into()),
        deployment,
        ..ProviderWorkspaceOverride::default()
    }
}

#[test]
fn a_remote_compatible_endpoint_stays_remote_and_the_network_can_opt_in() {
    let host = host(&[]);
    let route = local_route();
    let cloud = with("https://cloud.example/v1", None);
    assert!(!is_local_runtime(&route, Some(&cloud), None, &host));
    let lan = with("http://192.168.1.2/v1", Some(ProviderDeployment::Local));
    assert!(is_local_runtime(&route, Some(&lan), None, &host));
    let loopback = with("http://localhost/v1", Some(ProviderDeployment::Remote));
    assert!(!is_local_runtime(&route, Some(&loopback), None, &host));
}

#[test]
fn cloud_providers_never_become_local_from_a_context_value() {
    let host = host(&[]);
    let config = ProviderWorkspaceOverride {
        deployment: Some(ProviderDeployment::Local),
        ..ProviderWorkspaceOverride::default()
    };
    for provider_id in [
        ProviderId::Anthropic,
        ProviderId::Openai,
        ProviderId::Mistral,
        ProviderId::Google,
    ] {
        let route = ProviderRoute {
            provider_id,
            backend_kind: ProviderBackendKind::Unavailable,
            ..local_route()
        };
        assert!(
            !is_local_runtime(&route, Some(&config), None, &host),
            "{provider_id}"
        );
    }
}

#[test]
fn codexa_routes_are_always_local_and_unsloth_uses_its_studio_address() {
    let remote = host(&[("UNSLOTH_STUDIO_URL", "https://studio.example")]);
    for provider_id in [ProviderId::CodexaNative, ProviderId::CodexaCupy] {
        let route = ProviderRoute {
            provider_id,
            ..local_route()
        };
        assert!(is_local_runtime(&route, None, None, &remote));
    }
    let unsloth = ProviderRoute {
        local_backend: Some(ubume_core::provider_launcher::types::LocalBackendId::Unsloth),
        ..local_route()
    };
    assert!(!is_local_runtime(&unsloth, None, None, &remote));
    assert!(is_local_runtime(&unsloth, None, None, &host(&[])));
    let configured = with("https://cloud.example/v1", None);
    assert!(!is_local_runtime(
        &local_route(),
        None,
        Some(&configured),
        &host(&[])
    ));
    assert!(is_local_runtime(&local_route(), None, None, &host(&[])));
}
