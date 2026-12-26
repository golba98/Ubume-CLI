//! The session data model shared by the reducers, the screens and the saved snapshots.
//!
//! [`TimelineEvent`] is the unit everything renders and stores: prompts, replies, notices,
//! shell commands, and runs with their tool activity, thinking blocks and response segments.
//! [`UiState`] is the machine behind every busy or idle decision, and [`Screen`] names each
//! overlay.
//!
//! Field names serialize as the reference writes them. Where a file must match byte for byte,
//! the writer for that file decides key order; these types fix only names and shapes.

use serde::{Deserialize, Serialize};
use ubume_json::Tri;

use super::tool_details::{self, ToolDetails};
use crate::clock::Millis;
use crate::config::runtime_types::ResolvedRuntimeConfig;
use crate::workspace::types::{RunActivitySummary, RunFileActivity};

crate::string_enum! {
    /// Every screen the app can show. All but `Main` are overlays.
    pub enum Screen {
        Main = "main",
        ResumePicker = "resume-picker",
        ExternalSessionViewer = "external-session-viewer",
        SavedSessionViewer = "saved-session-viewer",
        ResumeWorkspace = "resume-workspace",
        WorkbenchPanel = "workbench-panel",
        ModelPicker = "model-picker",
        ModePicker = "mode-picker",
        ProviderPicker = "provider-picker",
        ProviderSetup = "provider-setup",
        AuthPanel = "auth-panel",
        ReasoningPicker = "reasoning-picker",
        ThemePicker = "theme-picker",
        Preferences = "preferences",
        StartupLogoPicker = "startup-logo-picker",
        StartupAnimationPicker = "startup-animation-picker",
        StartupHeaderPicker = "startup-header-picker",
        StartupRenderingPicker = "startup-rendering-picker",
        SettingsPanel = "settings-panel",
        PermissionsPanel = "permissions-panel",
        PermissionsApprovalPicker = "permissions-approval-picker",
        PermissionsSandboxPicker = "permissions-sandbox-picker",
        PermissionsNetworkPicker = "permissions-network-picker",
        PermissionsAddWritableRoot = "permissions-add-writable-root",
        PermissionsRemoveWritableRoot = "permissions-remove-writable-root",
        ImportConfirmation = "import-confirmation",
        ToolApproval = "tool-approval",
        UpdatePrompt = "update-prompt",
        UsagePanel = "usage-panel",
    }
}

crate::string_enum! {
    /// Whether an external provider command is ready to use.
    pub enum ExternalCliStatus {
        Idle = "idle",
        Starting = "starting",
        Ready = "ready",
        Failed = "failed",
    }
}

/// The state machine behind border colors, the composer's persona and turn dimming.
///
/// ```text
/// IDLE ─submit→ THINKING ─first token→ RESPONDING ─answer visible→ ANSWER_VISIBLE ─complete→ IDLE
///                  └─error→ ERROR          └─question→ AWAITING_USER_ACTION
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum UiState {
    #[serde(rename = "IDLE")]
    Idle,
    #[serde(rename = "THINKING", rename_all = "camelCase")]
    Thinking { turn_id: i64 },
    #[serde(rename = "RESPONDING", rename_all = "camelCase")]
    Responding { turn_id: i64 },
    #[serde(rename = "ANSWER_VISIBLE", rename_all = "camelCase")]
    AnswerVisible { turn_id: i64 },
    #[serde(rename = "AWAITING_USER_ACTION", rename_all = "camelCase")]
    AwaitingUserAction { turn_id: i64, question: String },
    #[serde(rename = "ERROR", rename_all = "camelCase")]
    Error { turn_id: i64, message: String },
    #[serde(rename = "SHELL_RUNNING", rename_all = "camelCase")]
    ShellRunning { shell_id: i64 },
}

impl UiState {
    /// Whether work is in flight, for guards that refuse input while busy.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            UiState::Thinking { .. }
                | UiState::Responding { .. }
                | UiState::AnswerVisible { .. }
                | UiState::ShellRunning { .. }
        )
    }
}

/// A prompt the user submitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPromptEvent {
    pub id: i64,
    pub created_at: Millis,
    pub prompt: String,
    /// Links the prompt to its run and reply.
    pub turn_id: i64,
}

/// A provider's reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantEvent {
    pub id: i64,
    pub created_at: Millis,
    pub content: String,
    /// Pieces gathered while streaming; empty once the reply is final.
    pub content_chunks: Vec<String>,
    pub turn_id: i64,
}

impl AssistantEvent {
    /// The whole reply: the joined pieces while streaming, the final text afterwards.
    pub fn full_content(&self) -> String {
        if self.content_chunks.is_empty() {
            self.content.clone()
        } else {
            self.content_chunks.concat()
        }
    }
}

crate::string_enum! {
    /// Where a tool call stands with the user's consent. Being announced proves neither
    /// consent nor execution.
    pub enum ToolAuthorization {
        Requested = "requested",
        Pending = "pending",
        Approved = "approved",
        Denied = "denied",
        Cancelled = "cancelled",
        Executing = "executing",
    }
}

crate::string_enum! {
    pub enum ToolStatus {
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        /// Codex: the user did not allow the command. Only a tool activity has it.
        Declined = "declined",
    }
}

/// A tool or shell action a provider took during a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunToolActivity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<ToolAuthorization>,
    pub id: String,
    pub command: String,
    pub status: ToolStatus,
    pub started_at: Millis,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub completed_at: Tri<Millis>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub summary: Tri<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_truncated: Option<bool>,
    /// Order within the turn, against thinking blocks and response segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_seq: Option<u64>,
    /// What the row shows besides the command, where the provider says it.
    #[serde(
        default,
        deserialize_with = "tool_details::read_leniently",
        skip_serializing_if = "ToolDetails::is_empty"
    )]
    pub details: Box<ToolDetails>,
}

crate::string_enum! {
    /// Where a progress update came from.
    pub enum RunProgressSource {
        Reasoning = "reasoning",
        Todo = "todo",
        Stdout = "stdout",
        Tool = "tool",
        Activity = "activity",
        Stderr = "stderr",
        Transcript = "transcript",
    }
}

crate::string_enum! {
    /// Whether a streamed block is still growing.
    pub enum StreamStatus {
        Active = "active",
        Completed = "completed",
    }
}

/// One visible thinking block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunProgressBlock {
    pub id: String,
    pub text: String,
    pub sequence: u64,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub status: StreamStatus,
    /// Order within the turn; set when the block first becomes visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_seq: Option<u64>,
}

/// A stretch of reply text, ended by the next thinking block or action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResponseSegment {
    pub id: String,
    pub stream_seq: u64,
    pub chunks: Vec<String>,
    pub status: StreamStatus,
    pub started_at: Millis,
}

impl RunResponseSegment {
    pub fn text(&self) -> String {
        self.chunks.concat()
    }
}

/// Plan text shown as its own stream item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunPlanBlock {
    pub id: String,
    pub stream_seq: u64,
    pub chunks: Vec<String>,
    pub status: StreamStatus,
    pub started_at: Millis,
}

impl RunPlanBlock {
    pub fn text(&self) -> String {
        self.chunks.concat()
    }
}

crate::string_enum! {
    pub enum RunStreamItemKind {
        Thinking = "thinking",
        Action = "action",
        Response = "response",
        Plan = "plan",
    }
}

/// A reference to a thinking block, action, response segment or plan, in stream order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunStreamItem {
    pub stream_seq: u64,
    pub kind: RunStreamItemKind,
    /// The id of the block, tool, segment or plan, depending on `kind`.
    pub ref_id: String,
}

/// One upstream progress item and the visible blocks derived from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunProgressEntry {
    pub id: String,
    pub source: RunProgressSource,
    pub sequence: u64,
    pub created_at: Millis,
    pub updated_at: Millis,
    /// The latest full text received for this item. It follows the times because the
    /// reference creates an entry with its text last, and the order shows in saved files.
    pub text: String,
    pub blocks: Vec<RunProgressBlock>,
    /// Trailing line breaks not yet committed to a block, so one and two line breaks stay
    /// distinguishable while streaming.
    pub pending_newline_count: u64,
}

/// A notice from the app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemEvent {
    pub id: i64,
    pub created_at: Millis,
    pub title: String,
    pub content: String,
}

/// An error notice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEvent {
    pub id: i64,
    pub created_at: Millis,
    pub title: String,
    pub content: String,
}

crate::string_enum! {
    pub enum RunStatus {
        Running = "running",
        Completed = "completed",
        Failed = "failed",
        Canceled = "canceled",
    }
}

crate::string_enum! {
    /// How a run's final text is presented.
    pub enum ResponsePresentation {
        Assistant = "assistant",
        Plan = "plan",
    }
}

/// One provider run: what was asked, what streamed, and how it ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    pub id: i64,
    pub created_at: Millis,
    pub backend_id: String,
    pub backend_label: String,
    pub runtime: ResolvedRuntimeConfig,
    pub prompt: String,
    pub progress_entries: Vec<RunProgressEntry>,
    pub status: RunStatus,
    pub summary: String,
    pub truncated_output: bool,
    pub started_at: Millis,
    pub duration_ms: Option<Millis>,
    pub tool_activities: Vec<RunToolActivity>,
    pub activity: Vec<RunFileActivity>,
    pub touched_file_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_summary: Option<RunActivitySummary>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub error_message: Tri<String>,
    pub turn_id: i64,
    /// References to thinking, action and response items in the order they streamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_items: Option<Vec<RunStreamItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_segments: Option<Vec<RunResponseSegment>>,
    /// The counter stream positions are handed out from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stream_seq: Option<u64>,
    /// The segment the next reply text extends; cleared by thinking and actions.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub active_response_segment_id: Tri<String>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub plan: Tri<RunPlanBlock>,
    /// The approved plan, put at the start of execution turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_presentation: Option<ResponsePresentation>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// A shell command the user ran with `!`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellEvent {
    pub id: i64,
    pub created_at: Millis,
    pub command: String,
    /// The last lines of standard output, and of standard error (see [`super::shell_output`]).
    pub lines: Vec<String>,
    pub stderr_lines: Vec<String>,
    /// How many lines of both came before these and were not kept. A line that arrived in two
    /// pieces while the command ran counts twice.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub earlier_lines: u64,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub summary: Tri<String>,
    pub status: ToolStatus,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<Millis>,
}

/// Anything that appears in the transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TimelineEvent {
    User(UserPromptEvent),
    Assistant(AssistantEvent),
    System(SystemEvent),
    Error(ErrorEvent),
    Run(Box<RunEvent>),
    Shell(ShellEvent),
}

impl TimelineEvent {
    pub fn id(&self) -> i64 {
        match self {
            TimelineEvent::User(event) => event.id,
            TimelineEvent::Assistant(event) => event.id,
            TimelineEvent::System(event) => event.id,
            TimelineEvent::Error(event) => event.id,
            TimelineEvent::Run(event) => event.id,
            TimelineEvent::Shell(event) => event.id,
        }
    }

    pub fn created_at(&self) -> Millis {
        match self {
            TimelineEvent::User(event) => event.created_at,
            TimelineEvent::Assistant(event) => event.created_at,
            TimelineEvent::System(event) => event.created_at,
            TimelineEvent::Error(event) => event.created_at,
            TimelineEvent::Run(event) => event.created_at,
            TimelineEvent::Shell(event) => event.created_at,
        }
    }

    /// The turn this event belongs to; notices and shell commands belong to none.
    pub fn turn_id(&self) -> Option<i64> {
        match self {
            TimelineEvent::User(event) => Some(event.turn_id),
            TimelineEvent::Assistant(event) => Some(event.turn_id),
            TimelineEvent::Run(event) => Some(event.turn_id),
            TimelineEvent::System(_) | TimelineEvent::Error(_) | TimelineEvent::Shell(_) => None,
        }
    }

    /// The reference's `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            TimelineEvent::User(_) => "user",
            TimelineEvent::Assistant(_) => "assistant",
            TimelineEvent::System(_) => "system",
            TimelineEvent::Error(_) => "error",
            TimelineEvent::Run(_) => "run",
            TimelineEvent::Shell(_) => "shell",
        }
    }
}
