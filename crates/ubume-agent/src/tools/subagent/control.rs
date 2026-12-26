//! `send_message`, `interrupt_agent` and `list_agents`. Reference:
//! `dsh-tool-subagent-control`, and `listChildren` and `listDescendants` of `dsh-subagent`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ubume_core::Millis;
use ubume_json::{Object, Value};
use ubume_text::js;

use super::manager::Manager;
use super::{caller, text};
use crate::message::{ContentBlock, ToolSchema};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};
use crate::tools::jobs::tool_schema;

const SEND_SCHEMA: &str = r#"{"name":"send_message","description":"Send a message to a direct continuable child by its agent id. If you are a resident continuable child, you may also target your direct parent. If the target is still working, the message steers its nearest step; if it is idle, the message starts a turn. This call returns no answer from the agent — only confirmation that the message was delivered. A failure means the message was NOT delivered.","parameters":{"type":"object","properties":{"agent_id":{"type":"string","description":"The agent id of your direct continuable child, or your direct parent when you are a resident continuable child."},"message":{"type":"string","description":"The message to deliver to the agent."}},"required":["agent_id","message"]}}"#;
const INTERRUPT_SCHEMA: &str = r#"{"name":"interrupt_agent","description":"Request cancellation of a background agent's current turn by its agent id. The target may be your direct child or a deeper agent created under you. Only the current turn stops: messages already queued for the agent stay parked until a later send_message, agents it started keep running, and the agent itself stays available for follow-ups. This call returns as soon as the stop request is accepted, so the target may keep running briefly; interrupting an agent that already finished is an accepted no-op.","parameters":{"type":"object","properties":{"agent_id":{"type":"string","description":"The agent id of the running agent to interrupt."}},"required":["agent_id"]}}"#;
const LIST_SCHEMA: &str = r#"{"name":"list_agents","description":"List your continuable background subagents by durable id and label. Use it to recall which ones you started, not to poll for completion — you are told when one finishes. Status comes from the live registry: running means the agent is working right now, idle means it is loaded but between turns (it may be waiting on agents it started), and ready means it exists only in storage — resumable, not terminal, and not a result waiting to be collected; a `send_message` steers a running child at its nearest step boundary or starts a turn for an idle or ready child, and a direct child remains a `send_message` candidate in every status. The snapshot is not a delivery promise — `send_message` performs the authoritative check and may still fail. Children that could not be read are reported as diagnostics instead of being silently dropped. Scope `descendants` walks the whole tree below you in stable pre-order, annotating each entry with its durable direct-parent session id and depth. You may use `send_message` only for depth-1 entries; deeper entries are candidates for `interrupt_agent` only.","parameters":{"type":"object","properties":{"scope":{"type":"string","description":"children (default) lists direct children only; descendants walks the complete tree below you.","enum":["children","descendants"]}}}}"#;

/// A session that has a parent, as far as listing it needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub parent: String,
    pub created_at: Millis,
    pub row: Row,
}

/// What a listing says of a session. Whatever it says, its children are looked at too.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// Nothing: a one-shot child, or a session that is no child of an agent.
    Hidden,
    /// A continuable child, by its label.
    Child(String),
    /// A child that could not be read: why (`corrupt` or `unavailable`).
    Diagnostic(&'static str),
}

/// The continuable children of `root`, or everyone below it in pre-order, one line each.
/// Siblings go by when they were made.
pub fn listing(
    nodes: &[Node],
    root: &str,
    descendants: bool,
    status: impl Fn(&str) -> &'static str,
) -> String {
    let mut children: HashMap<&str, Vec<&Node>> = HashMap::new();
    for node in nodes {
        children.entry(&node.parent).or_default().push(node);
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|a, b| {
            let made = a.created_at.total_cmp(&b.created_at);
            made.then_with(|| js::locale_compare(&a.id, &b.id))
        });
    }
    let below = |id: &str, depth: u64| {
        let found = children.get(id).into_iter().flatten().rev();
        found.map(|node| (*node, depth)).collect::<Vec<_>>()
    };
    let mut stack = below(root, 1);
    let mut visited = HashSet::from([root]);
    let mut lines = Vec::new();
    while let Some((node, depth)) = stack.pop() {
        if !visited.insert(&node.id) {
            continue;
        }
        let id = &node.id;
        let at = if descendants {
            format!(" parent={} depth={depth}", node.parent)
        } else {
            String::new()
        };
        match &node.row {
            Row::Hidden => {}
            Row::Child(label) => lines.push(format!("{id} [{}]{at} — {label}", status(id))),
            Row::Diagnostic(reason) => lines.push(format!("{id} [diagnostic: {reason}]{at}")),
        }
        if descendants {
            stack.extend(below(&node.id, depth + 1));
        }
    }
    if lines.is_empty() {
        "(no subagents)".to_string()
    } else {
        lines.join("\n")
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Send,
    Interrupt,
    List,
}

struct Control {
    kind: Kind,
    schema: ToolSchema,
    manager: Arc<Manager>,
}

pub(super) fn tools(manager: &Arc<Manager>) -> impl Iterator<Item = Arc<dyn Tool>> {
    [
        (Kind::Send, SEND_SCHEMA),
        (Kind::Interrupt, INTERRUPT_SCHEMA),
        (Kind::List, LIST_SCHEMA),
    ]
    .into_iter()
    .map(|(kind, schema)| {
        Arc::new(Control {
            kind,
            schema: tool_schema(schema),
            manager: Arc::clone(manager),
        }) as Arc<dyn Tool>
    })
}

impl Tool for Control {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let target = text(arguments, "agent_id");
        let agent = |tool| caller(&self.manager.agents, call, tool);
        let said = match self.kind {
            Kind::Send => {
                let sender = agent("send_message")?;
                let content = vec![ContentBlock::text(text(arguments, "message"))];
                self.manager
                    .send_message(&sender, target, content, call.cancel)?;
                format!("message delivered to agent {target}")
            }
            Kind::Interrupt => {
                self.manager.interrupt(&agent("interrupt_agent")?, target)?;
                format!("interrupt requested for agent {target}")
            }
            Kind::List => {
                let parent = agent("list_agents")?;
                if call.cancel.is_cancelled() {
                    return Err(ToolError::with_info(
                        "SubagentError",
                        "CANCELLED",
                        "subagent listing was cancelled",
                    ));
                }
                let descendants =
                    arguments.get("scope").and_then(Value::as_str) == Some("descendants");
                self.manager.list(parent.id(), descendants)?
            }
        };
        Ok(ToolOutput::text(said))
    }
}
