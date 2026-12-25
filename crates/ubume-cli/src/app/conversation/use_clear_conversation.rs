//! Port of `src/app/conversation/useClearConversation.ts`: `/clear` ends the current
//! conversation and returns to an empty home screen.
//!
//! The active run is canceled and the conversation saved first; the next prompt then starts a
//! new conversation. The transcript is swapped through the clear-frame boundary
//! ([`App::begin_transcript_replacement`]), which physically clears the terminal in the same
//! write as the fresh home frame.
//!
//! Like conversation switches, `/clear` holds `recovery` while it runs so queued prompts and
//! quits wait, and runs a quit requested meanwhile after.

use ubume_core::perf::render_debug;
use ubume_core::session::event_ids::create_startup_static_events;
use ubume_core::session::plan_flow::reset_plan_flow;
use ubume_json::Value;

use super::conversation_persistence::{
    close_harness_after_stopping, finish_recovery, reset_conversation_scratch_state,
};
use super::use_active_conversation::save_active_conversation;
use crate::app::run::use_run_lifecycle::{cancel_active_run, reset_to_home_screen};
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;

/// Names `/clear` in the render diagnostics.
const CLEAR_SOURCE: &str = "src/app/conversation/useClearConversation.ts:handleClear";

/// `/clear`: ends the run, saves the conversation and starts an empty one.
///
/// Late results of the old conversation stay out of the new one by the order of the steps:
/// queued submissions are abandoned first (the pipeline generation changes), then the run is
/// canceled, then everything stopping is waited for, and only then is the conversation saved,
/// detached and replaced.
pub fn handle_clear(app: &mut App, cx: &mut Cx<App>) {
    if !begin_clear(app) {
        return;
    }
    cancel_active_run(app, cx, true);
    let stopping = app.state.stopping.clone();
    stopping.then(cx, |app, cx, ()| {
        let result = clear_after_stopping(app, cx);
        end_clear(app, cx, result);
    });
}

/// Takes the guard of a clear. Refuses while a prompt is being submitted or a conversation
/// switch, a clear or a rewind is under way. Abandons any submission still waiting on
/// attachments or a stopping run.
pub fn begin_clear(app: &mut App) -> bool {
    if app.state.submission || app.state.recovery {
        return false;
    }
    app.state.pipeline_generation = app.state.pipeline_generation.wrapping_add(1);
    app.state.recovery = true;
    true
}

/// Ends a clear: a failure is reported and the conversation stays; either way the guard is
/// given up and a quit that waited runs.
pub fn end_clear(app: &mut App, cx: &mut Cx<App>, result: Result<(), String>) {
    if let Err(message) = result {
        app.append_event(Notice::Error, "Clear failed", &message);
    }
    finish_recovery(app, cx);
}

/// The steps after everything stopping has stopped. A conversation that could not be saved
/// is not cleared.
fn clear_after_stopping(app: &mut App, cx: &mut Cx<App>) -> Result<(), String> {
    save_active_conversation(app);
    if let Some(error) = &app.state.last_save_error {
        return Err(format!("Current chat could not be saved: {error}"));
    }
    app.begin_transcript_replacement(CLEAR_SOURCE);
    let clear_generation = app.session.get().clear_epoch + 1;

    // Detach the finished conversation.
    let harness_session = app
        .state
        .active_conversation
        .as_ref()
        .and_then(|conversation| conversation.metadata.local_harness_session.as_ref())
        .map(|session| session.session_id.clone());
    close_harness_after_stopping(app, cx, harness_session);
    app.state.active_conversation = None;
    app.state.preserve_saved_route = false;
    app.state.route_choice_required = None;
    app.state.conversation_store.release()?;

    // Reset per-conversation scratch state.
    reset_conversation_scratch_state(app);
    app.state.pasted_contents.clear();
    app.state.image_attachments.clear();
    app.state.file_attachments.clear();
    app.bump_workbench();
    app.state.conversation_route_override.set(None);
    app.state.active_turn_id = None;
    app.state.active_run_lifecycle = None;
    app.state.active_run_timing = None;
    app.state.plan_flow.set(reset_plan_flow());

    // The row caches were dropped with the transcript by `begin_transcript_replacement`.
    render_debug::trace_event("terminal", "clearReactStateRequested", || {
        [
            ("clearGeneration", Value::from(clear_generation)),
            ("clearPending", Value::from(true)),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into_iter()
        .collect()
    });
    let seed = create_startup_static_events(
        app.state.provider_workspace_config.get(),
        &app.services.ids,
        &*app.services.clock,
    );
    reset_to_home_screen(app, cx, seed);
    Ok(())
}
