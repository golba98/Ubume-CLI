//! Port of `src/app/run/promptRunPrep.ts`: the per-turn runtime configuration, the history sent
//! to the provider, and which final text to show.

use std::rc::Rc;
use std::time::Duration;

use ubume_core::codex::codex_prompt::{
    ExecutionModeDecision, is_clearly_safe_generated_cleanup_request, resolve_execution_mode,
};
use ubume_core::config::runtime_config::{merge_runtime_config, resolve_runtime_config};
use ubume_core::config::runtime_types::{
    PartialRuntimeConfig, ResolvedRuntimeConfig, ResolvedSandboxMode, RuntimeConfig,
    RuntimePolicyConfig, SandboxMode,
};
use ubume_core::config::settings::Mode;
use ubume_core::env::Platform;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::context_metadata::ModelContextMetadata;
use ubume_core::provider_runtime::types::{ProviderImageAttachment, ProviderRoute};
use ubume_core::session::conversation::{
    select_conversation_context, to_provider_conversation_history,
};
use ubume_core::session::prompt_run_timing::PromptRunTiming;
use ubume_core::session::types::ResponsePresentation;
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationRecord};
use ubume_text::js;

use crate::app::App;
use crate::runtime::event_loop::Cx;

/// What a run is for, which decides what it may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunIntent {
    #[default]
    Normal,
    /// Writing a plan.
    Plan,
    /// Carrying out a plan the user approved.
    ApprovedExecution,
}

/// How a run ended, for whoever started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// With the text of the response.
    Completed(String),
    /// With the error shown.
    Failed(String),
    Canceled,
}

/// Told once how the run ended, with its turn and run ids. Shared, as the lifecycle is kept
/// for the run and read by its end.
pub type RunEnded = Rc<dyn Fn(&mut App, &mut Cx<App>, RunEnd, i64, i64)>;

/// How one prompt is run. A plain prompt uses the defaults; plans, queued prompts, answers
/// and replays set what they need.
#[derive(Clone)]
pub struct PromptRunLifecycle {
    /// The history to send instead of the conversation's.
    pub history_override: Option<Vec<ConversationMessage>>,
    pub image_attachments: Vec<ProviderImageAttachment>,
    /// Whether a question at the end of the response waits for an answer. On by default.
    pub parse_action_required: bool,
    pub disable_mode_auto_upgrade: bool,
    pub runtime_override: Option<PartialRuntimeConfig>,
    pub response_presentation: Option<ResponsePresentation>,
    pub approved_plan: Option<String>,
    pub run_intent: RunIntent,
    /// When the prompt was submitted; now, when absent.
    pub submit_timing: Option<PromptRunTiming>,
    /// Adds the prompt to the history.
    pub commit_prompt: bool,
    /// Leaves the draft in the composer.
    pub preserve_input: bool,
    /// The queued prompts this run sends, which leave the queue when it starts.
    pub queued_prompt_ids: Vec<String>,
    pub ended: Option<RunEnded>,
}

impl Default for PromptRunLifecycle {
    fn default() -> PromptRunLifecycle {
        PromptRunLifecycle {
            history_override: None,
            image_attachments: Vec::new(),
            parse_action_required: true,
            disable_mode_auto_upgrade: false,
            runtime_override: None,
            response_presentation: None,
            approved_plan: None,
            run_intent: RunIntent::Normal,
            submit_timing: None,
            commit_prompt: false,
            preserve_input: false,
            queued_prompt_ids: Vec::new(),
            ended: None,
        }
    }
}

/// Keeps assistant text live while avoiding frame-wide terminal repaint churn during
/// streaming and action updates, in milliseconds.
pub const LIVE_UPDATE_FLUSH_MS: u64 = 50;

/// The flush interval when only progress and tool updates are pending (no assistant text), in
/// milliseconds.
pub const PROGRESS_ONLY_FLUSH_MS: u64 = 175;

/// Collapses runs of whitespace to one space and trims, as `text.replace(/\s+/g, " ").trim()`.
fn normalize_whitespace(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if js::is_whitespace(ch) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    js::trim(&collapsed).to_string()
}

/// The response text to show when a run completes, or `None` to keep what was already
/// streamed (avoiding a visible re-render). Streamed text "covers" the response when it
/// matches after whitespace normalization, or is a prefix of more than 80% of it. Plan runs
/// prefer the trailing plan section captured since the last tool call.
pub fn choose_final_response(
    streamed_assistant_content: &str,
    safe_response: &str,
    plan_section_content: &str,
    response_presentation: Option<ResponsePresentation>,
) -> Option<String> {
    if response_presentation == Some(ResponsePresentation::Plan) {
        return Some(if js::trim(plan_section_content).is_empty() {
            safe_response.to_string()
        } else {
            plan_section_content.to_string()
        });
    }
    let streamed = normalize_whitespace(streamed_assistant_content);
    let response = normalize_whitespace(safe_response);
    let covered = !streamed.is_empty()
        && (streamed == response
            || (response.starts_with(&streamed)
                && js::utf16_len(&streamed) as f64 / js::utf16_len(&response) as f64 > 0.8));
    if covered {
        None
    } else {
        Some(safe_response.to_string())
    }
}

/// Adds `codex login` recovery steps to an authentication failure message.
pub fn format_codex_auth_failure(safe_message: &str, codex_auth_failure: bool) -> String {
    if codex_auth_failure {
        [
            "Ubume reported an authentication/session error.",
            "Recovery:",
            "  codex login",
            "",
            &format!("Raw error: {safe_message}"),
        ]
        .join("\n")
    } else {
        safe_message.to_string()
    }
}

/// What [`prepare_prompt_run`] decided for one turn.
#[derive(Debug, Clone)]
pub struct PreparedRun {
    pub runtime_for_turn: ResolvedRuntimeConfig,
    pub fast_cleanup_run: bool,
    pub execution_mode_decision: ExecutionModeDecision,
    pub effective_mode: Mode,
}

/// Resolves the runtime config for one turn: lifecycle overrides, the active route's model and
/// reasoning, and the execution mode. Prompts that look like edits may auto-upgrade a
/// read-only mode (unless the lifecycle disables it); clearly safe cleanup prompts run with
/// low reasoning. Codexa always runs in `suggest` mode.
pub fn prepare_prompt_run(
    runtime_config: &RuntimeConfig,
    lifecycle: &PromptRunLifecycle,
    safe_provider_prompt: &str,
    active_provider_route: &ProviderRoute,
    provider_workspace_config: &ProviderWorkspaceConfig,
    platform: Platform,
) -> PreparedRun {
    let no_override = PartialRuntimeConfig::default();
    let requested = merge_runtime_config(
        runtime_config,
        lifecycle.runtime_override.as_ref().unwrap_or(&no_override),
        platform,
    );
    let codexa = active_provider_route.provider_id == ProviderId::CodexaNative;
    let decision = if codexa {
        ExecutionModeDecision {
            mode: Mode::Suggest,
            auto_upgraded: false,
        }
    } else if lifecycle.disable_mode_auto_upgrade {
        ExecutionModeDecision {
            mode: requested.mode,
            auto_upgraded: false,
        }
    } else {
        resolve_execution_mode(requested.mode, safe_provider_prompt)
    };
    let effective_mode = decision.mode;

    // A plan is written read-only; only the approved execution may write.
    let plan_read_only =
        requested.plan_mode && lifecycle.run_intent != RunIntent::ApprovedExecution;
    let policy = if plan_read_only {
        RuntimePolicyConfig {
            sandbox_mode: SandboxMode::ReadOnly,
            ..requested.policy.clone()
        }
    } else {
        requested.policy.clone()
    };
    let mut for_turn = RuntimeConfig {
        mode: effective_mode,
        policy,
        model: active_provider_route.model_id.clone(),
        reasoning_level: active_provider_route
            .reasoning
            .clone()
            .unwrap_or_else(|| requested.reasoning_level.clone()),
        ..requested
    };
    if let Some(path) = provider_workspace_config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Openai))
        .and_then(|openai| openai.codex_command_path.clone())
        .filter(|path| !path.is_empty())
    {
        for_turn.codex_command_path = Some(path);
    }
    let mut runtime_for_turn = resolve_runtime_config(&for_turn, platform);

    let fast_cleanup_run = !codexa
        && is_clearly_safe_generated_cleanup_request(safe_provider_prompt)
        && effective_mode != Mode::Suggest
        && runtime_for_turn.policy.sandbox_mode != ResolvedSandboxMode::ReadOnly;
    if fast_cleanup_run
        && ["medium", "high", "xhigh"].contains(&runtime_for_turn.reasoning_level.as_str())
    {
        runtime_for_turn = resolve_runtime_config(
            &RuntimeConfig {
                reasoning_level: "low".to_string(),
                ..for_turn
            },
            platform,
        );
    }
    PreparedRun {
        runtime_for_turn,
        fast_cleanup_run,
        execution_mode_decision: decision,
        effective_mode,
    }
}

/// The conversation history to send with a prompt. Local, Mistral and Codexa receive the full
/// history (they compact their own context window); other providers receive the most recent
/// messages that fit the model's context. Codexa receives its raw generation output instead of
/// rendered replies.
pub fn select_provider_history(
    active_conversation: Option<&ConversationRecord>,
    route: &ProviderRoute,
    context_metadata: Option<&ModelContextMetadata>,
) -> Vec<ConversationMessage> {
    let provider = route.provider_id;
    let own_window = matches!(
        provider,
        ProviderId::Local | ProviderId::Mistral | ProviderId::CodexaNative
    );
    let messages: Vec<ConversationMessage> = active_conversation
        .map(|conversation| conversation.messages.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|message| {
            match (
                &message.generation_metadata,
                provider == ProviderId::CodexaNative,
            ) {
                (Some(metadata), true) => ConversationMessage {
                    content: metadata.raw_output.clone(),
                    ..message.clone()
                },
                _ => message.clone(),
            }
        })
        .collect();
    let stored = to_provider_conversation_history(&messages, !own_window);
    // Local models own request-window compaction so they can create a semantic checkpoint
    // before sliding old messages out. Other providers retain tail selection.
    if own_window {
        stored
    } else {
        select_conversation_context(
            &stored,
            context_metadata
                .and_then(|metadata| metadata.context_length)
                .filter(|length| *length > 0)
                .map(|length| length as f64 * 4.0),
        )
    }
}

/// Runs `finish` after the live updates just flushed have been drawn: one timer turn later
/// when something was flushed, at once otherwise.
pub fn finish_after_live_flush(
    app: &mut App,
    cx: &mut Cx<App>,
    flushed_live_updates: bool,
    finish: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) {
    if flushed_live_updates {
        cx.set_timeout(Duration::ZERO, finish);
    } else {
        finish(app, cx);
    }
}
