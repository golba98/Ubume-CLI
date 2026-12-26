//! Replays the run-lifecycle goldens dumped from the reference by
//! `parity/core/session_reducers_lifecycle.ts`: blocking-question detection, the follow-up
//! prompt, every UI-state transition, run creation, long random operation sequences on one
//! run, thinking text growing through many readable boundaries, and the static transcript's
//! duplicate rule. Times come from a clock that moves on every read, as in the script.

#[path = "session_reducers_support.rs"]
mod support;

use support::{
    TickingClock, canonical, digest, golden, int, json, opt_f64, opt_str, run_params,
    run_with_runtime, typed, ui_action, without_runtime,
};
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::providers::types::BackendProgressUpdate;
use ubume_core::session::chat_lifecycle::{
    RUN_OUTPUT_TRUNCATION_NOTICE, append_run_activity, append_run_plan_chunk,
    append_run_response_chunk, append_run_thinking, append_static_events, build_follow_up_prompt,
    cancel_run_event, complete_run_event, create_run_event, extract_assistant_action_required,
    fail_run_event, finalize_plan_block, finalize_response_segments, transition_ui_state,
    upsert_run_tool_activity,
};
use ubume_core::session::types::{RunEvent, RunProgressSource, TimelineEvent, UiState};
use ubume_json::Value;
use ubume_testkit::Report;

fn apply_op(run: RunEvent, op: &Value, clock: &TickingClock) -> RunEvent {
    let text = |key: &str| opt_str(op, key);
    match op["op"].as_str().unwrap_or_default() {
        "response" => append_run_response_chunk(run, &text("chunk").unwrap(), clock),
        "plan" => append_run_plan_chunk(run, &text("chunk").unwrap(), clock),
        "tool" => upsert_run_tool_activity(run, &typed(&op["activity"])),
        "activity" => append_run_activity(run, &typed::<Vec<_>>(&op["activity"])),
        "thinking" => append_run_thinking(run, &typed::<Vec<_>>(&op["updates"]), clock),
        "segments" => finalize_response_segments(run, text("finalResponse").as_deref(), clock),
        "finalizePlan" => finalize_plan_block(run, text("finalPlan").as_deref(), clock),
        "complete" => complete_run_event(run, opt_f64(op, "durationMs"), clock),
        "fail" => fail_run_event(
            run,
            text("summary").as_deref(),
            text("errorMessage").as_deref(),
            opt_f64(op, "durationMs"),
            clock,
        ),
        "cancel" => cancel_run_event(run, opt_f64(op, "durationMs"), clock),
        other => panic!("unknown op {other}"),
    }
}

#[test]
fn questions_and_follow_ups_match_the_reference() {
    let golden = golden("session_reducers_lifecycle.json");
    let mut report = Report::default();
    for case in golden["questions"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let got = extract_assistant_action_required(input);
        let want = &case["output"];
        report.check(
            || format!("content of {input:?}"),
            got.content.as_str(),
            want["content"].as_str().unwrap(),
        );
        report.check(
            || format!("question of {input:?}"),
            got.question.as_deref(),
            want["question"].as_str(),
        );
    }
    for case in golden["followUps"].as_array().unwrap() {
        let params = &case["params"];
        report.check(
            || format!("follow-up for {params}"),
            build_follow_up_prompt(
                params["originalPrompt"].as_str().unwrap(),
                params["assistantQuestion"].as_str().unwrap(),
                params["userAnswer"].as_str().unwrap(),
            ),
            case["output"].as_str().unwrap().to_string(),
        );
    }
    report.check(
        || "truncation notice".into(),
        RUN_OUTPUT_TRUNCATION_NOTICE,
        golden["truncationNotice"].as_str().unwrap(),
    );
    report.finish("lifecycle questions");
}

#[test]
fn ui_state_transitions_match_the_reference() {
    let golden = golden("session_reducers_lifecycle.json");
    let mut report = Report::default();
    for case in golden["uiStates"].as_array().unwrap() {
        let state: UiState = typed(&case["state"]);
        let action = ui_action(&case["action"]);
        let next = transition_ui_state(&state, &action);
        report.check(
            || format!("{} after {}: same object", case["state"], case["action"]),
            next.is_none(),
            case["same"].as_bool().unwrap(),
        );
        report.check(
            || format!("{} after {}", case["state"], case["action"]),
            canonical(&json(&next.unwrap_or(state))),
            canonical(&case["next"]),
        );
    }
    report.finish("lifecycle UI states");
}

#[test]
fn run_creation_matches_the_reference() {
    let golden = golden("session_reducers_lifecycle.json");
    let runtime: ResolvedRuntimeConfig = typed(&golden["runtime"]);
    let clock = TickingClock::new(golden["tick"].as_f64().unwrap());
    let mut report = Report::default();
    for case in golden["creates"].as_array().unwrap() {
        clock.set(case["now"].as_f64().unwrap());
        let run = create_run_event(run_params(&case["params"], &runtime), &clock);
        report.check(
            || format!("created from {}", case["params"]),
            canonical(&without_runtime(&run)),
            canonical(&case["run"]),
        );
    }
    report.finish("lifecycle run creation");
}

#[test]
fn run_operation_sequences_match_the_reference() {
    let golden = golden("session_reducers_runs.json");
    let clock = TickingClock::new(golden["tick"].as_f64().unwrap());
    let mut report = Report::default();
    for (index, case) in golden["runs"].as_array().unwrap().iter().enumerate() {
        let mut run = run_with_runtime(&case["start"], &golden["runtime"]);
        for (step, entry) in case["steps"].as_array().unwrap().iter().enumerate() {
            clock.set(entry["now"].as_f64().unwrap());
            run = apply_op(run, &entry["op"], &clock);
            report.check(
                || format!("run {index} step {step} after {}", entry["op"]),
                digest(&without_runtime(&run)),
                entry["hash"].as_str().unwrap().to_string(),
            );
        }
        report.check(
            || format!("run {index} at the end"),
            canonical(&without_runtime(&run)),
            canonical(&case["final"]),
        );
    }
    report.finish("lifecycle run sequences");
}

#[test]
fn thinking_streams_match_the_reference() {
    let golden = golden("session_reducers_lifecycle.json");
    let clock = TickingClock::new(golden["tick"].as_f64().unwrap());
    let mut report = Report::default();
    for (index, case) in golden["thinking"].as_array().unwrap().iter().enumerate() {
        let mut run = run_with_runtime(&case["start"], &golden["runtime"]);
        let full: Vec<char> = case["full"].as_str().unwrap().chars().collect();
        for (step, entry) in case["steps"].as_array().unwrap().iter().enumerate() {
            clock.set(entry["now"].as_f64().unwrap());
            let at = int(entry, "at") as usize;
            let source = RunProgressSource::from_id(entry["source"].as_str().unwrap()).unwrap();
            let mut updates = vec![BackendProgressUpdate {
                id: "p1".into(),
                source,
                text: full[..at].iter().collect(),
            }];
            if let Some(rewrite) = opt_str(entry, "rewrite") {
                updates.push(BackendProgressUpdate {
                    id: "p1".into(),
                    source: RunProgressSource::Reasoning,
                    text: rewrite,
                });
            }
            run = append_run_thinking(run, &updates, &clock);
            report.check(
                || format!("thinking {index} step {step} at {at}"),
                digest(&without_runtime(&run)),
                entry["hash"].as_str().unwrap().to_string(),
            );
        }
        report.check(
            || format!("thinking {index} at the end"),
            canonical(&without_runtime(&run)),
            canonical(&case["final"]),
        );
    }

    let many = &golden["many"];
    let start = run_with_runtime(&many["start"], &golden["runtime"]);
    clock.set(many["now"].as_f64().unwrap());
    let updates: Vec<BackendProgressUpdate> = (0..int(many, "count"))
        .map(|index| BackendProgressUpdate {
            id: format!("e{index}"),
            source: RunProgressSource::Reasoning,
            text: format!("t{index}"),
        })
        .collect();
    let run = append_run_thinking(start, &updates, &clock);
    let mut summary = without_runtime(&run);
    let entries = summary["progressEntries"].as_array().unwrap().clone();
    let items = summary["streamItems"].as_array().unwrap().clone();
    summary["progressEntriesLength"] = Value::from(entries.len());
    summary["progressEntries"] =
        Value::Array(vec![entries[0].clone(), entries[entries.len() - 1].clone()]);
    summary["streamItemsLength"] = Value::from(items.len());
    summary["streamItems"] = Value::Array(items[items.len() - 3..].to_vec());
    report.check(
        || "more entries than a run keeps".into(),
        canonical(&summary),
        canonical(&many["run"]),
    );
    report.finish("lifecycle thinking");
}

#[test]
fn static_transcript_duplicates_match_the_reference() {
    let golden = golden("session_reducers_lifecycle.json");
    let mut report = Report::default();
    for case in golden["statics"].as_array().unwrap() {
        let events: Vec<TimelineEvent> = typed(&case["events"]);
        let additions: Vec<TimelineEvent> = typed(&case["additions"]);
        let ids: Vec<i64> = append_static_events(events, additions)
            .iter()
            .map(TimelineEvent::id)
            .collect();
        let want: Vec<i64> = typed(&case["output"]);
        report.check(|| format!("{case}"), ids, want);
    }
    report.finish("lifecycle static events");
}
