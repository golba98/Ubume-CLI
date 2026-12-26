//! The session state machine: one pure reducer over the whole interactive session.
//!
//! [`SessionState`] holds everything that belongs to the current conversation view: the
//! committed static transcript, the live in-flight events, the UI state machine, the
//! composer draft with its input history, and the external-CLI status.
//! [`reduce_session_state`] applies one [`SessionAction`] without side effects; all
//! provider-facing work happens elsewhere and arrives here as actions. The application loop
//! owns the state and replaces it with each result.

use std::fmt;

use serde::{Deserialize, Serialize};
use ubume_json::Value;
use ubume_text::js;

use crate::clock::{Clock, Millis};
use crate::perf::render_debug;
use crate::providers::types::BackendProgressUpdate;
use crate::session::chat_lifecycle::{
    UiStateAction, append_run_activity, append_run_plan_chunk, append_run_response_chunk,
    append_run_thinking, append_static_events, cancel_run_event, complete_run_event,
    fail_run_event, fields, finalize_plan_block, finalize_response_segments, transition_ui_state,
    ui_state_kind, ui_state_turn_id, upsert_run_tool_activity,
};
use crate::session::live_render_scheduler::LiveRenderUpdate;
use crate::session::shell_output::keep_last_lines;
use crate::session::types::{
    AssistantEvent, ExternalCliStatus, ResponsePresentation, RunEvent, RunToolActivity, ShellEvent,
    TimelineEvent, UiState, UserPromptEvent,
};
use crate::workspace::types::RunFileActivity;

/// How many prompts the input history keeps.
const MAX_HISTORY: usize = 50;

// ─── Types ───────────────────────────────────────────────────────────────────

/// The composer text and cursor saved while the user browses the input history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryDraft {
    pub value: String,
    /// In UTF-16 units.
    pub cursor: usize,
}

/// Everything that belongs to the current conversation view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    /// The committed transcript; finished events never change again.
    pub static_events: Vec<TimelineEvent>,
    /// The in-flight events, redrawn as they change.
    pub active_events: Vec<TimelineEvent>,
    pub ui_state: UiState,
    pub external_cli_status: ExternalCliStatus,
    /// The composer text.
    pub input_value: String,
    /// The composer cursor, in UTF-16 units.
    pub cursor: usize,
    /// Submitted prompts, newest first.
    pub history: Vec<String>,
    /// The history entry shown in the composer, or -1 for the draft.
    pub history_index: i64,
    /// The draft put aside while browsing the history.
    pub history_draft: Option<HistoryDraft>,
    /// How many times the transcript was cleared or replaced.
    pub clear_count: u64,
    /// Bumped with every clear, so late results of an earlier transcript can be recognized
    /// and dropped.
    pub clear_epoch: u64,
}

/// Builds the assistant event a run's reply is committed as, when the turn has none yet.
pub type AssistantFactory<'a> = Box<dyn FnOnce() -> AssistantEvent + 'a>;

/// Builds the live assistant event that the first streamed chunk opens.
pub type AssistantChunkFactory<'a> = Box<dyn FnOnce(&str) -> AssistantEvent + 'a>;

crate::string_enum! {
    /// How a run ended.
    pub enum RunOutcome {
        Completed = "completed",
        Failed = "failed",
        Canceled = "canceled",
    }
}

crate::string_enum! {
    /// Which output stream of a shell command lines came from.
    pub enum ShellStream {
        Stdout = "stdout",
        Stderr = "stderr",
    }
}

/// Ends a run: its events move to the static transcript.
pub struct FinalizeRun<'a> {
    pub run_id: i64,
    pub turn_id: i64,
    pub status: RunOutcome,
    /// The failure message; `Run failed` when absent.
    pub message: Option<String>,
    /// The authoritative final reply, reconciled with what streamed.
    pub response: Option<String>,
    /// The elapsed time to record; the time since the run started when absent.
    pub duration_ms: Option<Millis>,
    /// `Plan` commits the reply into the run's plan block instead of an assistant event.
    pub response_presentation: Option<ResponsePresentation>,
    /// A blocking question the reply ended with; the turn then waits for the user.
    pub question: Option<String>,
    /// Builds the assistant event when the turn streamed none.
    pub assistant_factory: AssistantFactory<'a>,
}

/// One change to the session.
pub enum SessionAction<'a> {
    /// Commits one event to the transcript, unless it repeats the notice before it.
    AppendStaticEvent(TimelineEvent),
    /// Commits events to the transcript, skipping repeated notices.
    AppendStaticEvents(Vec<TimelineEvent>),
    /// Replaces the composer text. The cursor defaults to the end and is clamped to the text.
    SetInput { value: String, cursor: Option<i64> },
    /// Empties the composer and leaves the history.
    ResetInput,
    /// Replaces the whole view with a saved session.
    RestoreSession {
        events: Vec<TimelineEvent>,
        value: String,
        cursor: usize,
        history: Vec<String>,
        ui_state: Option<UiState>,
    },
    /// Records a prompt at the top of the history, removing an older copy.
    PushHistory { value: String },
    /// Starts a prompt run in one step: clears the composer, records the prompt in the
    /// history, shows the turn's events and enters `THINKING`.
    SubmitPromptRun {
        history_value: Option<String>,
        preserve_input: bool,
        events: Vec<TimelineEvent>,
        turn_id: i64,
        run_id: i64,
    },
    /// Shows the next older history entry, putting the draft aside first.
    HistoryUp,
    /// Shows the next newer history entry, or the draft again.
    HistoryDown,
    /// Empties the transcript, optionally seeding it with home-screen events.
    ClearTranscript {
        seed_events: Option<Vec<TimelineEvent>>,
    },
    /// Replaces the live events; emptying them while a run animates is refused, so no
    /// frame shows a blank turn.
    SetActiveEvents { events: Vec<TimelineEvent> },
    /// Records file changes on a live run.
    RunAppendActivity {
        run_id: i64,
        activity: Vec<RunFileActivity>,
    },
    /// Applies progress updates to a live run.
    RunApplyProgressUpdates {
        run_id: i64,
        updates: Vec<BackendProgressUpdate>,
    },
    /// Adds or updates a tool on a live run.
    RunUpsertToolActivity {
        run_id: i64,
        activity: RunToolActivity,
    },
    /// Appends plan text to a live run of the turn.
    RunAppendPlanDelta {
        turn_id: i64,
        run_id: i64,
        chunk: String,
    },
    /// Appends reply text to a live run of the turn and to its assistant event, which
    /// `event_factory` builds when the turn has none.
    RunAppendAssistantDelta {
        turn_id: i64,
        run_id: i64,
        chunk: String,
        event_factory: AssistantFactory<'a>,
    },
    /// The final answer is visible: response segments complete, the state shows the answer.
    RunMarkFinalAnswerObserved {
        run_id: i64,
        turn_id: i64,
        response: Option<String>,
    },
    /// Applies one flushed batch of the live-render scheduler.
    RunApplyLiveUpdates {
        turn_id: i64,
        run_id: i64,
        updates: Vec<LiveRenderUpdate>,
        assistant_event_factory: AssistantChunkFactory<'a>,
    },
    /// Ends a run; see [`FinalizeRun`].
    FinalizeRun(FinalizeRun<'a>),
    /// Commits a finished shell command and ends its running state.
    FinalizeShell {
        shell_id: i64,
        final_event: ShellEvent,
    },
    /// Appends output lines to a running shell command, of which the last ones are kept.
    UpdateShellLines {
        shell_id: i64,
        stream: ShellStream,
        lines: Vec<String>,
        /// How many lines before these were not kept.
        earlier: u64,
    },
    /// Drops a run's live events (and its turn's prompt and reply when `turn_id` is given)
    /// without committing them.
    RemoveActiveRuntime { run_id: i64, turn_id: Option<i64> },
    /// Moves the UI state machine.
    UiAction(UiStateAction),
    /// Records whether the provider's command is ready.
    SetExternalCliStatus(ExternalCliStatus),
}

impl SessionAction<'_> {
    /// The reference's `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            SessionAction::AppendStaticEvent(_) => "APPEND_STATIC_EVENT",
            SessionAction::AppendStaticEvents(_) => "APPEND_STATIC_EVENTS",
            SessionAction::SetInput { .. } => "SET_INPUT",
            SessionAction::ResetInput => "RESET_INPUT",
            SessionAction::RestoreSession { .. } => "RESTORE_SESSION",
            SessionAction::PushHistory { .. } => "PUSH_HISTORY",
            SessionAction::SubmitPromptRun { .. } => "SUBMIT_PROMPT_RUN",
            SessionAction::HistoryUp => "HISTORY_UP",
            SessionAction::HistoryDown => "HISTORY_DOWN",
            SessionAction::ClearTranscript { .. } => "CLEAR_TRANSCRIPT",
            SessionAction::SetActiveEvents { .. } => "SET_ACTIVE_EVENTS",
            SessionAction::RunAppendActivity { .. } => "RUN_APPEND_ACTIVITY",
            SessionAction::RunApplyProgressUpdates { .. } => "RUN_APPLY_PROGRESS_UPDATES",
            SessionAction::RunUpsertToolActivity { .. } => "RUN_UPSERT_TOOL_ACTIVITY",
            SessionAction::RunAppendPlanDelta { .. } => "RUN_APPEND_PLAN_DELTA",
            SessionAction::RunAppendAssistantDelta { .. } => "RUN_APPEND_ASSISTANT_DELTA",
            SessionAction::RunMarkFinalAnswerObserved { .. } => "RUN_MARK_FINAL_ANSWER_OBSERVED",
            SessionAction::RunApplyLiveUpdates { .. } => "RUN_APPLY_LIVE_UPDATES",
            SessionAction::FinalizeRun(_) => "FINALIZE_RUN",
            SessionAction::FinalizeShell { .. } => "FINALIZE_SHELL",
            SessionAction::UpdateShellLines { .. } => "UPDATE_SHELL_LINES",
            SessionAction::RemoveActiveRuntime { .. } => "REMOVE_ACTIVE_RUNTIME",
            SessionAction::UiAction(_) => "UI_ACTION",
            SessionAction::SetExternalCliStatus(_) => "SET_EXTERNAL_CLI_STATUS",
        }
    }
}

impl fmt::Debug for SessionAction<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.type_name())
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

impl SessionState {
    /// The state a session starts in, optionally with home-screen events in the transcript.
    pub fn new(static_events: Vec<TimelineEvent>) -> SessionState {
        SessionState {
            static_events,
            active_events: Vec::new(),
            ui_state: UiState::Idle,
            external_cli_status: ExternalCliStatus::Idle,
            input_value: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_index: -1,
            history_draft: None,
            clear_count: 0,
            clear_epoch: 0,
        }
    }
}

impl Default for SessionState {
    fn default() -> SessionState {
        SessionState::new(Vec::new())
    }
}

/// The prompt event of `turn_id`, if the events hold one.
pub fn find_user_prompt(events: &[TimelineEvent], turn_id: i64) -> Option<&UserPromptEvent> {
    events.iter().find_map(|event| match event {
        TimelineEvent::User(user) if user.turn_id == turn_id => Some(user),
        _ => None,
    })
}

fn is_run(event: &TimelineEvent, run_id: i64) -> bool {
    matches!(event, TimelineEvent::Run(run) if run.id == run_id)
}

fn is_turn_run(event: &TimelineEvent, run_id: i64, turn_id: i64) -> bool {
    matches!(event, TimelineEvent::Run(run) if run.id == run_id && run.turn_id == turn_id)
}

fn is_turn_assistant(event: &TimelineEvent, turn_id: i64) -> bool {
    matches!(event, TimelineEvent::Assistant(assistant) if assistant.turn_id == turn_id)
}

fn is_turn_user(event: &TimelineEvent, turn_id: i64) -> bool {
    matches!(event, TimelineEvent::User(user) if user.turn_id == turn_id)
}

/// Applies `update` to every run event with `run_id`, or returns `None` when there is none,
/// so an update for a run that already ended is dropped.
fn update_run_event(
    events: &[TimelineEvent],
    run_id: i64,
    mut update: impl FnMut(RunEvent) -> RunEvent,
) -> Option<Vec<TimelineEvent>> {
    if !events.iter().any(|event| is_run(event, run_id)) {
        return None;
    }
    Some(
        events
            .iter()
            .map(|event| match event {
                TimelineEvent::Run(run) if run.id == run_id => {
                    TimelineEvent::Run(Box::new(update((**run).clone())))
                }
                other => other.clone(),
            })
            .collect(),
    )
}

/// `text.replace(/\s+/g, " ").trim()`.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for scalar in text.chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(scalar);
            in_space = false;
        }
    }
    js::trim(&out).to_string()
}

/// The reply to commit: what streamed, or the authoritative final response when they
/// differ beyond whitespace.
fn reconcile_assistant_content(
    streamed: &str,
    response: Option<&str>,
    status: RunOutcome,
) -> String {
    if status != RunOutcome::Completed {
        return if js::trim(streamed).is_empty() {
            String::new()
        } else {
            streamed.to_string()
        };
    }
    let Some(response) = response.filter(|response| !js::trim(response).is_empty()) else {
        return streamed.to_string();
    };
    if js::trim(streamed).is_empty() {
        return response.to_string();
    }
    if collapse_whitespace(streamed) == collapse_whitespace(response) {
        return streamed.to_string();
    }
    response.to_string()
}

fn is_animated_lifecycle_kind(state: &UiState) -> bool {
    matches!(
        state,
        UiState::Thinking { .. } | UiState::Responding { .. } | UiState::ShellRunning { .. }
    )
}

fn trace_ui_transition(
    previous: &UiState,
    next: &UiState,
    reason: &str,
    run_id: Option<i64>,
    turn_id: Option<i64>,
    clock: &dyn Clock,
) {
    // The time is read whether or not the record is written.
    let ts = clock.now_ms();
    render_debug::trace_lifecycle_transition(|| {
        let turn_id = turn_id
            .or_else(|| ui_state_turn_id(next))
            .or_else(|| ui_state_turn_id(previous));
        let mut record = ubume_json::Object::new();
        if let Some(run_id) = run_id {
            record.insert("runId".into(), Value::from(run_id));
        }
        record.extend(fields(serde_json::json!({
            "turnId": turn_id,
            "prevKind": ui_state_kind(previous),
            "nextKind": ui_state_kind(next),
            "reason": reason,
            "composerEnabled": !is_animated_lifecycle_kind(next),
            "animationActive": is_animated_lifecycle_kind(next),
            "ts": ts,
        })));
        record
    });
}

fn reduce_traced_ui_state(
    state: &UiState,
    action: &UiStateAction,
    reason: Option<&str>,
    run_id: Option<i64>,
    clock: &dyn Clock,
) -> UiState {
    match transition_ui_state(state, action) {
        None => state.clone(),
        Some(next) => {
            trace_ui_transition(
                state,
                &next,
                reason.unwrap_or(action.type_name()),
                run_id,
                action.turn_id(),
                clock,
            );
            next
        }
    }
}

/// A [`FinalizeRun`] without its factory.
struct Outcome {
    run_id: i64,
    turn_id: i64,
    status: RunOutcome,
    message: Option<String>,
    response: Option<String>,
    duration_ms: Option<Millis>,
    response_presentation: Option<ResponsePresentation>,
    question: Option<String>,
}

fn has_question(action: &Outcome) -> Option<&str> {
    action
        .question
        .as_deref()
        .filter(|question| !question.is_empty())
}

fn failure_message(action: &Outcome) -> String {
    action
        .message
        .clone()
        .unwrap_or_else(|| "Run failed".to_string())
}

fn terminal_action_for_finalize(action: &Outcome) -> UiStateAction {
    let turn_id = action.turn_id;
    match action.status {
        RunOutcome::Completed => match has_question(action) {
            Some(question) => UiStateAction::AwaitingUserAction {
                turn_id,
                question: question.to_string(),
            },
            None => UiStateAction::RunCompleted { turn_id },
        },
        RunOutcome::Failed => UiStateAction::RunFailed {
            turn_id,
            message: failure_message(action),
        },
        RunOutcome::Canceled => UiStateAction::RunCanceled { turn_id },
    }
}

/// When the state belonged to the finished turn, it must end where the outcome says, even
/// if the transition did not get it there.
fn enforce_finalize_post_condition(
    previous: &UiState,
    reduced: UiState,
    action: &Outcome,
    clock: &dyn Clock,
) -> UiState {
    if ui_state_turn_id(previous) != Some(action.turn_id) {
        return reduced;
    }
    let forced = match (action.status, has_question(action)) {
        (RunOutcome::Completed, Some(question)) => UiState::AwaitingUserAction {
            turn_id: action.turn_id,
            question: question.to_string(),
        },
        (RunOutcome::Failed, _) => UiState::Error {
            turn_id: action.turn_id,
            message: failure_message(action),
        },
        _ => UiState::Idle,
    };
    if reduced == forced {
        return reduced;
    }
    trace_ui_transition(
        &reduced,
        &forced,
        "FINALIZE_RUN_POST_CONDITION",
        Some(action.run_id),
        Some(action.turn_id),
        clock,
    );
    forced
}

fn reduce_finalize_ui_state(state: &UiState, action: &Outcome, clock: &dyn Clock) -> UiState {
    let reason = format!("FINALIZE_RUN:{}", action.status.id());
    let reduced = reduce_traced_ui_state(
        state,
        &terminal_action_for_finalize(action),
        Some(&reason),
        Some(action.run_id),
        clock,
    );
    enforce_finalize_post_condition(state, reduced, action, clock)
}

// ─── Run finalization ─────────────────────────────────────────────────────────

/// The run event with its outcome applied.
fn finalize_base_run(run: RunEvent, action: &Outcome, clock: &dyn Clock) -> RunEvent {
    match action.status {
        RunOutcome::Completed => complete_run_event(run, action.duration_ms, clock),
        RunOutcome::Failed => {
            let message = failure_message(action);
            fail_run_event(
                run,
                Some(&message),
                Some(&message),
                action.duration_ms,
                clock,
            )
        }
        RunOutcome::Canceled => cancel_run_event(run, action.duration_ms, clock),
    }
}

/// The finished turn's events, taken out of the live region.
struct FinishedTurn {
    user: Option<UserPromptEvent>,
    run: Option<RunEvent>,
    assistant: Option<AssistantEvent>,
    remaining: Vec<TimelineEvent>,
}

fn take_finished_turn(active: Vec<TimelineEvent>, run_id: i64, turn_id: i64) -> FinishedTurn {
    let mut turn = FinishedTurn {
        user: None,
        run: None,
        assistant: None,
        remaining: Vec::with_capacity(active.len()),
    };
    for event in active {
        match event {
            TimelineEvent::Run(run) if run.id == run_id => {
                if turn.run.is_none() {
                    turn.run = Some(*run);
                }
            }
            TimelineEvent::Assistant(assistant) if assistant.turn_id == turn_id => {
                if turn.assistant.is_none() {
                    turn.assistant = Some(assistant);
                }
            }
            TimelineEvent::User(user) if user.turn_id == turn_id => {
                if turn.user.is_none() {
                    turn.user = Some(user);
                }
            }
            other => turn.remaining.push(other),
        }
    }
    turn
}

/// Commits a finished plan-mode turn: its events move to the static transcript with the
/// plan text finalized into the run's plan block.
fn finalize_plan_presentation(
    state: SessionState,
    action: Outcome,
    turn: FinishedTurn,
    run: RunEvent,
    clock: &dyn Clock,
) -> SessionState {
    // The plan is the text streamed after the last tool call (earlier text was demoted to
    // prose segments). The final response holds that chatter too, so it is used only when
    // nothing streamed.
    let streamed_plan = run.plan.value().map(|plan| plan.text()).unwrap_or_default();
    let plan_content = if js::trim(&streamed_plan).is_empty() {
        reconcile_assistant_content("", action.response.as_deref(), action.status)
    } else {
        streamed_plan
    };
    let finalized = finalize_plan_block(
        finalize_response_segments(finalize_base_run(run, &action, clock), None, clock),
        Some(&plan_content),
        clock,
    );

    let mut additions = Vec::with_capacity(2);
    if let Some(user) = turn.user {
        additions.push(TimelineEvent::User(user));
    }
    additions.push(TimelineEvent::Run(Box::new(finalized)));

    let ui_state = reduce_finalize_ui_state(&state.ui_state, &action, clock);
    SessionState {
        static_events: append_static_events(state.static_events, additions),
        active_events: turn.remaining,
        ui_state,
        ..state
    }
}

/// Commits a finished turn as an assistant reply: its events move to the static
/// transcript, the streamed text is reconciled with the authoritative final response, and
/// the assistant event is finalized (or created) with that text.
fn finalize_assistant_presentation(
    state: SessionState,
    action: Outcome,
    assistant_factory: AssistantFactory<'_>,
    turn: FinishedTurn,
    run: RunEvent,
    clock: &dyn Clock,
) -> SessionState {
    let streamed = turn
        .assistant
        .as_ref()
        .map(AssistantEvent::full_content)
        .unwrap_or_default();
    let content = reconcile_assistant_content(&streamed, action.response.as_deref(), action.status);

    // When the authoritative text differs from what streamed (or nothing streamed), the
    // trailing segment is rewritten or synthesized so the final answer shows in place.
    let trimmed_final = js::trim(&content);
    let override_text = (!trimmed_final.is_empty() && trimmed_final != js::trim(&streamed))
        .then_some(content.as_str());
    let finalized =
        finalize_response_segments(finalize_base_run(run, &action, clock), override_text, clock);

    let mut additions = Vec::with_capacity(3);
    if let Some(user) = turn.user {
        additions.push(TimelineEvent::User(user));
    }
    additions.push(TimelineEvent::Run(Box::new(finalized)));
    if !js::trim(&content).is_empty() {
        let assistant = match turn.assistant {
            Some(assistant) => AssistantEvent {
                content,
                content_chunks: Vec::new(),
                ..assistant
            },
            None => assistant_factory(),
        };
        additions.push(TimelineEvent::Assistant(assistant));
    }

    let ui_state = reduce_finalize_ui_state(&state.ui_state, &action, clock);
    SessionState {
        static_events: append_static_events(state.static_events, additions),
        active_events: turn.remaining,
        ui_state,
        ..state
    }
}

fn reduce_finalize_run(
    state: SessionState,
    action: FinalizeRun<'_>,
    clock: &dyn Clock,
) -> SessionState {
    let FinalizeRun {
        run_id,
        turn_id,
        status,
        message,
        response,
        duration_ms,
        response_presentation,
        question,
        assistant_factory,
    } = action;
    let action = Outcome {
        run_id,
        turn_id,
        status,
        message,
        response,
        duration_ms,
        response_presentation,
        question,
    };
    let mut state = state;
    let active = std::mem::take(&mut state.active_events);
    let mut turn = take_finished_turn(active, action.run_id, action.turn_id);

    // A run that already left the live region (a duplicate finalize after a cancel, say)
    // still finishes the turn's UI state.
    let Some(run) = turn.run.take() else {
        render_debug::trace_event("transcript", "finalizeWithoutRunEvent", || {
            fields(serde_json::json!({
                "runId": action.run_id,
                "turnId": action.turn_id,
                "remainingEventsLength": turn.remaining.len(),
            }))
        });
        let ui_state = reduce_finalize_ui_state(&state.ui_state, &action, clock);
        return SessionState {
            active_events: turn.remaining,
            ui_state,
            ..state
        };
    };

    if action.response_presentation == Some(ResponsePresentation::Plan) {
        finalize_plan_presentation(state, action, turn, run, clock)
    } else {
        finalize_assistant_presentation(state, action, assistant_factory, turn, run, clock)
    }
}

// ─── Live updates ────────────────────────────────────────────────────────────

fn reduce_live_updates(
    state: SessionState,
    turn_id: i64,
    run_id: i64,
    updates: Vec<LiveRenderUpdate>,
    factory: AssistantChunkFactory<'_>,
    clock: &dyn Clock,
) -> SessionState {
    let Some(TimelineEvent::Run(existing_run)) = state
        .active_events
        .iter()
        .find(|event| is_turn_run(event, run_id, turn_id))
    else {
        return state;
    };
    let mut next_run = (**existing_run).clone();
    let mut next_assistant = state.active_events.iter().find_map(|event| match event {
        TimelineEvent::Assistant(assistant) if assistant.turn_id == turn_id => {
            Some(assistant.clone())
        }
        _ => None,
    });
    let mut factory = Some(factory);
    let mut assistant_created = false;
    let mut saw_text = false;

    for update in updates {
        match update {
            LiveRenderUpdate::Activity { activity } => {
                next_run = append_run_activity(next_run, &activity);
            }
            LiveRenderUpdate::Progress { update } => {
                next_run = append_run_thinking(next_run, std::slice::from_ref(&update), clock);
            }
            LiveRenderUpdate::Tool { activity } => {
                render_debug::trace_event("action", "upsert", || {
                    fields(serde_json::json!({
                        "runId": run_id,
                        "actionId": activity.id,
                        "status": activity.status.id(),
                    }))
                });
                next_run = upsert_run_tool_activity(next_run, &activity);
            }
            LiveRenderUpdate::Plan { chunk } => {
                saw_text = true;
                next_run = append_run_plan_chunk(next_run, &chunk, clock);
            }
            LiveRenderUpdate::Assistant { chunk } => {
                saw_text = true;
                next_run = append_run_response_chunk(next_run, &chunk, clock);
                match next_assistant.as_mut() {
                    Some(assistant) => assistant.content_chunks.push(chunk),
                    None => {
                        if let Some(factory) = factory.take() {
                            next_assistant = Some(factory(&chunk));
                            assistant_created = true;
                        }
                    }
                }
            }
        }
    }

    let mut active_events: Vec<TimelineEvent> = state
        .active_events
        .iter()
        .map(|event| match event {
            TimelineEvent::Run(run) if run.id == run_id => {
                TimelineEvent::Run(Box::new(next_run.clone()))
            }
            TimelineEvent::Assistant(assistant) if assistant.turn_id == turn_id => {
                match &next_assistant {
                    Some(next) => TimelineEvent::Assistant(next.clone()),
                    None => event.clone(),
                }
            }
            other => other.clone(),
        })
        .collect();
    if assistant_created && let Some(assistant) = next_assistant {
        active_events.push(TimelineEvent::Assistant(assistant));
    }

    let ui_state = if saw_text {
        reduce_traced_ui_state(
            &state.ui_state,
            &UiStateAction::FirstAssistantDelta { turn_id },
            None,
            Some(run_id),
            clock,
        )
    } else {
        state.ui_state.clone()
    };
    SessionState {
        active_events,
        ui_state,
        ..state
    }
}

// ─── Reducer ─────────────────────────────────────────────────────────────────

fn push_history(history: &[String], value: &str) -> Vec<String> {
    std::iter::once(value.to_string())
        .chain(history.iter().filter(|entry| *entry != value).cloned())
        .take(MAX_HISTORY)
        .collect()
}

/// The session after `action`. Pure apart from the clock and opt-in diagnostics: actions
/// that do not apply in the current state (an update for a run that already ended, a delta
/// for another turn) return the state unchanged.
pub fn reduce_session_state(
    state: SessionState,
    action: SessionAction<'_>,
    clock: &dyn Clock,
) -> SessionState {
    match action {
        SessionAction::AppendStaticEvent(event) => SessionState {
            static_events: append_static_events(state.static_events, [event]),
            ..state
        },
        SessionAction::AppendStaticEvents(events) => SessionState {
            static_events: append_static_events(state.static_events, events),
            ..state
        },
        SessionAction::SetInput { value, cursor } => {
            let length = js::utf16_len(&value) as i64;
            let cursor = cursor.unwrap_or(length).min(length).max(0) as usize;
            SessionState {
                input_value: value,
                cursor,
                ..state
            }
        }
        SessionAction::ResetInput => SessionState {
            input_value: String::new(),
            cursor: 0,
            history_index: -1,
            history_draft: None,
            ..state
        },
        SessionAction::RestoreSession {
            events,
            value,
            cursor,
            history,
            ui_state,
        } => SessionState {
            static_events: events,
            active_events: Vec::new(),
            ui_state: ui_state.unwrap_or(UiState::Idle),
            external_cli_status: ExternalCliStatus::Idle,
            input_value: value,
            cursor,
            history,
            history_index: -1,
            history_draft: None,
            clear_count: state.clear_count + 1,
            clear_epoch: state.clear_epoch + 1,
        },
        SessionAction::PushHistory { value } => SessionState {
            history: push_history(&state.history, &value),
            history_index: -1,
            ..state
        },
        SessionAction::SubmitPromptRun {
            history_value,
            preserve_input,
            events,
            turn_id,
            run_id,
        } => {
            let history = match history_value.as_deref() {
                Some(value) if !value.is_empty() => push_history(&state.history, value),
                _ => state.history.clone(),
            };
            let ui_state = reduce_traced_ui_state(
                &state.ui_state,
                &UiStateAction::PromptRunStarted { turn_id },
                Some("SUBMIT_PROMPT_RUN"),
                Some(run_id),
                clock,
            );
            let (input_value, cursor) = if preserve_input {
                (state.input_value.clone(), state.cursor)
            } else {
                (String::new(), 0)
            };
            SessionState {
                active_events: events,
                ui_state,
                input_value,
                cursor,
                history_draft: None,
                history,
                history_index: -1,
                ..state
            }
        }
        SessionAction::HistoryUp => {
            if state.history.is_empty() {
                return state;
            }
            let last = state.history.len() as i64 - 1;
            let next_index = (state.history_index + 1).min(last);
            let next_value = usize::try_from(next_index)
                .ok()
                .and_then(|index| state.history.get(index))
                .cloned()
                .unwrap_or_default();
            let history_draft = if state.history_index == -1 {
                Some(HistoryDraft {
                    value: state.input_value.clone(),
                    cursor: state.cursor,
                })
            } else {
                state.history_draft.clone()
            };
            SessionState {
                history_draft,
                history_index: next_index,
                cursor: js::utf16_len(&next_value),
                input_value: next_value,
                ..state
            }
        }
        SessionAction::HistoryDown => {
            if state.history_index <= 0 {
                let (input_value, cursor) = match &state.history_draft {
                    Some(draft) => (draft.value.clone(), draft.cursor),
                    None => (String::new(), 0),
                };
                return SessionState {
                    history_index: -1,
                    input_value,
                    cursor,
                    history_draft: None,
                    ..state
                };
            }
            let next_index = state.history_index - 1;
            let next_value = usize::try_from(next_index)
                .ok()
                .and_then(|index| state.history.get(index))
                .cloned()
                .unwrap_or_default();
            SessionState {
                history_index: next_index,
                cursor: js::utf16_len(&next_value),
                input_value: next_value,
                ..state
            }
        }
        SessionAction::ClearTranscript { seed_events } => {
            render_debug::trace_event("transcript", "clear", || {
                fields(serde_json::json!({
                    "previousStaticEventsLength": state.static_events.len(),
                    "previousActiveEventsLength": state.active_events.len(),
                    "seedEventsLength": seed_events.as_ref().map_or(0, Vec::len),
                    "uiStateKind": ui_state_kind(&state.ui_state),
                }))
            });
            SessionState {
                static_events: seed_events.unwrap_or_default(),
                active_events: Vec::new(),
                ui_state: UiState::Idle,
                clear_count: state.clear_count + 1,
                clear_epoch: state.clear_epoch + 1,
                ..state
            }
        }
        SessionAction::SetActiveEvents { events } => {
            let prevented = events.is_empty()
                && !state.active_events.is_empty()
                && is_animated_lifecycle_kind(&state.ui_state);
            render_debug::trace_event("transcript", "activeEventsReplace", || {
                fields(serde_json::json!({
                    "previousLength": state.active_events.len(),
                    "nextLength": events.len(),
                    "uiStateKind": ui_state_kind(&state.ui_state),
                    "preventedEmptyIntermediate": prevented,
                }))
            });
            if prevented {
                render_debug::trace_blank_frame("Session", || {
                    fields(serde_json::json!({
                        "reason": "prevented-empty-active-events-replacement",
                        "previousActiveEventsLength": state.active_events.len(),
                        "uiStateKind": ui_state_kind(&state.ui_state),
                    }))
                });
                return state;
            }
            SessionState {
                active_events: events,
                ..state
            }
        }
        SessionAction::RunAppendActivity { run_id, activity } => {
            match update_run_event(&state.active_events, run_id, |run| {
                append_run_activity(run, &activity)
            }) {
                Some(active_events) => SessionState {
                    active_events,
                    ..state
                },
                None => state,
            }
        }
        SessionAction::RunApplyProgressUpdates { run_id, updates } => {
            match update_run_event(&state.active_events, run_id, |run| {
                append_run_thinking(run, &updates, clock)
            }) {
                Some(active_events) => SessionState {
                    active_events,
                    ..state
                },
                None => state,
            }
        }
        SessionAction::RunUpsertToolActivity { run_id, activity } => {
            match update_run_event(&state.active_events, run_id, |run| {
                render_debug::trace_event("action", "upsert", || {
                    fields(serde_json::json!({
                        "runId": run_id,
                        "actionId": activity.id,
                        "status": activity.status.id(),
                    }))
                });
                upsert_run_tool_activity(run, &activity)
            }) {
                Some(active_events) => SessionState {
                    active_events,
                    ..state
                },
                None => state,
            }
        }
        SessionAction::RunAppendPlanDelta {
            turn_id,
            run_id,
            chunk,
        } => {
            if !state
                .active_events
                .iter()
                .any(|event| is_turn_run(event, run_id, turn_id))
            {
                return state;
            }
            let active_events = state
                .active_events
                .iter()
                .map(|event| match event {
                    TimelineEvent::Run(run) if run.id == run_id => TimelineEvent::Run(Box::new(
                        append_run_plan_chunk((**run).clone(), &chunk, clock),
                    )),
                    other => other.clone(),
                })
                .collect();
            let ui_state = reduce_traced_ui_state(
                &state.ui_state,
                &UiStateAction::FirstAssistantDelta { turn_id },
                None,
                Some(run_id),
                clock,
            );
            SessionState {
                active_events,
                ui_state,
                ..state
            }
        }
        SessionAction::RunAppendAssistantDelta {
            turn_id,
            run_id,
            chunk,
            event_factory,
        } => {
            if !state
                .active_events
                .iter()
                .any(|event| is_turn_run(event, run_id, turn_id))
            {
                return state;
            }
            let has_assistant = state
                .active_events
                .iter()
                .any(|event| is_turn_assistant(event, turn_id));
            let mut active_events: Vec<TimelineEvent> = state
                .active_events
                .iter()
                .map(|event| match event {
                    TimelineEvent::Assistant(assistant)
                        if has_assistant && assistant.turn_id == turn_id =>
                    {
                        let mut assistant = assistant.clone();
                        assistant.content_chunks.push(chunk.clone());
                        TimelineEvent::Assistant(assistant)
                    }
                    TimelineEvent::Run(run) if run.id == run_id => TimelineEvent::Run(Box::new(
                        append_run_response_chunk((**run).clone(), &chunk, clock),
                    )),
                    other => other.clone(),
                })
                .collect();
            if !has_assistant {
                active_events.push(TimelineEvent::Assistant(event_factory()));
            }
            let ui_state = reduce_traced_ui_state(
                &state.ui_state,
                &UiStateAction::FirstAssistantDelta { turn_id },
                None,
                Some(run_id),
                clock,
            );
            SessionState {
                active_events,
                ui_state,
                ..state
            }
        }
        SessionAction::RunApplyLiveUpdates {
            turn_id,
            run_id,
            updates,
            assistant_event_factory,
        } => reduce_live_updates(
            state,
            turn_id,
            run_id,
            updates,
            assistant_event_factory,
            clock,
        ),
        SessionAction::RunMarkFinalAnswerObserved {
            run_id,
            turn_id,
            response,
        } => {
            if !state
                .active_events
                .iter()
                .any(|event| is_turn_run(event, run_id, turn_id))
            {
                return state;
            }
            // Plan runs keep their text in the plan block; passing the final response here
            // would synthesize a duplicate response segment.
            let active_events = update_run_event(&state.active_events, run_id, |run| {
                let response = if run.response_presentation == Some(ResponsePresentation::Plan) {
                    None
                } else {
                    response.as_deref()
                };
                finalize_response_segments(run, response, clock)
            })
            .unwrap_or_else(|| state.active_events.clone());
            let ui_state = reduce_traced_ui_state(
                &state.ui_state,
                &UiStateAction::FinalAnswerVisible { turn_id },
                None,
                Some(run_id),
                clock,
            );
            SessionState {
                active_events,
                ui_state,
                ..state
            }
        }
        SessionAction::FinalizeRun(action) => reduce_finalize_run(state, action, clock),
        SessionAction::FinalizeShell {
            shell_id,
            final_event,
        } => {
            let ui_state = reduce_traced_ui_state(
                &state.ui_state,
                &UiStateAction::ShellFinished { shell_id },
                None,
                None,
                clock,
            );
            let mut state = state;
            let active_events = std::mem::take(&mut state.active_events)
                .into_iter()
                .filter(
                    |event| !matches!(event, TimelineEvent::Shell(shell) if shell.id == shell_id),
                )
                .collect();
            SessionState {
                static_events: append_static_events(
                    std::mem::take(&mut state.static_events),
                    [TimelineEvent::Shell(final_event)],
                ),
                active_events,
                ui_state,
                ..state
            }
        }
        SessionAction::UpdateShellLines {
            shell_id,
            stream,
            lines,
            earlier,
        } => {
            let mut state = state;
            for event in &mut state.active_events {
                if let TimelineEvent::Shell(shell) = event
                    && shell.id == shell_id
                {
                    let kept = match stream {
                        ShellStream::Stdout => &mut shell.lines,
                        ShellStream::Stderr => &mut shell.stderr_lines,
                    };
                    kept.extend(lines.iter().cloned());
                    shell.earlier_lines += earlier + keep_last_lines(kept);
                }
            }
            state
        }
        SessionAction::RemoveActiveRuntime { run_id, turn_id } => {
            let mut state = state;
            state.active_events.retain(|event| {
                let in_turn = |check: fn(&TimelineEvent, i64) -> bool| {
                    turn_id.is_some_and(|turn_id| check(event, turn_id))
                };
                !(is_run(event, run_id)
                    || in_turn(is_turn_assistant)
                    || matches!(event, TimelineEvent::Shell(shell) if shell.id == run_id)
                    || in_turn(is_turn_user))
            });
            state
        }
        SessionAction::UiAction(action) => {
            let ui_state = reduce_traced_ui_state(&state.ui_state, &action, None, None, clock);
            SessionState { ui_state, ..state }
        }
        SessionAction::SetExternalCliStatus(status) => SessionState {
            external_cli_status: status,
            ..state
        },
    }
}

#[cfg(test)]
mod tests;
