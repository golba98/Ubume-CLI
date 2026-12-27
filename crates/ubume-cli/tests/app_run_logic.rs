//! The pure decisions of the run hooks: `golden/cli/app_run_logic.json` replayed. The gates,
//! the run preparation, the finalization rules, the failure description and the file activity
//! merge are each run over the corpus the reference produced.

use serde::Deserialize;
use ubume_cli::app::run::prompt_gates::{
    CodexAuthInput, GateRejection, RouteReadyInput, check_codex_auth, check_image_support,
    check_route_ready, sanitize_prompts,
};
use ubume_cli::app::run::prompt_run_prep::{
    PromptRunLifecycle, RunIntent, choose_final_response, format_codex_auth_failure,
    prepare_prompt_run, select_provider_history,
};
use ubume_cli::app::run::provider_run_session::{describe_run_failure, merge_file_activity};
use ubume_cli::app::run::run_finalize::{
    parse_final_response, sanitize_response_text, should_pause_queue_after_run,
};
use ubume_core::codex::codex_auth::CodexAuthProbeResult;
use ubume_core::config::runtime_types::{
    ApprovalPolicy, PartialRuntimeConfig, PartialRuntimePolicy, RuntimeConfig, SandboxMode,
};
use ubume_core::config::settings::Mode;
use ubume_core::env::Platform;
use ubume_core::provider_launcher::types::{ProviderConfig, ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::context_metadata::ModelContextMetadata;
use ubume_core::provider_runtime::failures::ProviderFailure;
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::session::app_session::RunOutcome;
use ubume_core::session::persisted_response::PersistedFileActivity;
use ubume_core::session::types::ResponsePresentation;
use ubume_core::workspace::conversation_store::ConversationRecord;
use ubume_json::{Value, json, to_value};
use ubume_testkit::{Report, load_golden};

fn rejection(rejection: Option<GateRejection>) -> Value {
    rejection.map_or(
        Value::Null,
        |rejection| json!({ "title": rejection.title, "message": rejection.message }),
    )
}

#[derive(Deserialize)]
struct SanitizeCase {
    display: String,
    provider: String,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RouteInput {
    route_choice_required: Option<String>,
    pending_provider_id: Option<ProviderId>,
    active_provider_id: ProviderId,
    model_id: String,
    retry_delay_ms: f64,
    model_unavailable: bool,
}

#[derive(Deserialize)]
struct RouteCase {
    input: RouteInput,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageCase {
    route: ProviderRoute,
    supports_vision: Option<bool>,
    has_profile: bool,
    count: usize,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthCase {
    has_provider_override: bool,
    provider_id: ProviderId,
    backend: String,
    auth_status: CodexAuthProbeResult,
    result: Value,
}

#[derive(Deserialize)]
struct ChooseCase {
    streamed: String,
    response: String,
    plan: String,
    presentation: Option<ResponsePresentation>,
    result: Option<String>,
}

#[derive(Deserialize)]
struct AuthFailureCase {
    message: String,
    flag: bool,
    result: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParseCase {
    status: RunOutcome,
    raw: Option<String>,
    safe: Option<String>,
    parse_action_required: bool,
    content: Option<String>,
    question: Option<String>,
    presentation: Option<ResponsePresentation>,
    has_lifecycle: bool,
    pause: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FailureCase {
    message: String,
    raw_output: Option<String>,
    evidence: Option<ProviderFailure>,
    route: ProviderRoute,
    result: FailureResult,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FailureResult {
    failure: ProviderFailure,
    failure_message: String,
    codex_auth_failure: bool,
}

#[derive(Deserialize)]
struct MergeCase {
    batches: Vec<Vec<PersistedFileActivity>>,
    result: Vec<PersistedFileActivity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Override {
    mode: Option<Mode>,
    plan_mode: Option<bool>,
    policy: Option<OverridePolicy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OverridePolicy {
    sandbox_mode: Option<SandboxMode>,
    approval_policy: Option<ApprovalPolicy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrepLifecycle {
    runtime_override: Option<Override>,
    #[serde(default)]
    disable_mode_auto_upgrade: bool,
    run_intent: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrepCase {
    runtime_config: RuntimeConfig,
    lifecycle: PrepLifecycle,
    prompt: String,
    route: ProviderRoute,
    provider_config: ProviderWorkspaceConfig,
    result: Value,
}

#[derive(Deserialize)]
struct HistoryCase {
    conversation: Option<ConversationRecord>,
    route: ProviderRoute,
    metadata: Option<ModelContextMetadata>,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    sanitize_prompts: Vec<SanitizeCase>,
    route_ready: Vec<RouteCase>,
    image_support: Vec<ImageCase>,
    codex_auth: Vec<AuthCase>,
    choose_final_response: Vec<ChooseCase>,
    auth_failure: Vec<AuthFailureCase>,
    parse: Vec<ParseCase>,
    failures: Vec<FailureCase>,
    merges: Vec<MergeCase>,
    preparation: Vec<PrepCase>,
    history: Vec<HistoryCase>,
}

/// A provider as the picker lists it, with the one capability the image gate reads.
fn provider_with_vision(vision: Option<bool>) -> ProviderConfig {
    ubume_json::from_str(
        &json!({
            "id": "local",
            "displayName": "Local",
            "currentModel": "m",
            "capabilityProfile": {
                "providerId": "local", "modelId": "m", "family": null, "maxOutputTokens": null,
                "supportsStreaming": null, "supportsToolCalls": null, "supportsSystemPrompt": null,
                "supportsVision": vision, "source": "api", "confidence": "verified"
            },
            "backendType": "local-openai-compatible",
            "routeMode": "in-ubume",
            "enabled": true,
            "statusLabel": "",
            "launchCommand": null,
            "isDefault": false,
            "isActiveRoute": false,
            "routeUnavailableReason": null
        })
        .to_string(),
    )
    .expect("a provider")
}

#[test]
fn the_run_decisions_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_run_logic.json");
    let mut report = Report::default();

    for (number, case) in golden.sanitize_prompts.iter().enumerate() {
        let got = match sanitize_prompts(&case.display, &case.provider) {
            Ok(prompts) => json!({
                "safeDisplayPrompt": prompts.safe_display_prompt,
                "safeProviderPrompt": prompts.safe_provider_prompt,
            }),
            Err(reject) => rejection(Some(reject)),
        };
        report.check(|| format!("sanitize {number}"), got, case.result.clone());
    }

    for (number, case) in golden.route_ready.iter().enumerate() {
        let input = &case.input;
        let got = check_route_ready(&RouteReadyInput {
            route_choice_required: input.route_choice_required.as_deref(),
            pending_provider_id: input.pending_provider_id,
            active_provider_id: input.active_provider_id,
            model_id: &input.model_id,
            retry_delay_ms: input.retry_delay_ms,
            model_unavailable: input.model_unavailable,
        });
        report.check(
            || format!("route ready {number}"),
            rejection(got),
            case.result.clone(),
        );
    }

    for (number, case) in golden.image_support.iter().enumerate() {
        let provider = case
            .has_profile
            .then(|| provider_with_vision(case.supports_vision));
        let got = check_image_support(&case.route, provider.as_ref(), case.count);
        report.check(
            || format!("images {number}"),
            rejection(got),
            case.result.clone(),
        );
    }

    for (number, case) in golden.codex_auth.iter().enumerate() {
        let gate = check_codex_auth(&CodexAuthInput {
            has_provider_override: case.has_provider_override,
            provider_id: case.provider_id,
            backend: &case.backend,
            auth_status: &case.auth_status,
        });
        let got = json!({
            "rejection": rejection(gate.rejection),
            "warning": gate.warning,
        });
        report.check(|| format!("codex auth {number}"), got, case.result.clone());
    }

    for (number, case) in golden.choose_final_response.iter().enumerate() {
        report.check(
            || format!("final response {number}"),
            choose_final_response(
                &case.streamed,
                &case.response,
                &case.plan,
                case.presentation,
            ),
            case.result.clone(),
        );
    }
    for (number, case) in golden.auth_failure.iter().enumerate() {
        report.check(
            || format!("auth failure {number}"),
            format_codex_auth_failure(&case.message, case.flag),
            case.result.clone(),
        );
    }

    for (number, case) in golden.parse.iter().enumerate() {
        let safe = sanitize_response_text(case.raw.as_deref());
        report.check(
            || format!("sanitize response {number}"),
            safe.clone(),
            case.safe.clone(),
        );
        let parsed = parse_final_response(case.status, safe.as_deref(), case.parse_action_required);
        report.check(
            || format!("content {number}"),
            parsed.content,
            case.content.clone(),
        );
        report.check(
            || format!("question {number}"),
            parsed.question.clone(),
            case.question.clone(),
        );
        let lifecycle = case.has_lifecycle.then(|| PromptRunLifecycle {
            response_presentation: case.presentation,
            ..PromptRunLifecycle::default()
        });
        report.check(
            || format!("pause {number}"),
            should_pause_queue_after_run(
                case.status,
                parsed.question.as_deref(),
                lifecycle.as_ref(),
            ),
            case.pause,
        );
    }

    for (number, case) in golden.failures.iter().enumerate() {
        let described = describe_run_failure(
            &case.message,
            case.raw_output.as_deref(),
            case.evidence.as_ref(),
            &case.route,
        );
        report.check(
            || format!("failure {number}"),
            described.failure,
            case.result.failure.clone(),
        );
        report.check(
            || format!("failure message {number}"),
            described.failure_message,
            case.result.failure_message.clone(),
        );
        report.check(
            || format!("auth failure flag {number}"),
            described.codex_auth_failure,
            case.result.codex_auth_failure,
        );
    }

    for (number, case) in golden.merges.iter().enumerate() {
        let mut files = Vec::new();
        for batch in &case.batches {
            merge_file_activity(&mut files, batch);
        }
        let got: Vec<PersistedFileActivity> = files.into_iter().map(|(_, file)| file).collect();
        report.check(|| format!("merge {number}"), got, case.result.clone());
    }

    for (number, case) in golden.preparation.iter().enumerate() {
        let lifecycle = PromptRunLifecycle {
            runtime_override: case.lifecycle.runtime_override.as_ref().map(|over| {
                PartialRuntimeConfig {
                    mode: over.mode,
                    plan_mode: over.plan_mode,
                    policy: over.policy.as_ref().map(|policy| PartialRuntimePolicy {
                        sandbox_mode: policy.sandbox_mode,
                        approval_policy: policy.approval_policy,
                        ..PartialRuntimePolicy::default()
                    }),
                    ..PartialRuntimeConfig::default()
                }
            }),
            disable_mode_auto_upgrade: case.lifecycle.disable_mode_auto_upgrade,
            run_intent: match case.lifecycle.run_intent.as_deref() {
                Some("plan") => RunIntent::Plan,
                Some("approved-execution") => RunIntent::ApprovedExecution,
                _ => RunIntent::Normal,
            },
            ..PromptRunLifecycle::default()
        };
        let prepared = prepare_prompt_run(
            &case.runtime_config,
            &lifecycle,
            &case.prompt,
            &case.route,
            &case.provider_config,
            Platform::Linux,
        );
        let got = json!({
            "runtimeForTurn": to_value(&prepared.runtime_for_turn).expect("a configuration"),
            "fastCleanupRun": prepared.fast_cleanup_run,
            "executionModeDecision": {
                "mode": prepared.execution_mode_decision.mode.id(),
                "autoUpgraded": prepared.execution_mode_decision.auto_upgraded,
            },
            "effectiveMode": prepared.effective_mode.id(),
        });
        // The reference lowers the level of a cleanup prompt to Low; Ubume sends the level it
        // shows. Where it did, the level is that of the route, else the configuration's.
        let mut want = case.result.clone();
        let shown = case.route.reasoning.clone().unwrap_or_else(|| {
            to_value(&case.runtime_config).expect("a configuration")["reasoningLevel"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        });
        if prepared.fast_cleanup_run && ["medium", "high", "xhigh"].contains(&shown.as_str()) {
            assert_eq!(
                want["runtimeForTurn"]["reasoningLevel"], "low",
                "prepare {number}"
            );
            want["runtimeForTurn"]["reasoningLevel"] = json!(shown);
        }
        report.check(|| format!("prepare {number}"), got, want);
    }

    for (number, case) in golden.history.iter().enumerate() {
        let got = select_provider_history(
            case.conversation.as_ref(),
            &case.route,
            case.metadata.as_ref(),
        );
        report.check(
            || format!("history {number}"),
            to_value(&got).expect("a history"),
            case.result.clone(),
        );
    }

    report.finish("app_run_logic");
}
