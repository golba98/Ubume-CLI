//! Port of `src/app/run/useRunLifecycle.ts`: ending runs and returning home. Finalizing a
//! completed or failed run, canceling the active run (prompt or shell), Esc handling,
//! quitting, copying the transcript and saving plan files.
//!
//! Only the current run can be finalized or canceled; a late provider report for an older
//! run is ignored (`is_current_run`).

use std::sync::{Arc, Mutex};

use ubume_core::perf::{profiler, render_debug};
use ubume_core::session::app_session::{FinalizeRun, RunOutcome, SessionAction};
use ubume_core::session::chat_lifecycle::{UiStateAction, is_current_run};
use ubume_core::session::persisted_response::PersistedRunStatus;
use ubume_core::session::plan_flow::{PlanFlowState, cancel_plan_feedback};
use ubume_core::session::transcript_export::{
    CLIPBOARD_NOTICE_TITLE, build_transcript_export, clipboard_notice_content,
};
use ubume_core::session::types::{
    AssistantEvent, RunStatus, Screen, ShellEvent, TimelineEvent, ToolStatus, UiState,
};
use ubume_core::shared::clipboard::{CopyToClipboardOptions, copy_to_clipboard};
use ubume_core::workspace::plan_storage::save_plan;
use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_ui::input::focus::FocusTargetId;

use super::prompt_run_prep::{PromptRunLifecycle, RunEnd};
use super::provider_run_session::{end_waiting_run, latch_to_later};
use super::run_finalize::{
    parse_final_response, sanitize_response_text, should_pause_queue_after_run,
};
use super::use_plan_flow::{replace_plan_flow, reset_plan_flow_state};
use crate::app::conversation::use_active_conversation::{
    RunResponse, capture_final, persist_run_conversation_message, save_workbench,
};
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;

/// How a run ended: an error to show, the final text (`None` keeps what was streamed), and
/// the text to save when it differs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunResult {
    /// The error to show.
    pub message: Option<String>,
    /// The final text; `None` keeps what was streamed.
    pub response: Option<String>,
    /// The text to save, when it differs.
    pub persisted_response: Option<String>,
}

/// Runs a clipboard command with text on its standard input; true when it exited with 0.
/// Tests hand one in so nothing reaches the real clipboard.
pub type ClipboardSpawn = Arc<dyn Fn(&str, &[&str], &str) -> bool + Send + Sync>;

/// Empties the composer.
pub fn reset_composer(app: &mut App, _cx: &mut Cx<App>) {
    app.dispatch(SessionAction::ResetInput);
}

/// Replaces the transcript with `seed_events` (the startup notices) and resets the composer,
/// usage totals and focus. Used by `/clear`.
pub fn reset_to_home_screen(app: &mut App, cx: &mut Cx<App>, seed_events: Vec<TimelineEvent>) {
    app.dispatch(SessionAction::ClearTranscript {
        seed_events: Some(seed_events),
    });
    app.state.conversation_chars.set(0);
    // Local token totals describe one conversation; a new one starts from zero.
    app.services.registry.local_usage().reset();
    app.state.screen.set(Screen::Main);
    reset_composer(app, cx);
    app.focus(FocusTargetId::Composer);
}

/// What a run leaves behind when it is detached.
struct Detached {
    cleanup: Option<crate::app::state::app_state::Action>,
    lifecycle: Option<PromptRunLifecycle>,
}

/// Clears the active-run refs so no further reports treat the run as current, and returns its
/// cleanup and lifecycle for the caller to finish. Focus returns to the composer only on the
/// main screen, so a run that ends while a picker or panel is open (for example during model
/// recovery) does not steal focus from it.
fn detach_active_run(app: &mut App) -> Detached {
    let detached = Detached {
        cleanup: app.state.cleanup.take(),
        lifecycle: app.state.active_run_lifecycle.take(),
    };
    app.state.active_run_timing = None;
    app.state.active_run_id = None;
    app.state.active_turn_id = None;
    if *app.state.screen.get() == Screen::Main {
        app.focus(FocusTargetId::Composer);
    }
    detached
}

/// Moves the UI state machine out of its running state after a cancel.
fn dispatch_run_ended(app: &mut App, run_id: i64, prompt_turn_id: Option<i64>) {
    if matches!(app.session.get().ui_state, UiState::ShellRunning { .. }) {
        app.dispatch(SessionAction::UiAction(UiStateAction::ShellFinished {
            shell_id: run_id,
        }));
    } else if let Some(turn_id) = prompt_turn_id {
        app.dispatch(SessionAction::UiAction(UiStateAction::RunCanceled {
            turn_id,
        }));
    }
}

fn persisted_status(status: RunStatus) -> Option<PersistedRunStatus> {
    match status {
        RunStatus::Completed => Some(PersistedRunStatus::Completed),
        RunStatus::Failed => Some(PersistedRunStatus::Failed),
        RunStatus::Canceled => Some(PersistedRunStatus::Canceled),
        RunStatus::Running => None,
    }
}

fn outcome(status: RunStatus) -> Option<RunOutcome> {
    match status {
        RunStatus::Completed => Some(RunOutcome::Completed),
        RunStatus::Failed => Some(RunOutcome::Failed),
        RunStatus::Canceled => Some(RunOutcome::Canceled),
        RunStatus::Running => None,
    }
}

/// Ends the current run: flushes its last live updates, detaches it, runs its cleanup,
/// persists the assistant message and dispatches `FINALIZE_RUN`.
///
/// Returns false (and does nothing) when `run_id` is no longer the current run, which makes
/// late provider reports harmless. A `response` of `None` tells the reducer to keep the
/// streamed text as the final answer.
pub fn finalize_prompt_run(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    turn_id: i64,
    status: RunStatus,
    result: RunResult,
) -> bool {
    let (Some(outcome), Some(persisted)) = (outcome(status), persisted_status(status)) else {
        return false;
    };
    if !is_current_run(app.state.active_run_id, run_id) {
        return false;
    }
    profiler::mark("finalize_start");

    let timing = app
        .state
        .active_run_timing
        .filter(|timing| timing.run_id == run_id)
        .map(|timing| timing.timing);
    let duration_ms = timing.map_or(0.0, |timing| {
        js::round(timing.elapsed_ms(app.services.clock.instant())).max(0.0)
    });
    render_debug::trace_event("run", "finalizeTiming", || {
        let mut fields = Object::new();
        fields.insert("runId".into(), Value::from(run_id as f64));
        fields.insert("turnId".into(), Value::from(turn_id as f64));
        fields.insert("status".into(), Value::from(status.id()));
        if let Some(timing) = timing {
            fields.insert(
                "promptSubmitEpochMs".into(),
                Value::from(timing.submit_epoch_ms),
            );
        }
        fields.insert("elapsedWallMs".into(), Value::from(duration_ms));
        fields
    });
    if app
        .state
        .final_flush
        .as_ref()
        .is_some_and(|flush| flush.run_id == run_id)
        && let Some(flush) = app.state.final_flush.take()
    {
        (flush.flush)(app, cx);
    }
    let Detached { cleanup, lifecycle } = detach_active_run(app);
    if let Some(cleanup) = cleanup {
        cleanup(app, cx);
    }

    let safe_message = result
        .message
        .as_deref()
        .filter(|message| !message.is_empty())
        .map(sanitize_terminal_output);
    let parsed = parse_final_response(
        outcome,
        sanitize_response_text(result.response.as_deref()).as_deref(),
        lifecycle
            .as_ref()
            .is_none_or(|lifecycle| lifecycle.parse_action_required),
    );

    persist_run_conversation_message(
        app,
        cx,
        run_id,
        persisted,
        RunResponse {
            rendered: parsed.content.clone(),
            complete: sanitize_response_text(result.persisted_response.as_deref()),
            error: safe_message.clone(),
        },
    );

    let ids = Arc::clone(&app.services.ids);
    let clock = Arc::clone(&app.services.clock);
    let content = parsed.content.clone();
    app.dispatch(SessionAction::FinalizeRun(FinalizeRun {
        run_id,
        turn_id,
        status: outcome,
        message: safe_message.clone(),
        response: parsed.content.clone(),
        duration_ms: Some(duration_ms),
        response_presentation: lifecycle
            .as_ref()
            .and_then(|lifecycle| lifecycle.response_presentation),
        question: if outcome == RunOutcome::Completed {
            parsed.question.clone()
        } else {
            None
        },
        assistant_factory: Box::new(move || AssistantEvent {
            id: ids.create_event_id(),
            created_at: clock.now_ms(),
            content: match &content {
                Some(text) if !js::trim(text).is_empty() => text.clone(),
                _ => String::new(),
            },
            content_chunks: Vec::new(),
            turn_id,
        }),
    }));

    if should_pause_queue_after_run(outcome, parsed.question.as_deref(), lifecycle.as_ref()) {
        app.state.prompt_queue.paused = true;
    }

    capture_final(app, cx, run_id);
    save_workbench(app, cx);
    app.bump_workbench();

    profiler::mark("finalize_done");
    let content_length = parsed.content.as_deref().map_or(0, js::utf16_len) as f64;
    profiler::set_meta("content_length", || Value::from(content_length));
    profiler::set_meta("status", || Value::from(status.id()));
    profiler::set_meta("elapsed_wall_ms", || Value::from(duration_ms));
    if let Some(session) = profiler::session() {
        profiler::persist_session(&session);
    }

    if let Some(ended) = lifecycle.and_then(|lifecycle| lifecycle.ended) {
        let end = match outcome {
            RunOutcome::Completed => RunEnd::Completed(parsed.content.unwrap_or_default()),
            RunOutcome::Failed => {
                RunEnd::Failed(safe_message.unwrap_or_else(|| "Run failed".into()))
            }
            RunOutcome::Canceled => RunEnd::Canceled,
        };
        ended(app, cx, end, turn_id, run_id);
    }
    true
}

/// Cancels the active prompt or shell run (Ctrl+C, /quit, queue edits). Returns whether there
/// was one.
///
/// Any pending tool approval is denied first. With `retain_history` the canceled turn stays in
/// the transcript (a prompt run is finalized as canceled; a shell run is marked failed).
/// Without it, the run's events are removed and the conversation records the turn as
/// canceled.
pub fn cancel_active_run(app: &mut App, cx: &mut Cx<App>, retain_history: bool) -> bool {
    let Some(run_id) = app.state.active_run_id else {
        return false;
    };
    if retain_history && end_waiting_run(app, cx) {
        return true;
    }
    if let Some(resolver) = app.state.tool_approval_resolver.take() {
        resolver(ubume_core::providers::types::ToolApprovalResult::Decision(
            ubume_core::providers::types::ToolApprovalDecision::Deny,
        ));
    }
    app.state.tool_approval.set(None);
    if *app.state.screen.get() == Screen::ToolApproval {
        app.state.screen.set(Screen::Main);
    }
    let prompt_turn_id = app.state.active_turn_id;

    let (shell_event, run_turn): (Option<ShellEvent>, Option<i64>) = {
        let events = app.session.drawn_active_events();
        let shell = events.iter().find_map(|event| match event {
            TimelineEvent::Shell(shell) if shell.id == run_id => Some(shell.clone()),
            _ => None,
        });
        let run = events.iter().find_map(|event| match event {
            TimelineEvent::Run(run) if run.id == run_id => Some(run.turn_id),
            _ => None,
        });
        (shell, run)
    };

    if retain_history && let Some(turn_id) = run_turn {
        return finalize_prompt_run(
            app,
            cx,
            run_id,
            turn_id,
            RunStatus::Canceled,
            RunResult::default(),
        );
    }

    let Detached { cleanup, lifecycle } = detach_active_run(app);
    if let Some(cleanup) = cleanup {
        cleanup(app, cx);
    }
    let ended = lifecycle.and_then(|lifecycle| lifecycle.ended);
    let notify_canceled = |app: &mut App, cx: &mut Cx<App>| {
        if let (Some(ended), Some(turn_id)) = (&ended, prompt_turn_id) {
            ended(app, cx, RunEnd::Canceled, turn_id, run_id);
        }
    };

    if retain_history {
        if let Some(shell) = shell_event {
            app.dispatch(SessionAction::FinalizeShell {
                shell_id: run_id,
                final_event: ShellEvent {
                    status: ToolStatus::Failed,
                    exit_code: Some(-1),
                    duration_ms: None,
                    ..shell
                },
            });
        } else {
            // A run event would have been finalized above, so only the prompt remains.
            app.dispatch(SessionAction::RemoveActiveRuntime {
                run_id,
                turn_id: prompt_turn_id,
            });
            notify_canceled(app, cx);
        }
    } else {
        persist_run_conversation_message(
            app,
            cx,
            run_id,
            PersistedRunStatus::Canceled,
            RunResponse::default(),
        );
        notify_canceled(app, cx);
        dispatch_run_ended(app, run_id, prompt_turn_id);
        app.dispatch(SessionAction::RemoveActiveRuntime {
            run_id,
            turn_id: prompt_turn_id,
        });
        return true;
    }

    dispatch_run_ended(app, run_id, prompt_turn_id);
    true
}

/// Esc: cancels the running turn, leaves plan feedback, cancels plan review, or dismisses a
/// transient error or question, in that order. It always pauses the prompt queue and
/// invalidates a submission in progress.
pub fn handle_cancel(app: &mut App, cx: &mut Cx<App>) {
    if app.state.submission {
        app.state.pipeline_generation += 1;
    }
    app.state.prompt_queue.paused = true;
    app.bump_workbench();
    if app.busy() {
        cancel_active_run(app, cx, true);
        return;
    }
    match app.state.plan_flow.get() {
        PlanFlowState::CollectingFeedback { .. } => {
            replace_plan_flow(app, cancel_plan_feedback);
            return;
        }
        PlanFlowState::AwaitingAction { .. } => {
            reset_plan_flow_state(app);
            app.append_event(
                Notice::System,
                "Plan review",
                "Plan review canceled. No changes were made.",
            );
            return;
        }
        _ => {}
    }
    if matches!(
        app.session.get().ui_state,
        UiState::AwaitingUserAction { .. } | UiState::Error { .. }
    ) {
        app.dispatch(SessionAction::UiAction(UiStateAction::DismissTransient {
            only_error: false,
        }));
        reset_composer(app, cx);
    }
}

/// Quits after canceling the active run and letting providers stop, the Codexa model unload
/// and the workbench save. During a conversation switch the quit waits until the switch
/// finishes.
pub fn handle_quit(app: &mut App, cx: &mut Cx<App>) {
    let quit = |app: &mut App, cx: &mut Cx<App>| {
        app.state.pipeline_generation += 1;
        app.state.prompt_queue.paused = true;
        cancel_active_run(app, cx, true);
        let unload = app
            .services
            .registry
            .codexa_native()
            .unload(Some("Ubume exiting."));
        let unloaded = latch_to_later(app, cx, &unload);
        let stopping = app.state.stopping.clone();
        stopping.then(cx, move |_, cx, ()| {
            unloaded.then(cx, |app, cx, ()| {
                save_workbench(app, cx);
                let _ = app.state.conversation_store.release();
                cx.exit(0);
            });
        });
    };
    // Let journaled file transactions and session switches finish before exiting.
    if app.state.recovery {
        app.state.pending_quit = Some(Box::new(quit));
    } else {
        quit(app, cx);
    }
}

/// Copies the transcript to the clipboard and says how it went. Nothing happens when there is
/// nothing to copy.
pub fn handle_copy(app: &mut App, cx: &mut Cx<App>) {
    let Some(exported) = build_transcript_export(app.session.drawn_static_events()) else {
        return;
    };
    let host = Arc::clone(&app.services.host);
    let stand_in = app.hooks.plan_flow.clipboard.clone();
    let terminal_attached = app.services.output.is_tty;
    let written: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&written);
    let turns = exported.turn_count;
    cx.spawn(
        "clipboard",
        move || {
            let mut write = |sequence: &str| {
                if let Ok(mut written) = sink.lock() {
                    written.push(sequence.to_string());
                }
            };
            let spawn = stand_in.as_ref().map(|spawn| {
                move |command: &str, args: &[&str], text: &str| spawn(command, args, text)
            });
            let options = CopyToClipboardOptions {
                spawn_text: spawn
                    .as_ref()
                    .map(|spawn| spawn as &dyn Fn(&str, &[&str], &str) -> bool),
                write_terminal: terminal_attached.then_some(&mut write as &mut dyn FnMut(&str)),
                ..CopyToClipboardOptions::default()
            };
            copy_to_clipboard(&exported.transcript, options, &host)
        },
        move |app, cx, result| {
            let sequences = written
                .lock()
                .map(|written| written.clone())
                .unwrap_or_default();
            for sequence in sequences {
                let _ = cx.terminal.write(&sequence);
            }
            app.append_event(
                Notice::System,
                CLIPBOARD_NOTICE_TITLE,
                &clipboard_notice_content(turns, &result),
            );
        },
    );
}

/// Saves a plan and returns its path; a failure is reported.
pub fn save_plan_file(app: &mut App, _cx: &mut Cx<App>, plan: &str) -> Option<String> {
    let path = save_plan(
        &app.services.host,
        &*app.services.clock,
        plan,
        &app.services.workspace_root,
    );
    if path.is_none() {
        app.append_event(
            Notice::Error,
            "Plan file unavailable",
            "The generated plan could not be saved.",
        );
    }
    path
}
