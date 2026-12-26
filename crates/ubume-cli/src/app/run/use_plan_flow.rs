//! Port of `src/app/run/usePlanFlow.ts`: plan mode. Generate a plan, let the user review it,
//! then run it.
//!
//! The plan state machine itself lives in `ubume_core::session::plan_flow` (`idle`,
//! `generating`, `awaiting_action`, `executing`, with `collecting_feedback` for revisions).
//! This module connects it to prompt runs:
//!
//! - Plan generation runs read-only (`suggest`) with action parsing off and the response
//!   rendered as a plan block; the plan is saved to the app-data dir.
//! - Approving runs the plan in `auto-edit` and turns plan mode off for the session.
//! - It also submits the `--prompt` initial prompt once at startup, and drains the prompt
//!   queue whenever the app becomes idle.

use std::rc::Rc;

use ubume_core::codex::codex_prompt::{
    PlanningPromptParams, build_plan_execution_prompt, build_planning_prompt,
};
use ubume_core::config::persistence::save_runtime_mode_preference;
use ubume_core::config::runtime_types::{
    ApprovalPolicy, PartialRuntimeConfig, PartialRuntimePolicy, SandboxMode,
};
use ubume_core::config::settings::{Mode, format_mode_label};
use ubume_core::session::chat_lifecycle::ui_state_kind;
use ubume_core::session::plan_flow::{
    PlanFeedbackMode, PlanFlowState, approve_plan_execution, begin_plan_feedback,
    finish_plan_generation, reset_plan_flow, start_plan_generation, submit_plan_feedback,
};
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::Screen;
use ubume_core::workspace::workspace_guard::get_prompt_workspace_guard_message;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_input;
use ubume_ui::panels::plan_action_picker::PlanActionValue;

use super::prompt_run_prep::{PromptRunLifecycle, RunEnd, RunEnded, RunIntent};
use super::provider_run_session::RunHook;
use super::use_prompt_execution::SharedOutput;
use super::use_prompt_run::start_prompt_run;
use super::use_run_lifecycle::{ClipboardSpawn, save_plan_file};
use crate::app::conversation::use_active_conversation::save_workbench;
use crate::app::settings::use_runtime_settings::update_runtime_config;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;

/// Starts a run from a display prompt, a provider prompt and a lifecycle. Returns whether it
/// started.
pub type RunStarter = Rc<dyn Fn(&mut App, &mut Cx<App>, &str, &str, PromptRunLifecycle) -> bool>;

/// Starts a run through the stand-in when a test set one, else for real.
fn begin_run(
    app: &mut App,
    cx: &mut Cx<App>,
    display_prompt: &str,
    provider_prompt: &str,
    lifecycle: PromptRunLifecycle,
) -> bool {
    match app.hooks.plan_flow.starter.clone() {
        Some(starter) => starter(app, cx, display_prompt, provider_prompt, lifecycle),
        None => start_prompt_run(app, cx, display_prompt, provider_prompt, lifecycle),
    }
}

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct PlanFlowHook {
    /// The provider run under way.
    pub run: RunHook,
    /// Stands in for the clipboard commands, in tests.
    pub clipboard: Option<ClipboardSpawn>,
    /// Starts runs in place of `start_prompt_run`, in tests of the plan flow.
    pub starter: Option<RunStarter>,
    /// The output of the shell command under way.
    pub shell: Option<SharedOutput>,
    /// Set while a plan action is being carried out, so a repeated Enter cannot start the same
    /// plan twice.
    action_in_flight: bool,
    save_effect: Effect<u64>,
    reset_effect: Effect<u64>,
    initial_prompt_effect: Effect<(bool, Mode, bool)>,
}

impl PlanFlowHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Replaces the plan flow with what `change` makes of the latest one. Each result is a new
/// object in the reference, so it counts as a change.
pub fn replace_plan_flow(app: &mut App, change: impl FnOnce(&PlanFlowState) -> PlanFlowState) {
    let next = change(app.state.plan_flow.latest());
    app.state.plan_flow.replace(next);
}

/// Leaves plan mode's flow.
pub fn reset_plan_flow_state(app: &mut App) {
    app.state.plan_flow.replace(reset_plan_flow());
}

/// Runs the effects that are due, in the order the reference declares them.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    save_on_review(app, cx);
    release_action_guard(app);
    submit_initial_prompt(app, cx);
    drain_queue(app, cx);
}

/// Finalization saves before the run's end updates the plan flow. Save review states after
/// commit rather than waiting for the draft autosave debounce.
fn save_on_review(app: &mut App, cx: &mut Cx<App>) {
    let version = app.state.plan_flow.version();
    if !app.hooks.plan_flow.save_effect.due(version) {
        return;
    }
    // Saving does nothing without a conversation, so it is only asked for when there is one.
    if app.state.active_conversation.is_some()
        && matches!(
            app.state.plan_flow.get(),
            PlanFlowState::AwaitingAction { .. } | PlanFlowState::CollectingFeedback { .. }
        )
    {
        save_workbench(app, cx);
    }
}

fn release_action_guard(app: &mut App) {
    let version = app.state.plan_flow.version();
    if app.hooks.plan_flow.reset_effect.due(version) {
        app.hooks.plan_flow.action_in_flight = false;
    }
}

/// How the end of a plan run is handled.
fn plan_run_ended() -> RunEnded {
    Rc::new(|app, cx, end, _turn_id, _run_id| match end {
        RunEnd::Completed(response) => {
            let next_plan = js::trim(&response).to_string();
            if next_plan.is_empty() {
                reset_plan_flow_state(app);
                app.append_event(
                    Notice::Error,
                    "Plan generation failed",
                    "Plan mode expected a concrete plan, but the response was empty.",
                );
                return;
            }
            let plan_file_path = save_plan_file(app, cx, &next_plan);
            replace_plan_flow(app, |current| {
                finish_plan_generation(current, &next_plan, plan_file_path.as_deref())
            });
        }
        RunEnd::Failed(_) | RunEnd::Canceled => reset_plan_flow_state(app),
    })
}

/// Starts a read-only planning run for a `Generating` state. Any outcome other than a
/// non-empty plan resets plan mode's flow to idle. `options` gives the submission's timing,
/// images and queued prompts, and whether to commit the prompt and keep the draft. Returns
/// whether the run started.
pub fn run_plan_generation(
    app: &mut App,
    cx: &mut Cx<App>,
    state: PlanFlowState,
    display_prompt: &str,
    options: PromptRunLifecycle,
) -> bool {
    let PlanFlowState::Generating {
        original_prompt,
        constraints,
        current_plan,
        pending_feedback,
        ..
    } = &state
    else {
        return false;
    };
    let provider_prompt = build_planning_prompt(&PlanningPromptParams {
        task: original_prompt,
        constraints,
        current_plan: current_plan.as_deref(),
        pending_feedback: pending_feedback.as_ref(),
    });
    let lifecycle = PromptRunLifecycle {
        runtime_override: Some(PartialRuntimeConfig {
            mode: Some(Mode::Suggest),
            plan_mode: Some(false),
            policy: Some(PartialRuntimePolicy {
                sandbox_mode: Some(SandboxMode::ReadOnly),
                approval_policy: Some(ApprovalPolicy::Untrusted),
                ..PartialRuntimePolicy::default()
            }),
            ..PartialRuntimeConfig::default()
        }),
        disable_mode_auto_upgrade: true,
        parse_action_required: false,
        response_presentation: Some(ubume_core::session::types::ResponsePresentation::Plan),
        run_intent: RunIntent::Plan,
        ended: Some(plan_run_ended()),
        ..options
    };
    let started = begin_run(app, cx, display_prompt, &provider_prompt, lifecycle);
    if !started {
        reset_plan_flow_state(app);
    }
    started
}

/// Runs an approved plan in auto-edit mode. If the run cannot start, the review state is
/// restored so the user can try again, and false is returned.
fn start_approved_plan_execution(app: &mut App, cx: &mut Cx<App>, state: &PlanFlowState) -> bool {
    let PlanFlowState::AwaitingAction {
        original_prompt,
        constraints,
        current_plan,
        ..
    } = state
    else {
        return false;
    };
    let submit_timing = create_prompt_run_timing(&*app.services.clock);
    app.state.plan_flow.replace(approve_plan_execution(state));
    let reset: RunEnded = Rc::new(|app, _, _, _, _| reset_plan_flow_state(app));
    let started = begin_run(
        app,
        cx,
        original_prompt,
        &build_plan_execution_prompt(original_prompt, current_plan, constraints),
        PromptRunLifecycle {
            // The approved plan is sent to the provider without duplicating its transcript block.
            run_intent: RunIntent::ApprovedExecution,
            submit_timing: Some(submit_timing),
            runtime_override: Some(PartialRuntimeConfig {
                mode: Some(Mode::AutoEdit),
                plan_mode: Some(false),
                ..PartialRuntimeConfig::default()
            }),
            ended: Some(reset),
            ..PromptRunLifecycle::default()
        },
    );
    if !started {
        app.state.plan_flow.set(state.clone());
        return false;
    }

    // Approving the plan ends plan mode for the session, not just for this run: otherwise the
    // footer keeps showing PLAN and the next prompt plans again. The run itself already
    // carries the override above. Not routed through the plan-mode notice, which would reset
    // the plan flow mid-run.
    update_runtime_config(app, |current| {
        current.mode = Mode::AutoEdit;
        current.plan_mode = false;
    });
    save_runtime_mode_preference(&app.services.host, Mode::AutoEdit, false);
    app.append_event(
        Notice::System,
        "Plan mode",
        &format!(
            "Plan approved. Plan mode off · {}.",
            format_mode_label("auto-edit")
        ),
    );
    true
}

/// Does what was chosen for a plan. Repeated choices are ignored until the plan flow has moved
/// on, so a double Enter cannot start the same plan twice.
pub fn handle_plan_action(app: &mut App, cx: &mut Cx<App>, action: PlanActionValue) {
    let plan_flow = app.state.plan_flow.get().clone();
    if !matches!(plan_flow, PlanFlowState::AwaitingAction { .. })
        || app.hooks.plan_flow.action_in_flight
    {
        return;
    }
    app.hooks.plan_flow.action_in_flight = true;
    match action {
        PlanActionValue::Implement => {
            // A rejected start (a gate, say) restores the same plan flow object, so the reset
            // effect never runs; release the guard here instead.
            if !start_approved_plan_execution(app, cx, &plan_flow) {
                app.hooks.plan_flow.action_in_flight = false;
            }
        }
        PlanActionValue::Revise => {
            let feedback = "Redo the plan. Review the original task and constraints, correct gaps and mistakes, and produce a complete revised plan.";
            let next_state = submit_plan_feedback(
                &begin_plan_feedback(&plan_flow, PlanFeedbackMode::Revise),
                feedback,
            );
            if matches!(next_state, PlanFlowState::Generating { .. }) {
                app.state.plan_flow.replace(next_state.clone());
                let options = PromptRunLifecycle {
                    submit_timing: Some(create_prompt_run_timing(&*app.services.clock)),
                    ..PromptRunLifecycle::default()
                };
                if !run_plan_generation(app, cx, next_state, feedback, options) {
                    app.state.plan_flow.set(plan_flow);
                    app.hooks.plan_flow.action_in_flight = false;
                }
            }
        }
        PlanActionValue::Cancel => {
            reset_plan_flow_state(app);
            app.append_event(
                Notice::System,
                "Plan review",
                "Plan review canceled. No changes were made.",
            );
        }
    }
}

/// Has the plan written again with the user's feedback.
pub fn handle_plan_feedback_submit(app: &mut App, cx: &mut Cx<App>, feedback: &str) {
    let plan_flow = app.state.plan_flow.get().clone();
    if !matches!(plan_flow, PlanFlowState::CollectingFeedback { .. }) {
        return;
    }
    let feedback = js::trim(&sanitize_terminal_input(feedback)).to_string();
    if feedback.is_empty() {
        app.append_event(
            Notice::System,
            "Plan review",
            "Add a short revision note or constraint before submitting.",
        );
        return;
    }
    let next_state = submit_plan_feedback(&plan_flow, &feedback);
    if !matches!(next_state, PlanFlowState::Generating { .. }) {
        return;
    }
    app.state.plan_flow.replace(next_state.clone());
    let options = PromptRunLifecycle {
        submit_timing: Some(create_prompt_run_timing(&*app.services.clock)),
        ..PromptRunLifecycle::default()
    };
    run_plan_generation(app, cx, next_state, &feedback, options);
}

/// Submits `--prompt` once, as soon as the app is idle.
fn submit_initial_prompt(app: &mut App, cx: &mut Cx<App>) {
    let busy = app.busy();
    let runtime = app.derived.runtime();
    let (mode, plan_mode) = (runtime.mode, runtime.plan_mode);
    if !app
        .hooks
        .plan_flow
        .initial_prompt_effect
        .due((busy, mode, plan_mode))
    {
        return;
    }
    if app.state.initial_prompt_submitted || busy {
        return;
    }
    let initial_prompt = js::trim(&sanitize_terminal_input(
        app.services
            .launch_args
            .initial_prompt
            .as_deref()
            .unwrap_or(""),
    ))
    .to_string();
    if initial_prompt.is_empty() {
        return;
    }
    app.state.initial_prompt_submitted = true;

    if let Some(message) = get_prompt_workspace_guard_message(
        &initial_prompt,
        &app.services.workspace_root,
        &app.derived.resolved_config.policy.writable_roots,
        &app.services.host,
    ) {
        app.append_event(Notice::Error, "Workspace boundary", &message);
        return;
    }

    let submit_timing = Some(create_prompt_run_timing(&*app.services.clock));
    if plan_mode {
        let next_plan_state = start_plan_generation(&initial_prompt, mode);
        app.state.plan_flow.replace(next_plan_state.clone());
        run_plan_generation(
            app,
            cx,
            next_plan_state,
            &initial_prompt,
            PromptRunLifecycle {
                submit_timing,
                commit_prompt: true,
                ..PromptRunLifecycle::default()
            },
        );
        return;
    }
    begin_run(
        app,
        cx,
        &initial_prompt,
        &initial_prompt,
        PromptRunLifecycle {
            submit_timing,
            commit_prompt: true,
            ..PromptRunLifecycle::default()
        },
    );
}

/// Drains the prompt queue whenever the app becomes idle on the main screen. Readiness is
/// checked twice: here (from what is drawn) to decide whether to start draining, and again
/// once the previous run has fully stopped, from refs and live session state. The generation
/// counter makes a cancel or clear in between abandon the drain.
fn drain_queue(app: &mut App, cx: &mut Cx<App>) {
    let busy = app.busy();
    let screen = *app.state.screen.get();
    let plan_kind = app.state.plan_flow.get().kind();
    let ui_kind = ui_state_kind(&app.session.get().ui_state);
    let idle = !busy
        && screen == Screen::Main
        && plan_kind == "idle"
        && ui_kind == "IDLE"
        && !app.state.recovery;
    if !idle {
        return;
    }

    let generation = app.state.pipeline_generation;
    if !app.state.prompt_queue.begin_drain() {
        return;
    }
    let stopping = app.state.stopping.clone();
    stopping.then(cx, move |app, cx, ()| {
        let ready = generation == app.state.pipeline_generation
            && app.state.active_run_id.is_none()
            && !app.state.submission
            && !app.state.recovery
            && *app.state.screen.get() == Screen::Main
            && ui_state_kind(&app.session.latest().ui_state) == "IDLE"
            && app.state.plan_flow.get().kind() == "idle";
        if !ready {
            app.state.prompt_queue.abort_drain();
            return;
        }
        let Some(item) = app.state.prompt_queue.next_to_start() else {
            return;
        };
        let runtime = app.derived.runtime();
        let (plan_mode, mode) = (runtime.plan_mode, runtime.mode);
        let accepted = if plan_mode {
            let next_plan = start_plan_generation(&item.submitted, mode);
            app.state.plan_flow.replace(next_plan.clone());
            run_plan_generation(
                app,
                cx,
                next_plan,
                &item.display,
                PromptRunLifecycle {
                    submit_timing: Some(create_prompt_run_timing(&*app.services.clock)),
                    commit_prompt: true,
                    image_attachments: item.images.clone(),
                    preserve_input: true,
                    queued_prompt_ids: vec![item.id.clone()],
                    ..PromptRunLifecycle::default()
                },
            )
        } else {
            begin_run(
                app,
                cx,
                &item.display,
                &item.submitted,
                PromptRunLifecycle {
                    commit_prompt: true,
                    preserve_input: true,
                    queued_prompt_ids: vec![item.id.clone()],
                    image_attachments: item.images.clone(),
                    ..PromptRunLifecycle::default()
                },
            )
        };
        if app.state.prompt_queue.finish_start(accepted) {
            save_workbench(app, cx);
            app.bump_workbench();
        }
    });
}
