//! The provider picker's pure decisions: `golden/cli/app_providers_actions.json` replayed, and
//! the reference's own tests of `providerActions.ts`.

use serde::Deserialize;
use ubume_cli::app::providers::provider_actions::{
    ActivationInput, ProviderActivation, build_setup_spawn, is_usable_saved_model,
    local_backend_status_from_error, local_backend_status_from_validation,
    resolve_provider_activation, route_unavailable_message, selected_local_model,
    workspace_default_notice,
};
use ubume_core::provider_launcher::types::{
    ProviderActiveRoute, ProviderConfig, ProviderId, ProviderRouteMode, ProviderWorkspaceConfig,
    ProviderWorkspaceOverride,
};
use ubume_core::provider_launcher::workspace_config::set_model_reasoning;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, ProviderBackendKind, ProviderModel, ProviderModelDiscoveryResult,
    RouteReadiness,
};
use ubume_json::Tri;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::provider_picker::{LocalBackendState, LocalBackendStatus};

#[derive(Deserialize)]
struct Usable {
    model: Option<String>,
    catalog: Vec<ProviderModel>,
    verified: bool,
    output: bool,
}

#[derive(Deserialize)]
struct ActivationRow {
    input: ActivationJson,
    output: ActivationOutput,
}

/// The reference's input has a discovery without the fields the port's type requires.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivationJson {
    provider: ProviderConfig,
    config: ProviderWorkspaceConfig,
    discovery: PartialDiscovery,
    rejected: bool,
    catalog_marks_unavailable: bool,
}

#[derive(Deserialize)]
struct PartialDiscovery {
    models: Vec<ProviderModel>,
    freshness: Option<ubume_core::provider_runtime::types::InventoryFreshness>,
    complete: Option<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum ActivationOutput {
    Activate { model: String, reasoning: String },
    PickModel,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoticeCase {
    provider: ProviderConfig,
    configured: bool,
    label: String,
    unavailable: String,
    default_notice: String,
}

#[derive(Deserialize)]
struct BadgeJson {
    state: String,
    label: String,
}

#[derive(Deserialize)]
struct ValidationJson {
    status: RouteReadiness,
    message: Option<String>,
    diagnostics: Option<Diagnostics>,
}

#[derive(Deserialize)]
struct BadgeCase {
    validation: ValidationJson,
    fallback: String,
    badge: BadgeJson,
    selected: String,
}

#[derive(Deserialize)]
struct ErrorCase {
    message: String,
    badge: BadgeJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanJson {
    install_command: String,
    setup_command: Option<String>,
}

#[derive(Deserialize)]
struct SpawnJson {
    command: String,
    args: Vec<String>,
}

#[derive(Deserialize)]
struct SetupCase {
    plan: PlanJson,
    windows: bool,
    output: SpawnJson,
}

#[derive(Deserialize)]
struct Golden {
    usable: Vec<Usable>,
    activation: Vec<ActivationRow>,
    notices: Vec<NoticeCase>,
    badges: Vec<BadgeCase>,
    errors: Vec<ErrorCase>,
    setups: Vec<SetupCase>,
}

fn badge(json: &BadgeJson) -> LocalBackendStatus {
    LocalBackendStatus {
        state: LocalBackendState::from_id(&json.state).expect("a known state"),
        label: json.label.clone(),
    }
}

fn discovery(partial: &PartialDiscovery) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: partial.complete,
        status: RouteReadiness::Ready,
        provider_id: ProviderId::Google,
        backend_kind: ProviderBackendKind::Unavailable,
        models: partial.models.clone(),
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: partial.freshness,
        refresh_state: None,
        verified_at: None,
    }
}

#[test]
fn the_picker_decisions_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_providers_actions.json");
    let mut report = Report::default();
    for (number, case) in golden.usable.iter().enumerate() {
        report.check(
            || format!("usable case {number}: {:?}", case.model),
            is_usable_saved_model(case.model.as_deref(), &case.catalog, case.verified),
            case.output,
        );
    }
    let mut activated = 0;
    for (number, row) in golden.activation.iter().enumerate() {
        let input = &row.input;
        let result = discovery(&input.discovery);
        let got = resolve_provider_activation(&ActivationInput {
            provider: &input.provider,
            config: &input.config,
            discovery: &result,
            rejected: input.rejected,
            catalog_marks_unavailable: input.catalog_marks_unavailable,
        });
        let want = match &row.output {
            ActivationOutput::Activate { model, reasoning } => {
                activated += 1;
                ProviderActivation::Activate {
                    model: model.clone(),
                    reasoning: reasoning.clone(),
                }
            }
            ActivationOutput::PickModel => ProviderActivation::PickModel,
        };
        report.check(|| format!("activation case {number}"), got, want);
    }
    assert!(
        activated > 100 && activated < golden.activation.len() - 100,
        "the corpus reaches both outcomes ({activated})"
    );
    for (number, case) in golden.notices.iter().enumerate() {
        report.check(
            || format!("unavailable case {number}"),
            route_unavailable_message(&case.provider),
            case.unavailable.clone(),
        );
        report.check(
            || format!("default notice case {number}"),
            workspace_default_notice(&case.provider, case.configured, &case.label),
            case.default_notice.clone(),
        );
    }
    for (number, case) in golden.badges.iter().enumerate() {
        let validation = &case.validation;
        report.check(
            || format!("badge case {number}: {:?}", validation.message),
            local_backend_status_from_validation(
                validation.status,
                validation.message.as_deref(),
                validation.diagnostics.as_ref(),
            ),
            badge(&case.badge),
        );
        report.check(
            || format!("selected model case {number}"),
            selected_local_model(validation.diagnostics.as_ref(), &case.fallback),
            case.selected.clone(),
        );
    }
    for (number, case) in golden.errors.iter().enumerate() {
        report.check(
            || format!("error badge case {number}: {:?}", case.message),
            local_backend_status_from_error(&case.message),
            badge(&case.badge),
        );
    }
    for (number, case) in golden.setups.iter().enumerate() {
        let got = build_setup_spawn(
            &case.plan.install_command,
            case.plan.setup_command.as_deref().unwrap_or(""),
            case.windows,
        );
        report.check(
            || format!("setup case {number}"),
            (got.command, got.args),
            (case.output.command.clone(), case.output.args.clone()),
        );
    }
    report.finish("app_providers_actions");
}

// ─── Reference tests ─────────────────────────────────────────────────────────

fn from_json<T: serde::de::DeserializeOwned>(value: ubume_json::Value) -> T {
    ubume_json::from_str(&value.to_string()).expect("a record of the right shape")
}

fn model(model_id: &str) -> ProviderModel {
    from_json(ubume_json::json!({
        "id": model_id,
        "modelId": model_id,
        "label": model_id,
        "description": null,
        "defaultReasoningLevel": null,
        "supportedReasoningLevels": null,
    }))
}

fn provider(
    id: ProviderId,
    current_model: &str,
    route_mode: ProviderRouteMode,
    is_default: bool,
) -> ProviderConfig {
    from_json(ubume_json::json!({
        "id": id.id(),
        "displayName": "Google",
        "currentModel": current_model,
        "backendType": "unavailable",
        "routeMode": route_mode.id(),
        "enabled": true,
        "statusLabel": "",
        "launchCommand": null,
        "isDefault": is_default,
        "isActiveRoute": false,
        "routeUnavailableReason": null,
    }))
}

fn google() -> ProviderConfig {
    provider(
        ProviderId::Google,
        "Google default",
        ProviderRouteMode::InUbume,
        false,
    )
}

fn discovery_of(
    models: Vec<ProviderModel>,
    verified: bool,
    complete: Option<bool>,
) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        models,
        freshness: verified
            .then_some(ubume_core::provider_runtime::types::InventoryFreshness::Verified),
        complete,
        ..discovery(&PartialDiscovery {
            models: Vec::new(),
            freshness: None,
            complete: None,
        })
    }
}

fn config_for(
    provider_id: ProviderId,
    saved: ProviderWorkspaceOverride,
) -> ProviderWorkspaceConfig {
    ProviderWorkspaceConfig {
        providers: Some([(provider_id, saved)].into_iter().collect()),
        ..ProviderWorkspaceConfig::default()
    }
}

fn saved(model: Option<&str>, reasoning: Option<&str>) -> ProviderWorkspaceOverride {
    ProviderWorkspaceOverride {
        current_model: model.map(str::to_string),
        current_reasoning: reasoning.map(str::to_string),
        ..ProviderWorkspaceOverride::default()
    }
}

fn activation(
    provider: &ProviderConfig,
    config: &ProviderWorkspaceConfig,
    discovery: &ProviderModelDiscoveryResult,
    rejected: bool,
    marks_unavailable: bool,
) -> ProviderActivation {
    resolve_provider_activation(&ActivationInput {
        provider,
        config,
        discovery,
        rejected,
        catalog_marks_unavailable: marks_unavailable,
    })
}

#[test]
fn vibes_own_default_entry_is_a_real_mistral_choice_so_selecting_mistral_needs_no_picker() {
    let catalog = [
        model("devstral-small"),
        model("Vibe default"),
        model("mistral-medium-3.5"),
    ];
    assert!(is_usable_saved_model(Some("Vibe default"), &catalog, false));
}

#[test]
fn registry_placeholders_that_no_catalog_lists_still_require_a_model_choice() {
    assert!(!is_usable_saved_model(
        Some("Google default"),
        &[model("gemini-3.8-flash")],
        false
    ));
    assert!(!is_usable_saved_model(
        Some("Claude Code default"),
        &[],
        false
    ));
    assert!(!is_usable_saved_model(Some("Vibe default"), &[], false));
    assert!(!is_usable_saved_model(Some(""), &[model("x")], false));
    assert!(!is_usable_saved_model(None, &[model("x")], false));
}

#[test]
fn concrete_saved_models_stay_usable_even_before_discovery_has_loaded() {
    assert!(is_usable_saved_model(
        Some("mistral-medium-3.5"),
        &[],
        false
    ));
    assert!(is_usable_saved_model(Some("gemini-3.8-flash"), &[], false));
}

#[test]
fn a_verified_catalog_is_authoritative_only_listed_available_models_are_usable() {
    let mut unavailable = model("gemini-old");
    unavailable.available = Tri::Value(false);
    let catalog = [model("gemini-3.8-flash"), unavailable];
    assert!(is_usable_saved_model(
        Some("gemini-3.8-flash"),
        &catalog,
        true
    ));
    assert!(!is_usable_saved_model(Some("gemini-old"), &catalog, true));
    assert!(!is_usable_saved_model(
        Some("gemini-removed"),
        &catalog,
        true
    ));
    assert!(!is_usable_saved_model(None, &catalog, true));
}

#[test]
fn a_usable_saved_model_activates_with_the_providers_saved_reasoning() {
    let config = config_for(
        ProviderId::Google,
        saved(Some("gemini-3.8-flash"), Some("low")),
    );
    let result = discovery_of(vec![model("gemini-3.8-flash")], true, None);
    assert_eq!(
        activation(&google(), &config, &result, false, false),
        ProviderActivation::Activate {
            model: "gemini-3.8-flash".to_string(),
            reasoning: "low".to_string()
        }
    );
}

#[test]
fn a_saved_model_rejected_this_session_opens_the_picker_instead_of_retrying_it() {
    let config = config_for(ProviderId::Google, saved(Some("gemini-gone"), None));
    let result = discovery_of(Vec::new(), true, None);
    assert_eq!(
        activation(&google(), &config, &result, true, false),
        ProviderActivation::PickModel
    );
    assert_eq!(
        activation(&google(), &config, &result, false, true),
        ProviderActivation::PickModel
    );
}

#[test]
fn an_authoritative_catalog_that_omits_the_saved_model_opens_the_picker() {
    let config = config_for(ProviderId::Google, saved(Some("gemini-removed"), None));
    let result = discovery_of(vec![model("gemini-3.8-flash")], true, Some(true));
    assert_eq!(
        activation(&google(), &config, &result, false, false),
        ProviderActivation::PickModel
    );
}

#[test]
fn without_a_pick_google_takes_the_catalogs_level_and_the_others_their_default() {
    let mut flash = model("gemini-3.8-flash");
    flash.default_reasoning_level = Some("medium".to_string());
    let result = discovery_of(vec![flash], true, None);
    let mut active_google = config_for(ProviderId::Google, saved(Some("gemini-3.8-flash"), None));
    active_google.active_route = Some(ProviderActiveRoute {
        provider_id: ProviderId::Google,
        model_id: "gemini-3.8-flash".to_string(),
        backend_kind: Some(ProviderBackendKind::AntigravityCliAuth),
        reasoning: Some("high".to_string()),
        local_backend: None,
    });
    assert_eq!(
        activation(&google(), &active_google, &result, false, false),
        ProviderActivation::Activate {
            model: "gemini-3.8-flash".to_string(),
            reasoning: "high".to_string()
        }
    );
    let not_active = ProviderWorkspaceConfig {
        active_route: None,
        ..active_google
    };
    assert_eq!(
        activation(&google(), &not_active, &result, false, false),
        ProviderActivation::Activate {
            model: "gemini-3.8-flash".to_string(),
            reasoning: "medium".to_string()
        }
    );
    let anthropic = provider(
        ProviderId::Anthropic,
        "claude-x",
        ProviderRouteMode::InUbume,
        false,
    );
    assert_eq!(
        activation(
            &anthropic,
            &ProviderWorkspaceConfig::default(),
            &discovery_of(Vec::new(), true, None),
            false,
            false,
        ),
        ProviderActivation::Activate {
            model: "claude-x".to_string(),
            reasoning: String::new()
        }
    );
}

#[test]
fn the_level_picked_for_another_model_is_not_taken_over() {
    let claude = provider(
        ProviderId::Anthropic,
        "claude-x",
        ProviderRouteMode::InUbume,
        false,
    );
    let mut config = config_for(
        ProviderId::Anthropic,
        saved(Some("claude-new"), Some("max")),
    );
    let level = |config: &ProviderWorkspaceConfig, model: &str| {
        let of_model = ProviderWorkspaceConfig {
            providers: config.providers.clone().map(|mut providers| {
                let entry = providers.get_mut(&ProviderId::Anthropic).expect("Claude");
                entry.current_model = Some(model.to_string());
                providers
            }),
            ..config.clone()
        };
        let result = discovery_of(Vec::new(), true, None);
        match activation(&claude, &of_model, &result, false, false) {
            ProviderActivation::Activate { reasoning, .. } => reasoning,
            ProviderActivation::PickModel => panic!("a usable model"),
        }
    };
    assert_eq!(level(&config, "claude-new"), "max");
    config = set_model_reasoning(&config, ProviderId::Anthropic, "claude-old", None, "low");
    config = set_model_reasoning(&config, ProviderId::Anthropic, "claude-new", None, "max");
    assert_eq!(level(&config, "claude-old"), "low");
    assert_eq!(level(&config, "claude-new"), "max");
    config = set_model_reasoning(&config, ProviderId::Anthropic, "claude-new", None, "");
    assert_eq!(level(&config, "claude-new"), "");
    // Nothing was picked for this one, whatever the provider used last.
    let mut switched = config.clone();
    switched.active_route = Some(ProviderActiveRoute {
        provider_id: ProviderId::Anthropic,
        model_id: "claude-new".to_string(),
        backend_kind: Some(ProviderBackendKind::ClaudeCodeAuth),
        reasoning: Some("max".to_string()),
        local_backend: None,
    });
    let entry = switched
        .providers
        .as_mut()
        .and_then(|providers| providers.get_mut(&ProviderId::Anthropic))
        .expect("Claude");
    entry.current_reasoning = None;
    assert_eq!(level(&switched, "claude-other"), "");
}

fn diagnostics(entries: &[(&str, DiagnosticValue)]) -> Diagnostics {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

fn status(state: LocalBackendState, label: &str) -> LocalBackendStatus {
    LocalBackendStatus {
        state,
        label: label.to_string(),
    }
}

#[test]
fn local_backend_badges_reflect_the_probe_outcome() {
    let qwen = diagnostics(&[("selectedModel", text(" qwen "))]);
    assert_eq!(
        local_backend_status_from_validation(RouteReadiness::Ready, None, Some(&qwen)),
        status(LocalBackendState::Ready, "Running · qwen")
    );
    assert_eq!(
        local_backend_status_from_validation(RouteReadiness::Ready, None, None),
        status(LocalBackendState::Ready, "Running · Model loaded")
    );
    let no_models = diagnostics(&[("endpointCheckResult", text("no-models"))]);
    assert_eq!(
        local_backend_status_from_validation(RouteReadiness::NotConfigured, None, Some(&no_models))
            .state,
        LocalBackendState::NoModel
    );
    assert_eq!(
        local_backend_status_from_validation(
            RouteReadiness::NotConfigured,
            Some("Request timed out"),
            None
        )
        .state,
        LocalBackendState::Timeout
    );
    assert_eq!(
        local_backend_status_from_validation(
            RouteReadiness::NotConfigured,
            Some("Invalid API key"),
            None
        )
        .state,
        LocalBackendState::AuthFailed
    );
    assert_eq!(
        local_backend_status_from_error("ECONNREFUSED").state,
        LocalBackendState::NotRunning
    );
    let blank = diagnostics(&[("selectedModel", text("  "))]);
    assert_eq!(selected_local_model(Some(&blank), "fallback"), "fallback");
}

#[test]
fn provider_setup_chains_install_and_setup_so_setup_is_skipped_when_install_fails() {
    let posix = build_setup_spawn("npm i -g x", "x login", false);
    assert_eq!(posix.command, "sh");
    assert_eq!(posix.args, ["-lc", "npm i -g x && x login"]);
    assert_eq!(
        build_setup_spawn("npm i -g x", "", false).args,
        ["-lc", "npm i -g x"]
    );
    let windows = build_setup_spawn("irm a | iex", "agy", true);
    assert_eq!(windows.command, "powershell.exe");
    assert_eq!(
        windows.args.last().map(String::as_str),
        Some("$ErrorActionPreference='Stop'; irm a | iex; agy")
    );
}

#[test]
fn provider_notices_name_the_provider_and_the_route_that_stays_active() {
    let default_google = provider(
        ProviderId::Google,
        "Google default",
        ProviderRouteMode::InUbume,
        true,
    );
    assert!(route_unavailable_message(&default_google).contains("workspace default"));
    assert_eq!(
        route_unavailable_message(&google()),
        "Google in-Ubume routing is not configured yet."
    );
    let launch_only = provider(
        ProviderId::Google,
        "x",
        ProviderRouteMode::LaunchOnly,
        false,
    );
    assert_eq!(
        workspace_default_notice(&launch_only, false, "OpenAI / gpt"),
        "Google is now the workspace default external CLI. Active chat route remains OpenAI / gpt."
    );
    assert_eq!(
        workspace_default_notice(&google(), true, "OpenAI / gpt"),
        "Google is now the workspace default provider. Active chat route remains OpenAI / gpt."
    );
    assert!(
        workspace_default_notice(&google(), false, "OpenAI / gpt").contains("not configured yet")
    );
}
