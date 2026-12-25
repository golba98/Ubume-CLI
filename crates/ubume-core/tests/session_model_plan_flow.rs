//! Replays the plan-flow traces dumped from the reference by `parity/core/session_model_plan_flow.ts`
//! step by step, and ports the reference's `planFlow.test.ts`.

use ubume_core::config::settings::Mode;
use ubume_core::session::plan_flow::{
    PlanFeedbackMode, PlanFeedbackRequest, PlanFlowState, approve_plan_execution,
    begin_plan_feedback, cancel_plan_feedback, create_initial_plan_flow_state,
    finish_plan_generation, reset_plan_flow, resolve_plan_execution_mode, start_plan_generation,
    submit_plan_feedback,
};
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

/// The value as text with keys sorted, so key order does not matter.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(value))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().expect("a string field").to_string()
}

fn mode(id: &str) -> Mode {
    Mode::from_id(id).expect("a known mode")
}

#[test]
fn plan_flow_traces_match_the_reference() {
    let golden = golden("session_model_plan_flow.json");
    let mut report = Report::default();
    report.check(
        || "initial state".into(),
        canonical(&ubume_json::to_value(&create_initial_plan_flow_state()).unwrap()),
        canonical(&golden["initial"]),
    );
    for case in golden["modes"].as_array().unwrap() {
        report.check(
            || format!("resolved {case}"),
            resolve_plan_execution_mode(mode(case["mode"].as_str().unwrap())).id(),
            case["resolved"].as_str().unwrap(),
        );
    }
    let mut steps = 0;
    for (trace_index, trace) in golden["traces"].as_array().unwrap().iter().enumerate() {
        let mut state = create_initial_plan_flow_state();
        for (step_index, step) in trace["steps"].as_array().unwrap().iter().enumerate() {
            let op = &step["op"];
            state = match op["op"].as_str().unwrap() {
                "start" => start_plan_generation(&text(op, "prompt"), mode(&text(op, "mode"))),
                "finish" => finish_plan_generation(&state, &text(op, "plan"), op["path"].as_str()),
                "begin" => begin_plan_feedback(
                    &state,
                    PlanFeedbackMode::from_id(&text(op, "mode")).unwrap(),
                ),
                "submit" => submit_plan_feedback(&state, &text(op, "text")),
                "cancel" => cancel_plan_feedback(&state),
                "approve" => approve_plan_execution(&state),
                "reset" => reset_plan_flow(),
                other => panic!("unknown operation {other}"),
            };
            steps += 1;
            report.check(
                || format!("trace {trace_index} step {step_index} after {op}"),
                canonical(&ubume_json::to_value(&state).unwrap()),
                canonical(&step["state"]),
            );
            // The reference's own state reads back as the same Rust value.
            let read: PlanFlowState = serde_json::from_value(step["state"].clone()).unwrap();
            report.check(
                || format!("trace {trace_index} step {step_index} reads back"),
                &read,
                &state,
            );
        }
    }
    assert!(steps > 4000, "the traces are long: {steps} steps");
    report.finish("plan flow");
}

const PLAN_PATH: &str = "C:\\Workspace\\.ubume\\last-plan.md";

fn awaiting_plan_v1() -> PlanFlowState {
    finish_plan_generation(
        &start_plan_generation("Build a hello world script", Mode::AutoEdit),
        "Plan v1",
        Some(PLAN_PATH),
    )
}

#[test]
fn starts_a_fresh_plan_generation_flow_from_idle() {
    let state = start_plan_generation("Build a hello world script", Mode::AutoEdit);
    assert_eq!(create_initial_plan_flow_state(), PlanFlowState::Idle);
    assert_eq!(
        state,
        PlanFlowState::Generating {
            original_prompt: "Build a hello world script".into(),
            execution_mode: Mode::AutoEdit,
            constraints: vec![],
            plan_file_path: None,
            current_plan: None,
            pending_feedback: None,
        }
    );
}

#[test]
fn finishes_plan_generation_into_an_awaiting_action_state_with_a_plan_file_path() {
    let state = finish_plan_generation(
        &start_plan_generation("Build a hello world script", Mode::AutoEdit),
        "## Files\n- hello_world.py",
        Some(PLAN_PATH),
    );
    let PlanFlowState::AwaitingAction {
        current_plan,
        plan_file_path,
        ..
    } = state
    else {
        panic!("awaiting action expected");
    };
    assert_eq!(current_plan, "## Files\n- hello_world.py");
    assert_eq!(plan_file_path.as_deref(), Some(PLAN_PATH));
}

#[test]
fn revising_the_plan_keeps_constraints_and_records_revision_feedback() {
    let collecting = begin_plan_feedback(&awaiting_plan_v1(), PlanFeedbackMode::Revise);
    let generating = submit_plan_feedback(&collecting, "Keep it to a single file.");
    assert!(matches!(
        collecting,
        PlanFlowState::CollectingFeedback {
            mode: PlanFeedbackMode::Revise,
            ..
        }
    ));
    let PlanFlowState::Generating {
        current_plan,
        plan_file_path,
        constraints,
        pending_feedback,
        ..
    } = generating
    else {
        panic!("generating expected");
    };
    assert_eq!(current_plan.as_deref(), Some("Plan v1"));
    assert_eq!(plan_file_path.as_deref(), Some(PLAN_PATH));
    assert!(constraints.is_empty());
    assert_eq!(
        pending_feedback,
        Some(PlanFeedbackRequest {
            mode: PlanFeedbackMode::Revise,
            text: "Keep it to a single file.".into(),
        })
    );
}

#[test]
fn adding_constraints_accumulates_them_before_the_next_plan_pass() {
    let collecting = begin_plan_feedback(&awaiting_plan_v1(), PlanFeedbackMode::Constraints);
    let generating = submit_plan_feedback(&collecting, "Do not touch any other files.");
    let PlanFlowState::Generating {
        constraints,
        pending_feedback,
        ..
    } = generating
    else {
        panic!("generating expected");
    };
    assert_eq!(
        constraints,
        vec!["Do not touch any other files.".to_string()]
    );
    assert_eq!(
        pending_feedback,
        Some(PlanFeedbackRequest {
            mode: PlanFeedbackMode::Constraints,
            text: "Do not touch any other files.".into(),
        })
    );
}

#[test]
fn canceling_feedback_returns_to_the_action_picker_without_losing_the_plan() {
    let collecting = begin_plan_feedback(&awaiting_plan_v1(), PlanFeedbackMode::Revise);
    let canceled = cancel_plan_feedback(&collecting);
    let PlanFlowState::AwaitingAction {
        current_plan,
        plan_file_path,
        ..
    } = canceled
    else {
        panic!("awaiting action expected");
    };
    assert_eq!(current_plan, "Plan v1");
    assert_eq!(plan_file_path.as_deref(), Some(PLAN_PATH));
}

#[test]
fn approving_execution_moves_to_executing_and_reset_returns_to_idle() {
    let executing = approve_plan_execution(&awaiting_plan_v1());
    let PlanFlowState::Executing {
        execution_mode,
        plan_file_path,
        ..
    } = executing
    else {
        panic!("executing expected");
    };
    assert_eq!(execution_mode, Mode::AutoEdit);
    assert_eq!(plan_file_path.as_deref(), Some(PLAN_PATH));
    assert_eq!(reset_plan_flow(), PlanFlowState::Idle);
}

#[test]
fn plan_generation_upgrades_a_read_only_suggest_mode_to_auto_edit_for_execution() {
    assert_eq!(resolve_plan_execution_mode(Mode::Suggest), Mode::AutoEdit);
    assert_eq!(resolve_plan_execution_mode(Mode::AutoEdit), Mode::AutoEdit);
    assert_eq!(resolve_plan_execution_mode(Mode::FullAuto), Mode::FullAuto);
    let mode_of = |state: PlanFlowState| match state {
        PlanFlowState::Generating { execution_mode, .. } => execution_mode,
        other => panic!("generating expected, got {other:?}"),
    };
    assert_eq!(
        mode_of(start_plan_generation("Build it", Mode::Suggest)),
        Mode::AutoEdit
    );
    assert_eq!(
        mode_of(start_plan_generation("Build it", Mode::FullAuto)),
        Mode::FullAuto
    );
}
