//! Port of `src/app/conversation/useActiveConversation.ts`: the active conversation record
//! and its persistence.
//!
//! - A conversation is created by its first sent prompt ([`append_conversation_message`]).
//!   Autosave never creates one, so a draft alone does not become a `/resume` entry.
//! - Autosave runs 300 ms after composer or workbench changes, every second while a run is
//!   busy, once when a run ends, and when the application ends.
//! - [`capture_final`] finishes a run's file checkpoint once the provider process has stopped,
//!   and closes a Local harness session whose close was deferred while the run used it.
//!
//! Effects are declared in the order they ran in the original hook.

use std::sync::Arc;
use std::time::Duration;

use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::session::persisted_response::PersistedRunStatus;
use ubume_core::workspace::checkpoints::{FileBoundary, FileCheckpoint};
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationRecord, ConversationRoute,
};
use ubume_core::workspace::ownership::OwnershipLease;

use super::conversation_metadata::{build_run_assistant_message, with_route_metadata};
use super::conversation_persistence::{
    SaveOptions, build_workbench_snapshot, save_conversation_record,
};
use crate::app::state::app_state::ActiveCheckpoint;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::later::Later;
use ubume_core::session::workbench_snapshot::WorkbenchSnapshot;

/// How long after a change of the composer or the workbench the conversation is saved.
const AUTOSAVE_DEBOUNCE_MS: u64 = 300;
/// How often the conversation is saved while a run is busy.
const BUSY_AUTOSAVE_INTERVAL_MS: u64 = 1000;

/// Options shared by every save of the active conversation.
const ACTIVE_SAVE_OPTIONS: SaveOptions = SaveOptions {
    title: "Session save failed",
    deduplicate: true,
    remember_error: true,
    clear_on_success: true,
    session_is_current: true,
};

/// What makes the reference's `saveWorkbench` a different function: the route (and what the
/// route is worked out from), and the store.
type RouteKey = (u64, String, u64, String, u64, u64);

/// What the debounced save depends on.
type DebounceKey = (String, usize, u64, u64, RouteKey);

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ActiveConversationHook {
    debounce: Effect<DebounceKey>,
    debounce_timer: Option<TimerId>,
    busy: Effect<(bool, RouteKey)>,
    interval: Option<TimerId>,
}

impl ActiveConversationHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// What a finished run leaves to save: the text shown, the whole text, and why it failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunResponse {
    pub rendered: Option<String>,
    pub complete: Option<String>,
    pub error: Option<String>,
}

fn route_key(app: &App) -> RouteKey {
    let runtime = app.derived.runtime();
    (
        app.state.conversation_route_override.version(),
        runtime.model.clone(),
        app.state.provider_workspace_config.version(),
        runtime.reasoning_level.clone(),
        app.state.registry_nonce.version(),
        app.state.selection_coordinator.snapshot(),
    )
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    let key = route_key(app);
    let session = app.session.get();
    let debounce = (
        session.input_value.clone(),
        session.cursor,
        *app.state.workbench_version.get(),
        app.state.plan_flow.version(),
        key.clone(),
    );
    if app.hooks.active_conversation.debounce.due(debounce) {
        cx.clear_timer_in(&mut app.hooks.active_conversation.debounce_timer);
        let timer = cx.set_timeout(Duration::from_millis(AUTOSAVE_DEBOUNCE_MS), save_workbench);
        app.hooks.active_conversation.debounce_timer = Some(timer);
    }
    let busy = app.busy();
    if app.hooks.active_conversation.busy.due((busy, key)) {
        cx.clear_timer_in(&mut app.hooks.active_conversation.interval);
        if busy {
            let timer = cx.set_interval(
                Duration::from_millis(BUSY_AUTOSAVE_INTERVAL_MS),
                save_workbench,
            );
            app.hooks.active_conversation.interval = Some(timer);
        } else {
            save_workbench(app, cx);
        }
    }
}

/// Saves the conversation record with the workbench as it is now. The snapshot is built once;
/// the record the application holds and the file get the same one.
fn persist(app: &mut App, record: ConversationRecord) {
    let current = ConversationRecord {
        session: Some(build_workbench_snapshot(app)),
        ..record
    };
    app.state.active_conversation = Some(current.clone());
    save_conversation_record(app, current, ACTIVE_SAVE_OPTIONS);
}

/// The active route as a chat records it: with the reasoning that was picked, not with a level
/// that is inherited or that the model made of the pick. Default records none.
fn recorded_route(app: &App) -> ProviderRoute {
    let picked = &app.derived.picked_reasoning;
    ProviderRoute {
        reasoning: Some(picked.clone()).filter(|level| !level.is_empty()),
        ..app.derived.active_route.clone()
    }
}

/// Saves the active conversation with the current workbench snapshot. The route is updated to
/// the active one unless the conversation was resumed and its saved route must be kept.
/// Without a conversation this does nothing.
pub fn save_active_conversation(app: &mut App) {
    let Some(current) = app.state.active_conversation.clone() else {
        return;
    };
    let metadata = if app.state.preserve_saved_route {
        current.metadata.clone()
    } else {
        let route = recorded_route(app);
        // Keys the route adds are written after the ones the conversation had, in this order.
        if route.local_backend.is_some() {
            app.state
                .conversation_store
                .note_assigned(&current.metadata.id, "localBackend");
        }
        if route.reasoning.is_some() {
            app.state
                .conversation_store
                .note_assigned(&current.metadata.id, "reasoning");
        }
        with_route_metadata(&current.metadata, &route)
    };
    persist(
        app,
        ConversationRecord {
            metadata,
            ..current
        },
    );
}

/// Saves the active conversation with the state of the workbench. Without a conversation this
/// does nothing: a draft alone is not saved.
pub fn save_workbench(app: &mut App, _cx: &mut Cx<App>) {
    save_active_conversation(app);
}

fn new_conversation_route(route: &ProviderRoute) -> ConversationRoute {
    ConversationRoute {
        provider_id: Some(route.provider_id.id().to_string()),
        model_id: route.model_id.clone(),
        backend_kind: Some(route.backend_kind.id().to_string()),
        reasoning: route.reasoning.clone(),
        local_backend: route.local_backend,
    }
}

/// Adds a message to the conversation and saves it. The first message creates the
/// conversation. When the conversation cannot be created the user is told, and nothing is
/// saved.
pub fn append_conversation_message(app: &mut App, _cx: &mut Cx<App>, message: ConversationMessage) {
    let current = match app.state.active_conversation.clone() {
        Some(current) => current,
        None => {
            let route = new_conversation_route(&recorded_route(app));
            match app.state.conversation_store.create_conversation(route) {
                Ok(created) => created,
                Err(error) => {
                    app.append_event(Notice::Error, ACTIVE_SAVE_OPTIONS.title, &error);
                    return;
                }
            }
        }
    };
    let mut record = current;
    record.messages.push(message);
    persist(app, record);
}

/// Saves the reply of a finished run and releases its capture.
pub fn persist_run_conversation_message(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    status: PersistedRunStatus,
    response: RunResponse,
) {
    let capture = match app.state.active_run_capture.take() {
        Some(capture) if capture.run_id == run_id => Some(capture),
        other => {
            app.state.active_run_capture = other;
            None
        }
    };
    if let Some(message) = build_run_assistant_message(capture.as_ref(), status, &response) {
        append_conversation_message(app, cx, message);
    }
}

/// What finishing a run's checkpoint carries from step to step.
struct CaptureJob {
    capture: ActiveCheckpoint,
    original: Option<ConversationRecord>,
    original_snapshot: Option<WorkbenchSnapshot>,
    lease: Option<OwnershipLease>,
    work: Later<App, ()>,
}

/// Finishes the file checkpoint of a run once its process has stopped, and closes the harness
/// session whose close waited for it. Whatever else is stopping is replaced by this work, which
/// also releases the workspace lease the run held.
pub fn capture_final(app: &mut App, cx: &mut Cx<App>, run_id: i64) {
    let Some(capture) = app.state.active_checkpoint.take() else {
        return;
    };
    if capture.run_id != run_id {
        app.state.active_checkpoint = Some(capture);
        return;
    }
    let stopped = app.state.process_stopped.clone();
    let pending = app.state.pending_capture.clone();
    let work = Later::new();
    let job = CaptureJob {
        capture,
        original: app.state.active_conversation.clone(),
        original_snapshot: Some(build_workbench_snapshot(app)),
        lease: app.state.workspace_lease.take(),
        work: work.clone(),
    };
    app.state.stopping = work;
    pending.then(cx, move |_, cx, ()| {
        stopped.then(cx, move |app, cx, ()| close_deferred_session(app, cx, job));
    });
}

/// Closes the harness session whose close waited for the run.
fn close_deferred_session(app: &mut App, cx: &mut Cx<App>, job: CaptureJob) {
    let Some(session) = app.state.deferred_route_close.take() else {
        return capture_boundary(app, cx, job);
    };
    let harness = Arc::clone(app.services.registry.local_harness());
    cx.spawn(
        "local-harness-close",
        move || {
            harness
                .close_local_harness_session(Some(&session))
                .map_err(|error| error.message)
        },
        move |app, cx, closed| match closed {
            Ok(()) => capture_boundary(app, cx, job),
            Err(message) => fail_capture(app, cx, job, &message),
        },
    );
}

fn capture_boundary(_app: &mut App, cx: &mut Cx<App>, job: CaptureJob) {
    let store = Arc::clone(&job.capture.store);
    cx.spawn(
        "checkpoint-capture",
        move || store.capture(),
        move |app, cx, captured| match captured {
            Ok(boundary) => save_after_capture(app, cx, job, boundary),
            Err(message) => fail_capture(app, cx, job, &message),
        },
    );
}

fn set_after(checkpoints: &mut [FileCheckpoint], id: &str, boundary: &FileBoundary) {
    for checkpoint in checkpoints
        .iter_mut()
        .filter(|checkpoint| checkpoint.id == id)
    {
        checkpoint.after = Some(boundary.clone());
    }
}

/// Records the files after the run, then saves the run's own conversation. If the user
/// switched conversations meanwhile, the run's own conversation is saved directly instead of
/// overwriting the new one.
fn save_after_capture(
    app: &mut App,
    cx: &mut Cx<App>,
    mut job: CaptureJob,
    boundary: FileBoundary,
) {
    let id = job.capture.checkpoint.id.clone();
    set_after(&mut app.state.checkpoints, &id, &boundary);
    if let Some(snapshot) = job.original_snapshot.as_mut() {
        set_after(&mut snapshot.checkpoints, &id, &boundary);
    }
    let switched = job.original.as_ref().is_some_and(|original| {
        app.state
            .active_conversation
            .as_ref()
            .map(|active| active.metadata.id.as_str())
            != Some(original.metadata.id.as_str())
    });
    match (&job.original, switched) {
        (Some(original), true) => {
            let record = ConversationRecord {
                session: job.original_snapshot.clone(),
                ..original.clone()
            };
            if let Err(error) = app.state.conversation_store.save(&record) {
                return fail_capture(app, cx, job, error.message());
            }
        }
        _ => save_workbench(app, cx),
    }
    end_capture(cx, job);
}

fn fail_capture(app: &mut App, cx: &mut Cx<App>, job: CaptureJob, message: &str) {
    app.append_event(Notice::Error, "Checkpoint unavailable", message);
    end_capture(cx, job);
}

/// Gives up the lease the run held, and makes the work known.
fn end_capture(cx: &mut Cx<App>, mut job: CaptureJob) {
    if let Some(lease) = job.lease.as_mut() {
        // A lease that cannot be released is reclaimed once this process has exited.
        let _ = lease.release();
    }
    job.work.settle(cx, ());
}

/// What has to happen when the application ends, however it ends: the timers stop, the
/// conversation is saved a last time, and the workspace lease and the conversation's lock are
/// given up. The reference waits for a provider that is still stopping before it gives them
/// up; the process is ending, and the provider was ended by the application's own cleanup.
pub fn ended(app: &mut App, cx: &mut Cx<App>) {
    cx.clear_timer_in(&mut app.hooks.active_conversation.debounce_timer);
    cx.clear_timer_in(&mut app.hooks.active_conversation.interval);
    save_workbench(app, cx);
    if let Some(mut lease) = app.state.workspace_lease.take() {
        let _ = lease.release();
    }
    let _ = app.state.conversation_store.release();
}
