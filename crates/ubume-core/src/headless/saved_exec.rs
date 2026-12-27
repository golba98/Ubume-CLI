//! Adds session persistence to a headless run (`ubume exec` and `--resume`).
//!
//! Each run records one turn in the same conversation store and workbench snapshot format the
//! interactive app uses, so a headless session can be resumed in the app and the other way
//! round. The turn holds a user event, a run event, the streamed assistant event, and a file
//! checkpoint taken before and after the run so that `sessions diff` can show what changed.
//!
//! # Locks
//!
//! The run holds the session lease and the workspace-wide `execution` lease for its whole
//! duration, so a second writer (the app or another headless run) is refused with exit 3
//! instead of interleaving. Both are released on every path out of [`run_saved_exec`]: after
//! an error before the run, after a provider failure, after an interrupt at any point and
//! after a failed save.
//!
//! With `no_save`, nothing is written: there is no record, checkpoint or session line, and the
//! data folder is opened read-only. The execution lock is still taken.
//!
//! # Saving while the run streams
//!
//! Provider reports arrive on the provider's threads. Each one changes the session under the
//! recorder's lock and, for streaming updates, asks for a write 200 ms later. A saver thread
//! makes that write, so bursts of updates cost one write, and a crash mid-run still leaves a
//! recent partial answer on disk. The ordering rules, which the tests pin:
//!
//! - A write that fails while streaming is reported on stderr (`[ubume exec] save: …`) and
//!   swallowed, so a full disk cannot abort the run; the next update asks for another one.
//! - The initial and the final write report their errors to the caller.
//! - The final save closes the recorder under the same lock the writes take: a write that was
//!   due but has not started is dropped, and nothing is saved afterwards, even by a late
//!   report from a provider that is still tearing down.
//! - Cancelling the run (at any point, including while the provider starts) never skips the
//!   final save: the run reports exit code 130 with whatever was streamed, and the turn is
//!   recorded as `canceled`. Cancelling during the final save does not interrupt it.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::config::launch_args::LaunchArgs;
use crate::headless::command_result::{
    CommandError, CommandFailure, CommandIo, OutputStream, exit_code,
};
use crate::headless::context::{
    HeadlessExecutionContext, ResolveExecutionContextOptions, SavedProviderSessions,
    resolve_execution_context,
};
use crate::headless::exec_args::PromptPolicy;
use crate::headless::exec_runner::{
    HeadlessExecDependencies, HeadlessExecOptions, HeadlessExecResult, RunObserver,
    run_headless_exec,
};
use crate::headless::exec_timing::HeadlessExecTiming;
use crate::headless::redact::{Redactor, provider_secrets};
use crate::host::Host;
use crate::provider_launcher::types::ProviderId;
use crate::provider_runtime::registry::ProviderRegistry;
use crate::provider_runtime::types::ProviderRoute;
use crate::providers::codex_json_stream::is_file_change_row;
use crate::providers::types::{BackendProgressUpdate, ProviderEventKind};
use crate::session::chat_lifecycle::{RunEventParams, create_run_event};
use crate::session::conversation::conversation_messages_to_timeline;
use crate::session::plan_flow::PlanFlowState;
use crate::session::types::{
    AssistantEvent, RunProgressEntry, RunStatus, RunToolActivity, TimelineEvent, ToolStatus,
    UiState, UserPromptEvent,
};
use crate::session::workbench::{ToolOutputBudget, WorkbenchSnapshot, restored_events};
use crate::workspace::app_data::resolve_ubume_workspace_data_dir;
use crate::workspace::checkpoints::{CheckpointStore, FileCheckpoint, assert_file_recovery_ready};
use crate::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationMessage, ConversationMessageRole,
    ConversationRecord, ConversationRoute, ConversationStore, ConversationStoreOptions,
    LocalHarnessSessionMetadata, NativeSessionReference, StoreError,
};
use crate::workspace::ownership::{OwnershipLease, acquire_ownership};
use crate::workspace::workspace_files::{expand_file_attachments, read_file_attachment};

/// How long a burst of streaming updates is batched into one session write.
pub const SAVE_DEBOUNCE_MS: u64 = 200;
/// The most progress rows one run may persist, so that a runaway provider cannot bloat the
/// session file.
const MAX_PROGRESS_ENTRIES: usize = 500;
/// The most tool rows one run may persist.
const MAX_TOOL_ACTIVITIES: usize = 1000;
/// The rows of file changes are saved besides those, with a limit of their own.
const MAX_FILE_CHANGE_ROWS: usize = 200;
/// The most prompts kept in the session's recall history.
const MAX_PROMPT_HISTORY: usize = 50;

/// Called with the configured provider secrets once the context is loaded.
pub type SecretsCallback = Arc<dyn Fn(&[String]) + Send + Sync>;

/// What a saved run is asked to do.
#[derive(Default)]
pub struct SavedExecOptions {
    /// The prompt as typed (attachments are added to it here).
    pub prompt: String,
    /// The options as the interactive launcher would have parsed them.
    pub launch_args: LaunchArgs,
    /// The canonical workspace folder (from `command_workspace`).
    pub workspace_root: String,
    /// An explicit `--provider`.
    pub provider_id: Option<String>,
    /// The `chat_…` id to continue.
    pub resume_id: Option<String>,
    /// Run without creating or updating a saved session.
    pub no_save: bool,
    /// Workspace-relative text files to attach to the prompt.
    pub files: Vec<String>,
    /// How the prompt reaches the provider.
    pub prompt_policy: Option<PromptPolicy>,
    /// Cancelling this interrupts the run.
    pub signal: Option<CancelToken>,
    /// The phase timing sink.
    pub benchmark_diagnostics: Option<Arc<HeadlessExecTiming>>,
    /// A context the caller already resolved; skips resolving one (and the model refresh).
    pub context: Option<Arc<HeadlessExecutionContext>>,
    /// Receives the configured provider secrets once the context is loaded, for the caller's
    /// own redaction.
    pub on_secrets: Option<SecretsCallback>,
}

/// How a saved run ended: the runner's result and the session it was recorded in.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedExecResult {
    /// The runner's result, with its error redacted.
    pub result: HeadlessExecResult,
    /// The session the run was recorded in; none without saving.
    pub session_id: Option<String>,
}

// ─── Resume ──────────────────────────────────────────────────────────────────────────────

/// If the last run was cut off by a crash (still `running`, with a partial answer and a
/// dangling user message), appends that partial answer to the provider history once.
/// Otherwise the provider would see a user turn with no reply.
pub fn append_crash_interrupted_answer(record: &mut ConversationRecord) {
    let Some(session) = &record.session else {
        return;
    };
    let run = session.events.iter().rev().find_map(|event| match event {
        TimelineEvent::Run(run) => Some(run),
        _ => None,
    });
    let answer = session.events.iter().rev().find_map(|event| match event {
        TimelineEvent::Assistant(answer) => Some(answer),
        _ => None,
    });
    let (Some(run), Some(answer)) = (run, answer) else {
        return;
    };
    let last_is_user = record
        .messages
        .last()
        .is_some_and(|message| message.role == ConversationMessageRole::User);
    if run.status != RunStatus::Running || answer.turn_id != run.turn_id || !last_is_user {
        return;
    }
    let joined = answer.content_chunks.concat();
    let text = if joined.is_empty() {
        &answer.content
    } else {
        &joined
    };
    let message = ConversationMessage {
        generation_metadata: None,
        role: ConversationMessageRole::Assistant,
        content: format!("{text}\n\n[Run interrupted before session closed]"),
        activity_summary: None,
        submitted_content: None,
        turn_id: Some(run.turn_id),
        created_at: None,
    };
    record.messages.push(message);
}

/// Takes the session lease and loads the session for `--resume`.
///
/// # Errors
/// A command error (exit 3) if the session is busy, cannot be loaded, or is waiting for plan
/// review, which only the interactive app can complete.
fn load_resume_record(
    store: &mut ConversationStore,
    resume_id: &str,
) -> Result<ConversationRecord, CommandFailure> {
    store.acquire(resume_id)?;
    let mut record = store
        .load(resume_id)
        .ok_or_else(|| CommandError::new(format!("Session {resume_id} could not be loaded.")))?;
    if record
        .session
        .as_ref()
        .is_some_and(|session| !matches!(session.plan, PlanFlowState::Idle))
    {
        return Err(CommandError::new(
            "This session is awaiting plan review. Open it in the TUI before executing more work.",
        )
        .into());
    }
    append_crash_interrupted_answer(&mut record);
    Ok(record)
}

// ─── Turn setup ──────────────────────────────────────────────────────────────────────────

/// Appends `--file` attachments to the prompt as placeholder tokens, then expands them with the
/// same attachment pipeline as the interactive composer.
fn build_submitted_prompt(
    host: &Host,
    prompt: &str,
    files: &[String],
    workspace: &str,
) -> Result<String, CommandFailure> {
    let flavor = host.flavor();
    let mut attachments = Vec::new();
    let mut submitted = prompt.to_string();
    for (index, path) in files.iter().enumerate() {
        // Control characters cannot appear in typed text, so the token cannot collide with it.
        let token = format!("\u{1}ubume-file-{index}\u{2}");
        let attachment = read_file_attachment(workspace, path, flavor)?;
        attachments.push((token.clone(), attachment));
        submitted.push('\n');
        submitted.push_str(&token);
    }
    Ok(expand_file_attachments(
        &submitted,
        &attachments,
        workspace,
        flavor,
    )?)
}

fn empty_snapshot(events: Vec<TimelineEvent>) -> WorkbenchSnapshot {
    WorkbenchSnapshot {
        version: 1,
        events,
        ui_state: UiState::Idle,
        plan: PlanFlowState::Idle,
        draft: String::new(),
        cursor: 0,
        history: Vec::new(),
        pastes: Vec::new(),
        images: Vec::new(),
        files: Vec::new(),
        queue: Vec::new(),
        checkpoints: Vec::new(),
        restored_file_boundary: None,
        unknown: Default::default(),
    }
}

/// The turn id an event carries, if its kind has one.
fn event_turn_id(event: &TimelineEvent) -> i64 {
    match event {
        TimelineEvent::User(event) => event.turn_id,
        TimelineEvent::Assistant(event) => event.turn_id,
        TimelineEvent::Run(event) => event.turn_id,
        TimelineEvent::System(_) | TimelineEvent::Error(_) | TimelineEvent::Shell(_) => 0,
    }
}

/// The snapshot of this turn, the places its events sit in it, the counters that name them and
/// the "before" file checkpoint.
struct Turn {
    session: WorkbenchSnapshot,
    run_index: usize,
    turn_id: i64,
    next_event_id: i64,
    checkpoint_store: Option<CheckpointStore>,
}

/// Builds the session snapshot for this turn. It restores the previous events, takes the
/// "before" file checkpoint, and appends the user and run events.
///
/// Without a record (`no_save`), the snapshot only lives in memory and no checkpoint is taken.
fn start_turn(
    host: &Host,
    clock: &dyn Clock,
    record: Option<&ConversationRecord>,
    paths: (&str, &str),
    prompts: (&str, &str),
    context: &HeadlessExecutionContext,
    started_at: Millis,
) -> Result<Turn, CommandFailure> {
    let (workspace, data_root) = paths;
    let (prompt, submitted) = prompts;
    let mut event_id = record
        .and_then(|record| record.session.as_ref())
        .and_then(|session| session.events.iter().map(TimelineEvent::id).max())
        .unwrap_or(0)
        .max(0);
    let mut next_event_id = || {
        event_id += 1;
        event_id
    };

    // Sessions written by older versions have only messages, so their timeline is rebuilt.
    let existing_events = match record.and_then(|record| record.session.as_ref()) {
        Some(session) => restored_events(&session.events),
        None => conversation_messages_to_timeline(
            record.map_or(&[][..], |record| &record.messages[..]),
            &mut next_event_id,
            None,
            clock,
        ),
    };
    let turn_id = existing_events
        .iter()
        .map(event_turn_id)
        .chain(
            record
                .into_iter()
                .flat_map(|record| record.messages.iter().map(|m| m.turn_id.unwrap_or(0))),
        )
        .max()
        .unwrap_or(0)
        .max(0)
        + 1;

    let mut session = match record.and_then(|record| record.session.as_ref()) {
        Some(saved) => WorkbenchSnapshot {
            events: existing_events,
            ui_state: UiState::Idle,
            ..saved.clone()
        },
        None => empty_snapshot(existing_events),
    };

    let mut checkpoint_store = None;
    if let Some(record) = record {
        let store = CheckpointStore::new(host, workspace, &record.metadata.id, Some(data_root))?;
        // Finish any restore journal left behind by a crash before taking a new "before"
        // snapshot.
        store.recover()?;
        let checkpoint = FileCheckpoint {
            id: next_event_id().to_string(),
            turn_id,
            message_count: record.messages.len() as u64,
            prompt: prompt.to_string(),
            before: store.capture()?,
            after: None,
            recovery_invalidated: None,
        };
        session.checkpoints.push(checkpoint);
        checkpoint_store = Some(store);
    }
    // A new turn supersedes any boundary the user restored to in the interactive app.
    session.restored_file_boundary = None;

    session.events.push(TimelineEvent::User(UserPromptEvent {
        id: next_event_id(),
        created_at: started_at,
        prompt: prompt.to_string(),
        turn_id,
    }));
    let run = create_run_event(
        RunEventParams {
            id: next_event_id(),
            backend_id: context.runtime.provider.clone(),
            backend_label: context.provider.label(),
            runtime: context.runtime.clone(),
            prompt: submitted.to_string(),
            turn_id,
            started_at_ms: Some(started_at),
            approved_plan: None,
            response_presentation: None,
        },
        clock,
    );
    session.events.push(TimelineEvent::Run(Box::new(run)));
    let run_index = session.events.len() - 1;

    Ok(Turn {
        session,
        run_index,
        turn_id,
        next_event_id: event_id,
        checkpoint_store,
    })
}

// ─── Persistence during the run ──────────────────────────────────────────────────────────

/// What the recorder's lock guards: the turn as it is being written and the record it is
/// saved into.
struct Inner {
    record: Option<ConversationRecord>,
    store: ConversationStore,
    session: WorkbenchSnapshot,
    run_index: usize,
    assistant_index: Option<usize>,
    budget: ToolOutputBudget,
    turn_id: i64,
    next_event_id: i64,
    /// When the debounced write is due; none when no write is waiting.
    due: Option<Instant>,
    /// Set by the final save. Nothing is written or changed afterwards.
    closed: bool,
    /// Set when the recorder is done, so the saver thread ends.
    shutdown: bool,
    harness_session_to_close: Option<String>,
    shared_sessions: Option<Arc<Mutex<SavedProviderSessions>>>,
}

struct Recorder {
    inner: Mutex<Inner>,
    wake: Condvar,
    clock: Arc<dyn Clock>,
    stderr: OutputStream,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    fn run_mut(&mut self) -> Option<&mut crate::session::types::RunEvent> {
        match self.session.events.get_mut(self.run_index) {
            Some(TimelineEvent::Run(run)) => Some(run),
            _ => None,
        }
    }

    /// Writes the session into the record and the record to disk. Nothing without a record.
    fn save(&mut self) -> Result<(), StoreError> {
        if self.closed {
            return Ok(());
        }
        let Some(record) = &mut self.record else {
            return Ok(());
        };
        record.session = Some(self.session.clone());
        self.store.save(record)
    }

    fn next_id(&mut self) -> i64 {
        self.next_event_id += 1;
        self.next_event_id
    }
}

impl Recorder {
    /// Asks for a write in [`SAVE_DEBOUNCE_MS`], unless one is already waiting.
    fn schedule_save(&self, inner: &mut Inner) {
        if inner.closed || inner.due.is_some() {
            return;
        }
        inner.due = Some(self.clock.instant() + Duration::from_millis(SAVE_DEBOUNCE_MS));
        self.wake.notify_all();
    }

    /// Writes now if the debounced write is due at `now`. A failure is reported and swallowed.
    fn save_if_due(&self, now: Instant) -> bool {
        let mut inner = lock(&self.inner);
        if inner.due.is_none_or(|due| due > now) {
            return false;
        }
        inner.due = None;
        if let Err(error) = inner.save() {
            self.stderr
                .write(&format!("[ubume exec] save: {}\n", error.message()));
        }
        true
    }

    fn cancel_scheduled_save(&self) {
        lock(&self.inner).due = None;
    }

    /// The saver thread: waits for a due write and makes it, until the recorder is shut down.
    fn saver_loop(self: &Arc<Self>) {
        loop {
            {
                let mut inner = lock(&self.inner);
                loop {
                    if inner.shutdown {
                        return;
                    }
                    let Some(due) = inner.due else {
                        inner = self
                            .wake
                            .wait(inner)
                            .unwrap_or_else(PoisonError::into_inner);
                        continue;
                    };
                    let now = self.clock.instant();
                    if due <= now {
                        break;
                    }
                    let wait = (due - now).min(Duration::from_millis(SAVE_DEBOUNCE_MS));
                    inner = self
                        .wake
                        .wait_timeout(inner, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
            self.save_if_due(self.clock.instant());
        }
    }

    /// Creates the assistant event the first time it is needed, then replaces its content.
    fn set_answer(&self, inner: &mut Inner, text: &str) {
        if inner.closed {
            return;
        }
        let index = match inner.assistant_index {
            Some(index) => index,
            None => {
                let id = inner.next_id();
                inner
                    .session
                    .events
                    .push(TimelineEvent::Assistant(AssistantEvent {
                        id,
                        created_at: self.clock.now_ms(),
                        content: String::new(),
                        content_chunks: Vec::new(),
                        turn_id: inner.turn_id,
                    }));
                inner.assistant_index = Some(inner.session.events.len() - 1);
                inner.session.events.len() - 1
            }
        };
        if let Some(TimelineEvent::Assistant(assistant)) = inner.session.events.get_mut(index) {
            assistant.content = text.to_string();
            assistant.content_chunks.clear();
        }
        self.schedule_save(inner);
    }
}

impl RunObserver for Recorder {
    fn assistant_delta(&self, chunk: &str) {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return;
        }
        let index = inner.assistant_index;
        if let Some(TimelineEvent::Assistant(assistant)) =
            index.and_then(|index| inner.session.events.get_mut(index))
        {
            // Appended in place: a long answer arrives in very many small pieces.
            assistant.content.push_str(chunk);
            self.schedule_save(&mut inner);
        } else {
            self.set_answer(&mut inner, chunk);
        }
    }

    fn response(&self, text: &str) {
        let mut inner = lock(&self.inner);
        self.set_answer(&mut inner, text);
    }

    fn progress(&self, update: &BackendProgressUpdate) {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return;
        }
        let now = self.clock.now_ms();
        if let Some(run) = inner.run_mut() {
            if let Some(previous) = run
                .progress_entries
                .iter_mut()
                .find(|entry| entry.id == update.id)
            {
                previous.text.clone_from(&update.text);
            } else if run.progress_entries.len() < MAX_PROGRESS_ENTRIES {
                let sequence = run.progress_entries.len() as u64 + 1;
                run.progress_entries.push(RunProgressEntry {
                    id: update.id.clone(),
                    source: update.source,
                    text: update.text.clone(),
                    sequence,
                    created_at: now,
                    updated_at: now,
                    blocks: Vec::new(),
                    pending_newline_count: 0,
                });
            }
        }
        self.schedule_save(&mut inner);
    }

    fn tool_activity(&self, activity: &RunToolActivity) {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return;
        }
        let bounded = inner.budget.bound(activity);
        if let Some(run) = inner.run_mut() {
            if let Some(slot) = run
                .tool_activities
                .iter_mut()
                .find(|item| item.id == activity.id)
            {
                // A later report need not repeat what an earlier one said about the call.
                let details = slot.details.updated(&bounded.details).into();
                *slot = RunToolActivity { details, ..bounded };
            } else {
                let row = is_file_change_row(activity);
                let limit = if row {
                    MAX_FILE_CHANGE_ROWS
                } else {
                    MAX_TOOL_ACTIVITIES
                };
                let saved = run.tool_activities.iter();
                if saved.filter(|item| is_file_change_row(item) == row).count() < limit {
                    run.tool_activities.push(bounded);
                }
            }
        }
        self.schedule_save(&mut inner);
    }

    fn local_context_checkpoint(&self, checkpoint: &ConversationContextCheckpoint) {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return;
        }
        if let Some(record) = &mut inner.record {
            record.metadata.local_context_checkpoint = Some(checkpoint.clone());
            let id = record.metadata.id.clone();
            inner.store.note_assigned(&id, "localContextCheckpoint");
        }
        self.schedule_save(&mut inner);
    }

    fn native_session(&self, reference: &NativeSessionReference) {
        let mut inner = lock(&self.inner);
        if inner.closed {
            return;
        }
        let mut updated = None;
        if let Some(record) = &mut inner.record {
            let mut sessions: Vec<NativeSessionReference> = record
                .metadata
                .native_sessions
                .clone()
                .unwrap_or_default()
                .into_iter()
                .filter(|previous| {
                    previous.source != reference.source
                        || previous.session_id != reference.session_id
                })
                .collect();
            sessions.push(reference.clone());
            record.metadata.native_sessions = Some(sessions.clone());
            let id = record.metadata.id.clone();
            updated = Some((id, sessions));
        }
        if let Some((id, sessions)) = updated {
            inner.store.note_assigned(&id, "nativeSessions");
            if let Some(shared) = &inner.shared_sessions {
                lock(shared).native_sessions = Some(sessions);
            }
        }
        self.schedule_save(&mut inner);
    }

    fn local_harness_session(&self, session: Option<&LocalHarnessSessionMetadata>, id: &str) {
        let mut inner = lock(&self.inner);
        inner.harness_session_to_close = Some(id.to_string());
        if inner.closed {
            return;
        }
        let mut noted = None;
        if let Some(record) = &mut inner.record {
            record.metadata.local_harness_session = session.cloned();
            if session.is_some() {
                noted = Some(record.metadata.id.clone());
            }
        }
        if let Some(record_id) = noted {
            inner.store.note_assigned(&record_id, "localHarnessSession");
        }
        if inner.record.is_some()
            && let Some(shared) = &inner.shared_sessions
        {
            lock(shared).local_harness_session = session.cloned();
        }
        self.schedule_save(&mut inner);
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        matches!(
            kind,
            ProviderEventKind::LocalContextCheckpoint
                | ProviderEventKind::NativeSession
                | ProviderEventKind::LocalHarnessSession
        )
    }
}

/// Maps a headless exit code onto the persisted run status.
pub fn run_status_for_exit_code(code: i32) -> RunStatus {
    match code {
        exit_code::OK => RunStatus::Completed,
        exit_code::INTERRUPTED => RunStatus::Canceled,
        _ => RunStatus::Failed,
    }
}

// ─── Entry point ─────────────────────────────────────────────────────────────────────────

/// Sets the metadata of `record` to `route`, as the reference's object spread does: a route
/// key replaces the record's, keys the record lacked are noted for the store (they are written
/// after the keys it had), and a Local server is only replaced when the route has one.
fn apply_route(
    store: &mut ConversationStore,
    record: &mut ConversationRecord,
    route: &ProviderRoute,
) {
    let had_reasoning = record.metadata.reasoning.is_some();
    let had_local_backend = record.metadata.local_backend.is_some();
    let metadata = &mut record.metadata;
    metadata.provider_id = Some(route.provider_id.id().to_string());
    metadata.model_id = route.model_id.clone();
    metadata.backend_kind = Some(route.backend_kind.id().to_string());
    metadata.reasoning = route.reasoning.clone();
    if let Some(backend) = route.local_backend {
        metadata.local_backend = Some(backend);
    }
    let id = metadata.id.clone();
    if !had_reasoning && metadata.reasoning.is_some() {
        store.note_assigned(&id, "reasoning");
    }
    if !had_local_backend && metadata.local_backend.is_some() {
        store.note_assigned(&id, "localBackend");
    }
}

/// A stream that redacts what is written to it with the configured secrets.
struct RedactingWriter {
    target: OutputStream,
    redactor: Redactor,
}

impl std::io::Write for RedactingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.target.write(&self.redactor.text(&text));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything [`run_saved_exec`] must give back whatever happens.
struct Held {
    execution: Option<OwnershipLease>,
}

/// Runs one headless turn and records it in a new or resumed session.
///
/// Order of operations:
/// 1. Load the resume target.
/// 2. Resolve the context.
/// 3. Take the execution lock.
/// 4. Verify file recovery.
/// 5. Create the record.
/// 6. Expand attachments.
/// 7. Checkpoint and append the turn events.
/// 8. Save.
/// 9. Run.
/// 10. Finalize, take the "after" checkpoint, and save again.
///
/// Steps 1 to 5 fail before anything is executed or recorded for this turn.
///
/// All stderr output from the point the provider secrets are known is redacted with them. The
/// `[ubume exec] session: <id>` line on stderr is the stable way for scripts to discover the
/// session id outside `--json` mode.
///
/// # Errors
/// A command error for busy or missing sessions, plan review, pending file recovery or an
/// unavailable route (exit 3); any other failure of the store, a checkpoint or an attachment
/// as a plain error (exit 1, or 3 for a busy lease).
pub fn run_saved_exec(
    registry: &ProviderRegistry,
    options: SavedExecOptions,
    io: &CommandIo,
) -> Result<SavedExecResult, CommandFailure> {
    let host = registry.host();
    let clock = Arc::clone(registry.clock());
    let workspace = options.workspace_root.clone();
    let data_root = resolve_ubume_workspace_data_dir(host, &workspace, options.no_save);
    // Swapped for a redacting stream once the provider secrets are known (below), so that
    // later store diagnostics are redacted too.
    let stderr = Arc::new(Mutex::new(io.stderr.clone()));
    let sink = Arc::clone(&stderr);
    let mut store = ConversationStore::new(
        host,
        &workspace,
        ConversationStoreOptions {
            ownership: true,
            clock: Some(Arc::clone(&clock)),
            on_diagnostic: Some(Box::new(move |message| {
                lock(&sink).write(&format!("{message}\n"));
            })),
            ..ConversationStoreOptions::default()
        },
    );
    let mut held = Held { execution: None };
    let mut harness_to_close: Option<String> = None;

    let outcome = run_saved_exec_inner(
        registry,
        &options,
        io,
        &data_root,
        &stderr,
        &mut store,
        &mut held,
        &mut harness_to_close,
        &clock,
    );

    // A local harness session spans only this process; close it so that the server does not
    // leak it. Closing a session does not close the reusable JSON-RPC child: a one-shot
    // command must release that child too, or it prints success but never exits.
    let mut release_error: Option<String> = None;
    if let Some(id) = harness_to_close.as_deref()
        && let Err(error) = registry
            .local_harness()
            .close_local_harness_session(Some(id))
    {
        release_error = Some(error.to_string());
    }
    registry.local_harness().shutdown_local_harness();
    if let Some(mut lease) = held.execution.take()
        && let Err(message) = lease.release()
    {
        release_error = Some(message);
    }
    if let Err(message) = store.release() {
        release_error = Some(message);
    }
    match (outcome, release_error) {
        (_, Some(message)) => Err(CommandFailure::error(message)),
        (outcome, None) => outcome,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_saved_exec_inner(
    registry: &ProviderRegistry,
    options: &SavedExecOptions,
    io: &CommandIo,
    data_root: &str,
    stderr: &Arc<Mutex<OutputStream>>,
    store: &mut ConversationStore,
    held: &mut Held,
    harness_to_close: &mut Option<String>,
    clock: &Arc<dyn Clock>,
) -> Result<SavedExecResult, CommandFailure> {
    let host = registry.host();
    let workspace = options.workspace_root.as_str();
    let mut record = match options.resume_id.as_deref() {
        Some(resume_id) => Some(load_resume_record(store, resume_id)?),
        None => None,
    };
    let resumed = record.is_some();
    let context: Arc<HeadlessExecutionContext> = match &options.context {
        Some(context) => Arc::clone(context),
        None => Arc::new(resolve_execution_context(
            registry,
            workspace,
            &options.launch_args,
            ResolveExecutionContextOptions {
                provider_id: options.provider_id.clone(),
                saved: record.as_ref(),
                inspect: false,
            },
        )?),
    };
    // Resolve current capabilities before validating an explicit Claude effort; saved
    // lists may predate tool updates. Keep Vibe's existing model refresh.
    if options.context.is_none()
        && (context.route.provider_id == ProviderId::Mistral
            || (context.route.provider_id == ProviderId::Anthropic
                && context.route.reasoning.is_some()))
    {
        let provider_id = context.route.provider_id;
        registry.refresh_provider_models(
            provider_id,
            crate::models::model_catalog::CatalogContext {
                cwd: workspace.to_string(),
                provider_config: context
                    .config
                    .providers
                    .as_ref()
                    .and_then(|providers| providers.get(&provider_id))
                    .cloned(),
                force_refresh: Some(provider_id == ProviderId::Anthropic),
                ..crate::models::model_catalog::CatalogContext::default()
            },
        );
    }

    let secrets = provider_secrets(&context.config);
    let redactor = Redactor::new(&secrets, &host.env);
    if let Some(on_secrets) = &options.on_secrets {
        on_secrets(&secrets);
    }
    let redacted = OutputStream::new(RedactingWriter {
        target: io.stderr.clone(),
        redactor: redactor.clone(),
    });
    *lock(stderr) = redacted.clone();
    let redacted_io = CommandIo {
        stdout: OutputStream::new(RedactingWriter {
            target: io.stdout.clone(),
            redactor: redactor.clone(),
        }),
        stderr: redacted.clone(),
    };

    held.execution = Some(acquire_ownership(
        host,
        workspace,
        "execution",
        clock.as_ref(),
    )?);
    if let Err(message) = assert_file_recovery_ready(host, workspace, options.resume_id.as_deref())
    {
        return Err(CommandError::new(message).into());
    }
    if !options.no_save {
        let recorded = ProviderRoute {
            reasoning: context.picked_reasoning.clone(),
            ..context.route.clone()
        };
        let mut current = match record.take() {
            Some(record) => record,
            None => store
                .create_conversation(ConversationRoute {
                    provider_id: Some(context.route.provider_id.id().to_string()),
                    model_id: context.route.model_id.clone(),
                    backend_kind: Some(context.route.backend_kind.id().to_string()),
                    reasoning: recorded.reasoning.clone(),
                    local_backend: context.route.local_backend,
                })
                .map_err(CommandFailure::error)?,
        };
        store.acquire(&current.metadata.id)?;
        apply_route(store, &mut current, &recorded);
        record = Some(current);
    }

    let submitted = build_submitted_prompt(host, &options.prompt, &options.files, workspace)?;
    let started_at = clock.now_ms();
    let turn = start_turn(
        host,
        clock.as_ref(),
        record.as_ref(),
        (workspace, data_root),
        (&options.prompt, &submitted),
        &context,
        started_at,
    )?;

    // The provider sees the history from before this turn; the record gains the new user
    // message right away, so that a crash mid-run still saves the prompt.
    let history = record.clone();
    let Turn {
        mut session,
        run_index,
        turn_id,
        next_event_id,
        checkpoint_store,
    } = turn;
    if let Some(record) = &mut record {
        record.messages.push(ConversationMessage {
            generation_metadata: None,
            role: ConversationMessageRole::User,
            content: options.prompt.clone(),
            activity_summary: None,
            submitted_content: Some(submitted.clone()),
            turn_id: Some(turn_id),
            created_at: Some(started_at),
        });
    }
    session.history.insert(0, options.prompt.clone());
    session.history.truncate(MAX_PROMPT_HISTORY);

    let recorder = Arc::new(Recorder {
        inner: Mutex::new(Inner {
            record,
            store: std::mem::replace(
                store,
                ConversationStore::new(host, workspace, ConversationStoreOptions::default()),
            ),
            session,
            run_index,
            assistant_index: None,
            budget: ToolOutputBudget::new(),
            turn_id,
            next_event_id,
            due: None,
            closed: false,
            shutdown: false,
            harness_session_to_close: None,
            shared_sessions: resumed.then(|| Arc::clone(&context.saved_sessions)),
        }),
        wake: Condvar::new(),
        clock: Arc::clone(clock),
        stderr: redacted.clone(),
    });
    // Hand the store back to the caller when the run ends, so its lease is released there.
    run_with_recorder(
        registry,
        options,
        &redacted_io,
        &context,
        &recorder,
        history,
        &submitted,
        started_at,
        checkpoint_store,
        &redactor,
        store,
        harness_to_close,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_with_recorder(
    registry: &ProviderRegistry,
    options: &SavedExecOptions,
    redacted_io: &CommandIo,
    context: &Arc<HeadlessExecutionContext>,
    recorder: &Arc<Recorder>,
    history: Option<ConversationRecord>,
    submitted: &str,
    started_at: Millis,
    checkpoint_store: Option<CheckpointStore>,
    redactor: &Redactor,
    store_slot: &mut ConversationStore,
    harness_to_close: &mut Option<String>,
) -> Result<SavedExecResult, CommandFailure> {
    let saver = {
        let recorder = Arc::clone(recorder);
        std::thread::Builder::new()
            .name("ubume-session-saver".to_string())
            .spawn(move || recorder.saver_loop())
            .map_err(|error| CommandFailure::error(error.to_string()))
    };
    let outcome = (|| {
        lock(&recorder.inner).save()?;

        let observer: Arc<dyn RunObserver> = Arc::clone(recorder) as Arc<dyn RunObserver>;
        let result = run_headless_exec(
            registry,
            &HeadlessExecOptions {
                prompt: submitted.to_string(),
                launch_args: options.launch_args.clone(),
                workspace_root: Some(options.workspace_root.clone()),
                benchmark_diagnostics: options.benchmark_diagnostics.clone(),
                prompt_policy: options.prompt_policy,
                provider_id: options.provider_id.clone(),
                saved: history,
                signal: options.signal.clone(),
                handlers: Some(observer),
                context: Some(Arc::clone(context)),
            },
            redacted_io,
            &HeadlessExecDependencies::default(),
        );
        recorder.cancel_scheduled_save();
        let result = result?;
        finalize(
            recorder,
            &result,
            started_at,
            checkpoint_store.as_ref(),
            redactor,
        )
    })();

    // The store goes back to the caller (which releases its lease), whatever happened.
    {
        let mut inner = lock(&recorder.inner);
        inner.closed = true;
        inner.shutdown = true;
        *harness_to_close = inner.harness_session_to_close.take();
        std::mem::swap(store_slot, &mut inner.store);
    }
    recorder.wake.notify_all();
    if let Ok(handle) = saver {
        let _ = handle.join();
    }
    outcome
}

/// Closes out the turn: the final answer, the run event, the assistant message, the "after"
/// checkpoint and the final save, in that order, with the recorder locked throughout. The
/// recorder is closed by the save, so nothing is written afterwards.
fn finalize(
    recorder: &Arc<Recorder>,
    result: &HeadlessExecResult,
    started_at: Millis,
    checkpoint_store: Option<&CheckpointStore>,
    redactor: &Redactor,
) -> Result<SavedExecResult, CommandFailure> {
    let mut inner = lock(&recorder.inner);
    // setAnswer schedules another debounced write; the final save below covers it.
    if let Some(text) = result.text.as_deref().filter(|text| !text.is_empty()) {
        recorder.set_answer(&mut inner, text);
    }
    inner.due = None;

    let now = recorder.clock.now_ms();
    let exit = result.exit_code;
    if let Some(run) = inner.run_mut() {
        run.status = run_status_for_exit_code(exit);
        run.summary = if exit == exit_code::OK {
            "Completed".to_string()
        } else {
            result
                .error
                .clone()
                .unwrap_or_else(|| "Run failed".to_string())
        };
        run.duration_ms = Some(now - started_at);
        for tool in &mut run.tool_activities {
            if tool.status == ToolStatus::Running {
                tool.status = ToolStatus::Failed;
                tool.summary = ubume_json::Tri::Value("Interrupted".to_string());
            }
        }
    }
    let activity_summary = match inner.session.events.get(inner.run_index) {
        Some(TimelineEvent::Run(run)) => run
            .tool_activities
            .iter()
            .filter(|tool| !is_file_change_row(tool))
            .map(|tool| format!("{}: {}", tool.status.id(), tool.command))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let turn_id = inner.turn_id;
    if let (Some(text), Some(record)) = (
        result.text.as_deref().filter(|text| !text.is_empty()),
        &mut inner.record,
    ) {
        let suffix = if exit == exit_code::INTERRUPTED {
            "\n\n[Run interrupted]"
        } else {
            ""
        };
        record.messages.push(ConversationMessage {
            generation_metadata: None,
            role: ConversationMessageRole::Assistant,
            content: format!("{text}{suffix}"),
            activity_summary: Some(activity_summary),
            submitted_content: None,
            turn_id: Some(turn_id),
            created_at: Some(recorder.clock.now_ms()),
        });
    }
    if let Some(store) = checkpoint_store
        && let Some(checkpoint) = inner.session.checkpoints.last_mut()
    {
        checkpoint.after = Some(store.capture()?);
    }
    inner.save()?;
    inner.closed = true;
    let session_id = inner
        .record
        .as_ref()
        .map(|record| record.metadata.id.clone());
    if let Some(id) = &session_id {
        recorder
            .stderr
            .write(&format!("[ubume exec] session: {id}\n"));
    }
    let mut result = result.clone();
    if let Some(text) = &result.text {
        result.text = Some(redactor.text(text));
    }
    if let Some(error) = &result.error {
        result.error = Some(redactor.text(error));
    }
    Ok(SavedExecResult { result, session_id })
}
