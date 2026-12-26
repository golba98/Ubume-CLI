//! Cases from the reference's `appSession.test.ts`.

use super::*;
use crate::clock::ManualClock;
use crate::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use crate::env::Platform;
use crate::session::types::{
    RunPlanBlock, RunProgressSource, RunStatus, RunStreamItem, RunStreamItemKind, StreamStatus,
    SystemEvent, ToolStatus,
};
use ubume_json::Tri;

fn clock() -> ManualClock {
    ManualClock::new(1_000.0)
}

/// `isAnimatedBusyState` from the status indicators.
fn is_animated_busy_state(state: &UiState) -> bool {
    matches!(
        state,
        UiState::Thinking { .. } | UiState::Responding { .. } | UiState::ShellRunning { .. }
    )
}

fn make_user_event(turn_id: i64) -> TimelineEvent {
    TimelineEvent::User(UserPromptEvent {
        id: 1,
        created_at: 1.0,
        prompt: "Do work".into(),
        turn_id,
    })
}

fn make_run(turn_id: i64) -> RunEvent {
    RunEvent {
        id: 2,
        created_at: 2.0,
        backend_id: "codex-subprocess".into(),
        backend_label: "Ubume".into(),
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::Linux),
        prompt: "Do work".into(),
        progress_entries: Vec::new(),
        status: RunStatus::Running,
        summary: "Running".into(),
        truncated_output: false,
        started_at: 2.0,
        duration_ms: None,
        tool_activities: Vec::new(),
        activity: Vec::new(),
        touched_file_count: 0,
        activity_summary: None,
        error_message: Tri::Null,
        turn_id,
        stream_items: None,
        response_segments: None,
        last_stream_seq: None,
        active_response_segment_id: Tri::Absent,
        plan: Tri::Absent,
        approved_plan: None,
        response_presentation: None,
    }
}

fn make_run_event(turn_id: i64) -> TimelineEvent {
    TimelineEvent::Run(Box::new(make_run(turn_id)))
}

fn make_assistant(turn_id: i64, content: &str) -> AssistantEvent {
    AssistantEvent {
        id: 3,
        created_at: 3.0,
        content: content.into(),
        content_chunks: Vec::new(),
        turn_id,
    }
}

fn make_system_event(id: i64, title: &str, content: &str) -> TimelineEvent {
    TimelineEvent::System(SystemEvent {
        id,
        created_at: id as f64,
        title: title.into(),
        content: content.into(),
    })
}

fn progress(id: &str, text: &str) -> BackendProgressUpdate {
    BackendProgressUpdate {
        id: id.into(),
        source: RunProgressSource::Reasoning,
        text: text.into(),
    }
}

fn tool(id: &str, command: &str, status: ToolStatus, completed_at: Option<f64>) -> RunToolActivity {
    RunToolActivity {
        authorization: None,
        id: id.into(),
        command: command.into(),
        status,
        started_at: 10.0,
        completed_at: completed_at.map_or(Tri::Absent, Tri::Value),
        summary: Tri::Absent,
        output: None,
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    }
}

fn state_with_active_run(turn_id: i64) -> SessionState {
    SessionState {
        active_events: vec![make_user_event(turn_id), make_run_event(turn_id)],
        ..SessionState::default()
    }
}

fn reduce(state: SessionState, action: SessionAction<'_>) -> SessionState {
    reduce_session_state(state, action, &clock())
}

fn ui(state: SessionState, action: UiStateAction) -> SessionState {
    reduce(state, SessionAction::UiAction(action))
}

fn assistant_delta(turn_id: i64, chunk: &str) -> SessionAction<'_> {
    SessionAction::RunAppendAssistantDelta {
        turn_id,
        run_id: 2,
        chunk: chunk.into(),
        event_factory: Box::new(move || make_assistant(turn_id, chunk)),
    }
}

fn finalize<'a>(
    turn_id: i64,
    status: RunOutcome,
    response: Option<&str>,
    factory_content: &'a str,
) -> FinalizeRun<'a> {
    FinalizeRun {
        run_id: 2,
        turn_id,
        status,
        message: None,
        response: response.map(str::to_string),
        duration_ms: None,
        response_presentation: None,
        question: None,
        assistant_factory: Box::new(move || make_assistant(turn_id, factory_content)),
    }
}

fn types(events: &[TimelineEvent]) -> Vec<&'static str> {
    events.iter().map(TimelineEvent::type_name).collect()
}

fn run_in(events: &[TimelineEvent]) -> &RunEvent {
    events
        .iter()
        .find_map(|event| match event {
            TimelineEvent::Run(run) => Some(&**run),
            _ => None,
        })
        .expect("a run event")
}

fn assistant_in(events: &[TimelineEvent]) -> &AssistantEvent {
    events
        .iter()
        .find_map(|event| match event {
            TimelineEvent::Assistant(assistant) => Some(assistant),
            _ => None,
        })
        .expect("an assistant event")
}

fn kinds(run: &RunEvent) -> Vec<&'static str> {
    run.stream_items
        .iter()
        .flatten()
        .map(|item| item.kind.id())
        .collect()
}

fn plan_text(run: &RunEvent) -> String {
    run.plan.value().map(RunPlanBlock::text).unwrap_or_default()
}

fn segment_text(run: &RunEvent, index: usize) -> String {
    run.response_segments.as_ref().expect("segments")[index].text()
}

fn count(events: &[TimelineEvent], name: &str) -> usize {
    events
        .iter()
        .filter(|event| event.type_name() == name)
        .count()
}

#[test]
fn initial_session_state_can_seed_static_home_events() {
    let home = make_system_event(99, "Launch mode", "Ready");
    let state = SessionState::new(vec![home.clone()]);
    assert_eq!(state.static_events, [home]);
    assert!(state.active_events.is_empty());
    assert_eq!(state.ui_state, UiState::Idle);
    assert_eq!(state.input_value, "");
}

#[test]
fn submit_prompt_run_atomically_clears_composer_records_history_appends_one_turn_and_enters_thinking()
 {
    let turn_id = 50;
    let initial = SessionState {
        input_value: "hello".into(),
        cursor: 5,
        history: vec!["older".into()],
        ..SessionState::default()
    };
    let state = reduce(
        initial,
        SessionAction::SubmitPromptRun {
            history_value: Some("hello".into()),
            preserve_input: false,
            events: vec![make_user_event(turn_id), make_run_event(turn_id)],
            turn_id,
            run_id: 2,
        },
    );
    assert_eq!(state.input_value, "");
    assert_eq!(state.cursor, 0);
    assert_eq!(state.history, ["hello", "older"]);
    assert_eq!(types(&state.active_events), ["user", "run"]);
    assert_eq!(state.ui_state, UiState::Thinking { turn_id });
    assert!(state.static_events.is_empty());
}

#[test]
fn busy_lifecycle_preserves_one_canonical_active_turn_until_finalization() {
    let turn_id = 51;
    let mut state = reduce(
        SessionState::default(),
        SessionAction::SubmitPromptRun {
            history_value: Some("hello".into()),
            preserve_input: false,
            events: vec![make_user_event(turn_id), make_run_event(turn_id)],
            turn_id,
            run_id: 2,
        },
    );
    state = reduce(state, assistant_delta(turn_id, "Hello"));
    state = reduce(
        state,
        SessionAction::RunMarkFinalAnswerObserved {
            run_id: 2,
            turn_id,
            response: Some("Hello".into()),
        },
    );
    assert_eq!(types(&state.active_events), ["user", "run", "assistant"]);
    assert!(state.static_events.is_empty());

    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, None, "")),
    );
    assert!(state.active_events.is_empty());
    assert_eq!(types(&state.static_events), ["user", "run", "assistant"]);
    assert_eq!(count(&state.static_events, "user"), 1);
    assert_eq!(count(&state.static_events, "assistant"), 1);
    assert_eq!(state.ui_state, UiState::Idle);
}

#[test]
fn clear_transcript_removes_all_rendered_transcript_event_state_and_preserves_prompt_history() {
    let turn_id = 7;
    let shell = TimelineEvent::Shell(ShellEvent {
        id: 10,
        created_at: 10.0,
        command: "echo stale".into(),
        lines: vec!["stale shell output".into()],
        stderr_lines: Vec::new(),
        earlier_lines: 0,
        summary: Tri::Value("Executed shell".into()),
        status: ToolStatus::Completed,
        exit_code: Some(0),
        duration_ms: Some(20.0),
    });
    let mut finished = make_run(turn_id);
    finished.status = RunStatus::Completed;
    finished.duration_ms = Some(100.0);
    let state = SessionState {
        static_events: vec![
            make_user_event(turn_id),
            TimelineEvent::Run(Box::new(finished)),
            TimelineEvent::Assistant(make_assistant(turn_id, "stale assistant")),
            shell,
            make_system_event(11, "Mode", "Updated"),
        ],
        active_events: vec![
            make_user_event(turn_id + 1),
            make_run_event(turn_id + 1),
            TimelineEvent::Assistant(make_assistant(turn_id + 1, "streaming")),
        ],
        ui_state: UiState::Responding {
            turn_id: turn_id + 1,
        },
        input_value: "/clear".into(),
        cursor: 6,
        history: vec!["Hello".into()],
        ..SessionState::default()
    };
    let cleared = reduce(
        state.clone(),
        SessionAction::ClearTranscript { seed_events: None },
    );
    assert!(cleared.static_events.is_empty());
    assert!(cleared.active_events.is_empty());
    assert_eq!(cleared.ui_state, UiState::Idle);
    assert_eq!(cleared.clear_count, state.clear_count + 1);
    assert_eq!(cleared.clear_epoch, state.clear_epoch + 1);
    assert_eq!(cleared.history, ["Hello"]);
}

#[test]
fn clear_transcript_can_seed_the_clean_home_screen_events() {
    let state = SessionState {
        static_events: vec![
            make_user_event(1),
            TimelineEvent::Assistant(make_assistant(1, "old answer")),
        ],
        active_events: vec![make_user_event(2), make_run_event(2)],
        ui_state: UiState::Thinking { turn_id: 2 },
        input_value: "/clear".into(),
        cursor: 6,
        history: vec!["old prompt".into()],
        ..SessionState::default()
    };
    let launch = make_system_event(20, "Launch mode", "Ready");
    let migration = make_system_event(21, "Provider migrated", "Reverted to Local.");
    let cleared = reduce(
        state.clone(),
        SessionAction::ClearTranscript {
            seed_events: Some(vec![launch.clone(), migration.clone()]),
        },
    );
    assert_eq!(cleared.static_events, [launch, migration]);
    assert!(cleared.active_events.is_empty());
    assert_eq!(cleared.ui_state, UiState::Idle);
    assert_eq!(cleared.clear_count, state.clear_count + 1);
    assert_eq!(cleared.clear_epoch, state.clear_epoch + 1);
    assert_eq!(cleared.history, ["old prompt"]);
}

#[test]
fn finalize_run_preserves_streamed_content_when_response_is_undefined() {
    let turn_id = 1;
    let mut state = state_with_active_run(turn_id);
    state = reduce(state, assistant_delta(turn_id, "Streamed response text"));
    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, None, "")),
    );
    assert_eq!(
        assistant_in(&state.static_events).content,
        "Streamed response text"
    );
}

#[test]
fn finalize_run_stores_the_fixed_elapsed_duration_supplied_by_the_app() {
    let turn_id = 11;
    let mut action = finalize(turn_id, RunOutcome::Completed, Some("Done"), "Done");
    action.duration_ms = Some(9876.0);
    let state = reduce(
        state_with_active_run(turn_id),
        SessionAction::FinalizeRun(action),
    );
    assert_eq!(run_in(&state.static_events).duration_ms, Some(9876.0));
}

#[test]
fn finalize_run_replaces_streamed_content_when_response_differs() {
    let turn_id = 2;
    let mut state = state_with_active_run(turn_id);
    state = reduce(state, assistant_delta(turn_id, "Partial streamed text"));
    let full = "Full sanitized response with additional content";
    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, Some(full), full)),
    );
    assert_eq!(assistant_in(&state.static_events).content, full);
}

#[test]
fn run_append_assistant_delta_transitions_ui_state_to_responding() {
    let turn_id = 3;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    assert_eq!(state.ui_state, UiState::Thinking { turn_id });
    state = reduce(state, assistant_delta(turn_id, "First chunk"));
    assert_eq!(state.ui_state, UiState::Responding { turn_id });
}

#[test]
fn finalize_run_after_assistant_delta_transitions_ui_state_to_idle() {
    let turn_id = 35;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(state, assistant_delta(turn_id, "Done."));
    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, None, "")),
    );
    assert_eq!(state.ui_state, UiState::Idle);
    assert!(!is_animated_busy_state(&state.ui_state));
}

#[test]
fn run_mark_final_answer_observed_completes_visible_answer_without_thinking_animation() {
    let turn_id = 36;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(state, assistant_delta(turn_id, "READY"));
    state = reduce(
        state,
        SessionAction::RunMarkFinalAnswerObserved {
            run_id: 2,
            turn_id,
            response: Some("READY".into()),
        },
    );
    assert_eq!(state.ui_state, UiState::AnswerVisible { turn_id });
    assert!(!is_animated_busy_state(&state.ui_state));
    assert!(state.ui_state.is_busy());
    let run = run_in(&state.active_events);
    assert_eq!(
        run.response_segments
            .as_ref()
            .map(|segments| segments[0].status),
        Some(StreamStatus::Completed)
    );
}

fn make_plan_run_event(turn_id: i64) -> TimelineEvent {
    let mut run = make_run(turn_id);
    run.response_presentation = Some(ResponsePresentation::Plan);
    run.stream_items = Some(Vec::new());
    run.response_segments = Some(Vec::new());
    run.last_stream_seq = Some(0);
    run.active_response_segment_id = Tri::Null;
    run.plan = Tri::Null;
    TimelineEvent::Run(Box::new(run))
}

fn plan_state(turn_id: i64) -> SessionState {
    let state = SessionState {
        active_events: vec![make_user_event(turn_id), make_plan_run_event(turn_id)],
        ..SessionState::default()
    };
    ui(state, UiStateAction::PromptRunStarted { turn_id })
}

fn plan_delta(turn_id: i64, chunk: &str) -> SessionAction<'static> {
    SessionAction::RunAppendPlanDelta {
        turn_id,
        run_id: 2,
        chunk: chunk.into(),
    }
}

fn upsert(activity: RunToolActivity) -> SessionAction<'static> {
    SessionAction::RunUpsertToolActivity {
        run_id: 2,
        activity,
    }
}

#[test]
fn plan_mode_chatter_before_a_tool_is_demoted_to_prose_and_the_plan_block_re_opens_after_the_tool()
{
    let turn_id = 37;
    let mut state = plan_state(turn_id);
    state = reduce(state, plan_delta(turn_id, "Let me check."));
    state = reduce(
        state,
        upsert(tool(
            "tool-1",
            "Get-Content src/app.tsx",
            ToolStatus::Completed,
            Some(20.0),
        )),
    );
    let run = run_in(&state.active_events);
    assert_eq!(kinds(run), ["response", "action"]);
    assert_eq!(run.plan, Tri::Null);
    assert_eq!(segment_text(run, 0), "Let me check.");

    state = reduce(state, plan_delta(turn_id, "1. Inspect\n"));
    state = reduce(state, plan_delta(turn_id, "2. Render panel"));
    let run = run_in(&state.active_events);
    assert_eq!(kinds(run), ["response", "action", "plan"]);
    assert_eq!(plan_text(run), "1. Inspect\n2. Render panel");

    let mut action = finalize(
        turn_id,
        RunOutcome::Completed,
        Some("Let me check.\n1. Inspect\n2. Render panel"),
        "should not render",
    );
    action.response_presentation = Some(ResponsePresentation::Plan);
    state = reduce(state, SessionAction::FinalizeRun(action));
    let run = run_in(&state.static_events);
    assert_eq!(
        run.plan.value().map(|plan| plan.status),
        Some(StreamStatus::Completed)
    );
    assert_eq!(plan_text(run), "1. Inspect\n2. Render panel");
    assert_eq!(kinds(run), ["response", "action", "plan"]);
    let seqs: Vec<u64> = run
        .stream_items
        .iter()
        .flatten()
        .map(|item| item.stream_seq)
        .collect();
    assert_eq!(seqs, [1, 2, 4]);
    assert_eq!(segment_text(run, 0), "Let me check.");
    assert_eq!(count(&state.static_events, "assistant"), 0);
}

#[test]
fn run_mark_final_answer_observed_on_a_plan_run_does_not_synthesize_a_response_segment() {
    let turn_id = 40;
    let mut state = plan_state(turn_id);
    state = reduce(state, plan_delta(turn_id, "1. Inspect"));
    state = reduce(
        state,
        SessionAction::RunMarkFinalAnswerObserved {
            run_id: 2,
            turn_id,
            response: Some("1. Inspect".into()),
        },
    );
    let run = run_in(&state.active_events);
    assert_eq!(run.response_segments, Some(Vec::new()));
    assert_eq!(kinds(run), ["plan"]);
    assert_eq!(plan_text(run), "1. Inspect");
}

#[test]
fn run_mark_final_answer_observed_on_a_plan_run_keeps_demoted_chatter_intact() {
    let turn_id = 41;
    let mut state = plan_state(turn_id);
    state = reduce(state, plan_delta(turn_id, "Let me check."));
    state = reduce(
        state,
        upsert(tool("tool-1", "ls", ToolStatus::Completed, Some(20.0))),
    );
    state = reduce(state, plan_delta(turn_id, "1. Inspect"));
    state = reduce(
        state,
        SessionAction::RunMarkFinalAnswerObserved {
            run_id: 2,
            turn_id,
            response: Some("Let me check.\n1. Inspect".into()),
        },
    );
    let run = run_in(&state.active_events);
    assert_eq!(run.response_segments.as_ref().map(Vec::len), Some(1));
    assert_eq!(segment_text(run, 0), "Let me check.");
    assert_eq!(kinds(run), ["response", "action", "plan"]);
    assert_eq!(plan_text(run), "1. Inspect");
}

#[test]
fn finalize_run_with_plan_presentation_creates_visible_plan_from_final_response_without_deltas() {
    let turn_id = 38;
    let mut state = state_with_active_run(turn_id);
    state = reduce(
        state,
        upsert(tool(
            "tool-1",
            "rg --files",
            ToolStatus::Completed,
            Some(20.0),
        )),
    );
    let plan = "1. Inspect files\n2. Update the timeline cache";
    let mut action = finalize(
        turn_id,
        RunOutcome::Completed,
        Some(plan),
        "should not render",
    );
    action.response_presentation = Some(ResponsePresentation::Plan);
    state = reduce(state, SessionAction::FinalizeRun(action));
    let run = run_in(&state.static_events);
    assert_eq!(
        run.plan.value().map(|plan| plan.status),
        Some(StreamStatus::Completed)
    );
    assert_eq!(plan_text(run), plan);
    assert_eq!(kinds(run), ["action", "plan"]);
    assert_eq!(count(&state.static_events, "assistant"), 0);
}

#[test]
fn finalize_run_for_approved_plan_execution_keeps_approved_plan_and_records_assistant_response() {
    let turn_id = 39;
    let approved = "1. Inspect files\n2. Render panel";
    let mut run = make_run(turn_id);
    run.plan = Tri::Value(RunPlanBlock {
        id: "plan-2".into(),
        stream_seq: 1,
        chunks: vec![approved.into()],
        status: StreamStatus::Completed,
        started_at: 2.0,
    });
    run.approved_plan = Some(approved.into());
    run.stream_items = Some(vec![RunStreamItem {
        stream_seq: 1,
        kind: RunStreamItemKind::Plan,
        ref_id: "plan-2".into(),
    }]);
    run.response_segments = Some(Vec::new());
    run.last_stream_seq = Some(1);
    run.active_response_segment_id = Tri::Null;
    let state = SessionState {
        active_events: vec![make_user_event(turn_id), TimelineEvent::Run(Box::new(run))],
        ..SessionState::default()
    };
    let done = "Implemented the approved plan.";
    let state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, Some(done), done)),
    );
    let run = run_in(&state.static_events);
    assert_eq!(plan_text(run), approved);
    assert_eq!(kinds(run), ["plan", "response"]);
    assert_eq!(assistant_in(&state.static_events).content, done);
}

#[test]
fn finalize_run_for_canceled_thinking_only_run_transitions_ui_state_to_idle() {
    let turn_id = 36;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Canceled, None, "")),
    );
    assert_eq!(state.ui_state, UiState::Idle);
    assert!(!is_animated_busy_state(&state.ui_state));
}

#[test]
fn finalize_run_for_failed_run_records_error_and_exits_busy_animation() {
    let turn_id = 37;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    let mut action = finalize(turn_id, RunOutcome::Failed, None, "");
    action.message = Some("Provider exploded".into());
    state = reduce(state, SessionAction::FinalizeRun(action));
    let run = run_in(&state.static_events);
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error_message, Tri::Value("Provider exploded".into()));
    assert_eq!(
        state.ui_state,
        UiState::Error {
            turn_id,
            message: "Provider exploded".into()
        }
    );
    assert!(!is_animated_busy_state(&state.ui_state));
}

#[test]
fn stale_run_append_assistant_delta_does_not_mutate_current_ui_state() {
    let current = 38;
    let state = ui(
        state_with_active_run(current),
        UiStateAction::PromptRunStarted { turn_id: current },
    );
    let after = reduce(state.clone(), assistant_delta(current - 1, "late chunk"));
    assert_eq!(after, state);
    assert_eq!(after.ui_state, UiState::Thinking { turn_id: current });
}

#[test]
fn run_apply_progress_updates_preserves_separate_entries_and_updates_by_id() {
    let turn_id = 30;
    let mut state = state_with_active_run(turn_id);
    state = reduce(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![
                progress("progress-1", "Checking files"),
                progress("progress-2", "Comparing snapshots"),
            ],
        },
    );
    state = reduce(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress(
                "progress-1",
                "Checking files\n\nFound two candidates",
            )],
        },
    );
    let run = run_in(&state.active_events);
    assert_eq!(run.progress_entries.len(), 2);
    let first = &run.progress_entries[0];
    assert_eq!(first.text, "Checking files\n\nFound two candidates");
    assert_eq!(first.blocks.len(), 2);
    assert_eq!(first.blocks[0].text, "Checking files");
    assert_eq!(first.blocks[0].status, StreamStatus::Completed);
    assert_eq!(first.blocks[1].text, "Found two candidates");
    assert_eq!(run.progress_entries[1].text, "Comparing snapshots");
    assert_eq!(
        run.progress_entries[1].blocks[0].text,
        "Comparing snapshots"
    );
}

#[test]
fn run_apply_progress_updates_keeps_completed_block_identities_stable_while_the_active_block_grows()
{
    let turn_id = 31;
    let clock = ManualClock::new(1_000.0);
    let mut state = reduce_session_state(
        state_with_active_run(turn_id),
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress(
                "progress-1",
                "Inspecting workspace\n\nSwitching to scratch files",
            )],
        },
        &clock,
    );
    let first = run_in(&state.active_events).progress_entries[0].clone();
    clock.advance(std::time::Duration::from_millis(5));
    state = reduce_session_state(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress(
                "progress-1",
                "Inspecting workspace\n\nSwitching to scratch files in repo root",
            )],
        },
        &clock,
    );
    let second = &run_in(&state.active_events).progress_entries[0];
    // The completed block is untouched, down to its update time; the active one changed.
    assert_eq!(second.blocks[0], first.blocks[0]);
    assert_ne!(second.blocks[1], first.blocks[1]);
    assert_eq!(
        second.blocks[1].text,
        "Switching to scratch files in repo root"
    );
}

#[test]
fn reducer_preserves_response_action_response_ordering_across_dispatched_callbacks() {
    let turn_id = 32;
    let mut state = state_with_active_run(turn_id);
    state = reduce(state, assistant_delta(turn_id, "First segment."));
    state = reduce(
        state,
        upsert(tool(
            "tool-1",
            "Get-Content README.md",
            ToolStatus::Completed,
            Some(20.0),
        )),
    );
    state = reduce(state, assistant_delta(turn_id, "Second segment."));
    let run = run_in(&state.active_events);
    assert_eq!(kinds(run), ["response", "action", "response"]);
    assert_eq!(segment_text(run, 0), "First segment.");
    assert_eq!(segment_text(run, 1), "Second segment.");
}

#[test]
fn run_apply_live_updates_applies_ordered_busy_updates_in_one_reducer_action() {
    let turn_id = 34;
    let mut state = ui(
        state_with_active_run(turn_id),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(
        state,
        SessionAction::RunApplyLiveUpdates {
            turn_id,
            run_id: 2,
            updates: vec![
                LiveRenderUpdate::Progress {
                    update: progress("think-1", "Inspecting files"),
                },
                LiveRenderUpdate::Tool {
                    activity: tool("tool-1", "Get-Content README.md", ToolStatus::Running, None),
                },
                LiveRenderUpdate::Assistant {
                    chunk: "First segment.".into(),
                },
                LiveRenderUpdate::Tool {
                    activity: tool(
                        "tool-1",
                        "Get-Content README.md",
                        ToolStatus::Completed,
                        Some(20.0),
                    ),
                },
                LiveRenderUpdate::Assistant {
                    chunk: "Second segment.".into(),
                },
            ],
            assistant_event_factory: Box::new(move |chunk: &str| AssistantEvent {
                content_chunks: vec![chunk.to_string()],
                ..make_assistant(turn_id, "")
            }),
        },
    );
    let run = run_in(&state.active_events);
    let assistant = assistant_in(&state.active_events);
    assert_eq!(state.ui_state, UiState::Responding { turn_id });
    assert_eq!(kinds(run), ["thinking", "action", "response"]);
    assert_eq!(assistant.id, 3);
    assert_eq!(
        assistant.content_chunks,
        ["First segment.", "Second segment."]
    );
    assert_eq!(run.tool_activities[0].status, ToolStatus::Completed);
}

#[test]
fn first_prompt_lifecycle_exposes_progress_before_finalization_and_preserves_chronological_stream_order()
 {
    let turn_id = 33;
    let mut run = make_run(turn_id);
    run.summary = "Codex is starting...".into();
    let mut state = ui(
        SessionState::default(),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(
        state,
        SessionAction::SetActiveEvents {
            events: vec![make_user_event(turn_id), TimelineEvent::Run(Box::new(run))],
        },
    );
    assert_eq!(state.ui_state, UiState::Thinking { turn_id });
    assert_eq!(types(&state.active_events), ["user", "run"]);
    assert_eq!(run_in(&state.active_events).summary, "Codex is starting...");

    state = reduce(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress("think-1", "Codex is checking project structure.")],
        },
    );
    state = reduce(
        state,
        upsert(tool("tool-1", "Get-ChildItem", ToolStatus::Running, None)),
    );
    state = reduce(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress("think-2", "Codex is validating the startup flow.")],
        },
    );
    state = reduce(state, assistant_delta(turn_id, "Final answer."));
    assert_eq!(
        kinds(run_in(&state.active_events)),
        ["thinking", "action", "thinking", "response"]
    );

    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(turn_id, RunOutcome::Completed, None, "")),
    );
    assert_eq!(
        kinds(run_in(&state.static_events)),
        ["thinking", "action", "thinking", "response"]
    );
    assert_eq!(assistant_in(&state.static_events).content, "Final answer.");
}

#[test]
fn finalize_run_preserves_construction_trail_and_appends_final_response_after_actions() {
    let turn_id = 34;
    let mut run = make_run(turn_id);
    run.summary = "Codex is starting...".into();
    let mut state = ui(
        SessionState::default(),
        UiStateAction::PromptRunStarted { turn_id },
    );
    state = reduce(
        state,
        SessionAction::SetActiveEvents {
            events: vec![make_user_event(turn_id), TimelineEvent::Run(Box::new(run))],
        },
    );
    state = reduce(
        state,
        SessionAction::RunApplyProgressUpdates {
            run_id: 2,
            updates: vec![progress("think-1", "Inspecting 5-Date Verification.")],
        },
    );
    let mut read = tool(
        "tool-1",
        "Get-Content 5-Date-Verification.md",
        ToolStatus::Completed,
        Some(20.0),
    );
    read.summary = Tri::Value("Read 42 lines".into());
    state = reduce(state, upsert(read));
    state = reduce(
        state,
        SessionAction::FinalizeRun(finalize(
            turn_id,
            RunOutcome::Completed,
            Some("Final answer."),
            "Final answer.",
        )),
    );
    let run = run_in(&state.static_events);
    assert_eq!(kinds(run), ["thinking", "action", "response"]);
    assert_eq!(run.tool_activities[0].status, ToolStatus::Completed);
    assert_eq!(segment_text(run, 0), "Final answer.");
    assert_eq!(assistant_in(&state.static_events).content, "Final answer.");
}

#[test]
fn finalized_runs_retain_their_runtime_snapshot_after_unrelated_state_changes() {
    let turn_id = 4;
    let state = reduce(
        state_with_active_run(turn_id),
        SessionAction::FinalizeRun(finalize(
            turn_id,
            RunOutcome::Completed,
            Some("Done"),
            "Done",
        )),
    );
    let expected = resolve_runtime_config(&default_runtime_config(), Platform::Linux);
    let run = run_in(&state.static_events);
    assert_eq!(run.runtime.model, expected.model);
    assert_eq!(run.runtime.policy, expected.policy);
}

#[test]
fn initial_session_state_has_external_cli_status_idle() {
    assert_eq!(
        SessionState::default().external_cli_status,
        ExternalCliStatus::Idle
    );
}

#[test]
fn set_external_cli_status_transitions_idle_to_starting() {
    let next = reduce(
        SessionState::default(),
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Starting),
    );
    assert_eq!(next.external_cli_status, ExternalCliStatus::Starting);
}

#[test]
fn set_external_cli_status_transitions_starting_to_ready() {
    let state = reduce(
        SessionState::default(),
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Starting),
    );
    let next = reduce(
        state,
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Ready),
    );
    assert_eq!(next.external_cli_status, ExternalCliStatus::Ready);
}

#[test]
fn set_external_cli_status_is_a_no_op_when_status_is_already_the_same() {
    let state = reduce(
        SessionState::default(),
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Ready),
    );
    let again = reduce(
        state.clone(),
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Ready),
    );
    assert_eq!(again, state);
}

#[test]
fn submit_prompt_run_does_not_change_external_cli_status_when_provider_is_already_ready() {
    let state = reduce(
        SessionState::default(),
        SessionAction::SetExternalCliStatus(ExternalCliStatus::Ready),
    );
    let next = reduce(
        state,
        SessionAction::SubmitPromptRun {
            history_value: None,
            preserve_input: false,
            events: vec![make_user_event(99), make_run_event(99)],
            turn_id: 99,
            run_id: 2,
        },
    );
    assert_eq!(next.external_cli_status, ExternalCliStatus::Ready);
}

#[test]
fn the_user_prompt_of_a_turn_is_found_by_turn() {
    let events = [make_user_event(4), make_run_event(4)];
    assert_eq!(find_user_prompt(&events, 4).map(|user| user.id), Some(1));
    assert!(find_user_prompt(&events, 5).is_none());
}

#[test]
fn a_finalize_for_a_run_that_already_left_still_settles_the_turn() {
    let turn_id = 8;
    let state = ui(
        SessionState::default(),
        UiStateAction::PromptRunStarted { turn_id },
    );
    let mut action = finalize(turn_id, RunOutcome::Completed, None, "");
    action.question = Some("Which file?".into());
    let state = reduce(state, SessionAction::FinalizeRun(action));
    assert_eq!(
        state.ui_state,
        UiState::AwaitingUserAction {
            turn_id,
            question: "Which file?".into()
        }
    );
    assert!(state.static_events.is_empty());
}
