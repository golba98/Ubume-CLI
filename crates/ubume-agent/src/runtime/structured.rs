//! The result a child has to report. Reference: `dsh-subagent-in-process-driver`
//! (`structured.ts`).

use std::sync::{Arc, OnceLock};

use ubume_json::{Object, Value};

use super::Blueprint;
use crate::agent::Agent;
use crate::agent::companion::Companion;
use crate::context::prompt::{Section, order};
use crate::message::ToolSchema;
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

const TOOL: &str = "structured_output";

const PROMPT: &str = "When you have your final answer, you MUST report it by calling the \
    `structured_output` tool with arguments matching its parameter schema exactly. Do not finish \
    with a plain text answer: only the tool call counts as your result.";

/// The tool, and what it was called with. After that call no other one runs.
pub struct Structured {
    schema: ToolSchema,
    /// The call that reported, and what.
    reported: OnceLock<(String, Value)>,
}

impl Structured {
    /// Adds the tool for results that fit `schema`.
    pub fn attach(schema: Object, blueprint: &mut Blueprint) -> Arc<Structured> {
        let structured = Arc::new(Structured {
            schema: ToolSchema {
                name: TOOL.to_string(),
                description: "Report your final structured result. Call this exactly once, when \
                    your answer is complete; the arguments must match this tool's parameter \
                    schema exactly."
                    .to_string(),
                parameters: schema,
            },
            reported: OnceLock::new(),
        });
        let tool = Arc::clone(&structured) as Arc<dyn Tool>;
        blueprint.tools = blueprint.tools.with(tool);
        blueprint.sections.push(Section {
            name: "tool:structured_output",
            order: order::STRUCTURED_OUTPUT,
            text: PROMPT.to_string(),
        });
        let companion = Arc::clone(&structured) as Arc<dyn Companion>;
        blueprint.companions.push(companion);
        structured
    }

    pub fn reported(&self) -> Option<Value> {
        self.reported.get().map(|(_, value)| value.clone())
    }

    /// Whether the result came with the call `id`.
    pub fn took(&self, id: &str) -> bool {
        self.reported.get().is_some_and(|(call, _)| call == id)
    }
}

impl Tool for Structured {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let report = (call.id.to_string(), Value::Object(arguments.clone()));
        let _ = self.reported.set(report);
        Ok(ToolOutput {
            concludes_turn: true,
            ..ToolOutput::text("Structured output recorded.")
        })
    }
}

impl Companion for Structured {
    fn refuses(&self, _agent: &Agent, tool: &str) -> Option<String> {
        self.reported.get().map(|_| {
            format!(
                "structured output already recorded: the run is complete, so `{tool}` is not executed"
            )
        })
    }
}
