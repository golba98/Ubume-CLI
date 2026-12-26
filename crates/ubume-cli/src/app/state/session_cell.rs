//! The conversation on screen, with its drawn and its latest form.
//!
//! [`State`](crate::runtime::state::State) explains why handlers read the drawn value. The
//! transcript is too long to copy for that on every change, so a [`SessionCell`] holds one
//! [`SessionState`], the latest, and beside it a copy of only the small fields as drawn.
//! Views are drawn right after a commit, when the two are the same, and may read
//! [`latest`](SessionCell::latest).
//!
//! The events themselves can differ from the drawn ones only for a later key of the same
//! terminal read. The application calls [`keep_drawn_events`](SessionCell::keep_drawn_events)
//! before it handles a read of several keys; the first change to the events then copies them.

use ubume_core::clock::Clock;
use ubume_core::perf::{bench_trace, render_debug};
use ubume_core::session::app_session::{SessionAction, SessionState, reduce_session_state};
use ubume_core::session::chat_lifecycle::ui_state_kind;
use ubume_core::session::live_render_scheduler::LiveRenderUpdate;
use ubume_core::session::types::{ExternalCliStatus, TimelineEvent, UiState};
use ubume_json::{Object, Value, json};

/// The small fields of the session as last drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawnSession {
    pub ui_state: UiState,
    pub external_cli_status: ExternalCliStatus,
    pub input_value: String,
    /// In UTF-16 units.
    pub cursor: usize,
    pub history: Vec<String>,
    pub clear_count: u64,
    pub clear_epoch: u64,
    pub static_events: usize,
    pub active_events: usize,
}

impl DrawnSession {
    fn of(state: &SessionState) -> DrawnSession {
        DrawnSession {
            ui_state: state.ui_state.clone(),
            external_cli_status: state.external_cli_status,
            input_value: state.input_value.clone(),
            cursor: state.cursor,
            history: state.history.clone(),
            clear_count: state.clear_count,
            clear_epoch: state.clear_epoch,
            static_events: state.static_events.len(),
            active_events: state.active_events.len(),
        }
    }
}

struct KeptEvents {
    static_events: Vec<TimelineEvent>,
    active_events: Vec<TimelineEvent>,
}

/// See the module documentation.
pub struct SessionCell {
    latest: SessionState,
    drawn: DrawnSession,
    /// Whether the next change to the events must copy them first.
    keep_events: bool,
    kept: Option<KeptEvents>,
    /// The actions since the last commit, for the diagnostics.
    actions: Vec<&'static str>,
    version: u64,
    static_version: u64,
}

impl SessionCell {
    /// A session that starts with `static_events` in its transcript.
    pub fn new(static_events: Vec<TimelineEvent>) -> SessionCell {
        let latest = SessionState::new(static_events);
        SessionCell {
            drawn: DrawnSession::of(&latest),
            latest,
            keep_events: false,
            kept: None,
            actions: Vec::new(),
            version: 0,
            static_version: 0,
        }
    }

    /// The fields as last drawn: the reference's `sessionState` in a handler.
    pub fn get(&self) -> &DrawnSession {
        &self.drawn
    }

    /// The session with every action applied: the reference's `getSessionState()`.
    pub fn latest(&self) -> &SessionState {
        &self.latest
    }

    /// The finished events as last drawn.
    pub fn drawn_static_events(&self) -> &[TimelineEvent] {
        self.kept
            .as_ref()
            .map_or(&self.latest.static_events, |kept| &kept.static_events)
    }

    /// The live events as last drawn.
    pub fn drawn_active_events(&self) -> &[TimelineEvent] {
        self.kept
            .as_ref()
            .map_or(&self.latest.active_events, |kept| &kept.active_events)
    }

    /// A number that changes whenever the finished events do.
    pub fn static_version(&self) -> u64 {
        self.static_version
    }

    /// Makes the drawn events available until the next commit, whatever changes meanwhile.
    pub fn keep_drawn_events(&mut self) {
        self.keep_events = true;
    }

    /// Applies `action` to the latest session.
    pub fn dispatch(&mut self, action: SessionAction<'_>, clock: &dyn Clock) {
        if self.keep_events && self.kept.is_none() && may_change_events(&action) {
            self.kept = Some(KeptEvents {
                static_events: self.latest.static_events.clone(),
                active_events: self.latest.active_events.clone(),
            });
        }
        if may_change_events(&action) && !changes_live_events_only(&action) {
            self.static_version += 1;
        }
        self.actions.push(action.type_name());
        let texts = match &action {
            SessionAction::RunApplyLiveUpdates { updates, .. }
                if bench_trace::stream_trace_enabled() =>
            {
                updates.iter().map(update_text).collect()
            }
            _ => Vec::new(),
        };
        let state = std::mem::take(&mut self.latest);
        self.latest = reduce_session_state(state, action, clock);
        for text in texts {
            bench_trace::stream_mark("reduce", Some(&text));
        }
    }

    /// Makes the latest session the drawn one. Returns whether any action was applied.
    pub fn commit(&mut self) -> bool {
        self.keep_events = false;
        self.kept = None;
        if self.actions.is_empty() {
            return false;
        }
        let actions = std::mem::take(&mut self.actions);
        let next = DrawnSession::of(&self.latest);
        trace_commit(&actions, &self.drawn, &next);
        self.drawn = next;
        self.version += 1;
        if bench_trace::stream_trace_enabled() {
            trace_shown_text(&self.latest.active_events);
        }
        true
    }

    /// A number that differs after every commit that applied an action.
    pub fn version(&self) -> u64 {
        self.version
    }
}

fn may_change_events(action: &SessionAction<'_>) -> bool {
    !matches!(
        action,
        SessionAction::SetInput { .. }
            | SessionAction::ResetInput
            | SessionAction::PushHistory { .. }
            | SessionAction::HistoryUp
            | SessionAction::HistoryDown
            | SessionAction::UiAction(_)
            | SessionAction::SetExternalCliStatus(_)
    )
}

/// Whether `action` leaves every finished event alone: the updates of a running turn, which
/// come many times a second.
fn changes_live_events_only(action: &SessionAction<'_>) -> bool {
    matches!(
        action,
        SessionAction::SetActiveEvents { .. }
            | SessionAction::RunAppendActivity { .. }
            | SessionAction::RunApplyProgressUpdates { .. }
            | SessionAction::RunUpsertToolActivity { .. }
            | SessionAction::RunAppendPlanDelta { .. }
            | SessionAction::RunAppendAssistantDelta { .. }
            | SessionAction::RunApplyLiveUpdates { .. }
    )
}

fn update_text(update: &LiveRenderUpdate) -> String {
    match update {
        LiveRenderUpdate::Assistant { chunk } | LiveRenderUpdate::Plan { chunk } => chunk.clone(),
        other => ubume_json::to_string(other).unwrap_or_default(),
    }
}

/// Marks every text the new frame shows, to measure how long a streamed token took.
fn trace_shown_text(events: &[TimelineEvent]) {
    for event in events {
        match event {
            TimelineEvent::Assistant(reply) => {
                let text = format!("{}{}", reply.content, reply.content_chunks.concat());
                bench_trace::stream_mark("commit", Some(&text));
            }
            TimelineEvent::Run(run) => {
                for tool in &run.tool_activities {
                    bench_trace::stream_mark("commit", Some(&tool.command));
                }
            }
            _ => {}
        }
    }
}

fn trace_commit(actions: &[&str], previous: &DrawnSession, next: &DrawnSession) {
    let total = |session: &DrawnSession| session.static_events + session.active_events;
    render_debug::trace_timeline_update(|| {
        fields(json!({ "queuedActions": actions.len(), "actionTypes": actions }))
    });
    if (previous.static_events, previous.active_events) != (next.static_events, next.active_events)
    {
        render_debug::trace_event("transcript", "eventArrayLengthChange", || {
            fields(json!({
                "actionTypes": actions,
                "previousTotalLength": total(previous),
                "nextTotalLength": total(next),
                "previousStaticEventsLength": previous.static_events,
                "nextStaticEventsLength": next.static_events,
                "previousActiveEventsLength": previous.active_events,
                "nextActiveEventsLength": next.active_events,
                "previousUiStateKind": ui_state_kind(&previous.ui_state),
                "nextUiStateKind": ui_state_kind(&next.ui_state),
            }))
        });
    }
    if total(previous) > 0 && total(next) == 0 {
        render_debug::trace_blank_frame("Session", || {
            fields(json!({
                "reason": "transcript-length-dropped-to-zero",
                "actionTypes": actions,
                "previousTotalLength": total(previous),
                "previousStaticEventsLength": previous.static_events,
                "previousActiveEventsLength": previous.active_events,
                "nextUiStateKind": ui_state_kind(&next.ui_state),
            }))
        });
    }
}

fn fields(value: Value) -> Object {
    match value {
        Value::Object(fields) => fields,
        _ => Object::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::clock::ManualClock;
    use ubume_core::session::types::UserPromptEvent;

    fn prompt(id: i64) -> TimelineEvent {
        TimelineEvent::User(UserPromptEvent {
            id,
            created_at: 0.0,
            prompt: format!("prompt {id}"),
            turn_id: id,
        })
    }

    fn set_input(value: &str) -> SessionAction<'static> {
        SessionAction::SetInput {
            value: value.to_string(),
            cursor: None,
        }
    }

    #[test]
    fn handlers_read_the_drawn_fields_until_the_commit() {
        let clock = ManualClock::new(0.0);
        let mut session = SessionCell::new(vec![]);
        session.dispatch(set_input("hello"), &clock);
        assert_eq!(session.get().input_value, "");
        assert_eq!(session.latest().input_value, "hello");
        assert!(session.commit());
        assert_eq!(
            (session.get().input_value.as_str(), session.get().cursor),
            ("hello", 5)
        );
        assert_eq!(session.version(), 1);
        assert!(!session.commit());
        assert_eq!(session.version(), 1);
    }

    #[test]
    fn a_read_of_several_keys_still_sees_the_drawn_events() {
        let clock = ManualClock::new(0.0);
        let mut session = SessionCell::new(vec![prompt(1)]);
        session.keep_drawn_events();
        session.dispatch(set_input("x"), &clock);
        assert!(session.kept.is_none(), "typing copies no events");
        session.dispatch(SessionAction::AppendStaticEvent(prompt(2)), &clock);
        session.dispatch(SessionAction::AppendStaticEvent(prompt(3)), &clock);
        assert_eq!(session.drawn_static_events(), [prompt(1)]);
        assert_eq!(session.get().static_events, 1);
        assert_eq!(session.latest().static_events.len(), 3);
        assert!(session.commit());
        assert_eq!(session.drawn_static_events().len(), 3);
        session.dispatch(SessionAction::ClearTranscript { seed_events: None }, &clock);
        assert!(session.kept.is_none(), "one event at a time copies nothing");
        session.commit();
        assert_eq!(session.get().clear_count, 1);
        assert!(session.drawn_static_events().is_empty());
    }
}
