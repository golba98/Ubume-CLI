//! `exit_plan_mode`. Reference: `dsh-plan-mode`.
//!
//! Ubume never puts an agent into plan mode and nobody answers its questions, so the tool can
//! only refuse. The system prompt section and the approval of the reference are not reachable.

use std::sync::Arc;

use ubume_json::{Object, Value};

use super::jobs::tool_schema;
use crate::agent::Agents;
use crate::message::ToolSchema;
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

const SCHEMA: &str = r##"{"name":"exit_plan_mode","description":"Use only in plan mode. Present your plan for the user's review and, on approval, leave plan mode. Send the COMPLETE plan as markdown, starting with a # heading that names it. The user may approve (carry out the plan from your next step) or keep planning — their feedback comes back in the tool result; revise and present again.","parameters":{"type":"object","properties":{"plan":{"type":"string","description":"The complete plan, as markdown, starting with a # heading that names it."}},"required":["plan"]}}"##;

struct ExitPlanMode {
    schema: ToolSchema,
    agents: Arc<Agents>,
}

pub fn kit(shared: &Shared) -> Kit {
    let tool = ExitPlanMode {
        schema: tool_schema(SCHEMA),
        agents: Arc::clone(&shared.agents),
    };
    Kit {
        tools: vec![Arc::new(tool)],
        ..Kit::default()
    }
}

/// Whether `plan` starts with a level-one heading (`/^#\s+\S/` on the trimmed text).
fn has_heading(plan: &str) -> bool {
    ubume_text::js::trim(plan)
        .strip_prefix('#')
        .is_some_and(|rest| {
            let title = ubume_text::js::trim_start(rest);
            title.len() < rest.len() && !title.is_empty()
        })
}

impl Tool for ExitPlanMode {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let active = self.agents.get(&call.session.id).is_some_and(|agent| {
            agent.session().with_log(|log| {
                let mut entries = log.events().iter().rev();
                let last = entries.find(|event| event.kind == "plan/mode");
                last.is_some_and(|event| event.data.get("active") == Some(&Value::Bool(true)))
            })
        });
        if !active {
            return Err(ToolError::new(
                "exit_plan_mode is only available in plan mode",
            ));
        }
        let plan = arguments.get("plan").and_then(Value::as_str);
        if !has_heading(plan.unwrap_or_default()) {
            return Err(ToolError::new(
                "exit_plan_mode requires a non-empty markdown plan starting with a # heading",
            ));
        }
        Err(ToolError::with_info(
            "UserQuestionError",
            "NO_PROVIDER",
            "no user-questions answerer accepted the request",
        ))
    }
}
