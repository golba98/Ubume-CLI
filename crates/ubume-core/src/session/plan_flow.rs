//! The plan flow behind `/plan`: a plan is generated, reviewed by the user, optionally revised
//! with feedback, and finally carried out.
//!
//! The original prompt, the execution mode and the constraints gathered so far travel with
//! the plan through every stage.

use serde::{Deserialize, Serialize};

use crate::config::settings::Mode;

crate::string_enum! {
    /// What the user's feedback on a plan asks for: a revised plan, or added constraints.
    pub enum PlanFeedbackMode {
        Revise = "revise",
        Constraints = "constraints",
    }
}

/// Feedback on a plan, waiting to be applied by the next generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanFeedbackRequest {
    pub mode: PlanFeedbackMode,
    pub text: String,
}

/// Where a plan stands. Every stage but `Idle` carries the prompt the plan answers, the mode
/// it will be carried out in, the constraints gathered so far, and the file the plan was
/// saved to (`None` until it has been).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanFlowState {
    Idle,
    /// A plan is being written. `current_plan` is the plan being revised, if there is one.
    #[serde(rename_all = "camelCase")]
    Generating {
        original_prompt: String,
        execution_mode: Mode,
        constraints: Vec<String>,
        plan_file_path: Option<String>,
        current_plan: Option<String>,
        pending_feedback: Option<PlanFeedbackRequest>,
    },
    /// The plan is shown and the user decides what to do with it.
    #[serde(rename_all = "camelCase")]
    AwaitingAction {
        original_prompt: String,
        execution_mode: Mode,
        constraints: Vec<String>,
        plan_file_path: Option<String>,
        current_plan: String,
    },
    /// The user is typing feedback on the plan.
    #[serde(rename_all = "camelCase")]
    CollectingFeedback {
        original_prompt: String,
        execution_mode: Mode,
        constraints: Vec<String>,
        plan_file_path: Option<String>,
        current_plan: String,
        mode: PlanFeedbackMode,
    },
    /// The approved plan is being carried out.
    #[serde(rename_all = "camelCase")]
    Executing {
        original_prompt: String,
        execution_mode: Mode,
        constraints: Vec<String>,
        plan_file_path: Option<String>,
        current_plan: String,
    },
}

impl PlanFlowState {
    /// The reference's `kind` string.
    pub fn kind(&self) -> &'static str {
        match self {
            PlanFlowState::Idle => "idle",
            PlanFlowState::Generating { .. } => "generating",
            PlanFlowState::AwaitingAction { .. } => "awaiting_action",
            PlanFlowState::CollectingFeedback { .. } => "collecting_feedback",
            PlanFlowState::Executing { .. } => "executing",
        }
    }
}

/// The state a plan starts in: no plan.
pub fn create_initial_plan_flow_state() -> PlanFlowState {
    PlanFlowState::Idle
}

/// The mode an approved plan is carried out in. Planning is allowed in the read-only
/// `suggest` mode; approving the plan asks for writes, so it becomes `auto-edit`. Modes that
/// can already write are kept.
pub fn resolve_plan_execution_mode(mode: Mode) -> Mode {
    if mode == Mode::Suggest {
        Mode::AutoEdit
    } else {
        mode
    }
}

/// Starts writing a new plan for `original_prompt`.
pub fn start_plan_generation(original_prompt: &str, execution_mode: Mode) -> PlanFlowState {
    PlanFlowState::Generating {
        original_prompt: original_prompt.to_string(),
        execution_mode: resolve_plan_execution_mode(execution_mode),
        constraints: Vec::new(),
        plan_file_path: None,
        current_plan: None,
        pending_feedback: None,
    }
}

/// Ends generation with the written plan and the file it was saved to. Does nothing unless a
/// plan is being generated.
pub fn finish_plan_generation(
    state: &PlanFlowState,
    current_plan: &str,
    plan_file_path: Option<&str>,
) -> PlanFlowState {
    let PlanFlowState::Generating {
        original_prompt,
        execution_mode,
        constraints,
        ..
    } = state
    else {
        return state.clone();
    };
    PlanFlowState::AwaitingAction {
        original_prompt: original_prompt.clone(),
        execution_mode: *execution_mode,
        constraints: constraints.clone(),
        plan_file_path: plan_file_path.map(str::to_string),
        current_plan: current_plan.to_string(),
    }
}

/// Opens the feedback composer on the plan under review. Does nothing unless the plan is
/// waiting for the user's decision.
pub fn begin_plan_feedback(state: &PlanFlowState, mode: PlanFeedbackMode) -> PlanFlowState {
    let PlanFlowState::AwaitingAction {
        original_prompt,
        execution_mode,
        constraints,
        plan_file_path,
        current_plan,
    } = state
    else {
        return state.clone();
    };
    PlanFlowState::CollectingFeedback {
        original_prompt: original_prompt.clone(),
        execution_mode: *execution_mode,
        constraints: constraints.clone(),
        plan_file_path: plan_file_path.clone(),
        current_plan: current_plan.clone(),
        mode,
    }
}

/// Sends the user's feedback and writes the plan again. A constraint is kept for every later
/// pass; either kind of feedback is handed to the next pass. Does nothing unless feedback is
/// being collected.
pub fn submit_plan_feedback(state: &PlanFlowState, text: &str) -> PlanFlowState {
    let PlanFlowState::CollectingFeedback {
        original_prompt,
        execution_mode,
        constraints,
        plan_file_path,
        current_plan,
        mode,
    } = state
    else {
        return state.clone();
    };
    let mut constraints = constraints.clone();
    if *mode == PlanFeedbackMode::Constraints {
        constraints.push(text.to_string());
    }
    PlanFlowState::Generating {
        original_prompt: original_prompt.clone(),
        execution_mode: *execution_mode,
        constraints,
        plan_file_path: plan_file_path.clone(),
        current_plan: Some(current_plan.clone()),
        pending_feedback: Some(PlanFeedbackRequest {
            mode: *mode,
            text: text.to_string(),
        }),
    }
}

/// Closes the feedback composer and goes back to the plan's choices. Does nothing unless
/// feedback is being collected.
pub fn cancel_plan_feedback(state: &PlanFlowState) -> PlanFlowState {
    let PlanFlowState::CollectingFeedback {
        original_prompt,
        execution_mode,
        constraints,
        plan_file_path,
        current_plan,
        ..
    } = state
    else {
        return state.clone();
    };
    PlanFlowState::AwaitingAction {
        original_prompt: original_prompt.clone(),
        execution_mode: *execution_mode,
        constraints: constraints.clone(),
        plan_file_path: plan_file_path.clone(),
        current_plan: current_plan.clone(),
    }
}

/// Approves the plan, which is then carried out in the plan's execution mode. Does nothing
/// unless the plan is waiting for the user's decision.
pub fn approve_plan_execution(state: &PlanFlowState) -> PlanFlowState {
    let PlanFlowState::AwaitingAction {
        original_prompt,
        execution_mode,
        constraints,
        plan_file_path,
        current_plan,
    } = state
    else {
        return state.clone();
    };
    PlanFlowState::Executing {
        original_prompt: original_prompt.clone(),
        execution_mode: *execution_mode,
        constraints: constraints.clone(),
        plan_file_path: plan_file_path.clone(),
        current_plan: current_plan.clone(),
    }
}

/// Goes back to no plan: after execution, after a failed run, or on `/plan off`.
pub fn reset_plan_flow() -> PlanFlowState {
    create_initial_plan_flow_state()
}
