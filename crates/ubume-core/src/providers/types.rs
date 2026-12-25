//! What a running provider reports to the app and what the app is asked to decide, shared by
//! interactive and headless runs.

use serde::{Deserialize, Serialize};
use ubume_json::Object;

use crate::session::types::RunProgressSource;

/// How much of the model's context a run has used, as the provider counts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderContextUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The tokens now held in the context window.
    pub context_tokens: u64,
    /// The size of the context window in tokens; `None` when the provider does not say.
    pub context_window: Option<u64>,
    /// Whether the counts were reported by the provider and not estimated.
    pub exact: bool,
    /// Set when the provider has just compacted the conversation to make room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted: Option<bool>,
}

/// One thinking or progress update from a provider that is still running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendProgressUpdate {
    pub id: String,
    pub source: RunProgressSource,
    pub text: String,
}

crate::string_enum! {
    /// The answer to a request for consent.
    pub enum ToolApprovalDecision {
        AllowOnce = "allow-once",
        AllowForRun = "allow-for-run",
        Deny = "deny",
    }
}

/// One choice a provider offers in its own approval prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalAction {
    /// A stable identity owned by the provider's adapter; never a row position.
    pub id: String,
    pub label: String,
    pub decision: ToolApprovalDecision,
}

/// The choice made among a provider's own approval actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalSelection {
    pub request_id: String,
    /// The chosen action; `None` takes the provider's safe path of denying or canceling.
    pub action_id: Option<String>,
}

/// The outcome of an approval request: a plain decision, or the provider action that was
/// chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolApprovalResult {
    Decision(ToolApprovalDecision),
    Selection(ToolApprovalSelection),
}

crate::string_enum! {
    /// What kind of action an approval request is about.
    pub enum ToolApprovalKind {
        Command = "command",
        File = "file",
        Tool = "tool",
    }
}

/// A provider's request for consent before it acts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// The provider's own choices, when it supplies them. An empty list means it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<ToolApprovalAction>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restriction: Option<String>,
    /// More of the provider's input that bears on the decision. It is shown as text and
    /// nothing in it is carried out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    pub tool: String,
    /// The tool and its exact input as one string. Allowing an action for the run covers
    /// later requests with the same signature.
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the action may be allowed for the rest of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_for_run: Option<bool>,
    /// The provider's label for the prompt title; absent for the local harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The workspace the action targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Tells shell commands from file edits in the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolApprovalKind>,
    /// Set when a target path leads outside the workspace, symbolic links included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_workspace: Option<bool>,
    /// The provider's own explanation of why it is asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

crate::string_enum! {
    /// How a backend signs in.
    pub enum BackendAuthState {
        Delegated = "delegated",
        ApiKeyRequired = "api-key-required",
        ComingSoon = "coming-soon",
    }
}

/// How one generation by a development-only native model went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationMetadata {
    pub provider_id: String,
    pub model_id: String,
    pub checkpoint_sha256: String,
    pub preset: String,
    pub finish_reason: String,
    pub termination_cause: String,
    pub generated_tokens: u64,
    pub elapsed_seconds: f64,
    /// Time until the first token; `None` when no token was produced.
    pub first_token_seconds: Option<f64>,
    pub tokens_per_second: f64,
    /// The model's output before any cleanup.
    pub raw_output: String,
    /// The decoding settings the generation ran with.
    pub generation: Object,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_peak_allocated_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_peak_reserved_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_peak_bytes: Option<u64>,
}

// ─── The run contract ────────────────────────────────────────────────────────────────────
//
// The reference hands a provider an object of callbacks and gets a cancel function back.
// Here a provider is handed a shared `RunHandlers`, reports everything as a `ProviderEvent`
// from whichever thread does the work, and returns a `CancelToken` the caller cancels.

use std::sync::{Arc, Mutex};

use crate::cancel::CancelToken;
use crate::config::runtime_types::ResolvedRuntimeConfig;
use crate::latch::Latch;
use crate::provider_runtime::execution::ExecutionDiagnostic;
use crate::provider_runtime::failures::ProviderFailure;
use crate::provider_runtime::types::{
    ApprovalSurface, PromptPolicy, ProviderImageAttachment, RunIntent,
};
use crate::session::types::RunToolActivity;
use crate::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationMessage, LocalHarnessSessionMetadata,
    NativeSessionReference,
};
use crate::workspace::project_instructions::ProjectInstructions;

/// Live steering: hands a prompt to a run in progress and says whether the provider took it.
pub type Steer = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Who cleans up after one logical run, including any retry attempts inside it.
#[derive(Clone)]
pub struct ProviderRunControl {
    /// Set when the run has released everything it held. Wait for it before releasing the
    /// workspace; a delivered response alone does not mean the provider has shut down.
    pub stopped: Latch,
    /// Present when the provider accepts prompts mid-run.
    pub steer: Option<Steer>,
}

impl std::fmt::Debug for ProviderRunControl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderRunControl")
            .field("stopped", &self.stopped)
            .field("steer", &self.steer.is_some())
            .finish()
    }
}

crate::string_enum! {
    /// A boundary in the life of a provider's child process.
    pub enum ProcessLifecycleEvent {
        BeforeSpawn = "before-spawn",
        Spawned = "spawned",
        Exit = "exit",
        Error = "error",
        Cleanup = "cleanup",
    }
}

/// A timing point reported only for headless benchmark diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BenchmarkEvent {
    ProviderPromptPrepared {
        policy: PromptPolicy,
        character_count: u64,
    },
    ProviderPrepStart,
    ProviderPrepComplete,
    CodexProcessSpawned {
        executable: String,
        argv: Vec<String>,
    },
    /// The reference's optional `observed` argument.
    FirstStdout(Option<bool>),
    FirstStderr(Option<bool>),
    CodexProcessExit(Option<i64>),
    CleanupStart,
    CleanupComplete {
        skipped: bool,
    },
}

/// One thing a provider reports during a run: the reference's handler callbacks, as values.
#[derive(Debug, Clone)]
pub enum ProviderEvent {
    ExecutionDiagnostic(ExecutionDiagnostic),
    GenerationMetadata(Box<GenerationMetadata>),
    RunControl(ProviderRunControl),
    /// The completed response. Cleanup is reported separately, through the run control.
    Response(String),
    /// A failure, with the adapter's raw output and structured recovery evidence if any.
    Error {
        message: String,
        raw_output: Option<String>,
        failure: Option<Box<ProviderFailure>>,
    },
    /// A thinking or progress update while the run is still going.
    Progress(BackendProgressUpdate),
    /// New assistant text while the run is still going.
    AssistantDelta(String),
    /// The final answer is complete and visible, though the process may still be running.
    FinalAnswerObserved(String),
    /// A tool or shell action started or finished.
    ToolActivity(RunToolActivity),
    /// Rolling memory to save, used only when a local model's context window rolls over.
    LocalContextCheckpoint(ConversationContextCheckpoint),
    /// A native session of the provider's own tool, to resume later.
    NativeSession(NativeSessionReference),
    /// Resume data for the local harness; `None` invalidates the named session.
    LocalHarnessSession {
        session: Option<LocalHarnessSessionMetadata>,
        session_id: String,
    },
    /// Token usage as the provider itself counts it.
    ContextUsage(ProviderContextUsage),
    ProcessLifecycle(ProcessLifecycleEvent),
    Benchmark(BenchmarkEvent),
}

/// The kinds of report a caller may or may not listen for. In the reference most handlers
/// are optional and a provider sometimes behaves differently when one is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderEventKind {
    ExecutionDiagnostic,
    GenerationMetadata,
    RunControl,
    Progress,
    AssistantDelta,
    FinalAnswerObserved,
    ToolActivity,
    ToolApproval,
    LocalContextCheckpoint,
    NativeSession,
    LocalHarnessSession,
    ContextUsage,
    ProcessLifecycle,
    Benchmark,
}

impl ProviderEvent {
    /// The kind a caller must handle to care about this event; `None` for a response or an
    /// error, which every caller handles.
    pub fn kind(&self) -> Option<ProviderEventKind> {
        Some(match self {
            ProviderEvent::Response(_) | ProviderEvent::Error { .. } => return None,
            ProviderEvent::ExecutionDiagnostic(_) => ProviderEventKind::ExecutionDiagnostic,
            ProviderEvent::GenerationMetadata(_) => ProviderEventKind::GenerationMetadata,
            ProviderEvent::RunControl(_) => ProviderEventKind::RunControl,
            ProviderEvent::Progress(_) => ProviderEventKind::Progress,
            ProviderEvent::AssistantDelta(_) => ProviderEventKind::AssistantDelta,
            ProviderEvent::FinalAnswerObserved(_) => ProviderEventKind::FinalAnswerObserved,
            ProviderEvent::ToolActivity(_) => ProviderEventKind::ToolActivity,
            ProviderEvent::LocalContextCheckpoint(_) => ProviderEventKind::LocalContextCheckpoint,
            ProviderEvent::NativeSession(_) => ProviderEventKind::NativeSession,
            ProviderEvent::LocalHarnessSession { .. } => ProviderEventKind::LocalHarnessSession,
            ProviderEvent::ContextUsage(_) => ProviderEventKind::ContextUsage,
            ProviderEvent::ProcessLifecycle(_) => ProviderEventKind::ProcessLifecycle,
            ProviderEvent::Benchmark(_) => ProviderEventKind::Benchmark,
        })
    }

    /// A failure with a message alone.
    pub fn error(message: impl Into<String>) -> ProviderEvent {
        ProviderEvent::Error {
            message: message.into(),
            raw_output: None,
            failure: None,
        }
    }
}

/// What a caller gives a provider to report into: the reference's `BackendRunHandlers`.
/// Methods are called from the provider's worker threads, in the order things happen.
pub trait RunHandlers: Send + Sync {
    /// Receives one report. Must not block for long: it runs on the provider's thread.
    fn event(&self, event: ProviderEvent);

    /// Whether the caller listens for this kind: the reference's "is this handler defined".
    /// A provider that branches on a handler's presence asks here; events of a kind that is
    /// not handled may still be sent and are then ignored.
    fn handles(&self, _kind: ProviderEventKind) -> bool {
        true
    }

    /// Asks for consent before the provider performs an action that needs approval, and
    /// blocks until there is an answer. `withdrawn` is cancelled when the provider takes the
    /// request back or the run ends; the prompt then closes and the answer is ignored.
    /// Only called when `handles(ProviderEventKind::ToolApproval)` is true.
    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult;
}

/// Handlers shared between the caller and the provider's threads.
pub type SharedRunHandlers = Arc<dyn RunHandlers>;

/// Handlers that keep every report in order, for tests of providers and of callers.
#[derive(Default)]
pub struct RecordingHandlers {
    events: Mutex<Vec<ProviderEvent>>,
    requests: Mutex<Vec<ToolApprovalRequest>>,
    answers: Mutex<Vec<ToolApprovalResult>>,
    unhandled: Mutex<Vec<ProviderEventKind>>,
}

impl RecordingHandlers {
    /// Handlers that listen for everything and deny every approval.
    pub fn new() -> Arc<RecordingHandlers> {
        Arc::new(RecordingHandlers::default())
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Queues answers for the approval requests to come, first in first out. With none
    /// queued a request is denied.
    pub fn answer_with(&self, answers: impl IntoIterator<Item = ToolApprovalResult>) {
        Self::lock(&self.answers).extend(answers);
    }

    /// Makes `handles` say no for these kinds, as a caller that left those handlers out.
    pub fn ignore(&self, kinds: impl IntoIterator<Item = ProviderEventKind>) {
        Self::lock(&self.unhandled).extend(kinds);
    }

    /// Every report so far, in order.
    pub fn events(&self) -> Vec<ProviderEvent> {
        Self::lock(&self.events).clone()
    }

    /// Every approval request so far, in order.
    pub fn approval_requests(&self) -> Vec<ToolApprovalRequest> {
        Self::lock(&self.requests).clone()
    }

    /// The responses delivered so far.
    pub fn responses(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::Response(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// The failure messages reported so far.
    pub fn errors(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::Error { message, .. } => Some(message),
                _ => None,
            })
            .collect()
    }

    /// The assistant text streamed so far, joined.
    pub fn assistant_text(&self) -> String {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::AssistantDelta(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// The latch of the last run control reported, if any.
    pub fn stopped(&self) -> Option<Latch> {
        self.events()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                ProviderEvent::RunControl(control) => Some(control.stopped),
                _ => None,
            })
    }
}

impl RunHandlers for RecordingHandlers {
    fn event(&self, event: ProviderEvent) {
        Self::lock(&self.events).push(event);
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        !Self::lock(&self.unhandled).contains(&kind)
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        Self::lock(&self.requests).push(request);
        let mut answers = Self::lock(&self.answers);
        if answers.is_empty() {
            ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
        } else {
            answers.remove(0)
        }
    }
}

/// What a backend is asked to run, beside the prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendRunOptions {
    pub runtime: ResolvedRuntimeConfig,
    pub workspace_root: String,
    pub project_instructions: Option<ProjectInstructions>,
    pub prompt_policy: Option<PromptPolicy>,
    pub run_intent: Option<RunIntent>,
    /// `Interactive` when a person can answer tool approvals; headless runs leave it out.
    pub approval_surface: Option<ApprovalSurface>,
    pub conversation_history: Option<Vec<ConversationMessage>>,
    pub native_sessions: Option<Vec<NativeSessionReference>>,
    pub local_context_checkpoint: Option<ConversationContextCheckpoint>,
    pub image_attachments: Option<Vec<ProviderImageAttachment>>,
}

/// A backend adapter shared by the interactive and headless entry paths. Signing in stays
/// with the provider's own tool.
pub trait BackendProvider: Send + Sync {
    /// The backend's id; today only `codex-subprocess`.
    fn id(&self) -> &'static str;
    fn label(&self) -> String;
    fn description(&self) -> String;
    fn auth_state(&self) -> BackendAuthState;
    fn auth_label(&self) -> String;
    fn status_message(&self) -> String;
    fn supports_models(&self, model: &str) -> bool;

    /// Starts a logical run and returns at once with the token that cancels it; completion
    /// and cleanup are reported through `handlers`. `None` when this backend cannot run.
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken>;
}

#[cfg(test)]
mod run_contract_tests {
    use super::*;

    #[test]
    fn recorded_reports_keep_their_order_and_answers_are_served_in_turn() {
        let handlers = RecordingHandlers::new();
        let shared: SharedRunHandlers = handlers.clone();
        let stopped = Latch::new();
        shared.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: stopped.clone(),
            steer: None,
        }));
        shared.event(ProviderEvent::AssistantDelta("Hel".into()));
        shared.event(ProviderEvent::AssistantDelta("lo".into()));
        shared.event(ProviderEvent::Response("Hello".into()));
        shared.event(ProviderEvent::error("late failure"));
        assert_eq!(handlers.assistant_text(), "Hello");
        assert_eq!(handlers.responses(), ["Hello"]);
        assert_eq!(handlers.errors(), ["late failure"]);
        assert_eq!(handlers.events().len(), 5);
        assert!(!handlers.stopped().unwrap().is_set());
        stopped.set();
        assert!(handlers.stopped().unwrap().is_set());

        assert!(shared.handles(ProviderEventKind::ToolApproval));
        handlers.ignore([ProviderEventKind::ToolApproval]);
        assert!(!shared.handles(ProviderEventKind::ToolApproval));
        assert!(shared.handles(ProviderEventKind::Progress));

        handlers.answer_with([ToolApprovalResult::Decision(
            ToolApprovalDecision::AllowOnce,
        )]);
        let request: ToolApprovalRequest =
            ubume_json::from_str(r#"{"tool":"shell","signature":"ls","paths":[]}"#).unwrap();
        let token = CancelToken::new();
        assert_eq!(
            shared.tool_approval(request.clone(), &token),
            ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce)
        );
        assert_eq!(
            shared.tool_approval(request, &token),
            ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
        );
        assert_eq!(handlers.approval_requests().len(), 2);
    }

    #[test]
    fn only_a_response_and_an_error_are_always_handled() {
        assert_eq!(ProviderEvent::Response(String::new()).kind(), None);
        assert_eq!(ProviderEvent::error("x").kind(), None);
        assert_eq!(
            ProviderEvent::AssistantDelta(String::new()).kind(),
            Some(ProviderEventKind::AssistantDelta)
        );
        assert_eq!(
            ProviderEvent::ProcessLifecycle(ProcessLifecycleEvent::BeforeSpawn).kind(),
            Some(ProviderEventKind::ProcessLifecycle)
        );
        assert_eq!(ProcessLifecycleEvent::BeforeSpawn.id(), "before-spawn");
    }
}
