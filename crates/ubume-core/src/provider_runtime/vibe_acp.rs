//! Mistral Vibe over the Agent Client Protocol (`vibe-acp`): newline-delimited JSON-RPC 2.0 on
//! the child's standard input and output. Unlike headless `vibe -p`, the protocol lets Vibe
//! ask the host for permission (`session/request_permission`), so interactive runs route
//! those requests into the shared approval prompt.
//!
//! Three safety rules hold throughout: a persistent option (`allow_always*`) is never
//! selected; the model is never set through `session/set_config_option` (Vibe would save it
//! to the user's configuration; the routed model goes through the child's environment); and
//! no workspace trust decision is ever recorded.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use indexmap::IndexMap;
use serde::Serialize;
use ubume_json::{Object, Tri, Value, json};
use ubume_text::js;

use super::json_lines::JsonLines;
use super::provider_approval_queue::{
    ProviderApprovalOutcome, ProviderApprovalQueue, ProviderApprovalQueueOptions, canonical_json,
    display_workspace_path, is_outside_workspace,
};
use crate::clock::{Clock, Millis};
use crate::config::settings::APP_VERSION;
use crate::external_sessions::store_io::js_string_of;
use crate::host::Host;
use crate::path::Flavor;
use crate::process::process_validation::{FileProbe, RealFiles};
use crate::providers::types::{
    BackendProgressUpdate, ProviderEvent, SharedRunHandlers, ToolApprovalAction,
    ToolApprovalDecision, ToolApprovalKind, ToolApprovalRequest,
};
use crate::session::tool_details::{
    Changes, ToolChange, ToolDetails, ToolKind, search_target, target_text,
};
use crate::session::types::{RunProgressSource, RunToolActivity, ToolAuthorization, ToolStatus};

crate::string_enum! {
    /// The Vibe agents chosen over the protocol; plan and read-only runs stay on headless
    /// `vibe -p`.
    pub enum VibeAcpMode {
        AcceptEdits = "accept-edits",
        SmartApprove = "smart-approve",
    }
}

/// One step of Vibe's todo tracker, from protocol `plan` updates or the headless `todo` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct VibePlanStep {
    /// What the step does.
    pub content: String,
    /// Vibe's status for it, such as `pending`, `in_progress` or `completed`.
    pub status: String,
}

/// `value` as the reference reads it in a condition: empty text, zero, `NaN`, `false` and
/// `null` are false; everything else is true.
pub(crate) fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// A field that is present and not `null`: the reference's `value ?? fallback` test.
pub(crate) fn present<'a>(record: &'a Object, key: &str) -> Option<&'a Value> {
    record.get(key).filter(|value| !value.is_null())
}

/// Reads todo entries: each record with non-blank text content becomes a step with that
/// content trimmed, except cancelled ones; a missing status reads as `pending`.
pub fn vibe_plan_steps(entries: &Value) -> Vec<VibePlanStep> {
    let Value::Array(entries) = entries else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|entry| {
            let content = entry.get("content").and_then(Value::as_str)?;
            if js::trim(content).is_empty() {
                return None;
            }
            if entry.get("status").and_then(Value::as_str) == Some("cancelled") {
                return None;
            }
            Some(VibePlanStep {
                content: js::trim(content).to_string(),
                status: present(entry, "status")
                    .map_or_else(|| "pending".to_string(), js_string_of),
            })
        })
        .collect()
}

/// Renders todo steps as the checklist shown in progress and plan output.
pub fn format_vibe_plan_steps(steps: &[VibePlanStep]) -> String {
    steps
        .iter()
        .map(|step| {
            let mark = if step.status == "completed" {
                "[x]"
            } else {
                "[ ]"
            };
            format!("{mark} {}", step.content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The path the operating system resolved, written as Node's `realpathSync` writes it.
fn node_realpath(path: &std::path::Path, flavor: Flavor) -> String {
    let text = path.to_string_lossy().into_owned();
    if flavor != Flavor::Win32 {
        return text;
    }
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\")
        .map_or(text.clone(), str::to_string)
}

/// Finds `vibe-acp` beside the resolved `vibe` executable (as `uv tool` installs it), either
/// next to the given path or next to the file it links to. `VIBE_ACP_EXECUTABLE` overrides
/// both. A bare command name has no folder to look in, so it finds nothing.
pub fn resolve_vibe_acp_executable(vibe_executable: &str, host: &Host) -> Option<String> {
    let files = RealFiles;
    if let Some(configured) = host.env.get_trimmed("VIBE_ACP_EXECUTABLE") {
        return files.exists(configured).then(|| configured.to_string());
    }
    let flavor = host.flavor();
    if !flavor.is_absolute(vibe_executable) {
        return None;
    }
    let name = if host.platform.is_windows() {
        "vibe-acp.exe"
    } else {
        "vibe-acp"
    };
    let mut candidates = vec![flavor.join(&[flavor.dirname(vibe_executable), name])];
    if !vibe_executable.contains('\0')
        && let Ok(real) = std::fs::canonicalize(vibe_executable)
    {
        let real = node_realpath(&real, flavor);
        candidates.push(flavor.join(&[flavor.dirname(&real), name]));
    }
    candidates
        .into_iter()
        .find(|candidate| files.exists(candidate))
}

/// A tool call as Vibe described it over the protocol, merged across its updates. Fields
/// keep whatever JSON Vibe sent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AcpToolCall {
    /// Vibe's id for the call.
    pub tool_call_id: String,
    /// Vibe's label for the call.
    pub title: Option<Value>,
    /// The protocol's tool kind, such as `execute`, `edit` or `read`.
    pub kind: Option<Value>,
    /// The latest status Vibe reported.
    pub status: Option<Value>,
    /// The tool's arguments.
    pub raw_input: Option<Value>,
    /// The files the call touches.
    pub locations: Option<Value>,
    /// The content blocks Vibe reported for it.
    pub content: Option<Value>,
    /// The tool's raw result.
    pub raw_output: Option<Value>,
    /// When the call was first reported or, for a permission request, when the request came.
    pub started_at: Millis,
}

impl AcpToolCall {
    fn field(&mut self, key: &str) -> Option<&mut Option<Value>> {
        Some(match key {
            "title" => &mut self.title,
            "kind" => &mut self.kind,
            "status" => &mut self.status,
            "rawInput" => &mut self.raw_input,
            "locations" => &mut self.locations,
            "content" => &mut self.content,
            "rawOutput" => &mut self.raw_output,
            _ => return None,
        })
    }

    /// Copies every listed field `source` has a non-null value for.
    fn merge(&mut self, source: &Object, keys: &[&str]) {
        for key in keys {
            if let Some(value) = present(source, key)
                && let Some(slot) = self.field(key)
            {
                *slot = Some(value.clone());
            }
        }
    }
}

/// One choice Vibe offers in a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPermissionOption {
    /// The id to answer with.
    pub option_id: String,
    /// The protocol's option kind: `allow_once`, `allow_always`, `reject_once` or `reject_always`.
    pub kind: String,
    /// Vibe's label for the choice.
    pub name: Option<String>,
}

const FILE_KINDS: [&str; 3] = ["edit", "delete", "move"];

fn location_paths(locations: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(locations)) = locations else {
        return Vec::new();
    };
    locations
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|location| location.get("path").and_then(Value::as_str))
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect()
}

/// `text.replace(/[:\s]+$/, "")`.
fn trim_end_colons_and_space(text: &str) -> &str {
    text.trim_end_matches(|c: char| c == ':' || js::is_whitespace(c))
}

/// Turns one permission request into the shared approval prompt. The prompt names the
/// command or files exactly, never offers "allow for this run", and offers only Vibe's
/// one-shot choices; persistent scopes are reported as unavailable. A title that is not
/// text is refused, so the request is answered as unavailable.
pub fn to_vibe_approval_request(
    tool_call: &AcpToolCall,
    workspace_root: &str,
    permission_options: &[AcpPermissionOption],
    host: &Host,
) -> Result<ToolApprovalRequest, String> {
    let input = tool_call.raw_input.as_ref().and_then(Value::as_object);
    let kind_text = tool_call.kind.as_ref().and_then(Value::as_str);
    let kind = if kind_text == Some("execute") {
        ToolApprovalKind::Command
    } else if kind_text.is_some_and(|kind| FILE_KINDS.contains(&kind)) {
        ToolApprovalKind::File
    } else {
        ToolApprovalKind::Tool
    };
    let flavor = host.flavor();
    let mut by_resolved: IndexMap<String, String> = IndexMap::new();
    let input_paths = ["path", "file_path"]
        .into_iter()
        .filter_map(|key| {
            input
                .and_then(|input| input.get(key))
                .and_then(Value::as_str)
        })
        .filter(|path| !path.is_empty())
        .map(str::to_string);
    for path in location_paths(tool_call.locations.as_ref())
        .into_iter()
        .chain(input_paths)
    {
        by_resolved.insert(flavor.resolve(&host.cwd, &[workspace_root, &path]), path);
    }
    let raw_paths: Vec<String> = by_resolved.into_values().collect();
    let outside_workspace = raw_paths
        .iter()
        .any(|path| is_outside_workspace(path, workspace_root, host));
    let command = if kind == ToolApprovalKind::Command {
        input
            .and_then(|input| input.get("command"))
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };
    let title = match &tool_call.title {
        None => "Vibe tool".to_string(),
        Some(Value::String(title)) => match js::trim(title) {
            "" => "Vibe tool".to_string(),
            trimmed => trimmed.to_string(),
        },
        Some(_) => return Err("toolCall.title?.trim is not a function".to_string()),
    };
    let command_title = command.as_ref().and_then(|command| {
        title.strip_suffix(command.as_str()).map(|head| {
            let head = if command.is_empty() { "" } else { head };
            match trim_end_colons_and_space(head) {
                "" => "shell".to_string(),
                rest => rest.to_string(),
            }
        })
    });
    let details = input.map(|input| {
        let mut rest = input.clone();
        rest.shift_remove("command");
        ubume_json::stringify(&Value::Object(rest))
    });
    let signature = match input {
        Some(input) => format!(
            "vibe:{}:{}",
            tool_call
                .kind
                .as_ref()
                .map_or_else(|| "other".to_string(), js_string_of),
            canonical_json(&Value::Object(input.clone()))
        ),
        None => format!("vibe:{}", tool_call.tool_call_id),
    };
    let description = match (&command, &command_title) {
        (Some(command), None) if &title != command => Some(title.clone()),
        _ => None,
    };
    let unique: HashSet<&str> = permission_options
        .iter()
        .map(|option| option.option_id.as_str())
        .collect();
    let actions = if unique.len() != permission_options.len() {
        Vec::new()
    } else {
        permission_options
            .iter()
            .filter(|option| option.kind == "allow_once" || option.kind == "reject_once")
            .map(|option| {
                let allow = option.kind == "allow_once";
                ToolApprovalAction {
                    id: option.option_id.clone(),
                    label: match option.name.as_deref() {
                        Some(name) if !name.is_empty() => name.to_string(),
                        _ if allow => "Allow once".to_string(),
                        _ => "Deny".to_string(),
                    },
                    decision: if allow {
                        ToolApprovalDecision::AllowOnce
                    } else {
                        ToolApprovalDecision::Deny
                    },
                }
            })
            .collect()
    };
    let restriction = permission_options
        .iter()
        .any(|option| option.kind != "allow_once" && option.kind != "reject_once")
        .then(|| {
            "Persistent or unsupported permission scopes are unavailable in Ubume.".to_string()
        });
    Ok(ToolApprovalRequest {
        request_id: None,
        tool_use_id: Some(tool_call.tool_call_id.clone()),
        actions: Some(actions),
        restriction,
        details,
        tool: command_title.unwrap_or_else(|| title.clone()),
        signature,
        paths: raw_paths
            .iter()
            .map(|path| display_workspace_path(path, workspace_root, host))
            .collect(),
        command,
        description,
        allow_for_run: Some(false),
        provider: Some("Mistral Vibe".to_string()),
        workspace: Some(workspace_root.to_string()),
        kind: Some(kind),
        outside_workspace: outside_workspace.then_some(true),
        reason: None,
    })
}

/// The protocol outcome for a decision. Only one-shot options are ever chosen; a denial (or
/// an approval with no one-shot allow) picks Vibe's one-shot reject, and with none of those
/// the request is cancelled, which Vibe treats as a denial.
pub fn vibe_permission_outcome(options: &[AcpPermissionOption], allow: bool) -> Value {
    let wanted = if allow { "allow_once" } else { "reject_once" };
    let chosen = options
        .iter()
        .find(|option| option.kind == wanted)
        .or_else(|| {
            allow
                .then(|| options.iter().find(|option| option.kind == "reject_once"))
                .flatten()
        });
    match chosen {
        Some(option) => json!({ "outcome": "selected", "optionId": option.option_id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

fn content_text(content: Option<&Value>) -> &str {
    match content.and_then(Value::as_object) {
        Some(record) if record.get("type").and_then(Value::as_str) == Some("text") => {
            record.get("text").and_then(Value::as_str).unwrap_or("")
        }
        _ => "",
    }
}

fn tool_output(call: &AcpToolCall) -> String {
    let parts: Vec<&str> = match &call.content {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_object)
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("content"))
            .map(|item| content_text(item.get("content")))
            .filter(|text| !text.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    let text = parts.join("\n");
    if !text.is_empty() {
        return text;
    }
    call.raw_output
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn tool_label(call: &AcpToolCall) -> String {
    let command = call
        .raw_input
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|input| input.get("command"))
        .and_then(Value::as_str);
    let label = match command {
        Some(command) => command.to_string(),
        None => match call.title.as_ref().and_then(Value::as_str).map(js::trim) {
            Some(title) if !title.is_empty() => title.to_string(),
            _ => "Vibe tool".to_string(),
        },
    };
    if js::utf16_len(&label) > 120 {
        format!("{}…", js::slice(&label, 0, 119))
    } else {
        label
    }
}

/// What the row of a call shows, from the protocol's kind, the files it names and its input.
fn tool_details(call: &AcpToolCall) -> ToolDetails {
    let input = call.raw_input.as_ref().and_then(Value::as_object);
    let text = |key: &str| input?.get(key)?.as_str().filter(|text| !text.is_empty());
    let title = call
        .title
        .as_ref()
        .and_then(Value::as_str)
        .and_then(target_text)
        .unwrap_or_else(|| "Vibe tool".to_string());
    let path = || {
        location_paths(call.locations.as_ref())
            .into_iter()
            .next()
            .or_else(|| {
                text("path")
                    .or_else(|| text("file_path"))
                    .map(str::to_string)
            })
            // A diff names the file it changes.
            .or_else(|| location_paths(call.content.as_ref()).into_iter().next())
    };
    let command = text("command");
    let (kind, target) = match call.kind.as_ref().and_then(Value::as_str) {
        // The command text is this line, or the title, already.
        Some("execute") => return ToolDetails::new(ToolKind::Command, None),
        Some("read") => (ToolKind::Read, path()),
        Some("edit") => (ToolKind::Edit, path()),
        Some("delete") => (ToolKind::Delete, path()),
        Some("search") => (
            ToolKind::Search,
            search_target(text("pattern").or_else(|| text("query")), text("path")),
        ),
        Some("fetch") => match text("url") {
            Some(url) => (ToolKind::Fetch, Some(url.to_string())),
            None => (ToolKind::WebSearch, text("query").map(str::to_string)),
        },
        _ if command.is_some() => return ToolDetails::new(ToolKind::Command, None),
        _ => return ToolDetails::new(ToolKind::Tool, Some(title)),
    };
    ToolDetails::acting_on(kind, target.as_deref(), &title)
}

/// The changes in the `diff` blocks of a call's content.
fn tool_changes(content: Option<&Value>) -> Vec<ToolChange> {
    let mut changes = Changes::default();
    let blocks = content.and_then(Value::as_array);
    for block in blocks.into_iter().flatten().filter_map(Value::as_object) {
        if block.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        let (Some(path), Some(new)) = (
            block.get("path").and_then(Value::as_str),
            block.get("newText").and_then(Value::as_str),
        ) else {
            continue;
        };
        // No old text means a new file; anything but text means nothing.
        let old = match block.get("oldText") {
            None | Some(Value::Null) => None,
            Some(Value::String(old)) => Some(old.as_str()),
            Some(_) => continue,
        };
        let change = changes.compare(path, old, new);
        changes.add(change);
    }
    changes.into_list()
}

fn error_text(error: &Value) -> String {
    const FALLBACK: &str = "Vibe ACP request failed.";
    let Some(record) = error.as_object() else {
        return FALLBACK.to_string();
    };
    let message = record
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK);
    match record
        .get("data")
        .and_then(Value::as_object)
        .and_then(|data| data.get("details"))
        .and_then(Value::as_str)
    {
        Some(details) => format!("{message}: {details}"),
        None => message.to_string(),
    }
}

/// How a prompt turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VibeAcpTurnResult {
    /// Vibe's stop reason, `end_turn` when it gave none.
    pub stop_reason: String,
    /// The native session the turn ran in.
    pub session_id: String,
    /// The assistant text streamed during the turn.
    pub text: String,
}

/// Why a turn could not finish, and whether the prompt had already been sent (so falling
/// back to another transport could run it twice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VibeAcpFailure {
    /// The message to show.
    pub message: String,
    /// Whether the prompt had been sent before the failure.
    pub prompt_sent: bool,
}

/// Writes one line to the agent's standard input; false once it is closed.
pub type AcpWriter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// What one prompt turn needs.
pub struct VibeAcpTurnOptions {
    /// The folder Vibe works in, sent as the session's working directory.
    pub workspace_root: String,
    /// The Vibe agent mode to set for the session.
    pub mode: VibeAcpMode,
    /// The prompt for a new session, including any recovered transcript.
    pub fresh_prompt: String,
    /// The prompt for a loaded native session, which already holds the history.
    pub resume_prompt: String,
    /// The native session to load, when the turn continues one.
    pub resume_session_id: Option<String>,
    /// Where progress, assistant text and tool activity go.
    pub handlers: SharedRunHandlers,
    /// Where approval prompts go; without handlers that answer them every request is
    /// answered as unavailable.
    pub approvals: Option<SharedRunHandlers>,
    /// Told while an approval waits on the user.
    pub on_awaiting_user: Option<Box<dyn Fn(bool) + Send + Sync>>,
    /// Sends one line to Vibe.
    pub write: AcpWriter,
    /// Told once when the prompt turn ends.
    pub on_turn_end: Box<dyn Fn(VibeAcpTurnResult) + Send + Sync>,
    /// Told once when the turn cannot finish.
    pub on_failure: Box<dyn Fn(VibeAcpFailure) + Send + Sync>,
    /// Stamps tool activity.
    pub clock: Arc<dyn Clock>,
    /// Resolves and shows paths in approval prompts.
    pub host: Host,
}

/// A permission request waiting for its answer.
#[derive(Debug, Clone)]
pub struct AcpPermissionRequest {
    /// The JSON-RPC id Vibe gave the request, echoed in the answer.
    pub rpc_id: Value,
    /// The tool call the request is about.
    pub tool_call: AcpToolCall,
    /// The choices Vibe offers.
    pub options: Vec<AcpPermissionOption>,
}

/// Where the session setup is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Initialize,
    Load,
    New,
    SetMode,
    Prompt,
}

type RecordSink = Arc<Mutex<Vec<Object>>>;
type Framing = JsonLines<Box<dyn FnMut(Object) + Send>, fn(&str)>;

struct Core {
    next_id: u64,
    /// Requests waiting for their response, by id.
    pending: HashMap<u64, Step>,
    /// Settled responses whose continuation has not run yet.
    microtasks: VecDeque<(Step, Result<Object, String>)>,
    tool_calls: HashMap<String, AcpToolCall>,
    session_id: String,
    modes: Option<Value>,
    prompt: String,
    accepting: bool,
    prompt_sent: bool,
    settled: bool,
    text: String,
    thought_segment: u64,
    thought: String,
    framing: Framing,
    records: RecordSink,
}

/// What both the reader and the approval answers touch.
struct Wire {
    disposed: bool,
    /// Permission requests shown or queued, by their id as text.
    open: IndexMap<String, AcpPermissionRequest>,
}

struct Shared {
    options: VibeAcpTurnOptions,
    initial_line: String,
    wire: Mutex<Wire>,
    core: Mutex<Core>,
    approvals: Mutex<Option<ProviderApprovalQueue<AcpPermissionRequest>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn disposed(&self) -> bool {
        lock(&self.wire).disposed
    }

    /// Writes one JSON-RPC message, unless the turn was disposed.
    fn write_line(&self, message: Object) {
        let wire = lock(&self.wire);
        self.write_locked(&wire, message);
    }

    /// [`Shared::write_line`] for a caller that holds the wire lock.
    fn write_locked(&self, wire: &Wire, message: Object) {
        if wire.disposed {
            return;
        }
        let mut line = Object::new();
        line.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
        for (key, value) in message {
            line.insert(key, value);
        }
        (self.options.write)(&format!(
            "{}\n",
            ubume_json::stringify(&Value::Object(line))
        ));
    }

    fn approvals(&self) -> Option<ProviderApprovalQueue<AcpPermissionRequest>> {
        lock(&self.approvals).clone()
    }

    fn progress(&self, id: String, source: RunProgressSource, text: String) {
        self.options
            .handlers
            .event(ProviderEvent::Progress(BackendProgressUpdate {
                id,
                source,
                text,
            }));
    }

    fn encode_request(core: &mut Core, method: &str, params: Value, step: Step) -> String {
        core.next_id += 1;
        let id = core.next_id;
        core.pending.insert(id, step);
        format!(
            "{}\n",
            ubume_json::stringify(
                &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
            )
        )
    }

    fn call(&self, core: &mut Core, method: &str, params: Value, step: Step) {
        let line = Shared::encode_request(core, method, params, step);
        if !self.disposed() {
            (self.options.write)(&line);
        }
    }

    fn fail(&self, core: &mut Core, message: String) {
        if core.settled {
            return;
        }
        core.settled = true;
        (self.options.on_failure)(VibeAcpFailure {
            message,
            prompt_sent: core.prompt_sent,
        });
    }

    /// The reference's `run().catch`: a failure ends the turn unless it was disposed.
    fn abort_run(&self, core: &mut Core, message: String) {
        if !self.disposed() {
            self.fail(core, message);
        }
    }

    fn end_thought(core: &mut Core) {
        if !core.thought.is_empty() {
            core.thought_segment += 1;
        }
        core.thought.clear();
    }

    fn emit_tool(&self, call: &AcpToolCall) {
        let status = call.status.as_ref().and_then(Value::as_str);
        let mut details = tool_details(call);
        // A call that failed or has not finished changed nothing yet.
        if status == Some("completed") {
            details.changes = tool_changes(call.content.as_ref());
            let new_files = !details.changes.is_empty()
                && details
                    .changes
                    .iter()
                    .all(|change| change.kind == ToolKind::Create);
            if new_files && details.kind == Some(ToolKind::Edit) {
                details.kind = Some(ToolKind::Create);
            }
        }
        let activity = if let Some(status @ ("completed" | "failed")) = status {
            let output = tool_output(call);
            let summary = match js::slice(&output, 0, 200) {
                "" => status.to_string(),
                head => head.to_string(),
            };
            RunToolActivity {
                authorization: None,
                id: call.tool_call_id.clone(),
                command: tool_label(call),
                status: if status == "completed" {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                },
                started_at: call.started_at,
                completed_at: Tri::Value(self.options.clock.now_ms()),
                summary: Tri::Value(summary),
                output: Some(output),
                output_truncated: None,
                stream_seq: None,
                details: details.into(),
            }
        } else {
            RunToolActivity {
                authorization: Some(if status == Some("in_progress") {
                    ToolAuthorization::Executing
                } else {
                    ToolAuthorization::Requested
                }),
                id: call.tool_call_id.clone(),
                command: tool_label(call),
                status: ToolStatus::Running,
                started_at: call.started_at,
                completed_at: Tri::Absent,
                summary: Tri::Absent,
                output: None,
                output_truncated: None,
                stream_seq: None,
                details: details.into(),
            }
        };
        self.options
            .handlers
            .event(ProviderEvent::ToolActivity(activity));
    }

    fn handle_update(&self, core: &mut Core, update: &Object) {
        // A loaded session replays its history first; only this turn's updates are shown.
        if !core.accepting {
            return;
        }
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        match kind {
            Some("agent_message_chunk") => {
                let chunk = content_text(update.get("content"));
                if chunk.is_empty() {
                    return;
                }
                Shared::end_thought(core);
                core.text.push_str(chunk);
                self.options
                    .handlers
                    .event(ProviderEvent::AssistantDelta(chunk.to_string()));
                return;
            }
            Some("agent_thought_chunk") => {
                let chunk = content_text(update.get("content"));
                if chunk.is_empty() {
                    return;
                }
                core.thought.push_str(chunk);
                self.progress(
                    format!("vibe-acp-thought-{}", core.thought_segment),
                    RunProgressSource::Reasoning,
                    core.thought.clone(),
                );
                return;
            }
            Some("plan") => {
                if let Some(entries @ Value::Array(_)) = update.get("entries") {
                    let steps = vibe_plan_steps(entries);
                    if !steps.is_empty() {
                        self.progress(
                            "vibe-acp-plan".to_string(),
                            RunProgressSource::Todo,
                            format_vibe_plan_steps(&steps),
                        );
                    }
                    return;
                }
            }
            _ => {}
        }
        let tool_call_id = update.get("toolCallId").filter(|id| js_truthy(id));
        if let (Some("tool_call" | "tool_call_update"), Some(id)) = (kind, tool_call_id) {
            Shared::end_thought(core);
            let id = js_string_of(id);
            // The clock is read even for a known call, whose start time is kept.
            let now = self.options.clock.now_ms();
            let mut merged = core
                .tool_calls
                .get(&id)
                .cloned()
                .unwrap_or_else(|| AcpToolCall {
                    started_at: now,
                    ..AcpToolCall::default()
                });
            merged.tool_call_id = id.clone();
            merged.merge(
                update,
                &[
                    "title",
                    "kind",
                    "status",
                    "rawInput",
                    "locations",
                    "content",
                    "rawOutput",
                ],
            );
            core.tool_calls.insert(id, merged.clone());
            self.emit_tool(&merged);
        }
    }

    fn handle_agent_request(&self, core: &mut Core, message: &Object) {
        let rpc_id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method != "session/request_permission" {
            let mut reply = Object::new();
            reply.insert("id".to_string(), rpc_id);
            reply.insert(
                "error".to_string(),
                json!({ "code": -32601, "message": format!("Method not supported by Ubume: {method}") }),
            );
            self.write_line(reply);
            return;
        }
        let empty = Object::new();
        let params = message
            .get("params")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let reported = params
            .get("toolCall")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let id = match present(reported, "toolCallId") {
            Some(id) => js_string_of(id),
            None => format!("permission-{}", js_string_of(&rpc_id)),
        };
        let mut tool_call = core.tool_calls.get(&id).cloned().unwrap_or_default();
        tool_call.tool_call_id = id;
        tool_call.started_at = self.options.clock.now_ms();
        tool_call.merge(reported, &["title", "kind", "rawInput", "locations"]);
        let options = match params.get("options") {
            Some(Value::Array(options)) => options
                .iter()
                .filter_map(Value::as_object)
                .filter_map(|option| {
                    Some(AcpPermissionOption {
                        option_id: option.get("optionId")?.as_str()?.to_string(),
                        kind: option.get("kind")?.as_str()?.to_string(),
                        name: option
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    })
                })
                .collect(),
            _ => Vec::new(),
        };
        let key = js_string_of(&rpc_id);
        let request = AcpPermissionRequest {
            rpc_id,
            tool_call,
            options,
        };
        lock(&self.wire).open.insert(key.clone(), request.clone());
        if let Some(approvals) = self.approvals() {
            approvals.enqueue(&key, request);
        }
    }

    fn handle_message(&self, core: &mut Core, message: &Object) {
        if self.disposed() {
            return;
        }
        if message.get("method").is_some_and(Value::is_string) {
            if present(message, "id").is_some() {
                self.handle_agent_request(core, message);
                return;
            }
            if message.get("method").and_then(Value::as_str) == Some("session/update")
                && let Some(update) = message
                    .get("params")
                    .and_then(Value::as_object)
                    .and_then(|params| params.get("update"))
                    .and_then(Value::as_object)
            {
                self.handle_update(core, update);
            }
            return;
        }
        let Some(id) = message.get("id").and_then(Value::as_f64) else {
            return;
        };
        if id.fract() != 0.0 || id < 1.0 || id > u64::MAX as f64 {
            return;
        }
        let Some(step) = core.pending.remove(&(id as u64)) else {
            return;
        };
        let outcome = match message.get("error") {
            Some(error) => Err(error_text(error)),
            None => Ok(message
                .get("result")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()),
        };
        core.microtasks.push_back((step, outcome));
    }

    /// Runs the continuations of settled responses, as the reference's promise reactions run
    /// once the current input has been handled.
    fn run_microtasks(&self, core: &mut Core) {
        while let Some((step, outcome)) = core.microtasks.pop_front() {
            self.continue_run(core, step, outcome);
        }
    }

    fn continue_run(&self, core: &mut Core, step: Step, outcome: Result<Object, String>) {
        let options = &self.options;
        match (step, outcome) {
            (Step::Initialize, Ok(init)) => {
                core.prompt = options.fresh_prompt.clone();
                let load = init
                    .get("agentCapabilities")
                    .and_then(Value::as_object)
                    .and_then(|caps| caps.get("loadSession"))
                    == Some(&Value::Bool(true));
                match (&options.resume_session_id, load) {
                    (Some(session), true) if !session.is_empty() => {
                        let params = json!({
                            "sessionId": session,
                            "cwd": options.workspace_root,
                            "mcpServers": [],
                        });
                        self.call(core, "session/load", params, Step::Load);
                    }
                    _ => self.new_session(core),
                }
            }
            (Step::Load, Ok(loaded)) => {
                core.session_id = options.resume_session_id.clone().unwrap_or_default();
                core.modes = loaded.get("modes").cloned();
                core.prompt = options.resume_prompt.clone();
                self.select_mode(core);
            }
            (Step::Load, Err(_)) => {
                self.progress(
                    "vibe-resume-retry".to_string(),
                    RunProgressSource::Stderr,
                    "Saved Vibe session could not be resumed; continuing in a fresh session."
                        .to_string(),
                );
                self.new_session(core);
            }
            (Step::New, Ok(created)) => match created.get("sessionId").and_then(Value::as_str) {
                Some(session) if !session.is_empty() => {
                    core.session_id = session.to_string();
                    core.modes = created.get("modes").cloned();
                    self.select_mode(core);
                }
                _ => self.abort_run(core, "Vibe ACP did not return a session id.".to_string()),
            },
            (Step::SetMode, Ok(_)) => self.send_prompt(core),
            (Step::Prompt, Ok(response)) => {
                if core.settled {
                    return;
                }
                core.settled = true;
                (options.on_turn_end)(VibeAcpTurnResult {
                    stop_reason: response
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("end_turn")
                        .to_string(),
                    session_id: core.session_id.clone(),
                    text: core.text.clone(),
                });
            }
            (_, Err(message)) => self.abort_run(core, message),
        }
    }

    fn new_session(&self, core: &mut Core) {
        if !core.session_id.is_empty() {
            self.select_mode(core);
            return;
        }
        let params = json!({ "cwd": self.options.workspace_root, "mcpServers": [] });
        self.call(core, "session/new", params, Step::New);
    }

    fn select_mode(&self, core: &mut Core) {
        let mode = self.options.mode.id();
        let empty = Object::new();
        let state = core
            .modes
            .as_ref()
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        if state.get("currentModeId").and_then(Value::as_str) == Some(mode) {
            self.send_prompt(core);
            return;
        }
        let available = match state.get("availableModes") {
            Some(Value::Array(modes)) => modes.iter().any(|entry| {
                entry.as_object().and_then(|entry| entry.get("id")) == Some(&json!(mode))
            }),
            _ => false,
        };
        if !available {
            self.abort_run(core, format!("Vibe ACP does not offer the {mode} agent."));
            return;
        }
        let params = json!({ "sessionId": core.session_id, "modeId": mode });
        self.call(core, "session/set_mode", params, Step::SetMode);
    }

    fn send_prompt(&self, core: &mut Core) {
        if self.disposed() {
            return;
        }
        core.accepting = true;
        core.prompt_sent = true;
        let params = json!({
            "sessionId": core.session_id,
            "prompt": [{ "type": "text", "text": core.prompt }],
        });
        self.call(core, "session/prompt", params, Step::Prompt);
    }
}

/// One prompt turn over the protocol. [`VibeAcpTurn::initial_line`] (the `initialize`
/// request) is the child's first standard input; [`VibeAcpTurn::push`] takes its output.
/// Agent requests are answered one at a time, and after [`VibeAcpTurn::dispose`] nothing more
/// is written. Clones share one turn.
#[derive(Clone)]
pub struct VibeAcpTurn {
    shared: Arc<Shared>,
}

impl VibeAcpTurn {
    /// Starts a turn: the `initialize` request is prepared and the session setup waits for
    /// its response.
    pub fn new(options: VibeAcpTurnOptions) -> VibeAcpTurn {
        let records: RecordSink = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&records);
        let framing: Framing = JsonLines::new(Box::new(move |record: Object| {
            lock(&sink).push(record);
        }) as Box<dyn FnMut(Object) + Send>);
        let mut core = Core {
            next_id: 0,
            pending: HashMap::new(),
            microtasks: VecDeque::new(),
            tool_calls: HashMap::new(),
            session_id: String::new(),
            modes: None,
            prompt: String::new(),
            accepting: false,
            prompt_sent: false,
            settled: false,
            text: String::new(),
            thought_segment: 0,
            thought: String::new(),
            framing,
            records,
        };
        let initial_line = Shared::encode_request(
            &mut core,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "ubume", "title": "Ubume", "version": APP_VERSION },
            }),
            Step::Initialize,
        );
        let shared = Arc::new(Shared {
            options,
            initial_line,
            wire: Mutex::new(Wire {
                disposed: false,
                open: IndexMap::new(),
            }),
            core: Mutex::new(core),
            approvals: Mutex::new(None),
        });
        let respond_to = Arc::downgrade(&shared);
        let host = shared.options.host.clone();
        let workspace_root = shared.options.workspace_root.clone();
        let on_awaiting = Arc::downgrade(&shared);
        let queue = ProviderApprovalQueue::new(ProviderApprovalQueueOptions {
            handlers: shared.options.approvals.clone(),
            to_approval: Box::new(move |request: &AcpPermissionRequest| {
                to_vibe_approval_request(
                    &request.tool_call,
                    &workspace_root,
                    &request.options,
                    &host,
                )
            }),
            respond: Box::new(
                move |request: &AcpPermissionRequest,
                      outcome: ProviderApprovalOutcome,
                      action: Option<&ToolApprovalAction>| {
                    let Some(shared) = respond_to.upgrade() else {
                        return;
                    };
                    // Held while answering, so a cancellation that withdrew this request
                    // cannot be followed by a second answer.
                    let mut wire = lock(&shared.wire);
                    if shared
                        .approvals()
                        .is_some_and(|approvals| approvals.disposed())
                    {
                        return;
                    }
                    wire.open.shift_remove(&js_string_of(&request.rpc_id));
                    let chosen = match action {
                        Some(action) => json!({ "outcome": "selected", "optionId": action.id }),
                        None => vibe_permission_outcome(
                            &request.options,
                            outcome == ProviderApprovalOutcome::Allow,
                        ),
                    };
                    let mut reply = Object::new();
                    reply.insert("id".to_string(), request.rpc_id.clone());
                    reply.insert("result".to_string(), json!({ "outcome": chosen }));
                    shared.write_locked(&wire, reply);
                },
            ),
            on_awaiting_user: Some(Box::new(move |waiting: bool| {
                if let Some(shared) = on_awaiting.upgrade()
                    && let Some(on_awaiting_user) = &shared.options.on_awaiting_user
                {
                    on_awaiting_user(waiting);
                }
            })),
            on_decision: None,
        });
        *lock(&shared.approvals) = Some(queue);
        VibeAcpTurn { shared }
    }

    /// The `initialize` request, sent as the child's first standard input.
    pub fn initial_line(&self) -> &str {
        &self.shared.initial_line
    }

    /// Handles a chunk of the agent's output: notifications, agent requests and responses,
    /// then the session setup steps those responses allow. A malformed record fails the turn.
    pub fn push(&self, chunk: &str) {
        let shared = &self.shared;
        let mut core = lock(&shared.core);
        core.framing.push(chunk);
        let records = std::mem::take(&mut *lock(&core.records));
        for record in &records {
            shared.handle_message(&mut core, record);
        }
        if let Some(error) = core.framing.error() {
            shared.fail(&mut core, error.to_string());
        }
        shared.run_microtasks(&mut core);
    }

    /// Handles whatever output is left after the last line break. Continuations of a
    /// response found here wait for [`VibeAcpTurn::run_microtasks`].
    pub fn flush(&self) {
        let shared = &self.shared;
        let mut core = lock(&shared.core);
        core.framing.flush();
        let records = std::mem::take(&mut *lock(&core.records));
        for record in &records {
            shared.handle_message(&mut core, record);
        }
    }

    /// Runs the continuations still waiting: call it where the reference's promise reactions
    /// would run, at the end of the handler that settled them.
    pub fn run_microtasks(&self) {
        let shared = &self.shared;
        let mut core = lock(&shared.core);
        shared.run_microtasks(&mut core);
    }

    /// Whether the prompt was sent, so a fallback could run it twice.
    pub fn prompt_sent(&self) -> bool {
        lock(&self.shared.core).prompt_sent
    }

    /// The protocol session id; empty until one exists.
    pub fn session_id(&self) -> String {
        lock(&self.shared.core).session_id.clone()
    }

    /// The assistant text streamed so far.
    pub fn text(&self) -> String {
        lock(&self.shared.core).text.clone()
    }

    /// Asks Vibe to stop the turn and withdraws every open permission request as cancelled.
    pub fn cancel(&self) {
        let shared = &self.shared;
        if shared.disposed() {
            return;
        }
        // The queue stops answering first, so a prompt answered on another thread cannot
        // write after the request was withdrawn.
        if let Some(approvals) = shared.approvals() {
            approvals.dispose();
        }
        let open: Vec<AcpPermissionRequest> = lock(&shared.wire)
            .open
            .drain(..)
            .map(|(_, request)| request)
            .collect();
        for request in open {
            let mut reply = Object::new();
            reply.insert("id".to_string(), request.rpc_id);
            reply.insert(
                "result".to_string(),
                json!({ "outcome": { "outcome": "cancelled" } }),
            );
            shared.write_line(reply);
        }
        let session_id = lock(&shared.core).session_id.clone();
        if !session_id.is_empty() {
            let mut message = Object::new();
            message.insert(
                "method".to_string(),
                Value::String("session/cancel".to_string()),
            );
            message.insert("params".to_string(), json!({ "sessionId": session_id }));
            shared.write_line(message);
        }
    }

    /// Stops all writes and fails every outstanding request: the process exited or the run
    /// is being torn down.
    pub fn dispose(&self) {
        let shared = &self.shared;
        {
            let mut wire = lock(&shared.wire);
            if wire.disposed {
                return;
            }
            wire.disposed = true;
        }
        if let Some(approvals) = shared.approvals() {
            approvals.dispose();
        }
        lock(&shared.wire).open.clear();
        let mut core = lock(&shared.core);
        let mut waiting: Vec<(u64, Step)> = core.pending.drain().collect();
        waiting.sort_by_key(|(id, _)| *id);
        for (_, step) in waiting {
            core.microtasks
                .push_back((step, Err("Vibe ACP process ended.".to_string())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_steps_skip_cancelled_and_blank_entries() {
        let steps = vibe_plan_steps(&json!([
            { "content": " a ", "status": "completed" },
            { "content": "b" },
            { "content": "c", "status": "cancelled" },
            { "content": "  " },
            { "content": "d", "status": 3 },
            "e",
        ]));
        assert_eq!(format_vibe_plan_steps(&steps), "[x] a\n[ ] b\n[ ] d");
        assert_eq!(steps[2].status, "3");
        assert!(vibe_plan_steps(&json!({})).is_empty());
    }

    #[test]
    fn truthiness_follows_javascript() {
        assert!(!js_truthy(&json!(0)));
        assert!(!js_truthy(&json!("")));
        assert!(!js_truthy(&Value::Null));
        assert!(js_truthy(&json!([])));
        assert!(js_truthy(&json!("0")));
    }
}
