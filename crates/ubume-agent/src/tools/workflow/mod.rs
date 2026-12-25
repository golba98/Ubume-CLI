//! `workflow`: a script that sends children out. References: `dsh-tool-workflow` (the tool),
//! `dsh-workflow-worker-thread` `meta.ts` and `index.ts` (what a run may start with).

pub mod engine;
mod host;
pub mod schema;
mod sys;
mod values;

use std::sync::{Arc, Weak};

use ubume_core::CancelToken;
use ubume_json::{Object, Value, json, stringify_pretty};
use ubume_text::js;

use crate::agent::{Agent, Agents};
use crate::context::prompt::order;
use crate::event::NewEvent;
use crate::message::{ContentBlock, ToolSchema};
use crate::runtime::child::{ChildKind, ChildRequest};
use crate::runtime::{Kit, Runtime, Shared};
use crate::tool::{EventLog, Tool, ToolCall, ToolError, ToolOutput};
use engine::{AgentRequest, EngineProgram, Limits, Member, Script, StartedChild, Stop, Workflow};

/// What the system prompt says about it.
const PROMPT: &str = "Use the workflow tool ONLY when the user explicitly asks for a workflow or for large \
    multi-agent orchestration: you write a JavaScript script (the tool description documents \
    the exact format) that fans work out across many subagents with phases and structured \
    results. For one or two delegations, prefer plain subagent calls.";

const DESCRIPTION: &str = r##"Run a JavaScript workflow script that orchestrates subagents at scale. Use this for work that fans out across many independent pieces — an audit over many files, a migration, multi-angle research, adversarial verification of findings — where you write the orchestration as a script instead of delegating turn by turn.

The workflow's identity rides the `meta` parameter as JSON: required `name` (short kebab-case) and `description` strings, optional `whenToUse` string and `phases` array (`{title, detail?, provider?, model?}`). The `script` parameter is the plain JavaScript body ONLY (NOT TypeScript, and NO `export const meta` statement — meta is a parameter, not code), running with top-level await; end with `return <value>` — the value must be JSON-serializable and is this tool's result.

Script-body hooks:
- `agent(prompt, opts?): Promise<any>` — run one subagent to completion. Without `opts.schema` it resolves to the child's final text; with `opts.schema` (an object-rooted JSON Schema using ONLY type/properties/required/additionalProperties/items/enum/const/oneOf — no pattern/format/numeric bounds) it resolves to the validated object. Resolves `null` when the child fails (filter with `.filter(Boolean)`). Other opts: `label` (display), `phase` (progress group), and independent `provider`/`model` LLM target overrides (either may be provided alone). Anything else (`effort`/`isolation`/`agentType`) is rejected loudly.
- `pipeline(items, ...stages): Promise<any[]>` — run each item through the stages independently with NO barrier between stages (prefer this for multi-stage work). Each stage receives `(prev, item, index)`. An ordinary stage throw drops that ITEM to `null` and skips its remaining stages.
- `parallel(thunks): Promise<any[]>` — run zero-argument functions concurrently and await ALL of them (a barrier; use only when a stage genuinely needs every prior result together). A throwing thunk resolves to `null`.
- `phase(title)` — start a progress phase; `log(message)` — narrate progress; `args` — the tool call's `args` input, verbatim.

Misused hooks (bad arguments, unknown options, unsupported schemas, tripped caps) throw errors that ALWAYS kill the script — they never dissolve into a per-item `null`.

Constraints: concurrency and total-agent caps apply; no filesystem, network, timers, or Node.js APIs are provided — the agents do the work, the script only coordinates them. The run executes in the foreground: this call returns when the whole script finishes."##;

/// How much of a script's value the model is given, in UTF-16 units.
const MAX_RESULT_CHARS: usize = 50_000;

pub fn kit(shared: &Shared) -> Kit {
    let tool = Arc::new(WorkflowTool {
        schema: ToolSchema {
            name: "workflow".to_string(),
            description: DESCRIPTION.to_string(),
            parameters: parameters(),
        },
        children: Children::new(shared),
        program: EngineProgram::new(&shared.host, &shared.program),
    });
    Kit::new(vec![tool], "tool:workflow", order::WORKFLOW, PROMPT)
}

fn parameters() -> Object {
    let schema = json!({
        "type": "object",
        "properties": {
            "script": {
                "type": "string",
                "description": "The plain-JS workflow script body (top-level await allowed; NO `export const meta` statement; end with `return <json-value>`)."
            },
            "meta": {
                "type": "object",
                "description": "The workflow identity block (plain JSON — never code).",
                "additionalProperties": true,
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Short kebab-case workflow name."
                    },
                    "description": {
                        "type": "string",
                        "description": "One-line description of what the workflow does."
                    },
                    "whenToUse": {
                        "type": "string",
                        "description": "Optional guidance on when this workflow applies."
                    },
                    "phases": {
                        "type": "array",
                        "description": "Optional phase declarations matched by phase() calls.",
                        "items": {
                            "type": "object",
                            "additionalProperties": true,
                            "properties": {
                                "title": {
                                    "type": "string",
                                    "description": "The phase title phase() calls match by exact string."
                                },
                                "detail": {
                                    "type": "string",
                                    "description": "Optional one-line description of the phase."
                                },
                                "provider": {
                                    "type": "string",
                                    "description": "Optional provider override this phase is expected to use."
                                },
                                "model": {
                                    "type": "string",
                                    "description": "Optional model override this phase is expected to use."
                                }
                            },
                            "required": [
                                "title"
                            ]
                        }
                    }
                },
                "required": [
                    "name",
                    "description"
                ]
            },
            "args": {
                "type": "object",
                "description": "Optional JSON input exposed to the script as the `args` global (wrap a bare list as a field, e.g. {\"files\": [...]}).",
                "additionalProperties": true
            }
        },
        "required": [
            "script",
            "meta"
        ]
    });
    schema.as_object().cloned().unwrap_or_default()
}

/// Where a tool that runs scripts gets its children from.
pub(crate) struct Children {
    runtime: Weak<Runtime>,
    agents: Arc<Agents>,
}

impl Children {
    pub(crate) fn new(shared: &Shared) -> Children {
        Children {
            runtime: Weak::clone(&shared.runtime),
            agents: Arc::clone(&shared.agents),
        }
    }

    /// The runtime and the agent that makes `call`.
    pub(crate) fn of(&self, call: &ToolCall<'_>) -> Option<(Arc<Runtime>, Arc<Agent>)> {
        self.runtime
            .upgrade()
            .zip(self.agents.get(&call.session.id))
    }
}

/// The children of one run, started for the agent that called the tool.
pub(crate) struct Runner {
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) parent: Arc<Agent>,
    /// The record of the run in its parent's log, for the runs that have one.
    pub(crate) record: Option<Record>,
}

/// Writes a run into its parent's log, until one entry cannot be written.
pub(crate) struct Record {
    log: Arc<dyn EventLog>,
    run_id: String,
    broken: bool,
}

impl Record {
    fn append(&mut self, kind: &'static str, fields: Value) {
        if self.broken {
            return;
        }
        let mut data = Object::new();
        data.insert("runId".into(), self.run_id.as_str().into());
        data.extend(fields.as_object().cloned().unwrap_or_default());
        if let Err(error) = self.log.append(NewEvent::new(kind, Value::Object(data))) {
            eprintln!("tool-workflow: disabled durable record after {kind} append failed: {error}");
            self.broken = true;
        }
    }
}

impl Workflow for Runner {
    fn start_child(
        &mut self,
        request: AgentRequest,
        cancel: CancelToken,
    ) -> Result<StartedChild, String> {
        let request = ChildRequest {
            kind: ChildKind::Spawn,
            label: None,
            prompt: vec![ContentBlock::text(request.prompt)],
            provider: request.provider,
            model: request.model,
            max_depth: None,
            schema: request.schema,
            cancel,
        };
        let child = self.runtime.start_child(&self.parent, request);
        let child = child.map_err(|error| format!("Error: Error: {error}"))?;
        Ok(StartedChild {
            id: child.id().to_string(),
            finish: Box::new(move || child.finish()),
        })
    }

    fn agent_start(&mut self, member: &Member) {
        let Some(record) = &mut self.record else {
            return;
        };
        let mut fields = Object::new();
        fields.insert("seq".into(), member.seq.into());
        fields.insert("label".into(), member.label.as_str().into());
        if let Some(phase) = &member.phase {
            fields.insert("phase".into(), phase.as_str().into());
        }
        fields.insert("childId".into(), member.child_id.as_str().into());
        record.append("tool-workflow/agent-start", Value::Object(fields));
    }

    fn agent_end(&mut self, seq: u64, outcome: &'static str) {
        if let Some(record) = &mut self.record {
            let fields = json!({ "seq": seq, "outcome": outcome });
            record.append("tool-workflow/agent-end", fields);
        }
    }
}

/// Checks the identity block of a workflow and returns its name. Every fault is named.
pub fn validate_meta(meta: &Value) -> Result<String, String> {
    let violations = meta_violations(meta);
    if violations.is_empty() {
        Ok(meta["name"].as_str().unwrap_or_default().to_string())
    } else {
        Err(format!("invalid meta: {}", violations.join("; ")))
    }
}

fn meta_violations(meta: &Value) -> Vec<String> {
    let Some(record) = meta.as_object() else {
        return vec!["meta must be an object".to_string()];
    };
    let mut found = Vec::new();
    for key in record.keys() {
        if !["name", "description", "whenToUse", "phases"].contains(&key.as_str()) {
            found.push(format!(
                "meta.{key} is not a recognized field (name/description/whenToUse/phases)"
            ));
        }
    }
    let filled = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    };
    let text_if_there = |value: Option<&Value>| value.is_none_or(Value::is_string);
    for key in ["name", "description"] {
        if !filled(record.get(key)) {
            found.push(format!("meta.{key} must be a non-empty string"));
        }
    }
    if !text_if_there(record.get("whenToUse")) {
        found.push("meta.whenToUse must be a string".to_string());
    }
    let Some(phases) = record.get("phases") else {
        return found;
    };
    let Some(phases) = phases.as_array() else {
        found.push("meta.phases must be an array".to_string());
        return found;
    };
    for (index, phase) in phases.iter().enumerate() {
        let path = format!("meta.phases[{index}]");
        let Some(phase) = phase.as_object() else {
            found.push(format!("{path} must be an object"));
            continue;
        };
        for key in phase.keys() {
            if !["title", "detail", "provider", "model"].contains(&key.as_str()) {
                found.push(format!("{path}.{key} is not a recognized field"));
            }
        }
        if !filled(phase.get("title")) {
            found.push(format!("{path}.title must be a non-empty string"));
        }
        for key in ["detail", "provider", "model"] {
            if !text_if_there(phase.get(key)) {
                found.push(format!("{path}.{key} must be a string"));
            }
        }
    }
    found
}

/// Whether `body` starts with `export const meta`.
fn states_meta(body: &str) -> bool {
    let word = |text: &'static str| {
        move |rest: &str| {
            let after = rest.strip_prefix(text)?;
            let trimmed = js::trim_start(after);
            (trimmed.len() < after.len()).then(|| trimmed.to_string())
        }
    };
    let rest = word("export")(js::trim_start(body));
    let rest = rest.and_then(|rest| word("const")(&rest));
    rest.and_then(|rest| {
        let after = rest.strip_prefix("meta")?;
        let next = after.chars().next();
        Some(!next.is_some_and(|next| next.is_ascii_alphanumeric() || next == '_'))
    })
    .unwrap_or(false)
}

/// Fails when `body` cannot be run, with what the model is told.
pub fn assert_body_parses(program: &EngineProgram, body: &str, name: &str) -> Result<(), String> {
    if states_meta(body) {
        return Err("workflow meta rides the `meta` request field, not the script: remove the `export const meta = {...}` statement from the body".to_string());
    }
    engine::check_parses(program, body, name)
}

/// What the model reads of a run that completed.
pub fn render_result(name: &str, agents: u64, value: &Value, max_chars: usize) -> String {
    let rendered = stringify_pretty(value);
    let length = js::utf16_len(&rendered);
    let clipped = if length > max_chars {
        let kept = js::slice(&rendered, 0, max_chars as i64);
        let more = length - max_chars;
        format!("{kept}\n… [truncated: {more} more characters]")
    } else {
        rendered
    };
    let plural = if agents == 1 { "" } else { "s" };
    format!("workflow \"{name}\" completed ({agents} agent{plural}).\nReturn value:\n{clipped}")
}

struct WorkflowTool {
    schema: ToolSchema,
    children: Children,
    program: EngineProgram,
}

impl Tool for WorkflowTool {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let Some((runtime, parent)) = self.children.of(call) else {
            return Err(ToolError::new(
                "workflow tool requires a calling agent (exec.agent was undefined)",
            ));
        };
        let refused =
            |code: &'static str| move |error| ToolError::with_info("WorkflowError", code, error);
        let meta = arguments.get("meta").unwrap_or(&Value::Null);
        let name = validate_meta(meta).map_err(refused("META_INVALID"))?;
        let body = arguments.get("script").and_then(Value::as_str);
        let body = body.unwrap_or_default();
        assert_body_parses(&self.program, body, &name).map_err(refused("SCRIPT_PARSE"))?;

        let run_id = uuid::Uuid::new_v4().to_string();
        let mut record = Record {
            log: Arc::clone(&call.session.log),
            run_id,
            broken: false,
        };
        record.append("tool-workflow/run-start", json!({ "name": name }));
        let mut runner = Runner {
            runtime,
            parent,
            record: Some(record),
        };
        let script = Script {
            name: &name,
            body,
            args: arguments.get("args"),
        };
        let report = engine::run(
            &self.program,
            &script,
            &Limits::default(),
            call.cancel,
            &mut runner,
        );
        if let Some(record) = &mut runner.record {
            let fields = json!({ "stopReason": report.stop.id() });
            record.append("tool-workflow/run-end", fields);
        }
        let error = report.error.as_deref();
        match report.stop {
            Stop::Completed => Ok(ToolOutput::text(render_result(
                &name,
                report.agents_started,
                &report.value,
                MAX_RESULT_CHARS,
            ))),
            Stop::Cancelled => Err(ToolError::new(match error {
                Some(error) => format!("workflow run was cancelled ({error})"),
                None => "workflow run was cancelled".to_string(),
            })),
            Stop::Error => Err(ToolError::new(format!(
                "workflow run failed: {}",
                error.unwrap_or("unknown error")
            ))),
        }
    }
}
