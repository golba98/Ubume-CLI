//! Port of `src/app/input/useWorkbenchActions.ts`: the prompt queue, `/send-now`,
//! external-editor drafts, rewinding to a checkpoint, confirming outside-workspace file
//! imports, and the redraw key. (The interrupt keys are in
//! [`use_interrupt_keys`](super::use_interrupt_keys).)

use std::path::Path;
use std::sync::Arc;

use ubume_core::config::settings::Mode;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::plan_flow::{
    PlanFlowState, create_initial_plan_flow_state, start_plan_generation,
};
use ubume_core::session::prompt_queue::queued_prompt;
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::Screen;
use ubume_core::session::workbench_snapshot::{events_before_turn, restored_events};
use ubume_core::terminal::external_editor::{edit_external_prompt, editor_command, editor_setting};
use ubume_core::workspace::app_data::resolve_ubume_attachment_dir;
use ubume_core::workspace::attachments::{
    ImportedPath, import_external_file, rewrite_prompt_with_imported_paths,
};
use ubume_core::workspace::checkpoints::{
    CheckpointStore, FileBoundary, FileCheckpoint, RestoreOperation, assert_file_recovery_ready,
};
use ubume_core::workspace::conversation_store::{ConversationMessageRole, ConversationRoute};
use ubume_core::workspace::ownership::acquire_ownership;
use ubume_core::workspace::workspace_files::expand_file_attachments;
use ubume_text::js;
use ubume_ui::input::pasted_content::{
    assert_attached_content, expand_pasted_content, select_image_attachments,
};
use ubume_ui::panels::workbench_panel::{QueueAction, RecoveryMode, WorkbenchView};

use crate::app::conversation::conversation_persistence::{
    finish_recovery, reset_conversation_scratch_state,
};
use crate::app::conversation::use_active_conversation::save_workbench;
use crate::app::input::submit_steps::SubmitContext;
use crate::app::run::prompt_gates::{SanitizedPrompts, check_workspace_boundary, sanitize_prompts};
use crate::app::run::prompt_run_prep::PromptRunLifecycle;
use crate::app::run::use_plan_flow::run_plan_generation;
use crate::app::run::use_prompt_run::start_prompt_run;
use crate::app::run::use_run_lifecycle::{cancel_active_run, reset_composer};
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

/// Opens the workbench panel on a view (`/queue`, `/transcript`, `/diff`, `/rewind`).
pub fn open_workbench(app: &mut App, _cx: &mut Cx<App>, view: WorkbenchView) {
    app.state.workbench_view.set(view);
    app.state.screen.set(Screen::WorkbenchPanel);
}

// ─── Prompt queue ─────────────────────────────────────────────────────────────────────────

/// Moves a queued prompt back into an empty composer for editing. Editing uses the immutable
/// expanded file context; image chips are re-attached so a later submission cannot silently
/// lose the queued images. Returns false when the composer already holds a draft.
fn edit_queued_prompt(app: &mut App, id: &str) -> bool {
    if !js::trim(&app.session.latest().input_value).is_empty() {
        app.append_event(
            Notice::System,
            "Draft retained",
            "Clear or submit the current draft before editing a queued instruction.",
        );
        return false;
    }
    let Some(item) = app
        .state
        .prompt_queue
        .items
        .iter()
        .find(|queued| queued.id == id)
        .cloned()
    else {
        return true;
    };
    let mut draft = item.submitted.clone();
    for (token, image) in &app.state.image_attachments {
        if item
            .images
            .iter()
            .any(|attachment| attachment.path == image.path)
        {
            draft = draft.replace(token.as_str(), "");
        }
    }
    let now = app.services.clock.now_ms();
    let mut parts = vec![draft];
    for image in &item.images {
        let token = app
            .screen
            .composer
            .token_ids(now)
            .create_image_attachment_token(image);
        app.state
            .image_attachments
            .insert(token.clone(), image.clone());
        parts.push(token);
    }
    app.dispatch(SessionAction::SetInput {
        value: parts.join("\n"),
        cursor: None,
    });
    app.state.prompt_queue.remove(id);
    app.state.screen.set(Screen::Main);
    true
}

/// Applies a queue action to the queue. Returns false when the action was refused and nothing
/// changed that needs saving: editing a queued prompt while a draft is in the composer.
pub fn change_queue(app: &mut App, action: QueueAction, id: Option<&str>) -> bool {
    let id = id.filter(|id| !id.is_empty());
    match action {
        QueueAction::Pause => app.state.prompt_queue.paused = !app.state.prompt_queue.paused,
        QueueAction::Continue => app.state.prompt_queue.paused = false,
        QueueAction::Remove => {
            if let Some(id) = id {
                app.state.prompt_queue.remove(id);
            }
        }
        QueueAction::Up | QueueAction::Down => {
            if let Some(id) = id {
                let direction = if action == QueueAction::Up { -1 } else { 1 };
                app.state.prompt_queue.move_by(id, direction);
            }
        }
        QueueAction::Edit => {
            if let Some(id) = id
                && !edit_queued_prompt(app, id)
            {
                return false;
            }
        }
    }
    true
}

/// Changes the prompt queue, then saves the workbench and tells it the queue changed.
pub fn handle_queue_action(app: &mut App, cx: &mut Cx<App>, action: QueueAction, id: Option<&str>) {
    if change_queue(app, action, id) {
        save_workbench(app, cx);
        app.bump_workbench();
    }
}

/// Ctrl+L: draws the whole screen again, with the transcript written afresh.
pub fn handle_redraw(app: &mut App, _cx: &mut Cx<App>) {
    app.repaint();
}

// ─── External editor ──────────────────────────────────────────────────────────────────────

/// Edits the draft (with attachments expanded) in the user's editor, which takes the terminal
/// while it runs. The submission guard is held meanwhile; the screen is drawn afresh after.
pub fn handle_external_editor(app: &mut App, cx: &mut Cx<App>) {
    if app.state.submission {
        return;
    }
    app.state.submission = true;
    let expanded = expand_pasted_content(
        &app.session.latest().input_value,
        &app.state.pasted_contents,
    );
    let files = app.state.file_attachments.clone();
    let root = app.services.workspace_root.clone();
    let flavor = app.services.host.flavor();
    cx.spawn(
        "expand-attachments",
        move || expand_file_attachments(&expanded, &files, &root, flavor),
        |app, cx, text| match text {
            Ok(text) => open_editor(app, cx, text),
            Err(message) => editor_finished(app, cx, Err(message)),
        },
    );
}

/// Lends the terminal to the editor on `text`.
fn open_editor(app: &mut App, cx: &mut Cx<App>, text: String) {
    // A setting that names no editor fails before the terminal is taken.
    if let Err(message) = editor_command(&editor_setting(&app.services.host.env)) {
        editor_finished(app, cx, Err(message));
        return;
    }
    let host = Arc::clone(&app.services.host);
    let lent = cx.lend_terminal(
        "external-editor",
        move || {
            // The terminal is lent already, so there is nothing more to suspend.
            let mut suspend = |action: &mut dyn FnMut() -> Result<(), String>| action();
            edit_external_prompt(&text, &mut suspend, &host.env, &host)
        },
        editor_finished,
    );
    if let Err(error) = lent {
        editor_finished(app, cx, Err(error.to_string()));
    }
}

/// What follows the editor, however it went: the draft or the error, then a fresh screen.
fn editor_finished(app: &mut App, cx: &mut Cx<App>, edited: Result<String, String>) {
    match edited {
        Ok(value) => app.dispatch(SessionAction::SetInput {
            value,
            cursor: None,
        }),
        Err(message) => app.append_event(Notice::Error, "External editor", &message),
    }
    app.state.submission = false;
    handle_redraw(app, cx);
}

// ─── /send-now ────────────────────────────────────────────────────────────────────────────

/// Queues the composer draft (unless it is a command) with its attachments expanded. `done`
/// gets what went wrong, if anything.
fn queue_draft_for_send_now(
    app: &mut App,
    cx: &mut Cx<App>,
    done: impl FnOnce(&mut App, &mut Cx<App>, Result<(), String>) + 'static,
) {
    let draft = js::trim(&app.session.latest().input_value).to_string();
    if draft.is_empty() || draft.starts_with('/') {
        done(app, cx, Ok(()));
        return;
    }
    let files: indexmap::IndexMap<String, ()> = app
        .state
        .file_attachments
        .iter()
        .map(|(token, _)| (token.clone(), ()))
        .collect();
    if let Err(message) = assert_attached_content(
        &draft,
        &app.state.pasted_contents,
        &app.state.image_attachments,
        &files,
    ) {
        done(app, cx, Err(message));
        return;
    }
    let expanded = expand_pasted_content(&draft, &app.state.pasted_contents);
    let registry = app.state.file_attachments.clone();
    let root = app.services.workspace_root.clone();
    let flavor = app.services.host.flavor();
    cx.spawn(
        "expand-attachments",
        move || expand_file_attachments(&expanded, &registry, &root, flavor),
        move |app, cx, submitted| {
            let submitted = match submitted {
                Ok(text) => text,
                Err(message) => return done(app, cx, Err(message)),
            };
            let images = select_image_attachments(&draft, &app.state.image_attachments);
            for image in &images {
                if !Path::new(&image.path).exists() {
                    let message = format!("Image attachment is missing: {}", image.name);
                    return done(app, cx, Err(message));
                }
            }
            let item = queued_prompt(&draft, &submitted, &images, &*app.services.clock);
            app.state.prompt_queue.push(item);
            reset_composer(app, cx);
            done(app, cx, Ok(()));
        },
    );
}

/// What `/send-now` was pressed with. A setting changed while the draft is expanded or the old
/// run stops does not alter the batch under way.
struct SendNow {
    generation: u64,
    provider: ProviderId,
    writable_roots: Vec<String>,
    /// The mode to plan for, when the batch goes to plan generation.
    plan_for: Option<Mode>,
}

/// `/send-now`: delivers the draft and every queued prompt to the model now.
///
/// Providers that support steering receive them mid-run. Otherwise the active run is canceled
/// and the batch starts as one merged prompt. Queued items are removed only once they were
/// actually delivered.
pub fn handle_send_now(app: &mut App, cx: &mut Cx<App>) {
    let blocked = app.state.submission
        || app.state.recovery
        || !matches!(app.state.plan_flow.get(), PlanFlowState::Idle)
        || *app.state.screen.get() == Screen::ToolApproval;
    if blocked {
        return;
    }
    app.state.submission = true;
    let provider = app.derived.active_route.provider_id;
    let runtime = app.derived.runtime();
    let pressed = SendNow {
        generation: app.state.pipeline_generation,
        provider,
        writable_roots: app.derived.resolved_config.policy.writable_roots.clone(),
        plan_for: (runtime.plan_mode && provider != ProviderId::CodexaNative)
            .then_some(runtime.mode),
    };
    queue_draft_for_send_now(app, cx, move |app, cx, queued| match queued {
        Err(message) => send_now_finished(app, cx, Some(message)),
        Ok(()) => deliver_queue(app, cx, pressed),
    });
}

/// Hands the queue to the run under way, or restarts with it. The merged batch passes the same
/// prompt gates as a typed prompt first; a refusal leaves the queue as it was. In plan mode the
/// batch goes to plan generation and is never steered into a running turn.
fn deliver_queue(app: &mut App, cx: &mut Cx<App>, pressed: SendNow) {
    if app.state.prompt_queue.items.is_empty() {
        send_now_finished(app, cx, None);
        return;
    }
    let batch = app.state.prompt_queue.items.clone();
    let merged_display = batch
        .iter()
        .map(|item| item.display.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let merged_submitted = batch
        .iter()
        .map(|item| item.submitted.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let sanitized = match sanitize_prompts(&merged_display, &merged_submitted) {
        Ok(sanitized) => sanitized,
        Err(rejection) => {
            app.append_event(Notice::Error, &rejection.title, &rejection.message);
            send_now_finished(app, cx, None);
            return;
        }
    };
    if let Some(rejection) = check_workspace_boundary(
        &sanitized.safe_provider_prompt,
        &app.services.workspace_root,
        &pressed.writable_roots,
        pressed.provider,
        &app.services.host,
    ) {
        app.append_event(Notice::Error, &rejection.title, &rejection.message);
        send_now_finished(app, cx, None);
        return;
    }
    let steer = if pressed.plan_for.is_some() {
        None
    } else {
        app.state
            .run_control
            .as_ref()
            .and_then(|control| control.steer.clone())
    };
    let Some(steer) = steer else {
        restart_with_queue(app, cx, batch, sanitized, pressed);
        return;
    };
    let text = sanitized.safe_provider_prompt.clone();
    cx.spawn(
        "steer",
        move || steer(&text),
        move |app, cx, steered| {
            if steered {
                for item in &batch {
                    app.state.prompt_queue.remove(&item.id);
                }
                send_now_finished(app, cx, None);
            } else {
                restart_with_queue(app, cx, batch, sanitized, pressed);
            }
        },
    );
}

/// Cancels the active run and starts the batch as one merged prompt (or as plan generation).
fn restart_with_queue(
    app: &mut App,
    cx: &mut Cx<App>,
    batch: Vec<ubume_core::session::prompt_queue::QueuedPrompt>,
    sanitized: SanitizedPrompts,
    pressed: SendNow,
) {
    app.state.prompt_queue.paused = true;
    cancel_active_run(app, cx, true);
    let stopping = app.state.stopping.clone();
    stopping.then(cx, move |app, cx, ()| {
        if pressed.generation != app.state.pipeline_generation {
            send_now_finished(app, cx, None);
            return;
        }
        let images: Vec<_> = batch
            .iter()
            .flat_map(|item| item.images.iter().cloned())
            .collect();
        let merged = queued_prompt(
            &sanitized.safe_display_prompt,
            &sanitized.safe_provider_prompt,
            &images,
            &*app.services.clock,
        );
        let lifecycle = PromptRunLifecycle {
            commit_prompt: true,
            preserve_input: true,
            queued_prompt_ids: batch.iter().map(|item| item.id.clone()).collect(),
            image_attachments: merged.images.clone(),
            ..PromptRunLifecycle::default()
        };
        let started = if let Some(mode) = pressed.plan_for {
            let next = start_plan_generation(&merged.submitted, mode);
            app.state.plan_flow.set(next.clone());
            run_plan_generation(app, cx, next, &merged.display, lifecycle)
        } else {
            start_prompt_run(app, cx, &merged.display, &merged.submitted, lifecycle)
        };
        if started {
            for item in &batch {
                app.state.prompt_queue.remove(&item.id);
            }
        }
        send_now_finished(app, cx, None);
    });
}

/// What ends `/send-now`, however it went.
fn send_now_finished(app: &mut App, cx: &mut Cx<App>, failure: Option<String>) {
    if let Some(message) = failure {
        app.append_event(Notice::Error, "Send now failed", &message);
    }
    app.state.submission = false;
    save_workbench(app, cx);
    app.bump_workbench();
}

// ─── Rewind ───────────────────────────────────────────────────────────────────────────────

/// Goes back to a checkpoint, for callers that have no use for the outcome. The workbench
/// panel shows a failure itself and needs [`rewind`].
pub fn handle_rewind(
    app: &mut App,
    cx: &mut Cx<App>,
    checkpoint: FileCheckpoint,
    mode: RecoveryMode,
    operations: Vec<RestoreOperation>,
) {
    rewind(app, cx, checkpoint, mode, operations);
}

/// Rewinds to `checkpoint`. Depending on `mode` it restores the selected file edits, branches
/// the conversation at that turn (the original conversation is kept as the branch's parent),
/// or both. The outcome is an error when an operation is running or there is no conversation,
/// and the workbench panel shows it.
pub fn rewind(
    app: &mut App,
    cx: &mut Cx<App>,
    checkpoint: FileCheckpoint,
    mode: RecoveryMode,
    operations: Vec<RestoreOperation>,
) -> Later<App, Result<(), String>> {
    if app.state.active_run_id.is_some() || app.state.submission {
        return Later::settled(Err(
            "Stop the current operation before rewinding.".to_string()
        ));
    }
    if app.state.active_conversation.is_none() {
        return Later::settled(Err("No conversation to rewind.".to_string()));
    }
    app.state.recovery = true;
    let outcome = Later::new();
    let settle = outcome.clone();
    let stopping = app.state.stopping.clone();
    stopping.then(cx, move |app, cx, ()| {
        begin_rewind(app, cx, checkpoint, mode, operations, settle);
    });
    outcome
}

/// The rewind once the last run has stopped: takes the workspace, then restores and branches.
fn begin_rewind(
    app: &mut App,
    cx: &mut Cx<App>,
    checkpoint: FileCheckpoint,
    mode: RecoveryMode,
    operations: Vec<RestoreOperation>,
    outcome: Later<App, Result<(), String>>,
) {
    let host = Arc::clone(&app.services.host);
    let workspace = app.services.workspace_root.clone();
    let lease = match acquire_ownership(&host, &workspace, "execution", &*app.services.clock) {
        Ok(lease) => lease,
        Err(error) => {
            return end_rewind(app, cx, None, Err(error.message().to_string()), outcome);
        }
    };
    if let Err(message) = assert_file_recovery_ready(&host, &workspace, None) {
        return end_rewind(app, cx, Some(lease), Err(message), outcome);
    }
    save_workbench(app, cx);
    if mode == RecoveryMode::Conversation {
        let result = branch_conversation(app, cx, &checkpoint);
        return end_rewind(app, cx, Some(lease), result, outcome);
    }
    let Some(id) = app
        .state
        .active_conversation
        .as_ref()
        .map(|record| record.metadata.id.clone())
    else {
        return end_rewind(
            app,
            cx,
            Some(lease),
            Err("No conversation to rewind.".to_string()),
            outcome,
        );
    };
    cx.spawn(
        "restore-files",
        move || -> Result<FileBoundary, String> {
            let store = CheckpointStore::new(&host, &workspace, &id, None)?;
            store.restore(&operations)?;
            store.capture()
        },
        move |app, cx, restored| {
            let boundary = match restored {
                Ok(boundary) => boundary,
                Err(message) => return end_rewind(app, cx, Some(lease), Err(message), outcome),
            };
            app.state.restored_file_boundary = Some(boundary);
            // Old file chains describe a workspace that has now been superseded.
            for point in &mut app.state.checkpoints {
                point.recovery_invalidated = Some(true);
            }
            app.append_event(
                Notice::System,
                "File recovery",
                "Restored supported file edits. Earlier checkpoints remain available for conversation rewind.",
            );
            let result = if mode == RecoveryMode::Files {
                save_workbench(app, cx);
                Ok(())
            } else {
                branch_conversation(app, cx, &checkpoint)
            };
            end_rewind(app, cx, Some(lease), result, outcome);
        },
    );
}

/// Branches the conversation at the checkpoint: the branch keeps the messages before it, the
/// rewound prompt returns to the composer for editing, and the transcript is what it was
/// before that turn.
fn branch_conversation(
    app: &mut App,
    cx: &mut Cx<App>,
    checkpoint: &FileCheckpoint,
) -> Result<(), String> {
    let Some(current) = app.state.active_conversation.clone() else {
        return Err("No conversation to rewind.".to_string());
    };
    let session = app.session.latest();
    let branch_events: Vec<_> = session
        .static_events
        .iter()
        .chain(&session.active_events)
        .cloned()
        .collect();
    let route = ConversationRoute {
        provider_id: current.metadata.provider_id.clone(),
        model_id: current.metadata.model_id.clone(),
        backend_kind: current.metadata.backend_kind.clone(),
        reasoning: current.metadata.reasoning.clone(),
        local_backend: current.metadata.local_backend,
    };
    let mut branch = app.state.conversation_store.create_conversation(route)?;
    let count = usize::try_from(checkpoint.message_count).unwrap_or(usize::MAX);
    branch.messages = current.messages.iter().take(count).cloned().collect();
    branch.metadata.parent_conversation_id = Some(current.metadata.id.clone());
    branch.metadata.parent_checkpoint_id = Some(checkpoint.id.clone());
    // The rewound prompt returns to the composer for editing.
    let rewound = current
        .messages
        .get(count)
        .and_then(|message| message.submitted_content.clone())
        .unwrap_or_else(|| checkpoint.prompt.clone());
    let history: Vec<String> = branch
        .messages
        .iter()
        .filter(|message| message.role == ConversationMessageRole::User)
        .map(|message| message.content.clone())
        .rev()
        .collect();
    app.begin_transcript_replacement("user:rewind");
    app.state.active_conversation = Some(branch);
    app.state.pipeline_generation += 1;
    reset_conversation_scratch_state(app);
    app.state.plan_flow.set(create_initial_plan_flow_state());
    app.dispatch(SessionAction::RestoreSession {
        events: restored_events(&events_before_turn(&branch_events, checkpoint.turn_id)),
        cursor: js::utf16_len(&rewound),
        value: rewound,
        history,
        ui_state: None,
    });
    save_workbench(app, cx);
    Ok(())
}

/// What ends a rewind, however it went: the workspace is given back and the recovery ends.
fn end_rewind(
    app: &mut App,
    cx: &mut Cx<App>,
    lease: Option<ubume_core::workspace::ownership::OwnershipLease>,
    result: Result<(), String>,
    outcome: Later<App, Result<(), String>>,
) {
    if let Some(mut lease) = lease {
        // A lease that cannot be released again is the owner's to clean up.
        let _ = lease.release();
    }
    finish_recovery(app, cx);
    outcome.settle(cx, result);
}

// ─── Outside-workspace imports ────────────────────────────────────────────────────────────

/// Copies the outside-workspace files the prompt mentions into the attachments folder,
/// rewrites the prompt to point at the copies, and runs it. Files that fail to import are
/// reported and left as written.
pub fn handle_import_confirm(app: &mut App, cx: &mut Cx<App>) {
    let Some(pending) = app.state.pending_import.get().clone() else {
        return;
    };
    let flavor = app.services.host.flavor();
    let files = pending.files.clone();
    let dir = pending.attachments_dir.clone();
    cx.spawn(
        "import-files",
        move || {
            files
                .iter()
                .map(|file| import_external_file(&file.src_path, &dir, flavor))
                .collect::<Vec<_>>()
        },
        move |app, cx, imported| {
            let mut replacements = Vec::new();
            for (file, result) in pending.files.iter().zip(imported) {
                match result {
                    Ok(Some(dest)) => replacements.push(ImportedPath {
                        raw_path: file.raw_path.clone(),
                        replacement_path: dest,
                    }),
                    Ok(None) => {}
                    Err(message) => app.append_event(
                        Notice::Error,
                        "Import failed",
                        &format!(
                            "Could not import {}: {message}",
                            flavor.basename(&file.src_path, None)
                        ),
                    ),
                }
            }
            let rewritten =
                rewrite_prompt_with_imported_paths(&pending.provider_prompt, &replacements);
            app.state.pending_import.set(None);
            app.state.screen.set(Screen::Main);
            let timing = create_prompt_run_timing(&*app.services.clock);
            let context = SubmitContext::capture(app);
            if context.plan_mode && !context.codexa {
                let next = start_plan_generation(&rewritten, context.mode);
                app.state.plan_flow.set(next.clone());
                run_plan_generation(
                    app,
                    cx,
                    next,
                    &pending.prompt,
                    PromptRunLifecycle {
                        submit_timing: Some(timing),
                        commit_prompt: true,
                        ..PromptRunLifecycle::default()
                    },
                );
                return;
            }
            start_prompt_run(
                app,
                cx,
                &pending.prompt,
                &rewritten,
                PromptRunLifecycle {
                    submit_timing: Some(timing),
                    commit_prompt: true,
                    ..PromptRunLifecycle::default()
                },
            );
        },
    );
}

/// Returns the prompt to the composer without importing anything.
pub fn handle_import_cancel(app: &mut App, _cx: &mut Cx<App>) {
    let Some(pending) = app.state.pending_import.get().clone() else {
        return;
    };
    app.dispatch(SessionAction::SetInput {
        cursor: Some(js::utf16_len(&pending.prompt) as i64),
        value: pending.prompt,
    });
    app.state.pending_import.set(None);
    app.state.screen.set(Screen::Main);
}

/// The directory attachments go to, for the composer's image paste and the import.
pub fn attachments_dir(app: &App) -> String {
    resolve_ubume_attachment_dir(
        &app.services.host,
        &app.services.workspace_root,
        &app.derived.runtime().policy.attachment_dir,
    )
}
