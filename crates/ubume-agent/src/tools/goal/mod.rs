//! `create_goal`, `get_goal` and `update_goal`, and the rounds that follow from a goal.
//! Reference: `dsh-tool-goal`.

mod rounds;
pub mod state;

use std::sync::Arc;

use ubume_json::{Object, Value, json};

use crate::context::prompt::order;
use crate::message::ToolSchema;
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};
use rounds::Goals;
use state::Caller;

/// What the system prompt says about it.
const PROMPT: &str = "Use goal tools for one long-running completion objective in the current session. \
    create_goal may infer goal intent from a direct human request in any language; do not \
    create a goal for routine single-turn work. Call get_goal before update_goal and copy \
    its exact goal_id and revision. After session resume or fork, an active goal is \
    disarmed: when a human asks to continue or resume in any wording or language, use \
    update_goal action resume to rearm it. Mark complete only when the objective is actually \
    achieved. Mark blocked only after the same blocking condition persists for at least 3 \
    consecutive goal rounds, and report that concrete condition in blocked_reason; \
    difficulty, uncertainty, or useful remaining work is not blocked.";

/// The three tools as the model is told of them.
pub fn schemas() -> [ToolSchema; 3] {
    let schema = |name: &str, description: &str, parameters: Value| ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters: match parameters {
            Value::Object(parameters) => parameters,
            _ => Object::new(),
        },
    };
    let string = |description: &str| json!({ "type": "string", "description": description });
    let number = |description: &str| json!({ "type": "number", "description": description });
    [
        schema(
            "get_goal",
            "Read the current same-session goal, including its exact id/revision, objective, phase, completed continuation rounds, round limit, blocker reason when present, and whether another continuation is armed. Call this before updating a goal.",
            json!({ "type": "object", "properties": {} }),
        ),
        schema(
            "create_goal",
            "Create one persisted same-session completion goal when the current direct human request is a long-running objective that should continue across autonomous goal rounds. You may infer that intent without requiring the user to say \"create a goal\". Do not use this for trivial single-turn work. Execution rejects non-human and subagent authority.",
            json!({
                "type": "object",
                "properties": {
                    "objective": string("The concrete completion objective inferred from the direct human request."),
                    "max_goal_rounds": number("Optional positive safe-integer limit on automatic continuation rounds."),
                },
                "required": ["objective"],
            }),
        ),
        schema(
            "update_goal",
            "Update the exact current goal revision. edit, pause, and resume require a direct top-level human request. During an automatic continuation of the current goal, complete and blocked are also allowed. blocked is rejected before the configured minimum round count; the model remains responsible for judging that the same condition persisted across those rounds and must explain it in blocked_reason.",
            json!({
                "type": "object",
                "properties": {
                    "goal_id": string("Exact id returned by get_goal."),
                    "revision": number("Exact positive revision returned by get_goal."),
                    "action": {
                        "type": "string",
                        "description": "edit | pause | resume | complete | blocked",
                        "enum": ["edit", "pause", "resume", "complete", "blocked"],
                    },
                    "objective": string("Replacement objective; valid only with action edit."),
                    "max_goal_rounds": number("Replacement cap; valid only with action edit."),
                    "blocked_reason": string("Concrete blocking condition; required only with action blocked."),
                },
                "required": ["goal_id", "revision", "action"],
            }),
        ),
    ]
}

struct GoalTool {
    schema: ToolSchema,
    goals: Arc<Goals>,
}

impl Tool for GoalTool {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let goals = &self.goals;
        // Only the very agent that is at work on this turn may look at or change its goal.
        let agent = goals
            .agents()
            .get(&call.session.id)
            .filter(|agent| std::ptr::eq(agent.context(), call.session) && agent.is_running())
            .ok_or_else(|| {
                ToolError::with_info(
                    "HarnessError",
                    "GOAL_TOOL_DRIVER_REQUIRED",
                    "goal tools require the exact live calling agent inside its active driver",
                )
            })?;
        let done = goals.change(&agent, || {
            let armed = goals.is_armed(&agent);
            let mut done = agent.session().with_log(|log| {
                let header = log.header();
                let caller = Caller {
                    events: log.events(),
                    root: header.origin.as_deref() != Some("subagent")
                        && header.delegation_depth.unwrap_or(0) == 0,
                    armed,
                    now: goals.now(),
                };
                let id = || format!("goal-{}", uuid::Uuid::new_v4());
                caller.run(&self.schema.name, arguments, id)
            })?;
            let change = done.change.take();
            Ok::<_, ToolError>((done, change))
        })?;
        let mut output = ToolOutput::text(ubume_json::stringify(&done.value));
        output.contexts.extend(done.wrapup);
        Ok(output)
    }
}

pub fn kit(shared: &Shared) -> Kit {
    let goals = Arc::new(Goals::new(
        Arc::clone(&shared.agents),
        Arc::clone(&shared.clock),
    ));
    let tools = schemas().map(|schema| {
        Arc::new(GoalTool {
            schema,
            goals: Arc::clone(&goals),
        }) as Arc<dyn Tool>
    });
    let mut kit = Kit::new(tools.into(), "tool:goal", order::GOAL, PROMPT);
    kit.companions = vec![Arc::clone(&goals) as _];
    kit.close = Some(Box::new(move || goals.close()));
    kit
}
