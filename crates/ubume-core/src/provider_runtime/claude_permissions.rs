//! Claude Code permission integration: maps the app's execution mode to Claude's native
//! `--permission-mode`, and bridges Claude's stream-json `can_use_tool` control requests
//! (`--permission-prompt-tool stdio`) into the shared tool-approval handler.
//!
//! Claude itself evaluates every tool call (including compound shell commands and protected
//! paths); the app only answers the requests Claude escalates. Approvals are never broadened:
//! "allow for run" reuses a decision only for byte-identical tool input.

use std::sync::{Arc, LazyLock};

use ubume_json::{Object, Value};
use ubume_text::js;

use super::failures::pattern::JsRegex;
pub use super::provider_approval_queue::is_outside_workspace;
use super::provider_approval_queue::{
    OnDecision, ProviderApprovalOutcome, ProviderApprovalQueue, ProviderApprovalQueueOptions,
    canonical_json, display_workspace_path,
};
use super::types::RunIntent;
use crate::host::Host;
use crate::providers::types::{SharedRunHandlers, ToolApprovalKind, ToolApprovalRequest};

crate::string_enum! {
    /// One of Claude Code's own permission modes. `bypassPermissions` is never produced.
    pub enum ClaudePermissionMode {
        Default = "default",
        Manual = "manual",
        AcceptEdits = "acceptEdits",
        Auto = "auto",
        DontAsk = "dontAsk",
        Plan = "plan",
    }
}

/// The permission mode a run uses, and the one the app wanted before falling back for an
/// older command-line tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudePermissionModeResolution {
    pub mode: ClaudePermissionMode,
    pub requested: ClaudePermissionMode,
}

/// Maps the app's mode and run intent to Claude's permission mode. Auto and Full Access use
/// Claude's native `auto` mode, whose classifier still asks about (or blocks) risky actions;
/// Read-only uses `dontAsk`, so anything Claude would ask about is denied instead of prompting.
/// A fallback for an older tool never broadens: `auto` falls back to `acceptEdits`, anything
/// else to Claude's manual-approval mode. `supported` is the tool's advertised choice list,
/// when discovery saw one.
pub fn resolve_claude_permission_mode(
    mode: &str,
    run_intent: Option<RunIntent>,
    supported: Option<&[String]>,
) -> ClaudePermissionModeResolution {
    let requested = if run_intent == Some(RunIntent::Plan) {
        ClaudePermissionMode::Plan
    } else if mode == "suggest" {
        ClaudePermissionMode::DontAsk
    } else if mode == "auto-edit" || mode == "full-auto" {
        ClaudePermissionMode::Auto
    } else {
        ClaudePermissionMode::Default
    };
    let offers = |wanted: ClaudePermissionMode| {
        supported.is_some_and(|choices| choices.iter().any(|choice| choice == wanted.id()))
    };
    if supported.is_none_or(<[String]>::is_empty) || offers(requested) {
        return ClaudePermissionModeResolution {
            mode: requested,
            requested,
        };
    }
    // Claude 2.1 renamed `default` to `manual`.
    let manual = if offers(ClaudePermissionMode::Manual) {
        ClaudePermissionMode::Manual
    } else {
        ClaudePermissionMode::Default
    };
    ClaudePermissionModeResolution {
        mode: if requested == ClaudePermissionMode::Auto
            && offers(ClaudePermissionMode::AcceptEdits)
        {
            ClaudePermissionMode::AcceptEdits
        } else {
            manual
        },
        requested,
    }
}

/// One escalated `can_use_tool` control request from Claude's standard output.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCanUseToolRequest {
    pub request_id: String,
    pub tool_name: String,
    /// The tool's input exactly as Claude sent it.
    pub input: Object,
    pub tool_use_id: Option<String>,
    /// Claude's explanation of why it asks.
    pub decision_reason: Option<String>,
    /// The path that made Claude ask, when one did.
    pub blocked_path: Option<String>,
}

/// A control-protocol record Claude writes to its standard output.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeControlMessage {
    CanUseTool(ClaudeCanUseToolRequest),
    /// Claude takes back an earlier request.
    Cancel {
        request_id: String,
    },
    /// A request the app does not answer, or a malformed permission request.
    OtherRequest {
        request_id: String,
        subtype: String,
    },
}

/// `String(value)` for a JSON value, as a template literal prints it.
pub(crate) fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn string_field(record: &Object, key: &str) -> Option<String> {
    record.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Recognizes the control-protocol records Claude writes to its standard output; `None` for
/// every other record.
pub fn parse_claude_control_message(record: &Object) -> Option<ClaudeControlMessage> {
    let kind = record.get("type").and_then(Value::as_str);
    let request_id = string_field(record, "request_id");
    if kind == Some("control_cancel_request")
        && let Some(request_id) = &request_id
    {
        return Some(ClaudeControlMessage::Cancel {
            request_id: request_id.clone(),
        });
    }
    if kind != Some("control_request") {
        return None;
    }
    let request_id = request_id?;
    let body = record.get("request")?.as_object()?;
    let tool_name = body.get("tool_name").and_then(Value::as_str);
    let Some(tool_name) =
        tool_name.filter(|_| body.get("subtype").and_then(Value::as_str) == Some("can_use_tool"))
    else {
        return Some(ClaudeControlMessage::OtherRequest {
            request_id,
            subtype: match body.get("subtype") {
                None | Some(Value::Null) => "unknown".to_string(),
                Some(subtype) => js_string(subtype),
            },
        });
    };
    let Some(input) = body
        .get("input")
        .and_then(Value::as_object)
        .filter(|_| !js::trim(tool_name).is_empty())
    else {
        return Some(ClaudeControlMessage::OtherRequest {
            request_id,
            subtype: "malformed can_use_tool".to_string(),
        });
    };
    Some(ClaudeControlMessage::CanUseTool(ClaudeCanUseToolRequest {
        request_id,
        tool_name: tool_name.to_string(),
        input: input.clone(),
        tool_use_id: string_field(body, "tool_use_id"),
        decision_reason: string_field(body, "decision_reason"),
        blocked_path: string_field(body, "blocked_path"),
    }))
}

const FILE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const COMMAND_TOOLS: [&str; 2] = ["Bash", "PowerShell"];

/// The message given when Claude asks to run a shell tool without a command.
pub const CLAUDE_SHELL_MISSING_COMMAND: &str = "Claude shell permission is missing its command";

/// Converts a Claude control request into the provider-neutral approval prompt. A shell
/// request without a command is an error, which answers it as unavailable.
pub fn to_tool_approval_request(
    request: &ClaudeCanUseToolRequest,
    workspace_root: &str,
    host: &Host,
) -> Result<ToolApprovalRequest, String> {
    let input = &request.input;
    let tool_name = request.tool_name.as_str();
    let kind = if COMMAND_TOOLS.contains(&tool_name) {
        ToolApprovalKind::Command
    } else if FILE_TOOLS.contains(&tool_name) {
        ToolApprovalKind::File
    } else {
        ToolApprovalKind::Tool
    };
    let mut raw_paths: Vec<String> = Vec::new();
    let candidates = [
        input.get("file_path").and_then(Value::as_str),
        input.get("notebook_path").and_then(Value::as_str),
        input.get("path").and_then(Value::as_str),
        request.blocked_path.as_deref(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if !candidate.is_empty() && !raw_paths.iter().any(|seen| seen == candidate) {
            raw_paths.push(candidate.to_string());
        }
    }
    let outside_workspace = raw_paths
        .iter()
        .any(|path| is_outside_workspace(path, workspace_root, host));
    let command = if kind == ToolApprovalKind::Command {
        input
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };
    if kind == ToolApprovalKind::Command
        && command
            .as_deref()
            .is_none_or(|command| js::trim(command).is_empty())
    {
        return Err(CLAUDE_SHELL_MISSING_COMMAND.to_string());
    }
    let details: Object = input
        .iter()
        .filter(|(key, _)| *key != "command" && *key != "description")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let description = if kind == ToolApprovalKind::Tool {
        Some(ubume_json::stringify(&Value::Object(input.clone())))
    } else {
        input
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    Ok(ToolApprovalRequest {
        request_id: None,
        tool_use_id: request
            .tool_use_id
            .clone()
            .filter(|tool_use_id| !tool_use_id.is_empty()),
        actions: None,
        restriction: None,
        details: Some(ubume_json::stringify(&Value::Object(details))),
        tool: tool_name.to_string(),
        signature: format!(
            "{tool_name}:{}",
            canonical_json(&Value::Object(input.clone()))
        ),
        command,
        paths: raw_paths
            .iter()
            .map(|path| display_workspace_path(path, workspace_root, host))
            .collect(),
        description,
        // Exact-match reuse only; never offered for paths outside the workspace.
        allow_for_run: Some(!outside_workspace),
        provider: Some("Claude Code".to_string()),
        workspace: Some(workspace_root.to_string()),
        kind: Some(kind),
        outside_workspace: outside_workspace.then_some(true),
        reason: request
            .decision_reason
            .clone()
            .filter(|reason| !reason.is_empty()),
    })
}

/// What Claude is told when the user denies an action.
pub const CLAUDE_USER_DENIED_MESSAGE: &str = "The user denied this action in Ubume.";
/// The answer to `ExitPlanMode` in a plan run: the app's plan review is the only approval.
pub const CLAUDE_PLAN_CAPTURED_MESSAGE: &str = "Ubume captured this plan and will present it to the user for review; the user approves it in Ubume, not here. Stay in plan mode: do not implement anything and do not call ExitPlanMode again. End your turn now with the complete plan as your final message.";
/// What Claude is told when no approval prompt could be shown.
pub const CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE: &str =
    "Ubume could not show an approval prompt for this action, so it was denied.";

static NO_SURFACE: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("no approval surface", true));
static OUTSIDE: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        "outside (of )?(the )?(allowed |working |project )?(working )?director",
        true,
    )
});
static POLICY: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        "permission to use .+ has been denied|denied by (your )?permission (settings|rules)",
        true,
    )
});

/// Labels a failed Claude tool result that was a permission outcome and not a failure of
/// the tool itself; `None` for ordinary errors (non-zero exits, file-system errors).
pub fn classify_claude_tool_denial(output: &str) -> Option<&'static str> {
    if output.contains(CLAUDE_USER_DENIED_MESSAGE) {
        return Some("Denied by you in Ubume");
    }
    if output.contains(CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE) || NO_SURFACE.is_match(output) {
        return Some("Denied: no approval prompt available in this run");
    }
    if OUTSIDE.is_match(output) {
        return Some("Blocked: path is outside the allowed workspace");
    }
    if POLICY.is_match(output) {
        return Some("Blocked by Claude's permission policy");
    }
    None
}

fn control_line(response: Object) -> String {
    let mut record = Object::new();
    record.insert("type".into(), Value::String("control_response".into()));
    record.insert("response".into(), Value::Object(response));
    format!("{}\n", ubume_json::stringify(&Value::Object(record)))
}

/// One stream-json control response line answering `request_id` with `response`.
pub fn claude_control_response(request_id: &str, response: Object) -> String {
    let mut body = Object::new();
    body.insert("subtype".into(), Value::String("success".into()));
    body.insert("request_id".into(), Value::String(request_id.into()));
    body.insert("response".into(), Value::Object(response));
    control_line(body)
}

fn claude_control_error(request_id: &str, error: &str) -> String {
    let mut body = Object::new();
    body.insert("subtype".into(), Value::String("error".into()));
    body.insert("request_id".into(), Value::String(request_id.into()));
    body.insert("error".into(), Value::String(error.into()));
    control_line(body)
}

fn deny(message: &str) -> Object {
    let mut response = Object::new();
    response.insert("behavior".into(), Value::String("deny".into()));
    response.insert("message".into(), Value::String(message.into()));
    response
}

/// Writes one line to Claude's standard input; false once it is closed.
pub type WriteLine = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Receives the plan a plan run's `ExitPlanMode` request carried.
pub type OnPlanCaptured = Box<dyn Fn(&str) + Send + Sync>;

/// How a [`ClaudeApprovalBridge`] reaches the user and Claude.
pub struct ClaudeApprovalBridgeOptions {
    pub workspace_root: String,
    /// Resolves workspace paths and symbolic links.
    pub host: Host,
    /// Where approval prompts go; without handlers that answer approvals every escalation is
    /// denied as unavailable.
    pub handlers: Option<SharedRunHandlers>,
    pub write: WriteLine,
    /// Told whether the app waits on the user, so quiet-provider notices pause.
    pub on_awaiting_user: Option<Box<dyn Fn(bool) + Send + Sync>>,
    pub on_decision: Option<OnDecision>,
    /// The run's intent; plan runs answer `ExitPlanMode` themselves instead of prompting.
    pub run_intent: Option<RunIntent>,
    /// Receives the plan from a plan run's `ExitPlanMode` request.
    pub on_plan_captured: Option<OnPlanCaptured>,
}

struct BridgeInner {
    queue: ProviderApprovalQueue<ClaudeCanUseToolRequest>,
    write: WriteLine,
    run_intent: Option<RunIntent>,
    on_plan_captured: Option<OnPlanCaptured>,
}

/// Answers Claude's permission requests one at a time. Duplicate request ids are ignored, a
/// cancel withdraws a queued or visible request, and [`ClaudeApprovalBridge::dispose`]
/// (process exit or run cancel) withdraws everything without writing to the closed input.
/// Clones share one bridge.
#[derive(Clone)]
pub struct ClaudeApprovalBridge {
    inner: Arc<BridgeInner>,
}

impl ClaudeApprovalBridge {
    /// A bridge with nothing queued.
    pub fn new(options: ClaudeApprovalBridgeOptions) -> ClaudeApprovalBridge {
        let ClaudeApprovalBridgeOptions {
            workspace_root,
            host,
            handlers,
            write,
            on_awaiting_user,
            on_decision,
            run_intent,
            on_plan_captured,
        } = options;
        let respond_write = Arc::clone(&write);
        let queue = ProviderApprovalQueue::new(ProviderApprovalQueueOptions {
            handlers,
            to_approval: Box::new(move |request: &ClaudeCanUseToolRequest| {
                to_tool_approval_request(request, &workspace_root, &host)
            }),
            respond: Box::new(move |request, outcome, _action| {
                let response = if outcome == ProviderApprovalOutcome::Allow {
                    let mut response = Object::new();
                    response.insert("behavior".into(), Value::String("allow".into()));
                    response.insert("updatedInput".into(), Value::Object(request.input.clone()));
                    response
                } else if outcome == ProviderApprovalOutcome::Deny {
                    deny(CLAUDE_USER_DENIED_MESSAGE)
                } else {
                    deny(CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE)
                };
                respond_write(&claude_control_response(&request.request_id, response));
            }),
            on_awaiting_user,
            on_decision,
        });
        ClaudeApprovalBridge {
            inner: Arc::new(BridgeInner {
                queue,
                write,
                run_intent,
                on_plan_captured,
            }),
        }
    }

    /// Handles a control record; true when the record belonged to the control protocol.
    pub fn handle(&self, record: &Object) -> bool {
        let Some(message) = parse_claude_control_message(record) else {
            return false;
        };
        let inner = &self.inner;
        if inner.queue.disposed() {
            return true;
        }
        match message {
            ClaudeControlMessage::OtherRequest {
                request_id,
                subtype,
            } => {
                (inner.write)(&claude_control_error(
                    &request_id,
                    &format!("Unsupported control request: {subtype}"),
                ));
            }
            ClaudeControlMessage::Cancel { request_id } => inner.queue.withdraw(&request_id),
            ClaudeControlMessage::CanUseTool(request)
                if inner.run_intent == Some(RunIntent::Plan)
                    && request.tool_name == "ExitPlanMode" =>
            {
                // Approving here would let Claude leave plan mode and implement inside the
                // planning run, and duplicate the app's plan review. Keep the plan and keep
                // Claude in plan mode.
                if let Some(Value::String(plan)) = request.input.get("plan")
                    && !js::trim(plan).is_empty()
                    && let Some(on_plan_captured) = &inner.on_plan_captured
                {
                    on_plan_captured(plan);
                }
                (inner.write)(&claude_control_response(
                    &request.request_id,
                    deny(CLAUDE_PLAN_CAPTURED_MESSAGE),
                ));
            }
            ClaudeControlMessage::CanUseTool(request) => {
                let id = request.request_id.clone();
                inner.queue.enqueue(&id, request);
            }
        }
        true
    }

    /// How many requests are queued or shown.
    pub fn pending(&self) -> usize {
        self.inner.queue.pending()
    }

    /// Withdraws everything without answering and ignores later records.
    pub fn dispose(&self) {
        self.inner.queue.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_string_follows_template_literals() {
        assert_eq!(js_string(&ubume_json::json!([1, null, [2, "x"]])), "1,,2,x");
        assert_eq!(js_string(&ubume_json::json!({"a": 1})), "[object Object]");
        assert_eq!(js_string(&ubume_json::json!(1.5)), "1.5");
        assert_eq!(js_string(&Value::Null), "null");
    }

    #[test]
    fn a_cancel_needs_a_string_id_and_other_records_are_not_control() {
        let record = |value: Value| value.as_object().cloned().unwrap();
        assert_eq!(
            parse_claude_control_message(&record(
                ubume_json::json!({"type": "control_cancel_request", "request_id": 4})
            )),
            None
        );
        assert_eq!(
            parse_claude_control_message(&record(ubume_json::json!({
                "type": "control_request", "request_id": "r",
                "request": {"subtype": "can_use_tool", "tool_name": "  ", "input": {}}
            }))),
            Some(ClaudeControlMessage::OtherRequest {
                request_id: "r".into(),
                subtype: "malformed can_use_tool".into()
            })
        );
        assert_eq!(
            parse_claude_control_message(&record(ubume_json::json!({
                "type": "control_request", "request_id": "r", "request": {"subtype": null}
            }))),
            Some(ClaudeControlMessage::OtherRequest {
                request_id: "r".into(),
                subtype: "unknown".into()
            })
        );
    }
}
