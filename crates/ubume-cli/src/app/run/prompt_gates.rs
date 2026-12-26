//! Port of `src/app/run/promptGates.ts`: the checks that decide whether a prompt may start a
//! provider run.
//!
//! Each check is pure. It gives `None` when the prompt may go on, or a [`GateRejection`] saying
//! which error to show. [`use_prompt_run`](super::use_prompt_run) runs them in order and stops
//! at the first rejection, before any turn, transcript event or provider process exists.

use ubume_core::Host;
use ubume_core::codex::codex_auth::{CodexAuthProbeResult, get_run_gate_decision};
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId};
use ubume_core::provider_runtime::failures::model_recovery_message;
use ubume_core::provider_runtime::registry::format_runtime_provider_label;
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::workspace::workspace_guard::get_prompt_workspace_guard_message;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_input;

/// Why a prompt was not started, shown as an error event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRejection {
    pub title: String,
    pub message: String,
}

impl GateRejection {
    fn new(title: &str, message: impl Into<String>) -> GateRejection {
        GateRejection {
            title: title.to_string(),
            message: message.into(),
        }
    }
}

/// What [`check_route_ready`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct RouteReadyInput<'a> {
    /// Why the user must choose a route first, when they must.
    pub route_choice_required: Option<&'a str>,
    /// The provider chosen in the picker whose model is not chosen yet.
    pub pending_provider_id: Option<ProviderId>,
    pub active_provider_id: ProviderId,
    pub model_id: &'a str,
    /// How long the provider asked to wait, in milliseconds.
    pub retry_delay_ms: f64,
    pub model_unavailable: bool,
}

/// Checks that the active route is one a prompt can run on.
///
/// - A resumed conversation may require the user to pick a route first.
/// - A provider chosen in the picker but without a selected model blocks runs, so a prompt
///   never silently goes to the previously active provider.
/// - Model evidence from this session (a provider-requested retry delay, or an explicit
///   "model unavailable" rejection) blocks the run until the user waits, or changes model or
///   provider.
pub fn check_route_ready(input: &RouteReadyInput<'_>) -> Option<GateRejection> {
    if let Some(required) = input.route_choice_required.filter(|text| !text.is_empty()) {
        return Some(GateRejection::new("Select a route first", required));
    }
    if let Some(pending) = input
        .pending_provider_id
        .filter(|pending| *pending != input.active_provider_id)
    {
        return Some(GateRejection::new(
            "Choose a model",
            format!(
                "Choose a model for {} with /model, or change provider with /providers.",
                pending.id()
            ),
        ));
    }
    if input.retry_delay_ms > 0.0 {
        let seconds = (input.retry_delay_ms / 1000.0).ceil();
        return Some(GateRejection::new(
            "Retry later",
            format!(
                "The provider requested a retry delay. Retry in {} seconds, or change model or provider.",
                js::number_to_string(seconds)
            ),
        ));
    }
    if input.model_unavailable {
        return Some(GateRejection::new(
            "Model unavailable",
            model_recovery_message(input.model_id),
        ));
    }
    None
}

/// The display and provider prompts with terminal control characters removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedPrompts {
    pub safe_display_prompt: String,
    pub safe_provider_prompt: String,
}

/// Strips terminal control sequences from both prompt forms. Rejects when either becomes
/// empty, which means the input was only non-printable characters.
pub fn sanitize_prompts(
    display_prompt: &str,
    provider_prompt: &str,
) -> Result<SanitizedPrompts, GateRejection> {
    let safe_display_prompt = js::trim(&sanitize_terminal_input(display_prompt)).to_string();
    let safe_provider_prompt = js::trim(&sanitize_terminal_input(provider_prompt)).to_string();
    if safe_display_prompt.is_empty() || safe_provider_prompt.is_empty() {
        return Err(GateRejection::new(
            "Prompt blocked",
            "The prompt only contained non-printable/control characters after sanitization.",
        ));
    }
    Ok(SanitizedPrompts {
        safe_display_prompt,
        safe_provider_prompt,
    })
}

/// Rejects prompts that ask to write outside the workspace and its allowed roots. Codexa is a
/// conversational-only route and is exempt.
pub fn check_workspace_boundary(
    prompt: &str,
    workspace_root: &str,
    allowed_writable_roots: &[String],
    provider_id: ProviderId,
    host: &Host,
) -> Option<GateRejection> {
    let message =
        get_prompt_workspace_guard_message(prompt, workspace_root, allowed_writable_roots, host)?;
    if provider_id == ProviderId::CodexaNative {
        return None;
    }
    Some(GateRejection::new("Workspace boundary", message))
}

/// Rejects image attachments for routes without verified image transport. Only OpenAI and
/// Local models configured with `supports_vision` accept them.
pub fn check_image_support(
    route: &ProviderRoute,
    route_provider: Option<&ProviderConfig>,
    image_count: usize,
) -> Option<GateRejection> {
    if image_count == 0 {
        return None;
    }
    let vision = route_provider
        .and_then(|provider| provider.capability_profile.as_ref())
        .and_then(|profile| profile.supports_vision)
        == Some(true);
    if route.provider_id == ProviderId::Openai || (route.provider_id == ProviderId::Local && vision)
    {
        return None;
    }
    let message = if route.provider_id == ProviderId::Local {
        "The active Local model is not configured with supports_vision: true. Switch to a vision model or remove the image.".to_string()
    } else {
        format!(
            "{} does not have verified image transport in Ubume yet. Switch to Ubume/OpenAI or a vision-enabled Local model.",
            format_runtime_provider_label(route.provider_id)
        )
    };
    Some(GateRejection::new("Image not supported", message))
}

/// What [`check_codex_auth`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct CodexAuthInput<'a> {
    pub has_provider_override: bool,
    pub provider_id: ProviderId,
    pub backend: &'a str,
    pub auth_status: &'a CodexAuthProbeResult,
}

/// The outcome of [`check_codex_auth`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodexAuthGate {
    /// Why the run must not start.
    pub rejection: Option<GateRejection>,
    /// A caution to show when the run may start but the login state is uncertain.
    pub warning: Option<String>,
}

/// Applies the Codex login gate. Only the real Codex subprocess route is gated; an embedded
/// test provider is never blocked.
pub fn check_codex_auth(input: &CodexAuthInput<'_>) -> CodexAuthGate {
    let gated = !input.has_provider_override
        && input.provider_id == ProviderId::Openai
        && input.backend == "codex-subprocess";
    if !gated {
        return CodexAuthGate::default();
    }
    let decision = get_run_gate_decision(
        input.auth_status.state,
        Some(input.auth_status.checked_at > 0.0),
    );
    if !decision.allow_run {
        return CodexAuthGate {
            rejection: Some(GateRejection::new(
                "Authentication required",
                decision
                    .block_message
                    .unwrap_or_else(|| "Please sign in with `codex login`.".to_string()),
            )),
            warning: None,
        };
    }
    CodexAuthGate {
        rejection: None,
        warning: decision.warning_message,
    }
}
