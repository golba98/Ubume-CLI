//! `todo_write`. Reference: `dsh-tool-todo`.

use std::sync::Arc;

use ubume_json::{Object, Value, json};

use super::jobs::tool_schema;
use crate::event::NewEvent;
use crate::message::ToolSchema;
use crate::runtime::Kit;
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

const SCHEMA: &str = r#"{"name":"todo_write","description":"Record and update a structured task list for the current work. Send the ENTIRE list every call — it REPLACES the previous list (there are no partial updates, no per-item edits). Use it to plan multi-step work and show progress: add one todo per concrete step before you start. Mark every todo being actively worked on `in_progress` — several at once when work genuinely runs in parallel (e.g. concurrent subagents or background commands), one for sequential work; while work remains, at least one task should be `in_progress`. Mark a todo `completed` the moment it is done (do not batch completions), and allow no `in_progress` item only once all work is complete. Skip the list for trivial single-step tasks. Statuses: `pending` (not started), `in_progress` (being worked on now), `completed` (finished).","parameters":{"type":"object","properties":{"todos":{"type":"array","description":"The COMPLETE task list, replacing any previous list.","items":{"type":"object","additionalProperties":false,"properties":{"content":{"type":"string","description":"What the task is — a short imperative line."},"status":{"type":"string","description":"pending (not started) | in_progress (now) | completed (done).","enum":["pending","in_progress","completed"]}},"required":["content","status"]}}},"required":["todos"]}}"#;

struct TodoWrite(ToolSchema);

pub fn kit() -> Kit {
    Kit {
        tools: vec![Arc::new(TodoWrite(tool_schema(SCHEMA)))],
        ..Kit::default()
    }
}

impl Tool for TodoWrite {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let items = arguments.get("todos").and_then(Value::as_array);
        let mut todos = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        let mut counts = [0; 3];
        for item in items.into_iter().flatten() {
            let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
            let content = ubume_text::js::trim(text("content"));
            if content.is_empty() {
                return Err(ToolError::new(
                    "invalid todo: `content` must be a non-empty string",
                ));
            }
            if seen.contains(&content) {
                let quoted = ubume_json::stringify(&Value::from(content));
                return Err(ToolError::new(format!(
                    "invalid todos: duplicate content {quoted}"
                )));
            }
            seen.push(content);
            let status = text("status");
            match status {
                "pending" => counts[0] += 1,
                "in_progress" => counts[1] += 1,
                _ => counts[2] += 1,
            }
            todos.push(json!({ "content": content, "status": status }));
        }
        let entry = NewEvent::new("todo/write", json!({ "todos": todos }));
        call.session.log.append(entry)?;
        let [pending, active, completed] = counts;
        Ok(ToolOutput::text(format!(
            "Updated todo list: {pending} pending, {active} in progress, {completed} completed."
        )))
    }
}
