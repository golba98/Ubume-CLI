//! The pure decisions of the model hooks: `golden/cli/app_models_logic.json` replayed.

use serde::Deserialize;
use ubume_cli::app::models::catalog_logic::open_ai_capabilities_from_discovery;
use ubume_cli::app::models::selection_logic::{
    build_candidate_route, classify_validation_failure, google_reasoning_models,
    reasoning_excluded_by_model, reasoning_not_advertised,
};
use ubume_core::clock::ManualClock;
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::failures::ProviderFailure;
use ubume_core::provider_runtime::types::{
    InventoryFreshness, ProviderBackendKind, ProviderModel, ProviderModelDiscoveryResult,
};
use ubume_json::{Value, json, to_value};
use ubume_testkit::{Report, load_golden};

mod app_models;

#[derive(Deserialize)]
struct ReasoningCase {
    capability: Option<CodexModelCapability>,
    reasoning: String,
    excluded: bool,
    #[serde(rename = "notAdvertised")]
    not_advertised: bool,
}

#[derive(Deserialize)]
struct RouteInput {
    #[serde(rename = "providerId")]
    provider_id: ProviderId,
    #[serde(rename = "modelId")]
    model_id: String,
    reasoning: String,
    config: ProviderWorkspaceConfig,
    given: Option<LocalBackendId>,
}

#[derive(Deserialize)]
struct RouteCase {
    input: RouteInput,
    route: Value,
}

#[derive(Deserialize)]
struct FailureCase {
    failure: Option<ProviderFailure>,
    message: Option<String>,
    result: Value,
}

#[derive(Deserialize)]
struct GoogleCase {
    persisted: String,
    active: String,
    reasoning: String,
    catalog: Vec<ProviderModel>,
    result: Value,
}

#[derive(Deserialize)]
struct DiscoveryJson {
    freshness: Option<String>,
    message: Option<String>,
    models: Vec<ProviderModel>,
}

#[derive(Deserialize)]
struct CapabilitiesCase {
    discovery: DiscoveryJson,
    active: String,
    status: String,
    error: Option<String>,
    models: Vec<Value>,
}

#[derive(Deserialize)]
struct Golden {
    reasoning: Vec<ReasoningCase>,
    routes: Vec<RouteCase>,
    failures: Vec<FailureCase>,
    google: Vec<GoogleCase>,
    capabilities: Vec<CapabilitiesCase>,
}

#[test]
fn the_selection_and_catalog_decisions_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_models_logic.json");
    let mut report = Report::default();
    for (number, case) in golden.reasoning.iter().enumerate() {
        let capability = case.capability.as_ref();
        report.check(
            || format!("excluded {number}"),
            reasoning_excluded_by_model(capability, &case.reasoning),
            case.excluded,
        );
        report.check(
            || format!("not advertised {number}"),
            reasoning_not_advertised(capability, &case.reasoning),
            case.not_advertised,
        );
    }
    for (number, case) in golden.routes.iter().enumerate() {
        let input = &case.input;
        let route = build_candidate_route(
            input.provider_id,
            &input.model_id,
            &input.reasoning,
            ProviderBackendKind::LocalOpenaiCompatible,
            &input.config,
            input.given,
        );
        report.check(
            || format!("route {number}"),
            to_value(&route).expect("a route"),
            case.route.clone(),
        );
    }
    for (number, case) in golden.failures.iter().enumerate() {
        let got = classify_validation_failure(
            case.failure.as_ref(),
            case.message.as_deref(),
            "m1",
            "Set up the provider first.",
        );
        report.check(
            || format!("failure {number}"),
            json!({
                "failure": got.failure,
                "isModelFailure": got.is_model_failure,
                "userMessage": got.user_message,
                "routeError": got.route_error,
            }),
            case.result.clone(),
        );
    }
    for (number, case) in golden.google.iter().enumerate() {
        let got = google_reasoning_models(
            &case.persisted,
            &case.active,
            &case.reasoning,
            &case.catalog,
        );
        report.check(
            || format!("google {number}"),
            json!({"modelToPersist": got.model_to_persist, "runtimeModel": got.runtime_model}),
            case.result.clone(),
        );
    }
    let clock = ManualClock::new(0.0);
    for (number, case) in golden.capabilities.iter().enumerate() {
        let found = &case.discovery;
        let discovery = ProviderModelDiscoveryResult {
            freshness: found.freshness.as_deref().map(|text| match text {
                "verified" => InventoryFreshness::Verified,
                _ => InventoryFreshness::Unverified,
            }),
            message: found.message.clone(),
            ..app_models::discovery(
                ProviderId::Openai,
                ProviderBackendKind::CodexCliAuth,
                found.models.clone(),
            )
        };
        let got = open_ai_capabilities_from_discovery(&discovery, &case.active, &clock);
        report.check(
            || format!("capabilities {number}: status"),
            got.status.id().to_string(),
            case.status.clone(),
        );
        report.check(
            || format!("capabilities {number}: error"),
            got.error.clone(),
            case.error.clone(),
        );
        let listed: Vec<Value> = got
            .models
            .iter()
            .map(|model| json!({"id": model.id, "available": model.available}))
            .collect();
        report.check(
            || format!("capabilities {number}: models"),
            listed,
            case.models.clone(),
        );
    }
    report.finish("app_models_logic");
}
