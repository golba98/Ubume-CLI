//! The cases of `usePlanFlow.test.tsx`: a plan run's ending, including the endings that arrive
//! late, and the approval of a plan. Runs are started through a stand-in that records the
//! lifecycle each run was given.

use std::cell::RefCell;
use std::rc::Rc;

use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::{PromptRunLifecycle, RunEnd};
use ubume_cli::app::run::use_plan_flow::{
    RunStarter, handle_plan_action, reset_plan_flow_state, run_plan_generation,
};
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::config::settings::Mode;
use ubume_core::session::plan_flow::{PlanFlowState, start_plan_generation};
use ubume_ui::panels::plan_action_picker::PlanActionValue;

mod app_support;
use app_support::{app, host, run_app};

type Runs = Rc<RefCell<Vec<PromptRunLifecycle>>>;

/// A starter that records each lifecycle and accepts or rejects as told.
fn starter(runs: &Runs, accept: &Rc<RefCell<bool>>) -> RunStarter {
    let runs = Rc::clone(runs);
    let accept = Rc::clone(accept);
    Rc::new(move |_app, _cx, _display, _provider, lifecycle| {
        if !*accept.borrow() {
            return false;
        }
        runs.borrow_mut().push(lifecycle);
        true
    })
}

fn end(app: &mut App, cx: &mut Cx<App>, runs: &Runs, index: usize, how: RunEnd) {
    let ended = runs.borrow()[index]
        .ended
        .clone()
        .expect("an ended callback");
    ended(app, cx, how, 1, 1);
}

fn kind(app: &App) -> &'static str {
    match app.state.plan_flow.latest() {
        PlanFlowState::Idle => "idle",
        PlanFlowState::Generating { .. } => "generating",
        PlanFlowState::AwaitingAction { .. } => "awaiting_action",
        PlanFlowState::CollectingFeedback { .. } => "collecting_feedback",
        PlanFlowState::Executing { .. } => "executing",
    }
}

#[test]
fn a_completed_plan_enters_review_with_the_trimmed_plan_and_a_saved_file() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let runs: Runs = Rc::default();
    let accept = Rc::new(RefCell::new(true));
    let (runs_in, accept_in) = (Rc::clone(&runs), Rc::clone(&accept));
    run_app(&mut app, move |app, cx| {
        app.hooks.plan_flow.starter = Some(starter(&runs_in, &accept_in));
        let initial = start_plan_generation("Fix the bug", Mode::Suggest);
        app.state.plan_flow.replace(initial.clone());
        assert!(run_plan_generation(
            app,
            cx,
            initial,
            "Task",
            PromptRunLifecycle::default()
        ));
        end(
            app,
            cx,
            &runs_in,
            0,
            RunEnd::Completed("  1. Fix and test.  ".to_string()),
        );
    });
    match app.state.plan_flow.latest() {
        PlanFlowState::AwaitingAction {
            current_plan,
            plan_file_path,
            ..
        } => {
            assert_eq!(current_plan, "1. Fix and test.");
            let path = plan_file_path.as_deref().expect("a plan file");
            assert_eq!(
                std::fs::read_to_string(path).expect("the plan file").trim(),
                "1. Fix and test."
            );
        }
        other => panic!("expected review, got {other:?}"),
    }
}

#[test]
fn a_plan_that_ends_empty_failed_or_canceled_never_presents_approval() {
    for outcome in ["empty", "failed", "canceled", "late-completion"] {
        let sandbox = ubume_testkit::IsolatedEnv::new();
        let host = host(&sandbox);
        let mut app = app(&host, &[]);
        let runs: Runs = Rc::default();
        let accept = Rc::new(RefCell::new(true));
        let (runs_in, accept_in) = (Rc::clone(&runs), Rc::clone(&accept));
        run_app(&mut app, move |app, cx| {
            app.hooks.plan_flow.starter = Some(starter(&runs_in, &accept_in));
            let initial = start_plan_generation("Fix the bug", Mode::Suggest);
            app.state.plan_flow.replace(initial.clone());
            run_plan_generation(app, cx, initial, "Task", PromptRunLifecycle::default());
            let how = match outcome {
                "failed" => RunEnd::Failed("Failed".to_string()),
                "canceled" => RunEnd::Canceled,
                "empty" => RunEnd::Completed(" \n ".to_string()),
                _ => {
                    // The flow was reset before the completion arrived.
                    reset_plan_flow_state(app);
                    RunEnd::Completed("Old plan".to_string())
                }
            };
            end(app, cx, &runs_in, 0, how);
        });
        assert_eq!(kind(&app), "idle", "{outcome}");
    }
}

#[test]
fn a_rejected_approval_start_keeps_review_actionable_and_a_duplicate_approval_starts_once() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let runs: Runs = Rc::default();
    let accept = Rc::new(RefCell::new(true));
    let (runs_in, accept_in) = (Rc::clone(&runs), Rc::clone(&accept));
    let seen_kind = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let seen = Rc::clone(&seen_kind);
    run_app(&mut app, move |app, cx| {
        app.hooks.plan_flow.starter = Some(starter(&runs_in, &accept_in));
        let initial = start_plan_generation("Fix the bug", Mode::Suggest);
        app.state.plan_flow.replace(initial.clone());
        run_plan_generation(app, cx, initial, "Task", PromptRunLifecycle::default());
        end(
            app,
            cx,
            &runs_in,
            0,
            RunEnd::Completed("The plan".to_string()),
        );
        // Each choice comes in a later turn, after the screen showed the one before.
        cx.next_turn(move |app, cx| {
            *accept_in.borrow_mut() = false;
            handle_plan_action(app, cx, PlanActionValue::Implement);
            seen.borrow_mut().push(kind(app));
            cx.next_turn(move |app, cx| {
                *accept_in.borrow_mut() = true;
                handle_plan_action(app, cx, PlanActionValue::Implement);
                handle_plan_action(app, cx, PlanActionValue::Implement);
                cx.next_turn(move |app, _| seen.borrow_mut().push(kind(app)));
            });
        });
    });
    assert_eq!(*seen_kind.borrow(), ["awaiting_action", "executing"]);
    let runs = runs.borrow();
    assert_eq!(runs.len(), 2, "the duplicate approval started a second run");
    let runtime = runs[1]
        .runtime_override
        .as_ref()
        .expect("a runtime override");
    assert_eq!(runtime.plan_mode, Some(false));
    assert_eq!(runtime.mode, Some(Mode::AutoEdit));
}
