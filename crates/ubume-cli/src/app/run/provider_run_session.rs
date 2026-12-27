//! Port of `src/app/run/providerRunSession.ts`: one provider run, from its scheduled start to
//! its cleanup.
//!
//! `use_prompt_run` decides whether a prompt runs and creates the turn; this module owns the
//! run itself:
//!
//! 1. **Scheduling.** The provider starts only after the frame that shows the run has been
//!    drawn, so the user sees the prompt before any filesystem work.
//! 2. **Workspace preparation.** Take the workspace execution lease, capture a file
//!    checkpoint for rewind, and start the workspace activity tracker (Codex subprocess and
//!    Local routes).
//! 3. **Streaming.** Provider reports are collected by a live render scheduler and written to
//!    the session at its pace. Every report first checks that its run is still current,
//!    because a canceled or replaced run can keep reporting.
//!    An edit that ended well has its files compared with the run's checkpoint, so that its
//!    row shows the lines that really changed; the end of the run waits for that.
//! 4. **Completion.** Response and error reports flush pending live updates, then finalize
//!    the run one timer turn later so the last streamed frame lands before the final one.
//! 5. **Cleanup.** `app.state.cleanup` is installed to cancel a not-yet-started run, do a
//!    final workspace poll, stop the tracker and the provider.
//!
//! The reference keeps a run's state in a closure. Here it is a [`RunSession`] kept in
//! [`RunHook`] and shared by the timers and continuations of the run. The provider reports
//! from its own threads through a handler that posts every report to the application in
//! order; an approval request blocks the provider's thread until it is answered.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use indexmap::IndexMap;
use ubume_core::cancel::{CallbackId, CancelToken};
use ubume_core::codex::codex_auth::is_likely_auth_failure;
use ubume_core::codex::codex_prompt::{
    detect_hollow_response, format_hollow_response, get_blocked_cleanup_failure,
};
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::config::settings::Mode;
use ubume_core::latch::Latch;
use ubume_core::models::model_catalog::CatalogContext;
use ubume_core::perf::{bench_trace, profiler, render_debug};
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::failures::{
    ProviderFailure, classify_provider_failure, is_model_failure, model_recovery_message,
};
use ubume_core::provider_runtime::registry::{LocalHarnessSessionGetter, NativeSessionsGetter};
use ubume_core::provider_runtime::types::{
    ApprovalSurface, ProviderImageAttachment, ProviderRoute, RunIntent as ProviderRunIntent,
};
use ubume_core::providers::codex_json_stream::is_file_change_row;
use ubume_core::providers::codex_transcript::is_noise_line;
use ubume_core::providers::tool_approval::selected_tool_approval_action;
use ubume_core::providers::types::{
    BackendProgressUpdate, BackendProvider, BackendRunOptions, GenerationMetadata,
    ProviderContextUsage, ProviderEvent, ProviderEventKind, ProviderRunControl, RunHandlers,
    SharedRunHandlers, ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::is_current_run;
use ubume_core::session::file_versions::{self, FileVersions, Found, Reading};
use ubume_core::session::live_render_scheduler::{LiveRenderScheduler, LiveRenderUpdate};
use ubume_core::session::persisted_response::PersistedFileActivity;
use ubume_core::session::prompt_run_timing::PromptRunTiming;
use ubume_core::session::tool_details::ToolChange;
use ubume_core::session::types::{
    AssistantEvent, ExternalCliStatus, ResponsePresentation, RunProgressSource, RunStatus,
    RunToolActivity, Screen, ToolAuthorization, ToolStatus,
};
use ubume_core::session::workbench::ToolOutputBudget;
use ubume_core::usage::normalize::build_usage_scope_key;
use ubume_core::workspace::checkpoints::{FileBoundary, FileCheckpoint};
use ubume_core::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationMessage, ConversationRecord,
    LocalHarnessSessionMetadata, NativeSessionReference,
};
use ubume_core::workspace::ownership::acquire_ownership;
use ubume_core::workspace::project_instructions::ProjectInstructions;
use ubume_core::workspace::types::{RunFileActivity, RunFileOperation};
use ubume_core::workspace::workspace_activity::{
    WorkspaceActivityTrackerOptions, WorkspaceActivityWatcher, WorkspaceContentCache,
    WorkspaceSnapshot, capture_workspace_snapshot, diff_workspace_snapshots,
};
use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use super::prompt_run_prep::{
    LIVE_UPDATE_FLUSH_MS, PROGRESS_ONLY_FLUSH_MS, PromptRunLifecycle, RunIntent,
    choose_final_response, finish_after_live_flush, format_codex_auth_failure,
};
use super::use_run_lifecycle::{RunResult, finalize_prompt_run};
use crate::app::conversation::conversation_persistence::{SaveOptions, save_conversation_record};
use crate::app::conversation::use_active_conversation::save_workbench;
use crate::app::state::app_state::{ActiveCheckpoint, FinalFlush};
use crate::app::{App, Notice};
use crate::runtime::event_loop::{Cx, Poster, TimerId};
use crate::runtime::later::Later;

/// Everything decided about a run before it starts.
pub struct ProviderRunPlan {
    /// The run's id.
    pub run_id: i64,
    /// The id of the turn the run answers.
    pub turn_id: i64,
    /// The provider, model and sign-in the run goes to.
    pub route: ProviderRoute,
    /// What kind of run it is and what follows it.
    pub lifecycle: PromptRunLifecycle,
    /// When the prompt was submitted.
    pub submit_timing: PromptRunTiming,
    /// The prompt as shown to the user.
    pub safe_display_prompt: String,
    /// The prompt as the provider gets it.
    pub safe_provider_prompt: String,
    /// The configuration of this turn.
    pub runtime_for_turn: ResolvedRuntimeConfig,
    /// Whether blocked cleanup commands fail the run at once.
    pub fast_cleanup_run: bool,
    /// The mode the turn runs in.
    pub effective_mode: Mode,
    /// The earlier messages the provider is given.
    pub conversation_history: Vec<ConversationMessage>,
    /// The images attached to the prompt.
    pub image_attachments: Vec<ProviderImageAttachment>,
    /// The connection the run's model evidence is recorded under.
    pub model_connection: String,
    /// The selection revision the evidence is recorded for.
    pub model_revision: u64,
    /// The provider the run goes through.
    pub provider: Arc<dyn BackendProvider>,
    /// What the routed provider reads of the active conversation when it runs.
    pub sessions: Arc<ProviderSessions>,
    /// The configuration the run started with.
    pub provider_workspace_config: ProviderWorkspaceConfig,
    /// The instructions of the project, if it has any.
    pub project_instructions: Option<ProjectInstructions>,
}

/// The saved sessions of the active conversation, which a routed provider reads when a run
/// starts. The application writes them just before the provider is called.
#[derive(Default)]
pub struct ProviderSessions {
    local_harness: Mutex<Option<LocalHarnessSessionMetadata>>,
    native: Mutex<Option<Vec<NativeSessionReference>>>,
}

impl ProviderSessions {
    /// A holder with nothing in it.
    pub fn new() -> Arc<ProviderSessions> {
        Arc::new(ProviderSessions::default())
    }

    /// The reader of the local harness session for `create_routed_provider`.
    pub fn local_harness_getter(self: &Arc<ProviderSessions>) -> LocalHarnessSessionGetter {
        let sessions = Arc::clone(self);
        Arc::new(move || lock(&sessions.local_harness).clone())
    }

    /// The reader of the native sessions for `create_routed_provider`.
    pub fn native_getter(self: &Arc<ProviderSessions>) -> NativeSessionsGetter {
        let sessions = Arc::clone(self);
        Arc::new(move || lock(&sessions.native).clone())
    }

    /// Reads what `conversation` has saved, for the provider that is about to run.
    pub fn set(&self, conversation: Option<&ConversationRecord>) {
        *lock(&self.local_harness) =
            conversation.and_then(|record| record.metadata.local_harness_session.clone());
        *lock(&self.native) =
            conversation.and_then(|record| record.metadata.native_sessions.clone());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What one run remembers: the reference's closure variables.
pub struct RunSession {
    plan: ProviderRunPlan,
    is_plan_presentation: bool,
    tool_output_budget: ToolOutputBudget,
    streamed_assistant_content: String,
    /// Plan runs: text streamed since the last tool call. The reducer demotes pre-tool text
    /// to prose, so the plan handed to the plan flow must be the same trailing section.
    plan_section_content: String,
    plan_seen_tool_ids: HashSet<String>,
    legacy_progress_sequence: u64,
    first_render_fired: bool,
    final_answer_visible_fired: bool,
    blocked_cleanup_failure_surfaced: bool,
    pre_run_snapshot: Option<WorkspaceSnapshot>,
    /// Shared by the baseline, the tracker's polls and the final polls, so unchanged files
    /// are read once per run rather than on every scan.
    workspace_content_cache: Arc<Mutex<WorkspaceContentCache>>,
    final_workspace_poll_done: bool,
    activity_tracker: Option<WorkspaceActivityWatcher>,
    stop_provider_run: Option<CancelToken>,
    scheduled_start: Option<TimerId>,
    provider_start_cancelled: bool,
    startup_abort: CancelToken,
    startup_began: bool,
    /// Settled when the start is over; until the provider reports its own run control,
    /// "the process stopped" means this.
    startup_resolved: Later<App, ()>,
    scheduler: LiveRenderScheduler,
    scheduler_timer: Option<TimerId>,
    observed_tools: IndexMap<String, RunToolActivity>,
    comparisons: Comparisons,
}

/// How long the end of a run waits for its edits to be compared.
const COMPARE_WAIT: Duration = Duration::from_secs(5);

/// What ends a run once its edits are compared.
pub type Ending = Box<dyn FnOnce(&mut App, &mut Cx<App>)>;

/// The comparing of edited files with what they held before, one tool call after another on a
/// thread of its own, so that an edit's row shows what really changed.
#[derive(Default)]
struct Comparisons {
    /// Made for the first edit; away while a thread compares.
    versions: Option<FileVersions>,
    working: bool,
    /// The calls still to compare.
    queue: VecDeque<(String, Vec<ToolChange>)>,
    /// Every call that was queued, with what comparing replaced of what the provider said.
    calls: HashMap<String, Found>,
    /// The end of the run while it waits for the queue to empty, and the limit's timer.
    ending: Option<(TimerId, Ending)>,
}

/// A run's state, shared by everything that works for it.
pub type SharedSession = Rc<RefCell<RunSession>>;

/// Sees every action a run writes to the session: the time, the action's name and its
/// payload. For tests.
pub type ActionTap = Rc<dyn Fn(f64, &str, Value)>;

/// Ends a run: the run's id, its turn's id, how it ended and what it left. Returns whether the
/// run was current.
pub type Finalizer = Rc<dyn Fn(&mut App, &mut Cx<App>, i64, i64, RunStatus, RunResult) -> bool>;

/// What only this part of the application remembers for the run under way.
#[derive(Default)]
pub struct RunHook {
    session: Option<SharedSession>,
    /// Names the approval request that owns `app.state.tool_approval_resolver`.
    approval_serial: u64,
    /// Waits that a thread outside the application ends by posting its number.
    wakes: HashMap<u64, Later<App, ()>>,
    next_wake: u64,
    /// Sees every action the run writes to the session. For tests.
    pub tap: Option<ActionTap>,
    /// Ends runs in place of `finalize_prompt_run`. For tests of this module alone.
    pub finalizer: Option<Finalizer>,
    /// Takes each comparison instead of a thread running it. For tests: one that never comes
    /// back.
    pub hold_comparisons: Option<Rc<dyn Fn(Ending)>>,
}

impl RunHook {
    fn session_of(&self, run_id: i64) -> Option<SharedSession> {
        self.session
            .as_ref()
            .filter(|session| session.borrow().plan.run_id == run_id)
            .cloned()
    }

    fn register_wake(&mut self, later: Later<App, ()>) -> u64 {
        self.next_wake += 1;
        self.wakes.insert(self.next_wake, later);
        self.next_wake
    }
}

/// Ends the wait numbered `id`.
fn wake(app: &mut App, cx: &mut Cx<App>, id: u64) {
    if let Some(later) = app.hooks.plan_flow.run.wakes.remove(&id) {
        later.settle(cx, ());
    }
}

/// A wait that ends when `latch` is set.
pub fn latch_to_later(app: &mut App, cx: &Cx<App>, latch: &Latch) -> Later<App, ()> {
    if latch.is_set() {
        return Later::settled(());
    }
    let later = Later::new();
    let id = app.hooks.plan_flow.run.register_wake(later.clone());
    let poster = cx.poster();
    latch.on_set(move || poster.post(move |app, cx| wake(app, cx, id)));
    later
}

fn current(app: &App, run_id: i64) -> bool {
    is_current_run(app.state.active_run_id, run_id)
}

/// The session of `run_id` when it is the run in flight.
fn current_session(app: &App, run_id: i64) -> Option<SharedSession> {
    if !current(app, run_id) {
        return None;
    }
    app.hooks.plan_flow.run.session_of(run_id)
}

fn record(app: &App, action: &str, detail: impl FnOnce() -> Value) {
    if let Some(tap) = &app.hooks.plan_flow.run.tap {
        tap(app.services.clock.now_ms(), action, detail());
    }
}

fn set_external_cli_status(app: &mut App, status: ExternalCliStatus) {
    record(app, "SET_EXTERNAL_CLI_STATUS", || Value::from(status.id()));
    app.dispatch(SessionAction::SetExternalCliStatus(status));
}

// ─── Tool approval ───────────────────────────────────────────────────────────

/// What follows an answer to an approval request: it runs on the application's thread.
pub type ApprovalDone = Box<dyn FnOnce(&mut App, &mut Cx<App>, ToolApprovalResult) + Send>;

/// Pauses the queue and shows the approval overlay; a newer request denies the older one, and
/// a stale run is denied without showing anything. A withdrawn request (provider cancel or
/// exit) closes the overlay it opened.
///
/// `done` runs on the application's thread with the answer, in a later turn.
pub fn present_tool_approval(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    request: ToolApprovalRequest,
    signal: Option<&CancelToken>,
    done: ApprovalDone,
) {
    if !current(app, run_id) || signal.is_some_and(CancelToken::is_cancelled) {
        cx.next_turn(move |app, cx| {
            done(
                app,
                cx,
                ToolApprovalResult::Decision(ToolApprovalDecision::Deny),
            );
        });
        return;
    }
    app.hooks.plan_flow.run.approval_serial += 1;
    let serial = app.hooks.plan_flow.run.approval_serial;
    let poster = cx.poster();
    let withdraw_id: Arc<Mutex<Option<CallbackId>>> = Arc::new(Mutex::new(None));
    let resolver = {
        let signal = signal.cloned();
        let withdraw_id = Arc::clone(&withdraw_id);
        let poster = poster.clone();
        move |decision: ToolApprovalResult| {
            if let (Some(signal), Some(id)) = (&signal, lock(&withdraw_id).take()) {
                signal.remove(id);
            }
            poster.post(move |app, cx| done(app, cx, decision));
        }
    };
    if let Some(older) = app.state.tool_approval_resolver.take() {
        older(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
    }
    app.state.tool_approval_resolver = Some(Box::new(resolver));
    if let Some(signal) = signal {
        let id = signal.on_cancel(move || {
            poster.post(move |app, _| withdraw_approval(app, serial));
        });
        *lock(&withdraw_id) = Some(id);
    }
    app.state.prompt_queue.paused = true;
    app.bump_workbench();
    app.state.tool_approval.set(Some(request));
    app.state.screen.set(Screen::ToolApproval);
}

/// Takes a request back: closes the overlay it opened, unless a newer request replaced it.
fn withdraw_approval(app: &mut App, serial: u64) {
    if app.hooks.plan_flow.run.approval_serial != serial {
        return;
    }
    let Some(resolver) = app.state.tool_approval_resolver.take() else {
        return;
    };
    app.state.tool_approval.set(None);
    app.state.screen.set(Screen::Main);
    resolver(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
}

// ─── Pure helpers ────────────────────────────────────────────────────────────

/// What a provider error means for the user and for model evidence.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFailureDescription {
    /// The failure's classification.
    pub failure: ProviderFailure,
    /// The message shown to the user.
    pub failure_message: String,
    /// Whether the failure looks like a Codex sign-in problem.
    pub codex_auth_failure: bool,
}

/// What a provider error means for the user and for model evidence.
pub fn describe_run_failure(
    message: &str,
    raw_output: Option<&str>,
    evidence: Option<&ProviderFailure>,
    route: &ProviderRoute,
) -> RunFailureDescription {
    let safe_message = sanitize_terminal_output(message);
    let safe_raw_output = sanitize_terminal_output(raw_output.unwrap_or(""));
    let combined: Vec<&str> = [safe_message.as_str(), safe_raw_output.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    let combined_output = combined.join("\n");
    // The recovery hint is Codex-specific; other providers report their own auth errors.
    let codex_auth_failure =
        route.provider_id == ProviderId::Openai && is_likely_auth_failure(&combined_output);
    let failure = evidence
        .cloned()
        .unwrap_or_else(|| classify_provider_failure(&safe_message, None));
    let failure_message = if is_model_failure(&failure) {
        format!(
            "{}\n{safe_message}",
            model_recovery_message(&route.model_id)
        )
    } else {
        format_codex_auth_failure(&safe_message, codex_auth_failure)
    };
    RunFailureDescription {
        failure,
        failure_message,
        codex_auth_failure,
    }
}

/// Merges newly observed file activity into a run's file list. A file the run created stays
/// "created" even when it is modified again afterwards.
pub fn merge_file_activity(
    files: &mut Vec<(String, PersistedFileActivity)>,
    activity: &[PersistedFileActivity],
) {
    for entry in activity {
        let existing = files.iter().position(|(path, _)| *path == entry.path);
        if let Some(index) = existing
            && files[index].1.operation == RunFileOperation::Created
            && entry.operation == RunFileOperation::Modified
        {
            continue;
        }
        let value = (entry.path.clone(), entry.clone());
        match existing {
            Some(index) => files[index] = value,
            None => files.push(value),
        }
    }
}

// ─── The handlers a provider reports into ────────────────────────────────────

/// What a provider reports into: every report is posted to the application's thread, in
/// order, and handled there.
struct AppHandlers {
    poster: Poster<App>,
    run_id: i64,
    route: ProviderRoute,
}

impl RunHandlers for AppHandlers {
    fn event(&self, event: ProviderEvent) {
        let run_id = self.run_id;
        let route = self.route.clone();
        self.poster
            .post(move |app, cx| handle_event(app, cx, run_id, &route, event));
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        // The interactive application listens for what the reference passes handlers for.
        !matches!(
            kind,
            ProviderEventKind::ExecutionDiagnostic
                | ProviderEventKind::ProcessLifecycle
                | ProviderEventKind::Benchmark
        )
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        let (answer, answered) = mpsc::channel();
        let run_id = self.run_id;
        let signal = withdrawn.clone();
        self.poster.post(move |app, cx| {
            on_tool_approval(app, cx, run_id, request, signal, answer);
        });
        answered
            .recv()
            .unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny))
    }
}

/// Handles one report of the provider of `run_id`.
pub fn handle_event(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    route: &ProviderRoute,
    event: ProviderEvent,
) {
    match event {
        ProviderEvent::GenerationMetadata(metadata) => {
            on_generation_metadata(app, run_id, route, *metadata);
        }
        ProviderEvent::AssistantDelta(chunk) => on_assistant_delta(app, cx, run_id, &chunk),
        ProviderEvent::FinalAnswerObserved(response) => {
            on_final_answer_observed(app, cx, run_id, response);
        }
        ProviderEvent::ToolActivity(activity) => on_tool_activity(app, cx, run_id, activity),
        ProviderEvent::Response(response) => on_response(app, cx, run_id, response),
        ProviderEvent::Error {
            message,
            raw_output,
            failure,
        } => on_error(
            app,
            cx,
            run_id,
            &message,
            raw_output.as_deref(),
            failure.as_deref(),
        ),
        ProviderEvent::Progress(update) => on_progress(app, cx, run_id, update),
        ProviderEvent::LocalContextCheckpoint(checkpoint) => {
            on_local_context_checkpoint(app, route, checkpoint);
        }
        ProviderEvent::NativeSession(reference) => on_native_session(app, cx, run_id, reference),
        ProviderEvent::LocalHarnessSession {
            session,
            session_id,
        } => on_local_harness_session(app, run_id, route, session, &session_id),
        ProviderEvent::RunControl(control) => on_run_control(app, cx, run_id, control),
        ProviderEvent::ContextUsage(usage) => on_context_usage(app, run_id, route, &usage),
        ProviderEvent::ExecutionDiagnostic(_)
        | ProviderEvent::ProcessLifecycle(_)
        | ProviderEvent::Benchmark(_) => {}
    }
}

// ─── Live rendering ──────────────────────────────────────────────────────────

/// Flushes queued live updates now; returns whether anything was written.
fn flush_live_updates(app: &mut App, cx: &mut Cx<App>, session: &SharedSession) -> bool {
    profiler::inc("flushes", 1.0);
    let (updates, timer) = {
        let mut guard = session.borrow_mut();
        let updates = guard.scheduler.flush_now(&*app.services.clock);
        (updates, guard.scheduler_timer.take())
    };
    if let Some(timer) = timer {
        cx.clear_timer(timer);
    }
    let Some(updates) = updates else {
        return false;
    };
    apply_live_updates(app, session, updates);
    true
}

fn apply_live_updates(app: &mut App, session: &SharedSession, updates: Vec<LiveRenderUpdate>) {
    let (run_id, turn_id) = {
        let guard = session.borrow();
        (guard.plan.run_id, guard.plan.turn_id)
    };
    if !current(app, run_id) {
        return;
    }
    {
        let mut guard = session.borrow_mut();
        if !guard.first_render_fired
            && updates
                .iter()
                .any(|update| matches!(update, LiveRenderUpdate::Assistant { .. }))
        {
            guard.first_render_fired = true;
            profiler::mark("first_render");
        }
    }
    if bench_trace::stream_trace_enabled() {
        for update in &updates {
            let text = match update {
                LiveRenderUpdate::Assistant { chunk } | LiveRenderUpdate::Plan { chunk } => {
                    chunk.clone()
                }
                other => ubume_json::to_string(other).unwrap_or_default(),
            };
            bench_trace::stream_mark("flush", Some(&text));
        }
    }
    record(app, "RUN_APPLY_LIVE_UPDATES", || {
        ubume_json::to_value(&updates).unwrap_or(Value::Null)
    });
    let ids = Arc::clone(&app.services.ids);
    let clock = Arc::clone(&app.services.clock);
    app.dispatch(SessionAction::RunApplyLiveUpdates {
        turn_id,
        run_id,
        updates,
        assistant_event_factory: Box::new(move |chunk: &str| AssistantEvent {
            id: ids.create_event_id(),
            created_at: clock.now_ms(),
            content: String::new(),
            content_chunks: vec![chunk.to_string()],
            turn_id,
        }),
    });
}

/// Queues an update and arms the timer that writes it, unless one is armed.
fn enqueue_live_update(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    update: LiveRenderUpdate,
) {
    let mut guard = session.borrow_mut();
    guard.scheduler.enqueue(update, &*app.services.clock);
    if guard.scheduler_timer.is_some() {
        return;
    }
    if let Some(deadline) = guard.scheduler.next_deadline() {
        let delay = deadline.saturating_duration_since(app.services.clock.instant());
        let handle = Rc::clone(session);
        guard.scheduler_timer = Some(cx.set_timeout(delay, move |app, cx| {
            handle.borrow_mut().scheduler_timer = None;
            flush_live_updates(app, cx, &handle);
        }));
    }
}

fn trace_live_run_diagnostics(app: &App, session: &SharedSession, status: &str) {
    let guard = session.borrow();
    let stats = guard.scheduler.stats();
    let timing = guard.plan.submit_timing;
    let elapsed = timing.elapsed_ms(app.services.clock.instant());
    render_debug::trace_event("run", "liveBatchSummary", || {
        let mut fields = Object::new();
        fields.insert("runId".into(), Value::from(guard.plan.run_id as f64));
        fields.insert("turnId".into(), Value::from(guard.plan.turn_id as f64));
        fields.insert("status".into(), Value::from(status));
        fields.insert(
            "promptSubmitEpochMs".into(),
            Value::from(timing.submit_epoch_ms),
        );
        fields.insert(
            "elapsedWallMs".into(),
            Value::from(js::round(elapsed).max(0.0)),
        );
        fields.insert(
            "providerEventsReceived".into(),
            Value::from(stats.provider_events as f64),
        );
        fields.insert("uiFlushes".into(), Value::from(stats.flushes as f64));
        fields.insert(
            "averageFlushIntervalMs".into(),
            Value::from(stats.average_flush_interval_ms),
        );
        fields.insert(
            "maxFlushIntervalMs".into(),
            Value::from(stats.max_flush_interval_ms),
        );
        fields
    });
}

/// Any provider output (text, tool calls, reasoning) proves the CLI is up, so the composer
/// stops reporting "Still waiting for <CLI>".
fn mark_external_cli_ready(app: &mut App) {
    if app.session.latest().external_cli_status == ExternalCliStatus::Ready {
        return;
    }
    set_external_cli_status(app, ExternalCliStatus::Ready);
}

fn capture_file_activity(app: &mut App, run_id: i64, activity: &[RunFileActivity]) {
    if let Some(capture) = app
        .state
        .active_run_capture
        .as_mut()
        .filter(|capture| capture.run_id == run_id)
    {
        let persisted: Vec<PersistedFileActivity> = activity
            .iter()
            .map(|entry| PersistedFileActivity {
                path: entry.path.clone(),
                operation: entry.operation,
            })
            .collect();
        merge_file_activity(&mut capture.files, &persisted);
    }
}

/// Saves a conversation record the run changed and makes it the active one.
fn save_conversation(app: &mut App, next: ConversationRecord, options: SaveOptions) {
    app.state.active_conversation = Some(next.clone());
    save_conversation_record(app, next, options);
}

// ─── Provider callbacks ──────────────────────────────────────────────────────

fn on_generation_metadata(
    app: &mut App,
    run_id: i64,
    route: &ProviderRoute,
    metadata: GenerationMetadata,
) {
    let owns_capture = app
        .state
        .active_run_capture
        .as_ref()
        .is_some_and(|capture| capture.run_id == run_id);
    if !current(app, run_id) || !owns_capture {
        return;
    }
    if route.provider_id == ProviderId::CodexaNative {
        let content = format!(
            "{} · {} · {} tokens · {}",
            metadata.model_id,
            metadata.finish_reason,
            js::number_to_string(metadata.generated_tokens as f64),
            metadata.preset
        );
        if let Some(capture) = app.state.active_run_capture.as_mut() {
            capture.generation_metadata = Some(metadata);
        }
        app.append_event(Notice::System, "Codexa response", &content);
    } else if let Some(capture) = app.state.active_run_capture.as_mut() {
        capture.generation_metadata = Some(metadata);
    }
}

fn on_assistant_delta(app: &mut App, cx: &mut Cx<App>, run_id: i64, chunk: &str) {
    bench_trace::stream_mark("handler", Some(chunk));
    if chunk.is_empty() {
        return;
    }
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    let safe_chunk = sanitize_terminal_output(chunk);
    profiler::inc("chunks", 1.0);
    if safe_chunk.is_empty() {
        return;
    }
    mark_external_cli_ready(app);
    bench_trace::stream_mark("normalize", Some(&safe_chunk));
    let is_plan = session.borrow().is_plan_presentation;
    let update = if is_plan {
        LiveRenderUpdate::Plan {
            chunk: safe_chunk.clone(),
        }
    } else {
        LiveRenderUpdate::Assistant {
            chunk: safe_chunk.clone(),
        }
    };
    enqueue_live_update(app, cx, &session, update);
    bench_trace::stream_mark("schedule", Some(&safe_chunk));
    {
        let mut guard = session.borrow_mut();
        guard.streamed_assistant_content.push_str(&safe_chunk);
        if is_plan {
            guard.plan_section_content.push_str(&safe_chunk);
        }
    }
    if let Some(capture) = app
        .state
        .active_run_capture
        .as_mut()
        .filter(|capture| capture.run_id == run_id)
    {
        capture.text.push_str(&safe_chunk);
    }
}

fn on_final_answer_observed(app: &mut App, cx: &mut Cx<App>, run_id: i64, response: String) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    if session.borrow().final_answer_visible_fired {
        return;
    }
    let flushed = flush_live_updates(app, cx, &session);
    finish_after_live_flush(app, cx, flushed, move |app, _| {
        let Some(session) = current_session(app, run_id) else {
            return;
        };
        let (turn_id, is_plan) = {
            let mut guard = session.borrow_mut();
            if guard.final_answer_visible_fired {
                return;
            }
            guard.final_answer_visible_fired = true;
            (guard.plan.turn_id, guard.is_plan_presentation)
        };
        let safe_response = sanitize_terminal_output(&response);
        // Plan runs keep their text in the plan block; the reducer also guards this, but
        // never offer text that would be synthesized into a duplicate response segment.
        let offered = (!is_plan && !js::trim(&safe_response).is_empty()).then_some(safe_response);
        record(app, "RUN_MARK_FINAL_ANSWER_OBSERVED", || {
            offered.clone().map_or(Value::Null, Value::String)
        });
        app.dispatch(SessionAction::RunMarkFinalAnswerObserved {
            run_id,
            turn_id,
            response: offered,
        });
        profiler::mark("final_answer_visible");
    });
}

fn on_tool_activity(app: &mut App, cx: &mut Cx<App>, run_id: i64, mut activity: RunToolActivity) {
    bench_trace::stream_mark("handler", Some(&activity.command));
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    mark_external_cli_ready(app);
    // A no is final: what comes after it for the call is the refusal, which some providers
    // report as an ordinary result.
    let refused = session
        .borrow()
        .observed_tools
        .get(&activity.id)
        .is_some_and(|earlier| earlier.authorization == Some(ToolAuthorization::Denied));
    if refused && activity.authorization.is_none() {
        activity.authorization = Some(ToolAuthorization::Denied);
        activity.status = ToolStatus::Failed;
    }
    if let Some(capture) = app
        .state
        .active_run_capture
        .as_mut()
        // The row of a file change is Ubume's own: it is not one of the commands run.
        .filter(|capture| capture.run_id == run_id && !is_file_change_row(&activity))
    {
        match capture.tools.iter_mut().find(|(id, _)| *id == activity.id) {
            Some(entry) => entry.1.clone_from(&activity.command),
            None => capture
                .tools
                .push((activity.id.clone(), activity.command.clone())),
        }
    }
    let bounded = {
        let mut guard = session.borrow_mut();
        // A later report of a compared call must not bring the provider's lines back.
        if let Some(found) = guard.comparisons.calls.get(&activity.id) {
            file_versions::apply(found, &mut activity.details.changes);
        }
        if guard.is_plan_presentation && guard.plan_seen_tool_ids.insert(activity.id.clone()) {
            // First sight of a tool: mirrors the reducer's insert-only demotion.
            guard.plan_section_content.clear();
        }
        let bounded = guard.tool_output_budget.bound(&activity);
        // A report need not repeat what an earlier one said about the call.
        let details = match guard.observed_tools.get(&activity.id) {
            Some(earlier) => earlier.details.updated(&activity.details).into(),
            None => activity.details.clone(),
        };
        guard.observed_tools.insert(
            activity.id.clone(),
            // Only what a later update needs is remembered, as the reference does.
            RunToolActivity {
                details,
                completed_at: ubume_json::Tri::Absent,
                summary: ubume_json::Tri::Absent,
                output: None,
                output_truncated: None,
                stream_seq: None,
                ..activity.clone()
            },
        );
        bounded
    };
    bench_trace::stream_mark("normalize", Some(&bounded.command));
    let command = bounded.command.clone();
    enqueue_live_update(
        app,
        cx,
        &session,
        LiveRenderUpdate::Tool { activity: bounded },
    );
    bench_trace::stream_mark("schedule", Some(&command));
    if activity.status == ToolStatus::Completed {
        queue_comparison(app, cx, &session, &activity.id);
    }
    if activity.status == ToolStatus::Running {
        return;
    }

    // The fast cleanup profile fails fast when a cleanup command is blocked, rather than
    // letting the model improvise a riskier alternative.
    let (fast, surfaced, turn_id) = {
        let guard = session.borrow();
        (
            guard.plan.fast_cleanup_run,
            guard.blocked_cleanup_failure_surfaced,
            guard.plan.turn_id,
        )
    };
    if fast
        && !surfaced
        && let Some(failure) = get_blocked_cleanup_failure(&activity)
    {
        session.borrow_mut().blocked_cleanup_failure_surfaced = true;
        flush_live_updates(app, cx, &session);
        trace_live_run_diagnostics(app, &session, "failed");
        finish(
            app,
            cx,
            run_id,
            turn_id,
            RunStatus::Failed,
            RunResult {
                message: Some(failure),
                ..RunResult::default()
            },
        );
    }
}

/// Has the files of a call that ended well compared, once. Without a checkpoint of this run
/// the provider's changes stay.
fn queue_comparison(app: &mut App, cx: &mut Cx<App>, session: &SharedSession, id: &str) {
    {
        let mut guard = session.borrow_mut();
        let Some(changes) = guard
            .observed_tools
            .get(id)
            .map(|activity| activity.details.changes.clone())
            .filter(|changes| !changes.is_empty())
        else {
            return;
        };
        if guard.comparisons.calls.contains_key(id) {
            return;
        }
        if !guard.comparisons.working && guard.comparisons.versions.is_none() {
            let run_id = guard.plan.run_id;
            let Some(active) = app
                .state
                .active_checkpoint
                .as_ref()
                .filter(|active| active.run_id == run_id)
            else {
                return;
            };
            guard.comparisons.versions = Some(FileVersions::new(
                Arc::clone(&active.store),
                active.checkpoint.before.clone(),
                app.services.host.flavor(),
            ));
        }
        guard.comparisons.calls.insert(id.to_string(), Found::new());
        guard.comparisons.queue.push_back((id.to_string(), changes));
    }
    compare_next(app, cx, session);
}

fn compare_next(app: &mut App, cx: &mut Cx<App>, session: &SharedSession) {
    let next = {
        let mut guard = session.borrow_mut();
        let comparisons = &mut guard.comparisons;
        if comparisons.working {
            return;
        }
        match comparisons.queue.pop_front() {
            Some((id, changes)) => comparisons.versions.take().map(|versions| {
                comparisons.working = true;
                (id, changes, versions)
            }),
            None => None,
        }
    };
    let Some((id, changes, versions)) = next else {
        stop_comparing(app, cx, session, true);
        return;
    };
    let handle = Rc::clone(session);
    let work = move || {
        let reading = versions.read(&changes);
        (versions, reading)
    };
    let done = move |app: &mut App, cx: &mut Cx<App>, result: (FileVersions, Reading)| {
        let (mut versions, reading) = result;
        let found = {
            let mut guard = handle.borrow_mut();
            let comparisons = &mut guard.comparisons;
            let later = comparisons.queue.iter().flat_map(|(_, changes)| changes);
            let found = versions.settle(reading, later);
            comparisons.working = false;
            comparisons.versions = Some(versions);
            found
        };
        if !found.is_empty() {
            show_changes(app, cx, &handle, id, found);
        }
        compare_next(app, cx, &handle);
    };
    match app.hooks.plan_flow.run.hold_comparisons.clone() {
        Some(hold) => hold(Box::new(move |app, cx| done(app, cx, work()))),
        None => cx.spawn("file-versions", work, done),
    }
}

/// Sends a compared call again with its true changes.
fn show_changes(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    id: String,
    found: Found,
) {
    let activity = {
        let mut guard = session.borrow_mut();
        let activity = guard
            .observed_tools
            .get_mut(&id)
            .filter(|activity| activity.status == ToolStatus::Completed)
            .map(|activity| {
                file_versions::apply(&found, &mut activity.details.changes);
                activity.clone()
            });
        guard.comparisons.calls.insert(id, found);
        activity
    };
    if let Some(activity) = activity {
        enqueue_live_update(app, cx, session, LiveRenderUpdate::Tool { activity });
    }
}

/// Flushes the run's live updates and runs `end` once its edits are compared, at once when
/// none are being compared. The finished turn is written to the scrollback once, so its rows
/// have to be right by then.
fn end_after_comparisons(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    end: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) {
    if !session.borrow().comparisons.working {
        let flushed = flush_live_updates(app, cx, session);
        return finish_after_live_flush(app, cx, flushed, end);
    }
    let timed = Rc::clone(session);
    let timer = cx.set_timeout(COMPARE_WAIT, move |app, cx| {
        stop_comparing(app, cx, &timed, true);
    });
    session.borrow_mut().comparisons.ending = Some((timer, Box::new(end)));
}

/// Ends a run that was waiting for its comparisons; with `draw_first` the last live updates
/// are drawn before. Returns whether one was waiting.
fn stop_comparing(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    draw_first: bool,
) -> bool {
    let ending = session.borrow_mut().comparisons.ending.take();
    let Some((timer, end)) = ending else {
        return false;
    };
    cx.clear_timer(timer);
    let flushed = flush_live_updates(app, cx, session);
    finish_after_live_flush(app, cx, flushed && draw_first, end);
    true
}

/// Ends the current run at once, as the provider left it, if only comparisons hold it up.
/// Esc and /quit then have a finished run, not one to cancel.
pub fn end_waiting_run(app: &mut App, cx: &mut Cx<App>) -> bool {
    let session = app
        .state
        .active_run_id
        .and_then(|run_id| current_session(app, run_id));
    session.is_some_and(|session| stop_comparing(app, cx, &session, false))
}

/// Reports a run's end to the lifecycle.
fn finish(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    turn_id: i64,
    status: RunStatus,
    result: RunResult,
) {
    record(app, "finalize", || {
        ubume_json::json!({
            "status": status.id(),
            "message": result.message,
            "response": result.response,
            "persistedResponse": result.persisted_response,
        })
    });
    match app.hooks.plan_flow.run.finalizer.clone() {
        Some(finalizer) => {
            finalizer(app, cx, run_id, turn_id, status, result);
        }
        None => {
            finalize_prompt_run(app, cx, run_id, turn_id, status, result);
        }
    }
}

/// Records what a request for approval changed in the tool's record.
fn update_tool_authorization(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    request: &ToolApprovalRequest,
    authorization: ToolAuthorization,
) {
    let Some(id) = request.tool_use_id.as_deref().filter(|id| !id.is_empty()) else {
        return;
    };
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    let previous = session.borrow().observed_tools.get(id).cloned();
    let base = previous.unwrap_or_else(|| RunToolActivity {
        authorization: None,
        id: id.to_string(),
        command: request
            .command
            .clone()
            .unwrap_or_else(|| request.tool.clone()),
        status: ToolStatus::Running,
        started_at: app.services.clock.now_ms(),
        completed_at: ubume_json::Tri::Absent,
        summary: ubume_json::Tri::Absent,
        output: None,
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    });
    let status = if matches!(
        authorization,
        ToolAuthorization::Denied | ToolAuthorization::Cancelled
    ) {
        ToolStatus::Failed
    } else {
        ToolStatus::Running
    };
    on_tool_activity(
        app,
        cx,
        run_id,
        RunToolActivity {
            authorization: Some(authorization),
            status,
            ..base
        },
    );
}

fn on_tool_approval(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    request: ToolApprovalRequest,
    signal: CancelToken,
    answer: mpsc::Sender<ToolApprovalResult>,
) {
    // A signal that is already withdrawn never fires its listener.
    let listener = (!signal.is_cancelled()).then(|| {
        let poster = cx.poster();
        let for_update = request.clone();
        signal.on_cancel(move || {
            poster.post(move |app, cx| {
                update_tool_authorization(
                    app,
                    cx,
                    run_id,
                    &for_update,
                    ToolAuthorization::Cancelled,
                );
            });
        })
    });
    update_tool_authorization(app, cx, run_id, &request, ToolAuthorization::Pending);
    let asked = request.clone();
    let withdrawn = signal.clone();
    present_tool_approval(
        app,
        cx,
        run_id,
        request,
        Some(&signal),
        Box::new(move |app, cx, result| {
            if !withdrawn.is_cancelled() {
                let allowed =
                    selected_tool_approval_action(&asked, &result).is_some_and(|action| {
                        matches!(
                            action.decision,
                            ToolApprovalDecision::AllowOnce | ToolApprovalDecision::AllowForRun
                        )
                    });
                let authorization = if allowed {
                    ToolAuthorization::Approved
                } else {
                    ToolAuthorization::Denied
                };
                update_tool_authorization(app, cx, run_id, &asked, authorization);
            }
            if let Some(listener) = listener {
                withdrawn.remove(listener);
            }
            let _ = answer.send(result);
        }),
    );
}

/// Forces one final workspace poll so file changes made just before the provider finished
/// are not missed between tracker intervals. `then` runs when it is done, at once when there
/// is nothing to poll.
fn poll_late_workspace_activity(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    then: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) {
    let (baseline, cache, run_id) = {
        let guard = session.borrow();
        match (&guard.activity_tracker, &guard.pre_run_snapshot) {
            (Some(_), Some(baseline)) => (
                baseline.clone(),
                Arc::clone(&guard.workspace_content_cache),
                guard.plan.run_id,
            ),
            _ => {
                drop(guard);
                then(app, cx);
                return;
            }
        }
    };
    profiler::mark("snapshot_start");
    let root = app.services.workspace_root.clone();
    let flavor = app.services.host.flavor();
    let now = app.services.clock.now_ms();
    let handle = Rc::clone(session);
    cx.spawn(
        "workspace-final-poll",
        move || {
            let mut cache = lock(&cache);
            let snapshot = capture_workspace_snapshot(&root, flavor, Some(&mut cache));
            diff_workspace_snapshots(&baseline, &snapshot, now)
        },
        move |app, cx, late| {
            profiler::mark("snapshot_end");
            handle.borrow_mut().final_workspace_poll_done = true;
            if !late.is_empty() {
                capture_file_activity(app, run_id, &late);
                enqueue_live_update(
                    app,
                    cx,
                    &handle,
                    LiveRenderUpdate::Activity { activity: late },
                );
            }
            then(app, cx);
        },
    );
}

fn finalize_response(app: &mut App, cx: &mut Cx<App>, run_id: i64, response: &str) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    let safe_response = sanitize_terminal_output(response);
    // Text already counted by a context rollover is not counted twice.
    let visible = js::utf16_len(&safe_response) as u64;
    let newly_visible = visible.saturating_sub(app.state.rollover_response_chars);
    app.state.rollover_response_chars = 0;
    app.state
        .conversation_chars
        .update(|count| count + newly_visible);

    let (turn_id, effective_mode, provider_id, prompt, presentation) = {
        let guard = session.borrow();
        (
            guard.plan.turn_id,
            guard.plan.effective_mode,
            guard.plan.route.provider_id,
            guard.plan.safe_provider_prompt.clone(),
            guard.plan.lifecycle.response_presentation,
        )
    };
    // For write-intent prompts, a filler reply like "Hello." instead of execution feedback
    // gets a warning so the user is not silently misled.
    if effective_mode != Mode::Suggest && provider_id != ProviderId::CodexaNative {
        let hollow = detect_hollow_response(&prompt, &safe_response);
        if hollow.is_hollow {
            trace_live_run_diagnostics(app, &session, "completed");
            finish(
                app,
                cx,
                run_id,
                turn_id,
                RunStatus::Completed,
                RunResult {
                    response: Some(format_hollow_response(&hollow, Some(&safe_response), false)),
                    ..RunResult::default()
                },
            );
            return;
        }
    }

    // When the streamed text already shows the response, give nothing so the final event
    // keeps the rendered stream instead of flashing a re-render.
    let final_response = {
        let guard = session.borrow();
        choose_final_response(
            &guard.streamed_assistant_content,
            &safe_response,
            &guard.plan_section_content,
            presentation,
        )
    };
    trace_live_run_diagnostics(app, &session, "completed");
    finish(
        app,
        cx,
        run_id,
        turn_id,
        RunStatus::Completed,
        RunResult {
            message: None,
            response: final_response,
            persisted_response: Some(safe_response),
        },
    );
}

fn on_response(app: &mut App, cx: &mut Cx<App>, run_id: i64, response: String) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    // A completed response proves the model works on this connection.
    {
        let guard = session.borrow();
        app.state.selection_coordinator.validate(
            &guard.plan.model_connection,
            &guard.plan.route,
            Some(guard.plan.model_revision),
        );
    }
    profiler::mark("response_cb_start");
    let handle = Rc::clone(&session);
    poll_late_workspace_activity(app, cx, &session, move |app, cx| {
        // The late poll took time; the run may have ended meanwhile.
        if current_session(app, run_id).is_none() {
            return;
        }
        end_after_comparisons(app, cx, &handle, move |app, cx| {
            finalize_response(app, cx, run_id, &response);
        });
    });
}

fn on_error(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    message: &str,
    raw_output: Option<&str>,
    evidence: Option<&ProviderFailure>,
) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    app.state.rollover_response_chars = 0;
    let message = message.to_string();
    let raw_output = raw_output.map(str::to_string);
    let evidence = evidence.cloned();
    end_after_comparisons(app, cx, &session, move |app, cx| {
        fail_run(app, cx, run_id, message, raw_output, evidence);
    });
}

/// Ends the run with the provider's error.
fn fail_run(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    message: String,
    raw_output: Option<String>,
    evidence: Option<ProviderFailure>,
) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    let (route, turn_id, connection, revision) = {
        let guard = session.borrow();
        (
            guard.plan.route.clone(),
            guard.plan.turn_id,
            guard.plan.model_connection.clone(),
            guard.plan.model_revision,
        )
    };
    let described =
        describe_run_failure(&message, raw_output.as_deref(), evidence.as_ref(), &route);
    // The revision makes sure this error cannot reject a model the user has re-selected
    // since the run started.
    app.state.selection_coordinator.reject(
        &connection,
        &route.model_id,
        described.failure.clone(),
        Some(revision),
    );
    if described.codex_auth_failure {
        // Re-probe instead of assuming signed-out: a misclassified error must not block
        // every later run behind the auth gate.
        crate::app::models::use_model_catalog::refresh_auth_status(app, cx, false);
    }
    trace_live_run_diagnostics(app, &session, "failed");
    finish(
        app,
        cx,
        run_id,
        turn_id,
        RunStatus::Failed,
        RunResult {
            message: Some(described.failure_message),
            ..RunResult::default()
        },
    );
}

fn on_progress(app: &mut App, cx: &mut Cx<App>, run_id: i64, update: BackendProgressUpdate) {
    profiler::inc("progress_updates", 1.0);
    let safe_text = sanitize_terminal_output(&update.text);
    if safe_text.is_empty() || is_noise_line(&safe_text) {
        return;
    }
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    mark_external_cli_ready(app);
    let id = if js::trim(&update.id).is_empty() {
        let mut guard = session.borrow_mut();
        guard.legacy_progress_sequence += 1;
        format!("legacy-progress-{}", guard.legacy_progress_sequence)
    } else {
        update.id
    };
    enqueue_live_update(
        app,
        cx,
        &session,
        LiveRenderUpdate::Progress {
            update: BackendProgressUpdate {
                id,
                source: update.source,
                text: safe_text,
            },
        },
    );
}

/// Local and Codexa compact their own context window and report checkpoints. A checkpoint is
/// kept even when its run has ended: it belongs to the conversation, not to the run.
fn on_local_context_checkpoint(
    app: &mut App,
    route: &ProviderRoute,
    checkpoint: ConversationContextCheckpoint,
) {
    let owns_context = matches!(
        route.provider_id,
        ProviderId::Local | ProviderId::CodexaNative
    );
    let Some(current_record) = app
        .state
        .active_conversation
        .clone()
        .filter(|_| owns_context)
    else {
        return;
    };
    app.state.rollover_response_chars = checkpoint.response_chars_covered.unwrap_or(0);
    if let Some(window) = checkpoint.active_window_chars {
        app.state.conversation_chars.set(window);
    }
    let mut next = current_record;
    next.metadata.local_context_checkpoint = Some(checkpoint);
    save_conversation(
        app,
        next,
        SaveOptions {
            title: "Context checkpoint save failed",
            ..SaveOptions::default()
        },
    );
}

/// Remembers the provider CLI's own session id so the conversation can be resumed natively.
fn on_native_session(
    app: &mut App,
    cx: &mut Cx<App>,
    run_id: i64,
    reference: NativeSessionReference,
) {
    if app.state.active_conversation.is_none() || !current(app, run_id) {
        return;
    }
    if let Some(conversation) = app.state.active_conversation.as_mut() {
        let mut sessions: Vec<NativeSessionReference> = conversation
            .metadata
            .native_sessions
            .take()
            .unwrap_or_default()
            .into_iter()
            .filter(|previous| {
                previous.source != reference.source || previous.session_id != reference.session_id
            })
            .collect();
        sessions.push(reference);
        conversation.metadata.native_sessions = Some(sessions);
    }
    save_workbench(app, cx);
}

/// Tracks the Local harness session backing this conversation. A missing session clears it,
/// but only if it is still the session being reported.
fn on_local_harness_session(
    app: &mut App,
    run_id: i64,
    route: &ProviderRoute,
    session: Option<LocalHarnessSessionMetadata>,
    session_id: &str,
) {
    let Some(current_record) = app.state.active_conversation.clone() else {
        return;
    };
    if route.provider_id != ProviderId::Local || !current(app, run_id) {
        return;
    }
    if session.is_none()
        && current_record
            .metadata
            .local_harness_session
            .as_ref()
            .map(|held| held.session_id.as_str())
            != Some(session_id)
    {
        return;
    }
    let mut next = current_record;
    next.metadata.local_harness_session = session;
    save_conversation(
        app,
        next,
        SaveOptions {
            title: "Local chat save failed",
            remember_error: true,
            ..SaveOptions::default()
        },
    );
}

fn on_run_control(app: &mut App, cx: &mut Cx<App>, run_id: i64, control: ProviderRunControl) {
    if !current(app, run_id) {
        return;
    }
    app.state.process_stopped = latch_to_later(app, cx, &control.stopped);
    app.state.run_control = Some(control);
}

fn on_context_usage(
    app: &mut App,
    run_id: i64,
    route: &ProviderRoute,
    usage: &ProviderContextUsage,
) {
    let Some(session) = current_session(app, run_id) else {
        return;
    };
    let key = {
        let guard = session.borrow();
        build_usage_scope_key(
            route,
            guard
                .plan
                .provider_workspace_config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&route.provider_id)),
        )
    };
    app.services.registry.local_usage().record_context_usage(
        &key,
        usage,
        app.services.clock.now_ms(),
    );
    // A failed turn can report zero usage; keep the known conversation size.
    if usage.context_tokens > 0 {
        app.state.conversation_chars.set(usage.context_tokens * 4);
    }
}

// ─── Workspace preparation ───────────────────────────────────────────────────

fn release_workspace_lease(app: &mut App) {
    if let Some(mut lease) = app.state.workspace_lease.take() {
        let _ = lease.release();
    }
}

fn wanted(app: &App, session: &SharedSession) -> bool {
    let guard = session.borrow();
    !guard.provider_start_cancelled && current(app, guard.plan.run_id)
}

/// Ends the start: the process counts as stopped until the provider says otherwise.
fn end_startup(cx: &mut Cx<App>, session: &SharedSession) {
    let resolved = session.borrow().startup_resolved.clone();
    resolved.settle(cx, ());
}

/// Fails the run with an error that ended its start.
fn fail_startup(app: &mut App, cx: &mut Cx<App>, session: &SharedSession, message: String) {
    let (run_id, turn_id) = {
        let guard = session.borrow();
        (guard.plan.run_id, guard.plan.turn_id)
    };
    finish(
        app,
        cx,
        run_id,
        turn_id,
        RunStatus::Failed,
        RunResult {
            message: Some(message),
            ..RunResult::default()
        },
    );
}

/// Takes the workspace lease, captures the rewind checkpoint and starts the activity
/// tracker, then starts the provider. Every way out ends the start.
fn prepare_run_workspace(app: &mut App, cx: &mut Cx<App>, session: SharedSession) {
    let host = Arc::clone(&app.services.host);
    let root = app.services.workspace_root.clone();
    match acquire_ownership(&host, &root, "execution", &*app.services.clock) {
        Ok(lease) => app.state.workspace_lease = Some(lease),
        Err(error) => {
            let message = error.message().to_string();
            return workspace_busy(app, cx, &session, message);
        }
    }
    cx.spawn(
        "file-recovery-check",
        move || ubume_core::workspace::checkpoints::assert_file_recovery_ready(&host, &root, None),
        move |app, cx, ready| match ready {
            Err(message) => workspace_busy(app, cx, &session, message),
            Ok(()) => after_lease(app, cx, session),
        },
    );
}

fn workspace_busy(app: &mut App, cx: &mut Cx<App>, session: &SharedSession, message: String) {
    release_workspace_lease(app);
    app.append_event(Notice::Error, "Workspace busy", &message);
    fail_startup(app, cx, session, message);
    end_startup(cx, session);
}

fn after_lease(app: &mut App, cx: &mut Cx<App>, session: SharedSession) {
    if !wanted(app, &session) {
        release_workspace_lease(app);
        return end_startup(cx, &session);
    }
    let Some(conversation) = app.state.active_conversation.as_ref() else {
        return after_checkpoint(app, cx, session);
    };
    app.state.restored_file_boundary = None;
    let (run_id, turn_id, prompt) = {
        let guard = session.borrow();
        (
            guard.plan.run_id,
            guard.plan.turn_id,
            guard.plan.safe_display_prompt.clone(),
        )
    };
    let store = match ubume_core::workspace::checkpoints::CheckpointStore::new(
        &app.services.host,
        &app.services.workspace_root,
        &conversation.metadata.id,
        None,
    ) {
        Ok(store) => store.with_clock(Arc::clone(&app.services.clock)),
        Err(message) => {
            fail_startup(app, cx, &session, message);
            return end_startup(cx, &session);
        }
    };
    let store = Arc::new(store);
    let checkpoint = FileCheckpoint {
        id: run_id.to_string(),
        turn_id,
        // Messages before this turn; its user message is already appended.
        message_count: (conversation.messages.len() as u64).saturating_sub(1),
        prompt,
        before: FileBoundary {
            files: Default::default(),
            complete: false,
            skipped: Vec::new(),
        },
        after: None,
        recovery_invalidated: None,
    };
    app.state.checkpoints.push(checkpoint.clone());
    app.state.active_checkpoint = Some(ActiveCheckpoint {
        run_id,
        checkpoint,
        store: Arc::clone(&store),
    });
    let pending: Later<App, ()> = Later::new();
    app.state.pending_capture = pending.clone();
    cx.spawn(
        "checkpoint-capture",
        move || store.capture(),
        move |app, cx, captured| {
            match captured {
                Ok(boundary) => set_checkpoint_before(app, run_id, boundary),
                Err(message) => app.append_event(Notice::Error, "Checkpoint unavailable", &message),
            }
            pending.settle(cx, ());
            save_workbench(app, cx);
            after_checkpoint(app, cx, session);
        },
    );
}

fn set_checkpoint_before(app: &mut App, run_id: i64, boundary: FileBoundary) {
    let id = run_id.to_string();
    for checkpoint in app.state.checkpoints.iter_mut().filter(|c| c.id == id) {
        checkpoint.before = boundary.clone();
    }
    if let Some(active) = app
        .state
        .active_checkpoint
        .as_mut()
        .filter(|active| active.run_id == run_id)
    {
        active.checkpoint.before = boundary;
    }
}

fn after_checkpoint(app: &mut App, cx: &mut Cx<App>, session: SharedSession) {
    if !wanted(app, &session) {
        return end_startup(cx, &session);
    }
    // Capture the workspace state after the visible run has had a chance to render, so
    // first-prompt filesystem work cannot block initial progress.
    let tracks = {
        let guard = session.borrow();
        let provider_id = guard.plan.route.provider_id;
        (provider_id == ProviderId::Openai
            && guard.plan.runtime_for_turn.provider == "codex-subprocess")
            || provider_id == ProviderId::Local
    };
    if !tracks {
        return run_provider(app, cx, session);
    }
    let cache = Arc::clone(&session.borrow().workspace_content_cache);
    let root = app.services.workspace_root.clone();
    let flavor = app.services.host.flavor();
    // Off the application's thread so a large workspace cannot freeze the starting frame.
    cx.spawn(
        "workspace-baseline",
        move || {
            let mut cache = lock(&cache);
            capture_workspace_snapshot(&root, flavor, Some(&mut cache))
        },
        move |app, cx, baseline| {
            if !wanted(app, &session) {
                return end_startup(cx, &session);
            }
            start_activity_tracker(app, cx, &session, baseline);
            run_provider(app, cx, session);
        },
    );
}

fn start_activity_tracker(
    app: &mut App,
    cx: &mut Cx<App>,
    session: &SharedSession,
    baseline: WorkspaceSnapshot,
) {
    let (cache, run_id) = {
        let guard = session.borrow();
        (
            Arc::clone(&guard.workspace_content_cache),
            guard.plan.run_id,
        )
    };
    let mut options = WorkspaceActivityTrackerOptions::new(
        &app.services.workspace_root,
        app.services.host.flavor(),
    );
    options.initial_snapshot = Some(baseline.clone());
    options.content_cache = Some(cache);
    let poster = cx.poster();
    let watcher = WorkspaceActivityWatcher::start(
        options,
        Arc::clone(&app.services.clock),
        move |activity| {
            let poster = poster.clone();
            poster.post(move |app, cx| {
                let Some(session) = current_session(app, run_id) else {
                    return;
                };
                capture_file_activity(app, run_id, &activity);
                enqueue_live_update(app, cx, &session, LiveRenderUpdate::Activity { activity });
            });
        },
    );
    let mut guard = session.borrow_mut();
    guard.pre_run_snapshot = Some(baseline);
    guard.activity_tracker = Some(watcher);
}

// ─── Start and cleanup ───────────────────────────────────────────────────────

fn run_intent(intent: RunIntent) -> ProviderRunIntent {
    match intent {
        RunIntent::Normal => ProviderRunIntent::Normal,
        RunIntent::Plan => ProviderRunIntent::Plan,
        RunIntent::ApprovedExecution => ProviderRunIntent::ApprovedExecution,
    }
}

/// Hands the run to the provider.
fn run_provider(app: &mut App, cx: &mut Cx<App>, session: SharedSession) {
    profiler::mark("provider_run_start");
    let (run_id, route) = {
        let guard = session.borrow();
        (guard.plan.run_id, guard.plan.route.clone())
    };
    let owns_context = matches!(
        route.provider_id,
        ProviderId::Local | ProviderId::CodexaNative
    );
    let handlers: SharedRunHandlers = Arc::new(AppHandlers {
        poster: cx.poster(),
        run_id,
        route,
    });
    let (provider, prompt, options) = {
        let guard = session.borrow();
        let plan = &guard.plan;
        plan.sessions.set(app.state.active_conversation.as_ref());
        (
            Arc::clone(&plan.provider),
            plan.safe_provider_prompt.clone(),
            BackendRunOptions {
                runtime: plan.runtime_for_turn.clone(),
                workspace_root: app.services.workspace_root.clone(),
                project_instructions: plan.project_instructions.clone(),
                prompt_policy: None,
                run_intent: Some(run_intent(plan.lifecycle.run_intent)),
                approval_surface: Some(ApprovalSurface::Interactive),
                conversation_history: Some(plan.conversation_history.clone()),
                native_sessions: None,
                local_context_checkpoint: if owns_context {
                    app.state
                        .active_conversation
                        .as_ref()
                        .and_then(|record| record.metadata.local_context_checkpoint.clone())
                } else {
                    None
                },
                image_attachments: Some(plan.image_attachments.clone()),
            },
        )
    };
    match provider.run(&prompt, options, handlers) {
        Some(stop) => session.borrow_mut().stop_provider_run = Some(stop),
        None => {
            // A provider with nothing to run reports it here; the reference refuses before
            // this point.
            let message = format!(
                "{} is a planned provider placeholder. Use Ubume Core for runnable execution in v1.",
                provider.label()
            );
            app.append_event(Notice::Error, "Backend unavailable", &message);
            fail_startup(app, cx, &session, message);
        }
    }
    end_startup(cx, &session);
}

/// Waits for `work` on its own thread, but only as long as `signal` is not cancelled:
/// cancelling releases this run's wait without stopping the work, which other runs share.
fn wait_for_run_discovery(
    app: &mut App,
    cx: &mut Cx<App>,
    work: impl FnOnce() + Send + 'static,
    signal: &CancelToken,
    then: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
) {
    if signal.is_cancelled() {
        return cx.next_turn(then);
    }
    let released: Later<App, ()> = Later::new();
    let id = app.hooks.plan_flow.run.register_wake(released.clone());
    let poster = cx.poster();
    let listener = signal.on_cancel(move || poster.post(move |app, cx| wake(app, cx, id)));
    cx.spawn("claude-model-readiness", work, move |app, cx, ()| {
        wake(app, cx, id);
    });
    let signal = signal.clone();
    released.then(cx, move |app, cx, ()| {
        signal.remove(listener);
        then(app, cx);
    });
}

fn start_provider_run(app: &mut App, cx: &mut Cx<App>, session: SharedSession) {
    if !wanted(app, &session) {
        return end_startup(cx, &session);
    }
    let (route, run_id) = {
        let guard = session.borrow();
        (guard.plan.route.clone(), guard.plan.run_id)
    };
    if route.provider_id == ProviderId::Anthropic {
        // The composer can become usable before background discovery completes. Effort
        // validation must inspect the discovered descriptor, not the cold fallback.
        on_progress(
            app,
            cx,
            run_id,
            BackendProgressUpdate {
                id: "claude-model-readiness".to_string(),
                source: RunProgressSource::Stdout,
                text: "Checking Claude model capabilities.".to_string(),
            },
        );
        let registry = app.services.registry.clone();
        let context = CatalogContext {
            provider_config: session
                .borrow()
                .plan
                .provider_workspace_config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Anthropic))
                .cloned(),
            ..CatalogContext::new(&app.services.workspace_root)
        };
        let abort = session.borrow().startup_abort.clone();
        wait_for_run_discovery(
            app,
            cx,
            move || {
                let _ = registry.refresh_provider_models(ProviderId::Anthropic, context);
            },
            &abort,
            move |app, cx| {
                if !wanted(app, &session) {
                    return end_startup(cx, &session);
                }
                prepare_run_workspace(app, cx, session);
            },
        );
        return;
    }
    prepare_run_workspace(app, cx, session);
}

/// Starts a provider run (after the next drawn frame) and installs its cleanup.
pub fn start_provider_run_session(app: &mut App, cx: &mut Cx<App>, plan: ProviderRunPlan) {
    if bench_trace::stream_trace_enabled() {
        bench_trace::begin_stream_trace();
    }
    let run_id = plan.run_id;
    let is_plan_presentation =
        plan.lifecycle.response_presentation == Some(ResponsePresentation::Plan);
    let startup_resolved: Later<App, ()> = Later::new();
    let session: SharedSession = Rc::new(RefCell::new(RunSession {
        plan,
        is_plan_presentation,
        tool_output_budget: ToolOutputBudget::new(),
        streamed_assistant_content: String::new(),
        plan_section_content: String::new(),
        plan_seen_tool_ids: HashSet::new(),
        legacy_progress_sequence: 0,
        first_render_fired: false,
        final_answer_visible_fired: false,
        blocked_cleanup_failure_surfaced: false,
        pre_run_snapshot: None,
        workspace_content_cache: Arc::new(Mutex::new(WorkspaceContentCache::new())),
        final_workspace_poll_done: false,
        activity_tracker: None,
        stop_provider_run: None,
        scheduled_start: None,
        provider_start_cancelled: false,
        startup_abort: CancelToken::new(),
        startup_began: false,
        startup_resolved: startup_resolved.clone(),
        scheduler: LiveRenderScheduler::new(LIVE_UPDATE_FLUSH_MS, PROGRESS_ONLY_FLUSH_MS),
        scheduler_timer: None,
        observed_tools: IndexMap::new(),
        comparisons: Comparisons::default(),
    }));
    app.hooks.plan_flow.run.session = Some(Rc::clone(&session));

    // Until the provider reports its own run control, "stopped" means "startup finished" (or
    // never began).
    app.state.process_stopped = startup_resolved;
    app.state.run_control = None;

    let flusher = Rc::clone(&session);
    app.state.final_flush = Some(FinalFlush {
        run_id,
        flush: Box::new(move |app, cx| {
            flush_live_updates(app, cx, &flusher);
        }),
    });

    schedule_start(cx, &session);

    let cleaner = Rc::clone(&session);
    app.state.cleanup = Some(Box::new(move |app, cx| cleanup(app, cx, &cleaner)));
}

/// Starts the provider once the frame that shows the run has been drawn.
fn schedule_start(cx: &mut Cx<App>, session: &SharedSession) {
    let session = Rc::clone(session);
    cx.next_turn(move |_, cx| {
        if session.borrow().provider_start_cancelled {
            return;
        }
        let timed = Rc::clone(&session);
        let timer = cx.set_timeout(Duration::ZERO, move |app, cx| {
            {
                let mut guard = timed.borrow_mut();
                guard.scheduled_start = None;
                if guard.provider_start_cancelled {
                    return;
                }
                guard.startup_began = true;
            }
            start_provider_run(app, cx, timed);
        });
        session.borrow_mut().scheduled_start = Some(timer);
    });
}

fn cleanup(app: &mut App, cx: &mut Cx<App>, session: &SharedSession) {
    let (run_id, timer, began, abort) = {
        let mut guard = session.borrow_mut();
        guard.provider_start_cancelled = true;
        (
            guard.plan.run_id,
            guard.scheduled_start.take(),
            guard.startup_began,
            guard.startup_abort.clone(),
        )
    };
    abort.cancel();
    if let Some(timer) = timer {
        cx.clear_timer(timer);
    }
    if !began {
        end_startup(cx, session);
    }
    app.state.stopping = app.state.process_stopped.clone();
    flush_live_updates(app, cx, session);
    // One final poll before stopping the tracker captures any last-moment file changes that
    // were in flight. Its changes are written only while the run is still current, which a
    // run ended by `finalize_prompt_run` no longer is, so it is read only then.
    let baseline = {
        let guard = session.borrow();
        (guard.activity_tracker.is_some() && !guard.final_workspace_poll_done)
            .then(|| guard.pre_run_snapshot.clone())
            .flatten()
    };
    if let Some(baseline) = baseline
        && current(app, run_id)
    {
        let cache = Arc::clone(&session.borrow().workspace_content_cache);
        let snapshot = {
            let mut cache = lock(&cache);
            capture_workspace_snapshot(
                &app.services.workspace_root,
                app.services.host.flavor(),
                Some(&mut cache),
            )
        };
        let last = diff_workspace_snapshots(&baseline, &snapshot, app.services.clock.now_ms());
        if !last.is_empty() {
            record(app, "RUN_APPEND_ACTIVITY", || {
                ubume_json::to_value(&last).unwrap_or(Value::Null)
            });
            app.dispatch(SessionAction::RunAppendActivity {
                run_id,
                activity: last,
            });
        }
    }
    let (tracker, stop, scheduler_timer) = {
        let mut guard = session.borrow_mut();
        guard.scheduler.cancel();
        guard.comparisons.queue.clear();
        (
            guard.activity_tracker.take(),
            guard.stop_provider_run.take(),
            guard.scheduler_timer.take(),
        )
    };
    if let Some(timer) = scheduler_timer {
        cx.clear_timer(timer);
    }
    if let Some(mut tracker) = tracker {
        // Stopping waits for a scan in progress, which must not hold the application up.
        let _ = std::thread::Builder::new()
            .name("ubume-activity-stop".to_string())
            .spawn(move || tracker.stop());
    }
    if let Some(stop) = stop {
        stop.cancel();
    }
}
