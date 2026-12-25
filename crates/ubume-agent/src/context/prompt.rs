//! The system prompt and the runtime context. References: `dsh-system-prompt`, `dsh-agent-loop`
//! (`RuntimeContextProjection`), `dsh-sandbox-policy`, `dsh-user-approval` and Ubume's
//! `localHarness/profile.ts`.

use ubume_json::{Object, Value, json};
use ubume_text::js;

use crate::config::ApprovalPolicy;
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::sandbox::{SandboxMode, SandboxPolicy};
use crate::session::SessionLog;

/// One contribution to the system prompt or to the runtime context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: &'static str,
    pub order: i32,
    pub text: String,
}

/// What `{{provider}}`, `{{model}}` and `{{cwd}}` stand for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Variables<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub cwd: Option<&'a str>,
}

/// Where each section of this profile goes in the system prompt, and each part of the runtime
/// context in its snapshot.
pub mod order {
    pub const IDENTITY: i32 = -1000;
    pub const PERSONA: i32 = 0;
    pub const PLAN_POLICY: i32 = 500;
    pub const BASH: i32 = 1000;
    pub const PWSH: i32 = 1010;
    pub const READ: i32 = 1100;
    pub const WRITE: i32 = 1200;
    pub const EDIT: i32 = 1300;
    pub const GLOB: i32 = 1400;
    pub const GREP: i32 = 1500;
    pub const JOBS: i32 = 1600;
    pub const GOAL: i32 = 2400;
    pub const WORKFLOW: i32 = 2600;
    pub const RALPH: i32 = 2700;
    pub const SUBAGENT: i32 = 2800;
    pub const STRUCTURED_OUTPUT: i32 = 9900;

    pub const SANDBOX_POLICY: i32 = 110;
    pub const APPROVAL_POLICY: i32 = 115;
    pub const SUBAGENT_DELEGATION: i32 = 120;
}

const AGENT_PERSONA: &str = "You are a coding agent running inside Ubume. Work only in the \
    active workspace, use the provided Harness tools for shell and file operations, and respect \
    every Ubume permission decision. Put throwaway files you create only to test, debug, or \
    inspect your work (harness pages, probe scripts, logs, dumps, browser profiles) in the \
    session scratch directory under .ubume/scratch/ that Ubume names, never in the project root \
    or source tree. Only deliverables the user asked for belong in the project. Read-tool line \
    numbers are presentation metadata, never part of the file contents. Verify written files \
    and command exit codes before reporting success.";

const CHAT_PERSONA: &str = "You are a chat assistant running inside Ubume. This session has no \
    file, shell or browser tools. Answer the user's question directly. Never claim to have \
    read, written or executed anything in their workspace.";

/// The section every prompt starts with.
pub fn identity() -> Section {
    Section {
        name: "harness:identity",
        order: order::IDENTITY,
        text: "You are an AI agent powered by DeepSeek Harness.".to_string(),
    }
}

/// Ubume's own section; `tools` is whether the session has any.
pub fn persona(tools: bool) -> Section {
    Section {
        name: "deployment:persona",
        order: order::PERSONA,
        text: if tools { AGENT_PERSONA } else { CHAT_PERSONA }.to_string(),
    }
}

/// `interpolate`: a lone `{{` is prose, everything else between braces must be a known name.
fn interpolate(section: &Section, variables: Variables<'_>, kind: &str) -> Result<String, String> {
    let text = section.text.as_str();
    let name = section.name;
    let mut result = String::new();
    let mut last = 0;
    while let Some(found) = text[last..].find("{{") {
        let open = last + found;
        let inner = &text[open + 2..];
        let group = inner
            .find(['{', '}'])
            .filter(|&end| inner[end..].starts_with("}}"));
        let Some(end) = group else {
            if inner.contains("}}") {
                return Err(format!(
                    "malformed prompt variable reference at \"{}…\" in {kind} \"{name}\" \
                     (references are complete simple {{{{name}}}} groups)",
                    js::slice(&text[open..], 0, 16)
                ));
            }
            result.push_str(&text[last..open + 2]);
            last = open + 2;
            continue;
        };
        let variable = &inner[..end];
        let valid = variable.starts_with(|c: char| c.is_ascii_lowercase())
            && variable
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Err(format!(
                "malformed prompt variable reference \"{{{{{variable}}}}}\" in {kind} \
                 \"{name}\" (variable names match /^[a-z][a-z0-9_]*$/)"
            ));
        }
        let value = match variable {
            "provider" => Some(variables.provider),
            "model" => Some(variables.model),
            "cwd" => variables.cwd,
            _ => {
                return Err(format!(
                    "unknown prompt variable \"{{{{{variable}}}}}\" in {kind} \"{name}\"; \
                     registered variables: provider, model, cwd"
                ));
            }
        };
        let value = value.ok_or_else(|| {
            format!(
                "prompt variable \"{{{{{variable}}}}}\" has no value for this assembly \
                 ({kind} \"{name}\")"
            )
        })?;
        result.push_str(&text[last..open]);
        result.push_str(value);
        last = open + end + 4;
    }
    result.push_str(&text[last..]);
    Ok(result)
}

/// The sections in their order, with their variables filled in and empty ones dropped.
fn render(
    mut sections: Vec<Section>,
    variables: Variables<'_>,
    kind: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut rendered = Vec::new();
    // Sections of one order go by name; context parts keep the order they were given in.
    if kind == "section" {
        sections.sort_by(|a, b| (a.order, a.name).cmp(&(b.order, b.name)));
    } else {
        sections.sort_by_key(|section| section.order);
    }
    for section in &sections {
        let text = interpolate(section, variables, kind)?;
        if !text.is_empty() {
            rendered.push((section.name, text));
        }
    }
    Ok(rendered)
}

/// The system prompt: the sections sorted, empty ones dropped, joined by a blank line.
pub fn system_prompt(sections: Vec<Section>, variables: Variables<'_>) -> Result<String, String> {
    let texts: Vec<String> = render(sections, variables, "section")?
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    Ok(texts.join("\n\n"))
}

const SOURCE: &str = "@deepseek-ai/dsh-system-prompt";
const PREFIX: &str =
    "Current runtime context. This snapshot supersedes earlier runtime-context snapshots.";
const CLEARED: &str =
    "Current runtime context: none. Earlier runtime-context snapshots no longer apply.";

fn is_snapshot(data: &Value) -> bool {
    data["source"]["kind"] == "plugin" && data["source"]["plugin"] == SOURCE
}

/// The snapshot the model still has. `None`: there never was one. `Some(None)`: there was, but
/// compaction took it away.
fn retained(log: &SessionLog) -> Option<Option<&str>> {
    let mut seen = None;
    for event in log.events().iter().rev() {
        if event.kind != "user/message" || !is_snapshot(&event.data) {
            continue;
        }
        if log.nodes().contains(&event.seq) {
            let content = event.data["content"].as_array();
            let text = content
                .filter(|content| content.len() == 1 && content[0]["type"] == "text")
                .and_then(|content| content[0]["text"].as_str());
            return Some(text);
        }
        seen = Some(None);
    }
    seen
}

/// The message to send, if the model does not already have this text. The loop asks before it
/// compacts, so a snapshot that compaction removes is sent again one step later.
pub fn runtime_context(
    log: &SessionLog,
    parts: Vec<Section>,
    variables: Variables<'_>,
) -> Result<Option<Message>, String> {
    let parts = render(parts, variables, "context")?;
    let retained = retained(log);
    if retained.is_none() && parts.is_empty() {
        return Ok(None);
    }
    let snapshot = if parts.is_empty() {
        CLEARED.to_string()
    } else {
        let texts: Vec<&str> = parts.iter().map(|(_, text)| text.as_str()).collect();
        format!("{PREFIX}\n\n{}", texts.join("\n\n"))
    };
    if retained.flatten() == Some(snapshot.as_str()) {
        return Ok(None);
    }
    let mut rest = Object::new();
    if !parts.is_empty() {
        let sections = parts
            .iter()
            .map(|(name, text)| json!({ "name": name, "text": text }))
            .collect();
        rest.insert("sections".into(), sections);
    }
    let form = (!parts.is_empty()).then_some("snapshot");
    Ok(Some(Message::new(
        Role::User,
        vec![ContentBlock::text(snapshot)],
        MessageSource::plugin(SOURCE, form, rest),
    )))
}

/// The runtime context's part about what files may be written.
pub fn sandbox_context(policy: &SandboxPolicy) -> String {
    match policy.mode {
        SandboxMode::ReadOnly => "Current DSH file policy: read-only. Any available operation \
            enforced by the DSH file sandbox cannot modify files in the standing mode. Do not \
            refuse a required modification from this policy alone: try an available tool \
            normally and follow any denial and escalation guidance it returns."
            .to_string(),
        SandboxMode::WorkspaceWrite => format!(
            "Current DSH file policy: workspace-write. Any available operation enforced by the \
             DSH file sandbox may modify files under the session workspace: {}. Some platform \
             temporary areas may also be writable.",
            ubume_json::stringify(&Value::from(policy.workspace_root.as_str()))
        ),
        SandboxMode::DangerFullAccess => "Current DSH file policy: danger-full-access. The DSH \
            file sandbox does not restrict file modifications by available operations."
            .to_string(),
    }
}

/// The runtime context's part about approvals.
pub fn approval_context(policy: ApprovalPolicy) -> String {
    match policy {
        ApprovalPolicy::Ask => {
            "Approval policy: ask. Operations that require approval may ask \
            through the configured answerers; without an available answerer, the request fails \
            closed."
        }
        ApprovalPolicy::Never => {
            "Approval prompts are disabled in this session: actions that \
            require approval are rejected automatically — do not request sandbox escalation (do \
            not set `sandbox_permissions`)."
        }
    }
    .to_string()
}
