//! `subagent` and `subagent_fork`, which start an agent on a task. Reference:
//! `dsh-tool-subagent`. The three tools about agents that already exist are in [`control`].

pub mod control;
pub mod manager;
pub mod texts;

use std::sync::{Arc, Weak};

use ubume_core::CancelToken;
use ubume_json::{Object, Value};

use crate::agent::{Agent, Agents};
use crate::context::prompt::order;
use crate::jobs::{JobOutcome, JobRegistry, JobSpec, JobStatus, JobWork};
use crate::message::{ContentBlock, ToolSchema};
use crate::runtime::child::{ChildKind, ChildRequest, child_depth};
use crate::runtime::{Kit, Runtime, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};
use crate::tools::jobs::tool_schema;
use manager::Manager;

/// How deep agents may be nested.
const MAX_DEPTH: Option<u64> = Some(3);

/// What the system prompt says about it, where the tool is offered.
const PROMPT: &str = "Use subagent in the background by default. Start independent delegations \
    together in one assistant message and continue useful work while they run. Set \
    `run_in_background: false` only when your next action depends on that subagent's result. \
    When a background run settles, the runtime sends you a notice containing its outcome and \
    any final assistant message.";

const SUBAGENT_SCHEMA: &str = r#"{"name":"subagent","description":"Delegate a self-contained task to a subagent (a separate agent that works in its own context) to offload focused, independent work — research, a scoped implementation, an analysis — so it does not consume this conversation's context. The subagent returns its result, not its intermediate steps. Give it a complete, standalone prompt: it does not see this conversation. This tool runs in the background by default, immediately returns a durable subagent id, and keeps the child conversation available for later turns. When that run settles, the runtime sends the parent a notice containing its outcome and any final assistant message; `send_message` steers the child's nearest step while it is running and starts a turn while it is idle. Set `run_in_background: false` only when your next action depends on receiving the result.","parameters":{"type":"object","properties":{"description":{"type":"string","description":"A short (3-5 word) description of the delegated task, for display."},"prompt":{"type":"string","description":"The complete, self-contained task for the subagent. It does not share this conversation's context, so include everything it needs."},"run_in_background":{"type":"boolean","description":"Whether to run in the background and return a durable subagent id immediately. Defaults to true. Set false to wait for the result when your next action depends on it."}},"required":["description","prompt"]}}"#;
const FORK_SCHEMA: &str = r#"{"name":"subagent_fork","description":"Delegate a task to a subagent that inherits this conversation: a child agent seeded with all completed turns so far (it does not see the current in-flight turn). Use this when the subtask builds on this conversation's context — a follow-up analysis, a review, a continuation — without consuming this conversation's context for the work itself. You receive its result, not its intermediate steps. This call waits for the result by default. Set `run_in_background: true` to return a job id; collect with `job_output` and stop with `job_kill`.","parameters":{"type":"object","properties":{"description":{"type":"string","description":"A short (3-5 word) description of the delegated task, for display."},"prompt":{"type":"string","description":"The task for the subagent. It already sees this conversation's completed turns, so build on them freely and state only what is new."},"run_in_background":{"type":"boolean","description":"Whether to run as a background job and return its id. Defaults to false; collect with job_output or stop with job_kill."}},"required":["description","prompt"]}}"#;

pub fn kit(shared: &Shared) -> Kit {
    let manager = Manager::new(Weak::clone(&shared.runtime), Arc::clone(&shared.agents));
    let delegate = |kind, schema| -> Arc<dyn Tool> {
        Arc::new(Delegate {
            kind,
            schema: tool_schema(schema),
            manager: Arc::clone(&manager),
            runtime: Weak::clone(&shared.runtime),
            agents: Arc::clone(&shared.agents),
            jobs: Arc::clone(&shared.jobs),
        })
    };
    let mut tools = vec![
        delegate(ChildKind::Spawn, SUBAGENT_SCHEMA),
        delegate(ChildKind::Fork, FORK_SCHEMA),
    ];
    tools.extend(control::tools(&manager));
    let mut kit = Kit::new(tools, "tool:subagent", order::SUBAGENT, PROMPT);
    kit.close = Some(Box::new(move || manager.drain()));
    kit
}

/// The agent that makes this call.
fn caller(agents: &Agents, call: &ToolCall<'_>, tool: &str) -> Result<Arc<Agent>, ToolError> {
    agents.get(&call.session.id).ok_or_else(|| {
        ToolError::new(format!(
            "{tool} requires a calling agent (exec.agent was undefined)"
        ))
    })
}

fn text<'a>(arguments: &'a Object, key: &str) -> &'a str {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `subagent` (a fresh child, in the background unless told otherwise) and `subagent_fork`
/// (a child that knows the conversation, waited for unless told otherwise).
struct Delegate {
    kind: ChildKind,
    schema: ToolSchema,
    manager: Arc<Manager>,
    runtime: Weak<Runtime>,
    agents: Arc<Agents>,
    jobs: Arc<JobRegistry>,
}

impl Tool for Delegate {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn runs_in_parallel(&self, _arguments: &Object) -> bool {
        true
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let parent = caller(&self.agents, call, "subagent tool")?;
        let label = text(arguments, "description");
        let prompt = vec![ContentBlock::text(text(arguments, "prompt"))];
        let continuable = self.kind == ChildKind::Spawn;
        let background = arguments.get("run_in_background").and_then(Value::as_bool);
        let background = background.unwrap_or(continuable);
        if background && continuable {
            let id = self
                .manager
                .start(&parent, label, prompt, MAX_DEPTH, call.cancel)?;
            return Ok(ToolOutput::text(format!("started subagent {id}")));
        }
        let Some(runtime) = self.runtime.upgrade() else {
            return Err(ToolError::new("the runtime is closing"));
        };
        let request = ChildRequest {
            kind: self.kind,
            label: Some(label.to_string()),
            prompt,
            provider: None,
            model: None,
            max_depth: MAX_DEPTH,
            schema: None,
            cancel: call.cancel.clone(),
        };
        if background {
            let id = start_job(&self.jobs, runtime, parent, request)?;
            return Ok(ToolOutput::text(format!(
                "started background subagent job {id}"
            )));
        }
        let child = runtime.start_child(&parent, request)?;
        Ok(ToolOutput::text(texts::foreground(&child.finish())?))
    }
}

struct SubagentJob(CancelToken);

impl JobWork for SubagentJob {
    fn cancel(&self, _reason: Option<&str>) {
        self.0.cancel();
    }
}

fn start_job(
    jobs: &JobRegistry,
    runtime: Arc<Runtime>,
    parent: Arc<Agent>,
    mut request: ChildRequest,
) -> Result<String, String> {
    let spec = JobSpec {
        kind: "subagent",
        label: request.label.clone().unwrap_or_default(),
        owner: parent.id().to_string(),
        output_limit_bytes: None,
    };
    jobs.start(spec, move |end| {
        // The call that started it may be cancelled without it.
        let cancel = CancelToken::new();
        request.cancel = cancel.clone();
        let work = move || end.settle(run_job(&runtime, &parent, request));
        let thread = std::thread::Builder::new().name("subagent-job".into());
        thread.spawn(work).map_err(|error| error.to_string())?;
        Ok(Arc::new(SubagentJob(cancel)) as Arc<dyn JobWork>)
    })
}

fn run_job(runtime: &Arc<Runtime>, parent: &Arc<Agent>, request: ChildRequest) -> JobOutcome {
    let cancel = request.cancel.clone();
    // The reference words a start that failed as the error's class and message.
    let started = child_depth(parent, request.max_depth)
        .map_err(|message| format!("SubagentDepthError: {message}"))
        .and_then(|_| {
            let child = runtime.start_child(parent, request);
            child.map_err(|message| format!("Error: {message}"))
        });
    match started {
        Ok(child) => texts::job_outcome(&child.finish()),
        Err(_) if cancel.is_cancelled() => JobOutcome {
            status: JobStatus::Killed,
            detail: None,
            output: None,
        },
        Err(detail) => JobOutcome {
            status: JobStatus::Failed,
            detail: Some(detail),
            output: None,
        },
    }
}
