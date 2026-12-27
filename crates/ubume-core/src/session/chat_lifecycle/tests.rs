//! Cases from the reference's `chatLifecycle.test.ts`, plus checks of the details the
//! goldens rely on.

use super::*;
use crate::clock::ManualClock;
use crate::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use crate::env::Platform;
use crate::session::types::{ErrorEvent, SystemEvent};

fn test_runtime() -> ResolvedRuntimeConfig {
    resolve_runtime_config(&default_runtime_config(), Platform::Linux)
}

fn make_plan_run(
    approved_plan: Option<&str>,
    presentation: Option<ResponsePresentation>,
) -> RunEvent {
    create_run_event(
        RunEventParams {
            id: 7,
            backend_id: "codex-subprocess".into(),
            backend_label: "Ubume".into(),
            runtime: test_runtime(),
            prompt: "Plan it".into(),
            turn_id: 11,
            started_at_ms: Some(5.0),
            approved_plan: approved_plan.map(str::to_string),
            response_presentation: presentation,
        },
        &ManualClock::new(100.0),
    )
}

fn running_tool(id: &str) -> RunToolActivity {
    RunToolActivity {
        authorization: None,
        id: id.into(),
        command: format!("cmd {id}"),
        status: ToolStatus::Running,
        started_at: 10.0,
        completed_at: Tri::Absent,
        summary: Tri::Absent,
        output: None,
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    }
}

fn kinds(run: &RunEvent) -> Vec<&'static str> {
    run.stream_items
        .iter()
        .flatten()
        .map(|item| item.kind.id())
        .collect()
}

fn seqs(run: &RunEvent) -> Vec<u64> {
    run.stream_items
        .iter()
        .flatten()
        .map(|item| item.stream_seq)
        .collect()
}

fn plan_text(run: &RunEvent) -> String {
    run.plan.value().map(RunPlanBlock::text).unwrap_or_default()
}

fn system(id: i64, title: &str, content: &str) -> TimelineEvent {
    TimelineEvent::System(SystemEvent {
        id,
        created_at: id as f64 * 100.0,
        title: title.into(),
        content: content.into(),
    })
}

fn error(id: i64, title: &str, content: &str) -> TimelineEvent {
    TimelineEvent::Error(ErrorEvent {
        id,
        created_at: id as f64 * 100.0,
        title: title.into(),
        content: content.into(),
    })
}

fn ids(events: &[TimelineEvent]) -> Vec<i64> {
    events.iter().map(TimelineEvent::id).collect()
}

#[test]
fn committing_a_replacement_model_clears_stale_errors_without_dismissing_questions_or_active_runs()
{
    let action = UiStateAction::DismissTransient { only_error: true };
    assert_eq!(
        reduce_ui_state(
            &UiState::Error {
                turn_id: 1,
                message: "Model unavailable".into()
            },
            &action
        ),
        UiState::Idle
    );
    let question = UiState::AwaitingUserAction {
        turn_id: 2,
        question: "Continue?".into(),
    };
    assert_eq!(transition_ui_state(&question, &action), None);
    let running = UiState::Thinking { turn_id: 3 };
    assert_eq!(transition_ui_state(&running, &action), None);
}

#[test]
fn append_static_events_deduplicates_consecutive_identical_system_events() {
    let result = append_static_events(
        vec![system(1, "T1", "C1")],
        [system(2, "T1", "C1"), system(3, "T2", "C2")],
    );
    assert_eq!(ids(&result), [1, 3]);
}

#[test]
fn append_static_events_deduplicates_consecutive_identical_error_events() {
    let result = append_static_events(
        vec![error(1, "E1", "M1")],
        [error(2, "E1", "M1"), error(3, "E2", "M2")],
    );
    assert_eq!(ids(&result), [1, 3]);
}

#[test]
fn append_static_events_does_not_deduplicate_different_event_types_with_same_content() {
    let result = append_static_events(vec![system(1, "Same", "Same")], [error(2, "Same", "Same")]);
    assert_eq!(ids(&result), [1, 2]);
}

#[test]
fn append_static_events_does_not_deduplicate_non_consecutive_duplicates() {
    let result = append_static_events(
        vec![system(1, "T1", "C1")],
        [system(2, "T2", "C2"), system(3, "T1", "C1")],
    );
    assert_eq!(ids(&result), [1, 2, 3]);
}

#[test]
fn create_run_event_stores_response_presentation_on_the_run_event() {
    assert_eq!(
        make_plan_run(None, Some(ResponsePresentation::Plan)).response_presentation,
        Some(ResponsePresentation::Plan)
    );
    assert_eq!(
        make_plan_run(None, None).response_presentation,
        Some(ResponsePresentation::Assistant)
    );
}

#[test]
fn an_execution_run_seeded_without_approved_plan_carries_no_plan_block_to_re_render() {
    let run = make_plan_run(None, None);
    assert_eq!(run.plan, Tri::Null);
    assert_eq!(run.approved_plan, None);
    assert_eq!(run.stream_items, Some(Vec::new()));
    assert_eq!(run.last_stream_seq, Some(0));
}

#[test]
fn a_tool_insert_demotes_an_active_plan_block_into_a_completed_response_segment_at_the_same_stream_seq()
 {
    let clock = ManualClock::new(50.0);
    let mut run = append_run_plan_chunk(
        make_plan_run(None, Some(ResponsePresentation::Plan)),
        "Let me look",
        &clock,
    );
    run = upsert_run_tool_activity(run, &running_tool("tool-1"));

    assert_eq!(run.plan, Tri::Null);
    assert_eq!(
        run.response_segments,
        Some(vec![RunResponseSegment {
            id: "response-7-1".into(),
            stream_seq: 1,
            chunks: vec!["Let me look".into()],
            status: StreamStatus::Completed,
            started_at: 50.0,
        }])
    );
    assert_eq!(kinds(&run), ["response", "action"]);
    assert_eq!(seqs(&run), [1, 2]);
    assert_eq!(run.last_stream_seq, Some(2));
    assert_eq!(run.active_response_segment_id, Tri::Null);
}

#[test]
fn a_plan_delta_after_a_tool_starts_a_fresh_plan_block_at_the_tail() {
    let clock = ManualClock::new(50.0);
    let mut run = append_run_plan_chunk(
        make_plan_run(None, Some(ResponsePresentation::Plan)),
        "Let me look",
        &clock,
    );
    run = upsert_run_tool_activity(run, &running_tool("tool-1"));
    run = append_run_plan_chunk(run, "1. Do X", &clock);

    assert_eq!(kinds(&run), ["response", "action", "plan"]);
    assert_eq!(run.plan.value().map(|plan| plan.stream_seq), Some(3));
    assert_eq!(plan_text(&run), "1. Do X");
    assert_eq!(
        run.response_segments
            .as_ref()
            .map(|segments| segments[0].text()),
        Some("Let me look".to_string())
    );
}

#[test]
fn demotion_drops_an_empty_active_plan_block_instead_of_creating_an_empty_segment() {
    let clock = ManualClock::new(50.0);
    let mut run = append_run_plan_chunk(
        make_plan_run(None, Some(ResponsePresentation::Plan)),
        "   ",
        &clock,
    );
    run = upsert_run_tool_activity(run, &running_tool("tool-1"));

    assert_eq!(run.plan, Tri::Null);
    assert_eq!(run.response_segments, Some(Vec::new()));
    assert_eq!(kinds(&run), ["action"]);
}

#[test]
fn demotion_skips_approved_plan_blocks() {
    let run = upsert_run_tool_activity(
        make_plan_run(Some("1. Inspect"), Some(ResponsePresentation::Assistant)),
        &running_tool("tool-1"),
    );
    assert_eq!(plan_text(&run), "1. Inspect");
    assert_eq!(kinds(&run), ["plan", "action"]);
    assert_eq!(run.response_segments, Some(Vec::new()));
}

#[test]
fn merging_an_existing_tool_activity_does_not_demote_a_plan_block_a_second_time() {
    let clock = ManualClock::new(50.0);
    let mut run = append_run_plan_chunk(
        make_plan_run(None, Some(ResponsePresentation::Plan)),
        "Let me look",
        &clock,
    );
    run = upsert_run_tool_activity(run, &running_tool("tool-1"));
    run = append_run_plan_chunk(run, "1. Do X", &clock);
    run = upsert_run_tool_activity(
        run,
        &RunToolActivity {
            status: ToolStatus::Completed,
            completed_at: Tri::Value(20.0),
            ..running_tool("tool-1")
        },
    );

    assert_eq!(kinds(&run), ["response", "action", "plan"]);
    assert_eq!(plan_text(&run), "1. Do X");
    assert_eq!(run.response_segments.as_ref().map(Vec::len), Some(1));
}

#[test]
fn a_blocking_question_is_found_only_from_explicit_markers() {
    assert_eq!(
        extract_assistant_action_required("Shall I go on?").question,
        None
    );
    assert_eq!(
        extract_assistant_action_required("Done.\n[QUESTION]:  Which file? \nmore").question,
        Some("Which file?".into())
    );
    // `\s*` gives back a space so `.+` matches; the question is then blank.
    assert_eq!(
        extract_assistant_action_required("[QUESTION]:   ").question,
        Some(String::new())
    );
    assert_eq!(
        extract_assistant_action_required("[QUESTION]:\n").question,
        None
    );
    let block = "Intro\n**=====**\n**[ACTION REQUIRED]**\n**Verification Question:**\n  Is **this** right?\n\n  Really?\n=====\nOutro";
    assert_eq!(
        extract_assistant_action_required(block),
        ActionRequired {
            content: "Intro\n\nOutro".into(),
            question: Some("Is this right?\nReally?".into()),
        }
    );
}

#[test]
fn the_follow_up_prompt_carries_the_question_and_answer() {
    let prompt = build_follow_up_prompt("Fix it", "Which file?", "main.rs");
    assert!(prompt.starts_with("You are continuing an earlier task"));
    assert!(prompt.contains("Original task:\nFix it\n\nYour blocking question:\nWhich file?"));
    assert!(prompt.ends_with("exactly one [QUESTION]: line."));
}
