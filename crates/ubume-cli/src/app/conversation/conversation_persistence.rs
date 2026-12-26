//! Port of `src/app/conversation/conversationPersistence.ts`: the small persistence helpers
//! the conversation, run and workbench hooks share. Saving a conversation record, ending a
//! conversation switch, and resetting or restoring the per-conversation scratch state.

use ubume_core::session::workbench_snapshot::{FileAttachment, WorkbenchSnapshot};
use ubume_core::workspace::conversation_store::ConversationRecord;

use std::sync::Arc;

use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

/// How a save that fails is reported and remembered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SaveOptions {
    /// The title of the notice.
    pub title: &'static str,
    /// Says the same failure only once.
    pub deduplicate: bool,
    /// Keeps the failure, which stops conversations from being switched.
    pub remember_error: bool,
    /// Forgets an earlier failure when this save succeeds.
    pub clear_on_success: bool,
    /// The record already has the state of the workbench.
    pub session_is_current: bool,
}

/// The workbench as the active conversation saves it: the transcript, the composer, the plan,
/// the registries of attachments, the queue and the file checkpoints. The reference builds it
/// during render from the latest session and the refs; the plan is the one last drawn.
pub fn build_workbench_snapshot(app: &App) -> WorkbenchSnapshot {
    let session = app.session.latest();
    let state = &app.state;
    let mut events = session.static_events.clone();
    events.extend(session.active_events.iter().cloned());
    let pastes: Vec<_> = state
        .pasted_contents
        .iter()
        .map(|(chip, texts)| (chip.clone(), texts.clone()))
        .collect();
    let images: Vec<_> = state
        .image_attachments
        .iter()
        .map(|(chip, image)| (chip.clone(), image.clone()))
        .collect();
    WorkbenchSnapshot {
        version: 1,
        events,
        ui_state: session.ui_state.clone(),
        plan: state.plan_flow.get().clone(),
        draft: session.input_value.clone(),
        cursor: session.cursor as u64,
        history: session.history.clone(),
        pastes,
        images,
        files: state.file_attachments.clone(),
        queue: state.prompt_queue.items.clone(),
        checkpoints: state.checkpoints.clone(),
        restored_file_boundary: state.restored_file_boundary.clone(),
        unknown: Default::default(),
    }
}

/// Saves a conversation with the current workbench snapshot. A save error is reported under
/// `options.title`; `deduplicate` suppresses repeating the same error, `remember_error`
/// records it in `last_save_error` (which blocks conversation switches), and
/// `clear_on_success` clears it again.
pub fn save_conversation_record(app: &mut App, next: ConversationRecord, options: SaveOptions) {
    let session = if options.session_is_current {
        next.session.clone()
    } else {
        Some(build_workbench_snapshot(app))
    };
    let record = ConversationRecord { session, ..next };
    match app.state.conversation_store.save(&record) {
        Ok(()) => {
            if options.clear_on_success {
                app.state.last_save_error = None;
            }
        }
        Err(error) => {
            let message = error.message().to_string();
            if !options.deduplicate || app.state.last_save_error.as_deref() != Some(&message) {
                app.append_event(Notice::Error, options.title, &message);
            }
            if options.remember_error {
                app.state.last_save_error = Some(message);
            }
        }
    }
}

/// Ends a conversation switch, `/clear` or a rewind: releases `recovery`, refreshes the
/// workbench, and runs a quit requested while it was active.
pub fn finish_recovery(app: &mut App, cx: &mut Cx<App>) {
    app.state.recovery = false;
    app.bump_workbench();
    if let Some(quit) = app.state.pending_quit.take() {
        quit(app, cx);
    }
}

/// Empties the queue and the checkpoints, for another conversation.
pub fn reset_conversation_scratch_state(app: &mut App) {
    app.state.prompt_queue.restore(Vec::new());
    app.state.checkpoints = Vec::new();
    app.state.restored_file_boundary = None;
}

/// Restores pastes, attachments, checkpoints and the queue saved with a conversation.
pub(super) fn restore_conversation_scratch_state(app: &mut App, saved: Option<&WorkbenchSnapshot>) {
    let state = &mut app.state;
    state.pasted_contents = saved
        .map(|saved| saved.pastes.iter().cloned().collect())
        .unwrap_or_default();
    state.image_attachments = saved
        .map(|saved| saved.images.iter().cloned().collect())
        .unwrap_or_default();
    state.file_attachments = dedupe_files(saved.map(|saved| saved.files.as_slice()).unwrap_or(&[]));
    state.checkpoints = saved
        .map(|saved| saved.checkpoints.clone())
        .unwrap_or_default();
    state.restored_file_boundary = saved.and_then(|saved| saved.restored_file_boundary.clone());
    state
        .prompt_queue
        .restore(saved.map(|saved| saved.queue.clone()).unwrap_or_default());
}

/// The attachments as a map keeps them: a chip listed twice holds its last value, in the
/// position of its first.
fn dedupe_files(files: &[(String, FileAttachment)]) -> Vec<(String, FileAttachment)> {
    let mut kept: Vec<(String, FileAttachment)> = Vec::new();
    for (chip, file) in files {
        match kept.iter_mut().find(|(known, _)| known == chip) {
            Some(entry) => entry.1 = file.clone(),
            None => kept.push((chip.clone(), file.clone())),
        }
    }
    kept
}

/// Closes a Local harness session once everything already stopping has stopped, and makes
/// `stopping` known only after that. Closing waits for the harness, so it runs on a thread of
/// its own. A session that cannot be closed is already gone as far as the user can tell.
pub(super) fn close_harness_after_stopping(
    app: &mut App,
    cx: &mut Cx<App>,
    session_id: Option<String>,
) {
    let previous = app.state.stopping.clone();
    let closed: Later<App, ()> = Later::new();
    app.state.stopping = closed.clone();
    let harness = Arc::clone(app.services.registry.local_harness());
    previous.then(cx, move |_, cx, ()| {
        match session_id.filter(|id| !id.is_empty()) {
            Some(id) => cx.spawn(
                "local-harness-close",
                move || {
                    let _ = harness.close_local_harness_session(Some(&id));
                },
                move |_, cx, ()| closed.settle(cx, ()),
            ),
            None => closed.settle(cx, ()),
        }
    });
}
