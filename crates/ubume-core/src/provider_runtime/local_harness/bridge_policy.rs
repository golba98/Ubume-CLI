//! The decisions for the harness's own tools (not the browser), made from the workspace
//! guards and the runtime policy. Creating the scratch folder and asking the person for
//! approval belong to the process owner; nothing here writes to the disk.

use std::collections::HashSet;

use ubume_json::{Object, Value};

use crate::computer_use::browser::tools::{browser_description, is_browser_tool};
use crate::config::runtime_types::{ResolvedApprovalPolicy, ResolvedSandboxMode};
use crate::host::Host;
use crate::provider_runtime::local_harness::config::resolve_harness_sandbox_mode;
use crate::provider_runtime::provider_approval_queue::{canonical_json, is_outside_workspace};
use crate::provider_runtime::types::ProviderChatRequest;
use crate::workspace::scratch_dir::mentions_scratch_dir;
use crate::workspace::workspace_guard::{
    get_shell_workspace_guard_message, is_dangerous_shell_command,
};

/// Tool arguments as a record: anything that is not an object counts as no arguments.
pub fn normalized_args(value: &Value) -> Object {
    value.as_object().cloned().unwrap_or_default()
}

/// The text of a string argument, when the argument is a string.
fn string_arg<'a>(args: &'a Object, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// How a tool call is described in activity rows and approval prompts. Browser tools are
/// described in words, never with the text they type.
pub fn command_from(tool: &str, args: &Object) -> String {
    if is_browser_tool(tool) {
        return match string_arg(args, "description") {
            Some(description) => description.to_string(),
            None => browser_description(tool, args),
        };
    }
    if (tool == "bash" || tool == "pwsh")
        && let Some(command) = string_arg(args, "command")
    {
        return command.to_string();
    }
    if let Some(path) = string_arg(args, "path") {
        return format!("{tool} {path}");
    }
    if let Some(path) = string_arg(args, "file_path") {
        return format!("{tool} {path}");
    }
    tool.to_string()
}

/// The argument names the policy reads as paths.
const POLICY_PATH_KEYS: [&str; 12] = [
    "path",
    "file_path",
    "old_path",
    "new_path",
    "cwd",
    "workdir",
    "directory",
    "target",
    "dest",
    "destination",
    "src",
    "source",
];

/// The tools verified as read-only; every other tool is treated as mutating.
const READ_ONLY_HARNESS_TOOLS: [&str; 10] = [
    "read",
    "read_image",
    "glob",
    "grep",
    "get_goal",
    "job_output",
    "job_list",
    "list_subagent_models",
    "list_agents",
    "ask_user_question",
];

/// The paths a tool call names in its path-like arguments (`path`, `file_path`, `old_path`,
/// `new_path`, `cwd`, `workdir`, `directory`, `target`, `dest`, `destination`, `src` and
/// `source`), skipping any that are blank.
pub fn paths_from(args: &Object) -> Vec<String> {
    POLICY_PATH_KEYS
        .into_iter()
        .filter_map(|key| string_arg(args, key))
        .filter(|value| !ubume_text::js::trim(value).is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `tool` is off the verified read-only list, and so falls under the write policy.
pub fn is_mutating_tool(tool: &str) -> bool {
    !READ_ONLY_HARNESS_TOOLS.contains(&tool)
}

/// Whether `candidate` lies in the workspace or in one of the extra writable roots.
fn is_path_inside_allowed_workspace_roots(
    candidate: &str,
    workspace_root: &str,
    writable_roots: &[String],
    host: &Host,
) -> bool {
    if !is_outside_workspace(candidate, workspace_root, host) {
        return true;
    }
    writable_roots
        .iter()
        .any(|root| !is_outside_workspace(candidate, root, host))
}

crate::string_enum! {
    /// What the policy says about a tool call.
    pub enum ToolPolicyKind {
        Allow = "allow",
        Deny = "deny",
        Ask = "ask",
    }
}

/// A tool-policy answer: allow, deny or ask, with the reason shown for the last two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPolicyDecision {
    pub kind: ToolPolicyKind,
    pub reason: Option<String>,
}

impl ToolPolicyDecision {
    /// Allows the call.
    pub fn allow() -> ToolPolicyDecision {
        ToolPolicyDecision {
            kind: ToolPolicyKind::Allow,
            reason: None,
        }
    }

    /// Refuses the call with `reason`.
    pub fn deny(reason: impl Into<String>) -> ToolPolicyDecision {
        ToolPolicyDecision {
            kind: ToolPolicyKind::Deny,
            reason: Some(reason.into()),
        }
    }

    /// Asks the person, with `reason` as the question.
    pub fn ask(reason: impl Into<String>) -> ToolPolicyDecision {
        ToolPolicyDecision {
            kind: ToolPolicyKind::Ask,
            reason: Some(reason.into()),
        }
    }

    /// The answer as the bridge reads it: `{ kind }`, plus `reason` when there is one.
    pub fn to_value(&self) -> Value {
        let mut object = Object::new();
        object.insert("kind".into(), Value::from(self.kind.id()));
        if let Some(reason) = &self.reason {
            object.insert("reason".into(), Value::from(reason.as_str()));
        }
        Value::Object(object)
    }
}

/// A policy decision and whether the session's scratch folder must exist before the tool
/// runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPolicyOutcome {
    pub decision: ToolPolicyDecision,
    pub ensure_scratch: bool,
}

/// The approval signature of an exact action: the tool and its arguments as canonical JSON.
pub fn action_signature(tool: &str, args: &Object) -> String {
    format!("{tool}:{}", canonical_json(&Value::Object(args.clone())))
}

/// The policy for one harness tool call. Paths outside the workspace are refused for every
/// tool; tools off the read-only list are refused in read-only runs, dangerous or escaping
/// shell commands are refused, an exact action already allowed for the run passes, and the
/// rest asks unless approvals are `never`.
pub fn decide_tool_policy(
    tool: &str,
    args: &Object,
    request: &ProviderChatRequest,
    approvals: &HashSet<String>,
    host: &Host,
) -> ToolPolicyOutcome {
    let result = |decision: ToolPolicyDecision, ensure_scratch: bool| ToolPolicyOutcome {
        decision,
        ensure_scratch,
    };
    let policy = &request.runtime.policy;
    let paths = paths_from(args);
    for candidate in &paths {
        if !is_path_inside_allowed_workspace_roots(
            candidate,
            &request.workspace_root,
            &policy.writable_roots,
            host,
        ) {
            return result(
                ToolPolicyDecision::deny(format!(
                    "Path is outside the active workspace: {candidate}"
                )),
                false,
            );
        }
    }
    if !is_mutating_tool(tool) {
        return result(ToolPolicyDecision::allow(), false);
    }
    if resolve_harness_sandbox_mode(request) == ResolvedSandboxMode::ReadOnly {
        return result(
            ToolPolicyDecision::deny("Ubume's current runtime policy is read-only."),
            false,
        );
    }
    let command = string_arg(args, "command").unwrap_or("");
    if !command.is_empty() && is_dangerous_shell_command(command) {
        return result(
            ToolPolicyDecision::deny("Shell command blocked as dangerous."),
            false,
        );
    }
    if !command.is_empty()
        && let Some(guard) = get_shell_workspace_guard_message(
            command,
            &request.workspace_root,
            &policy.writable_roots,
            host,
        )
    {
        return result(ToolPolicyDecision::deny(guard), false);
    }
    let ensure_scratch = std::iter::once(command)
        .chain(paths.iter().map(String::as_str))
        .any(mentions_scratch_dir);
    if approvals.contains(&action_signature(tool, args)) {
        return result(ToolPolicyDecision::allow(), ensure_scratch);
    }
    let decision = if policy.approval_policy != ResolvedApprovalPolicy::Never {
        ToolPolicyDecision::ask(format!("Allow {}?", command_from(tool, args)))
    } else {
        ToolPolicyDecision::allow()
    };
    result(decision, ensure_scratch)
}
