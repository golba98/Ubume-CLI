//! Port of `src/app/providers/providerActions.ts`: the pure decisions behind the provider
//! picker.
//!
//! Everything here is deterministic: it reads configuration, catalog snapshots and validation
//! results and returns a decision or a message. The provider route module owns the side
//! effects (screen changes, saving, probes and launches).

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::models::model_selection::resolve_catalog_model;
use ubume_core::provider_launcher::types::{
    ProviderConfig, ProviderId, ProviderRouteMode, ProviderWorkspaceConfig,
};
use ubume_core::provider_runtime::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, ProviderModel, ProviderModelDiscoveryResult,
    RouteReadiness,
};
use ubume_json::Tri;
use ubume_text::js;
use ubume_ui::panels::provider_picker::{LocalBackendState, LocalBackendStatus};

/// A pattern of the reference, applied to the message with ASCII letters folded to lower
/// case. The reference's `i` flag folds nothing else, so this is exact. `.` is written out
/// because JavaScript's `.` also excludes `\r`, ` ` and ` `, and `\d` is ASCII only.
fn pattern(source: &str) -> Regex {
    let source = source
        .replace('.', "[^\\n\\r\\u{2028}\\u{2029}]")
        .replace("\\d", "[0-9]");
    Regex::new(&source).unwrap_or_else(|error| panic!("a built-in pattern is valid: {error}"))
}

static LOCAL_AUTH_FAILURE: LazyLock<Regex> =
    LazyLock::new(|| pattern("api.?key|authentication|authenticate|identity|http (?:401|403)"));
static LOCAL_NO_MODEL: LazyLock<Regex> =
    LazyLock::new(|| pattern("no model is loaded|no models were returned"));
static LOCAL_TIMEOUT: LazyLock<Regex> = LazyLock::new(|| pattern("timed out"));
static AUTH_REJECTED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        "http (?:401|403)|invalid.*(?:key|credential)|(?:key|credential).*(?:invalid|rejected)|authentication failed|unauthorized|forbidden",
    )
});
static SERVER_ERROR: LazyLock<Regex> =
    LazyLock::new(|| pattern("http 5\\d\\d|internal server error"));
static TIMEOUT: LazyLock<Regex> = LazyLock::new(|| pattern("timed? out|timeout"));

/// Whether a provider's saved model can be used directly when the provider is selected.
/// Registry placeholders ("Google default", "Claude Code default") are not choices, but a
/// "... default" entry the provider's own catalog lists is: Mistral's "Vibe default" runs
/// whatever model Vibe itself has active.
///
/// When `catalog_verified` is true the catalog is a complete, authoritative inventory, so a
/// model must be listed and not marked unavailable.
pub fn is_usable_saved_model(
    model: Option<&str>,
    catalog: &[ProviderModel],
    catalog_verified: bool,
) -> bool {
    let Some(model) = model.filter(|model| !model.is_empty()) else {
        return false;
    };
    if catalog_verified {
        return resolve_catalog_model(catalog, model)
            .is_some_and(|descriptor| descriptor.available != Tri::Value(false));
    }
    if !model.ends_with("default") {
        return true;
    }
    resolve_catalog_model(catalog, model).is_some()
}

/// What selecting a provider with "Use in Ubume" should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderActivation {
    /// Use the saved model straight away.
    Activate { model: String, reasoning: String },
    /// Open the provider's model picker.
    PickModel,
}

/// What [`resolve_provider_activation`] decides from.
#[derive(Debug, Clone, Copy)]
pub struct ActivationInput<'a> {
    pub provider: &'a ProviderConfig,
    pub config: &'a ProviderWorkspaceConfig,
    pub discovery: &'a ProviderModelDiscoveryResult,
    /// Whether this session saw the provider reject the saved model.
    pub rejected: bool,
    /// Whether the catalog proves the saved model unavailable.
    pub catalog_marks_unavailable: bool,
    pub session_reasoning_level: &'a str,
}

/// Decides whether selecting a (non-Local) provider can activate its saved model straight away
/// or must open that provider's model picker.
///
/// The saved model is only reused when nothing says it is unusable: it has no session
/// rejection, the catalog does not mark it unavailable, and [`is_usable_saved_model`] accepts
/// it. This is what stops a rejected Google model from being retried every time the user
/// returns to Google.
///
/// Reasoning falls back from the provider's saved reasoning, to the active route's reasoning
/// when this provider is already active, to the catalog default for Google, and finally to the
/// session's reasoning level.
pub fn resolve_provider_activation(input: &ActivationInput<'_>) -> ProviderActivation {
    let ActivationInput {
        provider,
        config,
        discovery,
        rejected,
        catalog_marks_unavailable,
        session_reasoning_level,
    } = *input;
    let provider_config = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider.id));
    let saved_model = provider_config
        .and_then(|saved| saved.current_model.as_deref())
        .unwrap_or(&provider.current_model);
    let authoritative = discovery.freshness == Some(InventoryFreshness::Verified)
        && discovery.complete == Some(true);

    let usable = !rejected
        && !catalog_marks_unavailable
        && is_usable_saved_model(Some(saved_model), &discovery.models, authoritative);
    if !usable {
        return ProviderActivation::PickModel;
    }

    let active_reasoning = config
        .active_route
        .as_ref()
        .filter(|route| route.provider_id == provider.id)
        .and_then(|route| route.reasoning.as_deref());
    let fallback_reasoning = if provider.id == ProviderId::Google {
        resolve_catalog_model(&discovery.models, saved_model)
            .and_then(|model| model.default_reasoning_level.as_deref())
            .unwrap_or("")
    } else {
        session_reasoning_level
    };
    ProviderActivation::Activate {
        model: saved_model.to_string(),
        reasoning: provider_config
            .and_then(|saved| saved.current_reasoning.as_deref())
            .or(active_reasoning)
            .unwrap_or(fallback_reasoning)
            .to_string(),
    }
}

/// The notice shown when a provider cannot be routed inside Ubume yet.
pub fn route_unavailable_message(provider: &ProviderConfig) -> String {
    if provider.is_default {
        format!(
            "{} is set as the workspace default, but in-Ubume routing is not configured yet.",
            provider.display_name
        )
    } else {
        format!(
            "{} in-Ubume routing is not configured yet.",
            provider.display_name
        )
    }
}

/// The notice shown after a provider becomes the workspace default.
pub fn workspace_default_notice(
    provider: &ProviderConfig,
    route_configured: bool,
    active_route_label: &str,
) -> String {
    let name = &provider.display_name;
    let active_route_note = format!("Active chat route remains {active_route_label}.");
    if provider.route_mode == ProviderRouteMode::LaunchOnly {
        return format!("{name} is now the workspace default external CLI. {active_route_note}");
    }
    if provider.route_mode == ProviderRouteMode::InUbume && route_configured {
        return format!("{name} is now the workspace default provider. {active_route_note}");
    }
    format!(
        "{name} is set as the workspace default, but in-Ubume routing is not configured yet. {active_route_note}"
    )
}

/// The model a Local backend reports as loaded, or `fallback` when it reports none.
pub fn selected_local_model(diagnostics: Option<&Diagnostics>, fallback: &str) -> String {
    let trimmed = match diagnostics.and_then(|diagnostics| diagnostics.get("selectedModel")) {
        Some(DiagnosticValue::Text(reported)) => js::trim(reported),
        _ => "",
    };
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
    .to_string()
}

fn badge(state: LocalBackendState, label: &str) -> LocalBackendStatus {
    LocalBackendStatus {
        state,
        label: label.to_string(),
    }
}

fn diagnostic_text<'a>(diagnostics: Option<&'a Diagnostics>, name: &str) -> Option<&'a str> {
    match diagnostics?.get(name) {
        Some(DiagnosticValue::Text(text)) => Some(text),
        _ => None,
    }
}

/// Maps a Local backend validation result to the picker's status badge.
pub fn local_backend_status_from_validation(
    status: RouteReadiness,
    message: Option<&str>,
    diagnostics: Option<&Diagnostics>,
) -> LocalBackendStatus {
    if status == RouteReadiness::Ready {
        let model = selected_local_model(diagnostics, "");
        let model = if model.is_empty() {
            "Model loaded".to_string()
        } else {
            model
        };
        return badge(LocalBackendState::Ready, &format!("Running · {model}"));
    }
    let message = message.unwrap_or("");
    let endpoint = diagnostic_text(diagnostics, "endpointCheckResult");
    if endpoint == Some("loading") {
        return badge(LocalBackendState::Loading, "Model loading");
    }
    if endpoint == Some("no-models") || LOCAL_NO_MODEL.is_match(&message.to_ascii_lowercase()) {
        return badge(LocalBackendState::NoModel, "Running · No model loaded");
    }
    if LOCAL_TIMEOUT.is_match(&message.to_ascii_lowercase()) {
        return badge(LocalBackendState::Timeout, "Check timed out");
    }
    local_backend_status_from_error(message)
}

/// Maps a Local backend probe that failed to the picker's status badge.
pub fn local_backend_status_from_error(message: &str) -> LocalBackendStatus {
    let message = message.to_ascii_lowercase();
    if AUTH_REJECTED.is_match(&message) {
        return badge(LocalBackendState::AuthFailed, "Authentication failed");
    }
    if LOCAL_AUTH_FAILURE.is_match(&message) {
        return badge(LocalBackendState::AuthRequired, "Authentication required");
    }
    if SERVER_ERROR.is_match(&message) {
        return badge(LocalBackendState::ServerError, "Server error");
    }
    if TIMEOUT.is_match(&message) {
        return badge(LocalBackendState::Timeout, "Check timed out");
    }
    badge(LocalBackendState::NotRunning, "Unreachable")
}

/// A shell invocation that installs and then sets up a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupSpawn {
    pub command: String,
    pub args: Vec<String>,
}

/// Builds the shell invocation for a provider's install and setup commands.
///
/// On POSIX the steps are chained with `&&` so setup is skipped when install fails.
/// PowerShell gets `$ErrorActionPreference='Stop'` for the same effect. An empty setup
/// command is left out.
pub fn build_setup_spawn(install_command: &str, setup_command: &str, windows: bool) -> SetupSpawn {
    let mut steps = vec![install_command];
    if !setup_command.is_empty() {
        steps.push(setup_command);
    }
    if windows {
        return SetupSpawn {
            command: "powershell.exe".to_string(),
            args: vec![
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-Command".to_string(),
                format!("$ErrorActionPreference='Stop'; {}", steps.join("; ")),
            ],
        };
    }
    SetupSpawn {
        command: "sh".to_string(),
        args: vec!["-lc".to_string(), steps.join(" && ")],
    }
}
