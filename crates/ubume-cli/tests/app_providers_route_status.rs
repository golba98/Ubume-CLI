//! The `/status` route report: `golden/cli/app_providers_route_status.json` replayed, and the
//! reference's own tests of `routeStatus.ts`.

mod app_support;

use std::collections::HashMap;

use app_support::{app, prepared};
use indexmap::IndexMap;
use serde::Deserialize;
use ubume_cli::app::providers::route_status::{
    ProviderRouteFacts, RouteStatusInput, format_route_status, route_status_message,
};
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId};
use ubume_core::provider_runtime::context_metadata::ModelContextMetadata;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, ProviderBackendKind, ProviderRoute,
};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactsJson {
    route_available: bool,
    route_configured: bool,
    backend_kind: ProviderBackendKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputJson {
    provider_registry: Vec<ProviderConfig>,
    diagnostics: IndexMap<String, Diagnostics>,
    active_provider_route: ProviderRoute,
    active_context_metadata: Option<ModelContextMetadata>,
    workspace_default_provider: Option<ProviderConfig>,
    active_route_provider: Option<ProviderConfig>,
    active_route_available: bool,
}

#[derive(Deserialize)]
struct Case {
    input: InputJson,
    output: String,
}

#[derive(Deserialize)]
struct Golden {
    facts: HashMap<String, FactsJson>,
    cases: Vec<Case>,
}

fn facts_of(golden: &HashMap<String, FactsJson>, provider: ProviderId) -> ProviderRouteFacts {
    let facts = &golden[provider.id()];
    ProviderRouteFacts {
        route_available: facts.route_available,
        route_configured: facts.route_configured,
        backend_kind: facts.backend_kind,
    }
}

#[test]
fn the_route_report_matches_the_reference() {
    let golden: Golden = load_golden("cli", "app_providers_route_status.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        let input = &case.input;
        let got = format_route_status(
            &RouteStatusInput {
                provider_registry: &input.provider_registry,
                diagnostics: &input.diagnostics,
                active_provider_route: &input.active_provider_route,
                active_context_metadata: input.active_context_metadata.as_ref(),
                workspace_default_provider: input.workspace_default_provider.as_ref(),
                active_route_provider: input.active_route_provider.as_ref(),
                active_route_available: input.active_route_available,
            },
            &|provider| facts_of(&golden.facts, provider),
        );
        report.check(
            || format!("route status case {number}"),
            got,
            case.output.clone(),
        );
    }
    report.finish("app_providers_route_status");
}

// ─── Reference tests ─────────────────────────────────────────────────────────

fn openai() -> ProviderConfig {
    ubume_json::from_str(
        r#"{"id":"openai","displayName":"OpenAI Codex CLI","currentModel":"x","backendType":"codex-cli-auth","routeMode":"in-ubume","enabled":true,"statusLabel":"","launchCommand":null,"isDefault":false,"isActiveRoute":false,"routeUnavailableReason":null}"#,
    )
    .expect("a provider")
}

fn route() -> ProviderRoute {
    ProviderRoute {
        provider_id: ProviderId::Openai,
        model_id: "gpt-x".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    }
}

fn report(metadata: Option<&ModelContextMetadata>, route_available: bool) -> String {
    let provider = openai();
    format_route_status(
        &RouteStatusInput {
            provider_registry: &[],
            diagnostics: &IndexMap::new(),
            active_provider_route: &route(),
            active_context_metadata: metadata,
            workspace_default_provider: Some(&provider),
            active_route_provider: Some(&provider),
            active_route_available: route_available,
        },
        &|_| ProviderRouteFacts {
            route_available: true,
            route_configured: true,
            backend_kind: ProviderBackendKind::CodexCliAuth,
        },
    )
}

fn metadata(length: Option<u64>, confidence: &str, source: &str) -> ModelContextMetadata {
    ubume_json::from_str(&format!(
        r#"{{"providerId":"openai","modelId":"gpt-x","contextLength":{},"source":"{source}","confidence":"{confidence}"}}"#,
        length.map_or("null".to_string(), |length| length.to_string())
    ))
    .expect("metadata")
}

#[test]
fn the_route_report_names_the_default_active_route_and_backend() {
    let text = report(None, true);
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[0], "Route status:");
    assert_eq!(lines[1], "  Workspace default provider: OpenAI Codex CLI");
    assert_eq!(lines[2], "  Active chat route: OpenAI Codex CLI / gpt-x");
    assert_eq!(lines[3], "  Context: Unknown");
    assert_eq!(lines[4], "  Backend kind: codex-cli-auth");
    assert_eq!(lines[6], "  External launch: Unavailable");
    assert!(report(None, false).contains("In-Ubume routing: unavailable"));
}

#[test]
fn the_context_line_shows_estimates_and_the_metadata_source() {
    let estimated = metadata(Some(128_000), "estimated", "known-registry");
    let text = report(Some(&estimated), true);
    let line = text
        .lines()
        .find(|line| line.starts_with("  Context: "))
        .expect("a context line");
    assert!(line.starts_with("  Context: ~"), "{line}");
    assert!(line.ends_with(" (known-registry)"), "{line}");
    let source_only = metadata(None, "unknown", "api");
    assert!(report(Some(&source_only), true).contains("Context: Unknown (api)"));
}

#[test]
fn the_status_for_the_state_as_drawn_lists_every_provider_and_keeps_its_report_until_the_registry_changes()
 {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let first = route_status_message(&app);
    assert!(first.starts_with("Route status:\n  Workspace default provider: "));
    assert!(first.contains("  Active chat route: "));
    assert_eq!(
        first.matches(" routing: ").count(),
        app.derived.providers.len() + 1
    );
    // A diagnostic recorded without rebuilding the registry does not show yet: the reference
    // keeps the report it made until something it depends on changes.
    app.state.provider_diagnostics.insert(
        "google".to_string(),
        [(
            "resolvedCommand".to_string(),
            DiagnosticValue::Text("claude-late".to_string()),
        )]
        .into_iter()
        .collect(),
    );
    assert_eq!(route_status_message(&app), first);
    app.state.registry_nonce.update(|nonce| nonce + 1);
    use ubume_cli::runtime::event_loop::Application;
    app.commit();
    assert!(route_status_message(&app).contains("claude-late"));
}
