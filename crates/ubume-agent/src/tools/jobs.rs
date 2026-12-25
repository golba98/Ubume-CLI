//! `job_output`, `job_list` and `job_kill`. Reference: `dsh-tool-jobs`.

use std::sync::Arc;

use ubume_json::{Object, Value};

use crate::agent::notices::JobNotices;
use crate::context::prompt::order;
use crate::jobs::{JobRegistry, JobSnapshot, status_line, tail_bytes};
use crate::message::ToolSchema;
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

/// What the system prompt says about background jobs.
pub const JOBS_PROMPT: &str = "Track every background job id you start. You are notified \
    in-session when a job finishes — do not busy-poll or sleep on one; keep working on \
    independent steps and do not duplicate a running job's work. Before giving a final answer, \
    collect every still-relevant job with job_output (set wait: true only when you are genuinely \
    blocked on it), and job_kill jobs that stopped mattering.";

/// How long `job_output` waits when the model names no time, and the longest it waits.
const WAIT_MS: f64 = 30_000.0;
const MAX_WAIT_MS: f64 = 600_000.0;

const OUTPUT_SCHEMA: &str = r#"{"name":"job_output","description":"Read a background job. Stream jobs return only output since the previous read; final-output jobs return their result after settlement. Every response ends with `[status: ...]`. Reads are non-blocking unless `wait: true`, which waits up to the configured cap.","parameters":{"type":"object","properties":{"job_id":{"type":"string","description":"Job id returned by the tool that started the background work."},"wait":{"type":"boolean","description":"Block until the job reaches a terminal status or the timeout expires. A timed-out wait returns [status: running] and leaves the job alive."},"timeout_ms":{"type":"number","description":"Max wait in milliseconds (only meaningful with wait: true). Defaults to the configured wait timeout; capped by the configured maximum."}},"required":["job_id"]}}"#;
const LIST_SCHEMA: &str = r#"{"name":"job_list","description":"List your background jobs (running and finished) with their ids, kinds, and statuses.","parameters":{"type":"object","properties":{}}}"#;
const KILL_SCHEMA: &str = r#"{"name":"job_kill","description":"Request cancellation of a running background job by job id. Returns immediately; the job settles as killed once its work actually stops.","parameters":{"type":"object","properties":{"job_id":{"type":"string","description":"Job id returned by the tool that started the background work."},"reason":{"type":"string","description":"Optional short reason, recorded in the log and forwarded to the job."}},"required":["job_id"]}}"#;

/// Which of the three a [`JobTool`] is.
#[derive(Clone, Copy)]
enum Kind {
    Output,
    List,
    Kill,
}

struct JobTool {
    kind: Kind,
    schema: ToolSchema,
    jobs: Arc<JobRegistry>,
}

pub fn kit(shared: &Shared) -> Kit {
    let jobs = &shared.jobs;
    let tools = job_tools(Arc::clone(jobs));
    let mut kit = Kit::new(tools, "tool:jobs", order::JOBS, JOBS_PROMPT);
    let notices = JobNotices::new(Arc::clone(jobs), Arc::clone(&shared.agents));
    kit.companions.push(notices);
    kit
}

/// The three tools over `jobs`.
pub fn job_tools(jobs: Arc<JobRegistry>) -> Vec<Arc<dyn Tool>> {
    [
        (Kind::Output, OUTPUT_SCHEMA),
        (Kind::List, LIST_SCHEMA),
        (Kind::Kill, KILL_SCHEMA),
    ]
    .into_iter()
    .map(|(kind, schema)| {
        Arc::new(JobTool {
            kind,
            schema: tool_schema(schema),
            jobs: Arc::clone(&jobs),
        }) as Arc<dyn Tool>
    })
    .collect()
}

/// A schema written as the JSON a model is sent.
pub(crate) fn tool_schema(json: &str) -> ToolSchema {
    serde_json::from_str(json).expect("the schema is written in this program")
}

/// The job a call names.
fn job_id(arguments: &Object) -> Result<&str, ToolError> {
    let id = arguments.get("job_id").and_then(Value::as_str);
    id.filter(|id| !id.is_empty())
        .ok_or_else(|| ToolError::new("invalid job_id: expected a non-empty string, got \"\""))
}

/// `content` and `suffix`, cut from the front to fit in `max` bytes (`fitWithSuffix`).
fn fit(content: &str, suffix: &str, max: Option<usize>, omitted: &str) -> String {
    let complete = format!("{content}{suffix}");
    let Some(max) = max.filter(|max| complete.len() > *max) else {
        return complete;
    };
    let mark = if content.ends_with(omitted.trim_start()) {
        ""
    } else {
        omitted
    };
    let fixed = format!("{mark}{suffix}");
    if fixed.len() >= max {
        return tail_bytes(&fixed, max).to_string();
    }
    format!("{}{fixed}", tail_bytes(content, max - fixed.len()))
}

fn output_text(text: &str, job: &JobSnapshot) -> String {
    let body = if text.is_empty() {
        "(no new output)"
    } else {
        text
    };
    let content = body.strip_suffix('\n').unwrap_or(body);
    let suffix = format!("\n{}", status_line(job));
    fit(
        content,
        &suffix,
        job.output_limit_bytes,
        "\n[output truncated]",
    )
}

impl Tool for JobTool {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let session = call.session.id.as_str();
        let text = match self.kind {
            Kind::Output => {
                let id = job_id(arguments)?;
                if arguments.get("wait") == Some(&Value::Bool(true)) {
                    let timeout = arguments.get("timeout_ms").and_then(Value::as_f64);
                    let timeout = timeout.unwrap_or(WAIT_MS).min(MAX_WAIT_MS);
                    self.jobs.wait(id, timeout, session, call.cancel)?;
                }
                let (text, job) = self.jobs.read(id, session)?;
                output_text(&text, &job)
            }
            Kind::List => {
                let jobs = self.jobs.list(session);
                let lines = jobs
                    .iter()
                    .map(|job| format!("{} [{}] {} — {}", job.id, job.kind, job.status, job.label));
                let lines: Vec<String> = lines.collect();
                if lines.is_empty() {
                    "(no background jobs)".to_string()
                } else {
                    lines.join("\n")
                }
            }
            Kind::Kill => {
                let id = job_id(arguments)?;
                let reason = arguments.get("reason").and_then(Value::as_str);
                let finished = self.jobs.kill(id, session, reason)?;
                let job = self.jobs.get(id, session)?;
                let text = if finished {
                    format!("job {} had already finished {}", job.id, status_line(&job))
                } else {
                    format!("requested cancellation of job {}", job.id)
                };
                fit(&text, "", job.output_limit_bytes, "\n[result truncated]")
            }
        };
        Ok(ToolOutput::text(text))
    }
}
