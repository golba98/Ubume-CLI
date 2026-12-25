//! Port of `src/app/run/usePromptRun.ts`: starts provider runs for prompts.
//!
//! [`start_prompt_run`] has three phases:
//!
//! 1. **Gate.** Refuse to run (returning false) when another run or a recovery is active, the
//!    route is not ready, the prompt is empty after sanitizing, it writes outside the
//!    workspace, it carries images the route cannot accept, or Codex login is required. See
//!    `prompt_gates`. Nothing is created before every gate passes.
//! 2. **Bootstrap the turn.** Record the user message, initialize the run-lifecycle state and
//!    dispatch `SUBMIT_PROMPT_RUN`, which renders the prompt and a "starting" run event.
//! 3. **Run.** Hand off to `start_provider_run_session`, which starts the provider after the
//!    next visible frame and owns streaming and cleanup.
//!
//! The connection and selection revision captured in phase 1 travel with the run, so its
//! success or failure is recorded as evidence for exactly the model selection that was active
//! when the prompt was submitted.

use std::sync::Arc;

use ubume_core::models::model_catalog::provider_connection_key;
use ubume_core::perf::profiler;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::providers::registry::get_backend_provider;
use ubume_core::providers::types::BackendProvider;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::{ExternalCliStatus, RunEvent, TimelineEvent, UserPromptEvent};
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use ubume_json::Value;
use ubume_text::js;

use super::prompt_gates::{
    CodexAuthInput, GateRejection, RouteReadyInput, check_codex_auth, check_image_support,
    check_route_ready, check_workspace_boundary, sanitize_prompts,
};
use super::prompt_run_prep::{PromptRunLifecycle, prepare_prompt_run, select_provider_history};
use super::provider_run_session::{ProviderRunPlan, ProviderSessions, start_provider_run_session};
use crate::app::conversation::use_active_conversation::append_conversation_message;
use crate::app::state::app_state::{ActiveRunTiming, RunCapture};
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;

fn reject(app: &mut App, rejection: GateRejection) -> bool {
    app.append_event(Notice::Error, &rejection.title, &rejection.message);
    false
}

/// Checks a prompt and starts its run. Returns whether it started; a refusal is reported.
pub fn start_prompt_run(
    app: &mut App,
    cx: &mut Cx<App>,
    display_prompt: &str,
    provider_prompt: &str,
    lifecycle: PromptRunLifecycle,
) -> bool {
    if app.state.active_run_id.is_some() || app.state.recovery {
        return false;
    }

    // --- Phase 1: gates ---------------------------------------------------------------

    if app
        .state
        .selection_coordinator
        .candidate
        .as_ref()
        .is_some_and(|candidate| candidate.local().is_some())
    {
        return reject(
            app,
            GateRejection {
                title: "Local selection pending".to_string(),
                message:
                    "Finish selecting the Local backend and model, or cancel the selection before sending."
                        .to_string(),
            },
        );
    }
    let route = app.derived.active_route.clone();
    let model_connection = provider_connection_key(
        &app.services.host,
        route.provider_id,
        &app.services.workspace_root,
        app.state.provider_workspace_config.get(),
        route.local_backend,
    );
    if route.provider_id == ProviderId::Local
        && let Some(committed) = &app.state.selection_coordinator.committed_local
        && committed.route.model_id == route.model_id
        && committed.route.local_backend == route.local_backend
        && committed.connection != model_connection
    {
        return reject(
            app,
            GateRejection {
                title: "Local connection changed".to_string(),
                message: "Select the Local backend again to verify its updated endpoint or credentials before sending."
                    .to_string(),
            },
        );
    }
    let model_revision = app
        .state
        .selection_coordinator
        .revision(&model_connection, &route.model_id);
    let route_rejection = {
        let coordinator = &app.state.selection_coordinator;
        check_route_ready(&RouteReadyInput {
            route_choice_required: app.state.route_choice_required.as_deref(),
            pending_provider_id: *app.state.pending_route_provider_id.get(),
            active_provider_id: route.provider_id,
            model_id: &route.model_id,
            retry_delay_ms: coordinator.retry_delay_now(&model_connection, &route.model_id),
            model_unavailable: coordinator
                .state(&model_connection, &route.model_id)
                .is_some_and(|state| {
                    state.status == ubume_core::models::selection_coordinator::SelectedModelStatus::Unavailable
                }),
        })
    };
    if let Some(rejection) = route_rejection {
        return reject(app, rejection);
    }

    let submit_timing = lifecycle
        .submit_timing
        .unwrap_or_else(|| create_prompt_run_timing(&*app.services.clock));
    let prompts = match sanitize_prompts(display_prompt, provider_prompt) {
        Ok(prompts) => prompts,
        Err(rejection) => return reject(app, rejection),
    };
    let safe_display_prompt = prompts.safe_display_prompt;
    let safe_provider_prompt = prompts.safe_provider_prompt;

    let image_attachments = lifecycle.image_attachments.clone();
    let content_rejection = check_workspace_boundary(
        &safe_provider_prompt,
        &app.services.workspace_root,
        &app.derived.resolved_config.policy.writable_roots,
        route.provider_id,
        &app.services.host,
    )
    .or_else(|| {
        check_image_support(
            &route,
            app.derived.active_provider(),
            image_attachments.len(),
        )
    });
    if let Some(rejection) = content_rejection {
        return reject(app, rejection);
    }

    let prepared = prepare_prompt_run(
        app.derived.runtime(),
        &lifecycle,
        &safe_provider_prompt,
        &route,
        app.state.provider_workspace_config.get(),
        app.services.host.platform,
    );
    if prepared.execution_mode_decision.auto_upgraded {
        app.append_event(
            Notice::System,
            "Mode auto-upgraded",
            "This prompt looks like a file-editing request, so the run is using Auto instead of Read-only.",
        );
    }
    if prepared.fast_cleanup_run {
        app.append_event(
            Notice::System,
            "Fast cleanup path",
            "Using a low-latency cleanup profile: shallow inspection, generated artifacts only, no branch/bootstrap setup.",
        );
    }

    let backend = app.derived.runtime().provider.clone();
    let sessions = ProviderSessions::new();
    let provider: Arc<dyn BackendProvider> = match &app.services.provider_override {
        Some(provider) => Arc::clone(provider),
        None => {
            let backend_provider: Arc<dyn BackendProvider> =
                Arc::from(get_backend_provider(&backend, &app.services.host));
            app.services.registry.create_routed_provider(
                route.clone(),
                backend_provider,
                app.state.provider_workspace_config.get().clone(),
                Some(sessions.local_harness_getter()),
                Some(sessions.native_getter()),
            )
        }
    };

    let auth = check_codex_auth(&CodexAuthInput {
        has_provider_override: app.services.provider_override.is_some(),
        provider_id: route.provider_id,
        backend: &backend,
        auth_status: app.state.auth_status.get(),
    });
    if let Some(rejection) = auth.rejection {
        return reject(app, rejection);
    }
    if let Some(warning) = auth.warning {
        app.append_event(Notice::System, "Auth warning", &warning);
    }

    // --- Phase 2: bootstrap the turn --------------------------------------------------

    let turn_id = app.services.ids.create_turn_id();
    // Local Harness session reuse hashes the history, so local requests get the exact saved
    // reply text; other providers also see what earlier runs did.
    let conversation_history = lifecycle.history_override.clone().unwrap_or_else(|| {
        select_provider_history(
            app.state.active_conversation.as_ref(),
            &route,
            app.state.active_context_metadata.get().as_ref(),
        )
    });
    let user_event = UserPromptEvent {
        id: app.services.ids.create_event_id(),
        created_at: submit_timing.submit_epoch_ms,
        prompt: safe_display_prompt.clone(),
        turn_id,
    };
    for id in &lifecycle.queued_prompt_ids {
        app.state.prompt_queue.remove(id);
    }
    append_conversation_message(
        app,
        cx,
        ConversationMessage {
            generation_metadata: None,
            role: ConversationMessageRole::User,
            content: safe_display_prompt.clone(),
            activity_summary: None,
            submitted_content: Some(safe_provider_prompt.clone()),
            turn_id: Some(turn_id),
            created_at: Some(submit_timing.submit_epoch_ms),
        },
    );
    let prompt_chars = js::utf16_len(&safe_provider_prompt) as u64;
    app.state
        .conversation_chars
        .update(|count| count + prompt_chars);

    let run_id = app.services.ids.create_event_id();
    app.state.active_run_capture = Some(RunCapture {
        run_id,
        text: String::new(),
        tools: Vec::new(),
        files: Vec::new(),
        generation_metadata: None,
    });
    // A failed or canceled rollover must not reduce the next response's accounting. Each
    // provider run starts with no response text covered.
    app.state.rollover_response_chars = 0;
    profiler::start_session(&run_id.to_string());
    profiler::mark("dispatch_start");
    let fast_cleanup = prepared.fast_cleanup_run;
    profiler::set_meta("fast_cleanup", || Value::from(fast_cleanup));
    let reasoning = prepared.runtime_for_turn.reasoning_level.clone();
    profiler::set_meta("reasoning", || Value::from(reasoning));
    app.state.active_run_id = Some(run_id);
    app.state.active_turn_id = Some(turn_id);
    // Codexa answers conversationally; it never asks for structured actions.
    app.state.active_run_lifecycle = Some(if route.provider_id == ProviderId::CodexaNative {
        PromptRunLifecycle {
            parse_action_required: false,
            ..lifecycle.clone()
        }
    } else {
        lifecycle.clone()
    });
    app.state.active_run_timing = Some(ActiveRunTiming {
        run_id,
        turn_id,
        timing: submit_timing,
    });
    if app.session.latest().external_cli_status == ExternalCliStatus::Idle {
        app.dispatch(SessionAction::SetExternalCliStatus(
            ExternalCliStatus::Starting,
        ));
    }
    let run_event = RunEvent {
        summary: "Ubume is starting...".to_string(),
        ..create_run_event(
            RunEventParams {
                id: run_id,
                backend_id: backend.clone(),
                backend_label: provider.label(),
                runtime: prepared.runtime_for_turn.clone(),
                prompt: safe_provider_prompt.clone(),
                turn_id,
                started_at_ms: Some(submit_timing.submit_epoch_ms),
                approved_plan: lifecycle.approved_plan.clone(),
                response_presentation: lifecycle.response_presentation,
            },
            &*app.services.clock,
        )
    };
    app.dispatch(SessionAction::SubmitPromptRun {
        history_value: lifecycle.commit_prompt.then(|| safe_display_prompt.clone()),
        preserve_input: lifecycle.preserve_input,
        turn_id,
        run_id,
        events: vec![
            TimelineEvent::User(user_event),
            TimelineEvent::Run(Box::new(run_event)),
        ],
    });

    // --- Phase 3: run -----------------------------------------------------------------

    let project_instructions = match &app.services.project_instructions {
        ubume_core::workspace::project_instructions::ProjectInstructionsLoadResult::Loaded {
            instructions,
        } => Some(instructions.clone()),
        _ => None,
    };
    start_provider_run_session(
        app,
        cx,
        ProviderRunPlan {
            run_id,
            turn_id,
            route,
            lifecycle,
            submit_timing,
            safe_display_prompt,
            safe_provider_prompt,
            runtime_for_turn: prepared.runtime_for_turn,
            fast_cleanup_run: prepared.fast_cleanup_run,
            effective_mode: prepared.effective_mode,
            conversation_history,
            image_attachments,
            model_connection,
            model_revision,
            provider,
            sessions,
            provider_workspace_config: app.state.provider_workspace_config.get().clone(),
            project_instructions,
        },
    );
    true
}
