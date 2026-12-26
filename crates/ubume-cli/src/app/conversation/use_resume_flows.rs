//! Port of `src/app/conversation/useResumeFlows.ts`: switching conversations. The `/resume`
//! picker, resuming a saved Ubume chat, importing or natively resuming another tool's session,
//! and starting Ubume again in a chat's original workspace.
//!
//! Every switch follows the same safety rules:
//! - It refuses to start while a run, a submission or another switch is active.
//! - It sets `recovery` for its duration, so queued prompts, quits and new runs wait until the
//!   switch has finished ([`finish_recovery`]).
//! - It saves the current chat first and gives up if that failed, so a switch can never lose
//!   unsaved work.
//!
//! [`resume_conversation`] replaces the transcript atomically with the clear-frame boundary
//! ([`App::begin_transcript_replacement`]) so the logo and the old transcript are not printed
//! twice.
//!
//! The reference's awaits are cuts here: after each one the switch asks whether it is still
//! the current one (`ResumeSwitch::is_current`), and a late answer of one that was canceled
//! or overtaken only gives up what it held. The reference also asks whether the application is
//! still mounted; the application's loop does not run a continuation after it has ended.
//! Leases are given up on every way out.

use std::sync::Arc;

use indexmap::IndexMap;
use ubume_core::external_sessions::index::{
    ExternalResumeLaunchResult, ExternalSessionExecutablePaths, ResumeLaunchOptions,
    build_external_resume_launch, external_provider_id, list_external_sessions,
    read_external_transcript,
};
use ubume_core::external_sessions::store_io::ExternalSessionContext;
use ubume_core::external_sessions::types::{
    ExternalSessionOptions, ExternalSessionScope, ExternalSessionSummary, ExternalTranscript,
    external_source_label,
};
use ubume_core::node_error::path_error_message;
use ubume_core::provider_launcher::launcher::{
    CliSpawner, LaunchCliOptions, ProviderLaunchResult, ProviderLaunchSpec, command_exists_on_path,
    launch_cli_command,
};
use ubume_core::provider_launcher::provider_identity::resolve_provider_identity;
use ubume_core::provider_launcher::registry::{find_provider, is_known_provider_id};
use ubume_core::provider_launcher::types::{
    ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use ubume_core::provider_runtime::local::LocalCheckOptions;
use ubume_core::providers::types::{BackendProvider, ToolApprovalDecision, ToolApprovalResult};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::plan_flow::create_initial_plan_flow_state;
use ubume_core::session::relocate_conversation::{RelocateOptions, relocate_conversation};
use ubume_core::session::restore_conversation::hydrate_conversation_events;
use ubume_core::session::resume_transition::{ResumeSwitch, ResumeTransition};
use ubume_core::session::session_catalog::{
    RelaunchResume, SavedRouteAssessment, SessionCatalogOptions, SessionCatalogResult, SessionRef,
    SessionScope, SessionSummary, UbumeSessionRef, assess_saved_route,
    create_session_workspace_relaunch, import_native_conversation, list_session_catalog,
    read_owned_conversation, session_is_in_workspace,
};
use ubume_core::session::session_continuation::describe_continuation;
use ubume_core::session::types::{Screen, TimelineEvent};
use ubume_core::session::workbench_snapshot::WorkbenchSnapshot;
use ubume_core::workspace::checkpoints::CheckpointStore;
use ubume_core::workspace::conversation_store::{
    ConversationMetadata, ConversationRecord, ConversationStore, ConversationStoreOptions,
    PreparedLease,
};
use ubume_core::workspace::launch_context::WorkspaceRelaunchPlan;
use ubume_core::workspace::ownership::acquire_ownership;
use ubume_core::workspace::workspace_handoff::WorkspaceHandoff;
use ubume_core::workspace::workspace_root::{
    normalize_workspace_root, same_folder, strip_verbatim_prefix,
};
use ubume_json::Tri;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::resume_picker_rows::ExternalListScope;

use super::conversation_metadata::{
    conversation_char_count, interrupted_run_message, prompt_history_from_messages,
};
use super::conversation_persistence::{
    close_harness_after_stopping, finish_recovery, restore_conversation_scratch_state,
};
use super::use_active_conversation::save_active_conversation;
use crate::app::{App, Notice};
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

/// Names `resumeConversation` in the render diagnostics.
const RESUME_SOURCE: &str = "src/app/conversation/useResumeFlows.ts:resumeConversation";

/// How a switch ends: nothing went wrong, or a switch could not even begin.
type Outcome = Later<App, Result<(), String>>;

/// The providers' settings as the configuration held them.
type SavedProviders = Option<IndexMap<ProviderId, ProviderWorkspaceOverride>>;

/// What only this module remembers: what its effects last ran for, and work under way.
#[derive(Default)]
pub struct ResumeFlowsHook {
    /// Guards the switch of one conversation for another.
    transition: ResumeTransition,
    /// The folder a saved conversation would be copied to, and the conversation, once the user
    /// has named one and has yet to confirm.
    relocation: Option<(String, SessionSummary)>,
    /// The providers' settings when the application first drew. Opening a session in its own
    /// tool reads them from there, as the reference's callback does.
    first_providers: Option<SavedProviders>,
    startup: Effect<()>,
}

impl ResumeFlowsHook {
    /// Makes the changes to its own drawn state count. Returns whether anything changed.
    pub fn commit(&mut self) -> bool {
        false
    }
}

/// Runs the effects that are due, in the order the reference declares them: the one that
/// resumes what `--resume` and `--import` ask for, once.
pub fn effects(app: &mut App, cx: &mut Cx<App>) {
    if app.hooks.resume_flows.first_providers.is_none() {
        let providers = app.state.provider_workspace_config.get().providers.clone();
        app.hooks.resume_flows.first_providers = Some(providers);
    }
    if app.hooks.resume_flows.startup.due(()) {
        resume_at_startup(app, cx);
    }
}

// ─── Shared guards ───────────────────────────────────────────────────────────────────────

/// A run, a prompt submission, or another conversation switch is in progress.
fn operation_active(app: &App) -> bool {
    app.state.active_run_id.is_some() || app.state.submission || app.state.recovery
}

/// Saves the current chat; fails if it (or an earlier save) failed.
fn save_current_chat_or_throw(app: &mut App) -> Result<(), String> {
    save_active_conversation(app);
    match &app.state.last_save_error {
        Some(error) => Err(format!("Current chat could not be saved: {error}")),
        None => Ok(()),
    }
}

fn is_directory(folder: &str) -> bool {
    std::fs::metadata(folder).is_ok_and(|metadata| metadata.is_dir())
}

/// Decides whether a resumed chat can keep running on the route it was saved with. An
/// embedded test provider accepts any route.
fn assess_resumed_route(
    app: &App,
    metadata: &ConversationMetadata,
    provider_override: Option<&Arc<dyn BackendProvider>>,
    config: &ProviderWorkspaceConfig,
) -> SavedRouteAssessment {
    let services = &app.services;
    let saved_provider = resolve_provider_identity(
        metadata.provider_id.as_deref(),
        metadata.backend_kind.as_deref(),
        false,
    );
    let route_provider = saved_provider
        .as_deref()
        .filter(|id| is_known_provider_id(id))
        .and_then(ProviderId::from_id);
    let discovery = match route_provider {
        Some(ProviderId::Local) => {
            let local = config
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Local))
                .cloned();
            Some(services.registry.local().discover_local_models(
                &local.map_or(Tri::Absent, Tri::Value),
                metadata.local_backend,
            ))
        }
        Some(provider) => Some(
            services
                .registry
                .discover_provider_models(provider, None)
                .into_result(),
        ),
        None => None,
    };
    let provider_enabled = route_provider.is_none_or(|provider| {
        config
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&provider))
            .and_then(|settings| settings.enabled)
            != Some(false)
    });
    assess_saved_route(
        &services.host,
        metadata,
        if provider_override.is_some() {
            None
        } else {
            discovery.as_ref()
        },
        provider_override.is_some() || provider_enabled,
    )
}

// ─── Resume picker and viewers ───────────────────────────────────────────────────────────

/// Opens the list of saved conversations.
pub fn open_resume_picker(app: &mut App, _cx: &mut Cx<App>) {
    if app.busy() || operation_active(app) {
        app.append_event(
            Notice::System,
            "Resume unavailable",
            "Finish the active run before switching conversations.",
        );
        return;
    }
    save_active_conversation(app);
    let listed = app.state.conversation_store.list();
    app.state.resume_conversations.replace(listed);
    app.state.catalog_lists.clear();
    app.state.resume_picker_position = None;
    app.state.screen.set(Screen::ResumePicker);
}

/// Lists the sessions of one tab of the picker. Requests while it is being listed share the
/// answer.
pub fn load_resume_sessions(
    app: &mut App,
    cx: &mut Cx<App>,
    scope: ExternalListScope,
) -> Later<App, Arc<SessionCatalogResult>> {
    if let Some(pending) = app.state.catalog_lists.get(&scope) {
        return pending.clone();
    }
    let host = Arc::clone(&app.services.host);
    let root = app.services.workspace_root.clone();
    let catalog_scope = match scope {
        ExternalListScope::Workspace => SessionScope::Workspace,
        ExternalListScope::All => SessionScope::All,
    };
    let pending = cx.later("session-catalog", move || {
        Arc::new(list_session_catalog(
            &host,
            &root,
            catalog_scope,
            &SessionCatalogOptions::default(),
        ))
    });
    app.state.catalog_lists.insert(scope, pending.clone());
    pending
}

/// Shows a session another tool saved.
pub fn open_external_session(app: &mut App, _cx: &mut Cx<App>, session: ExternalSessionSummary) {
    app.state.external_viewer_session.replace(Some(session));
    app.state.screen.set(Screen::ExternalSessionViewer);
}

/// Reads the session of another tool that is being shown.
pub fn load_external_transcript(
    app: &mut App,
    cx: &mut Cx<App>,
) -> Later<App, Result<Arc<ExternalTranscript>, String>> {
    let Some(session) = app.state.external_viewer_session.get().clone() else {
        return Later::settled(Err("No session selected.".to_string()));
    };
    let host = Arc::clone(&app.services.host);
    cx.later("external-transcript", move || {
        let options = ExternalSessionOptions::default();
        read_external_transcript(&session, &ExternalSessionContext::new(&host, &options))
            .map(Arc::new)
    })
}

/// Goes back from a session to the list it was opened from.
pub fn return_to_resume_picker(app: &mut App, _cx: &mut Cx<App>) {
    app.hooks.resume_flows.transition.cancel();
    app.hooks.resume_flows.relocation = None;
    app.state.relocation_target.set(None);
    app.state.relocation_error.set(None);
    app.state.external_viewer_session.set(None);
    app.state.saved_viewer_session.set(None);
    app.state.screen.set(Screen::ResumePicker);
}

/// Stops waiting for a conversation that is being opened.
pub fn cancel_resume(app: &mut App, _cx: &mut Cx<App>) {
    app.hooks.resume_flows.transition.cancel();
    app.state.screen.set(Screen::Main);
}

/// Leaves the question where a saved conversation's folder is now.
pub fn cancel_relocation(app: &mut App, _cx: &mut Cx<App>) {
    app.hooks.resume_flows.relocation = None;
    app.state.relocation_target.set(None);
    app.state.relocation_error.set(None);
    app.state.screen.set(Screen::SavedSessionViewer);
}

// ─── Leaving Ubume: another workspace, or another tool ───────────────────────────────────

/// What a relaunch resumes in the new session.
#[derive(Debug, Clone)]
enum RelaunchTarget {
    Conversation(String),
    Native { source: String, session_id: String },
}

/// Starts the application again in another folder.
pub fn handle_workspace_relaunch(app: &mut App, cx: &mut Cx<App>, target: &str) {
    relaunch_saved_session(app, cx, target, None);
}

/// Starts Ubume again in `target` to resume a chat saved there, then ends this instance.
/// `src/start.rs` starts the new session after the terminal is
/// given back.
fn relaunch_saved_session(
    app: &mut App,
    cx: &mut Cx<App>,
    target: &str,
    resume: Option<RelaunchTarget>,
) -> Later<App, ()> {
    if operation_active(app) {
        app.append_event(
            Notice::System,
            "Resume unavailable",
            "Stop the active operation before switching workspaces.",
        );
        return Later::settled(());
    }
    let resume_ref = resume.as_ref().map(|resume| match resume {
        RelaunchTarget::Conversation(id) => RelaunchResume::Conversation(id),
        RelaunchTarget::Native { source, session_id } => {
            RelaunchResume::Native { source, session_id }
        }
    });
    let prepared = create_session_workspace_relaunch(
        target,
        &app.services.launch_context,
        resume_ref,
        &app.services.host,
    );
    let plan = match prepared {
        Ok(plan) => plan,
        Err(message) => {
            app.append_event(Notice::Error, "Workspace unavailable", &message);
            app.state.screen.set(Screen::Main);
            return Later::settled(());
        }
    };
    app.state.recovery = true;
    let done = Later::new();
    let finished = done.clone();
    let stopping = app.state.stopping.clone();
    // With nothing to wait for, all of it happens before the next frame.
    if stopping.value().is_some() {
        relaunch_save(app, cx, plan, finished);
    } else {
        stopping.then(cx, move |app, cx, ()| {
            relaunch_save(app, cx, plan, finished)
        });
    }
    done
}

fn relaunch_save(
    app: &mut App,
    cx: &mut Cx<App>,
    plan: WorkspaceRelaunchPlan,
    done: Later<App, ()>,
) {
    if let Err(message) = save_current_chat_or_throw(app) {
        return relaunch_failed(app, cx, &message, done);
    }
    let harness = app
        .state
        .active_conversation
        .as_ref()
        .and_then(|conversation| conversation.metadata.local_harness_session.as_ref())
        .map(|session| session.session_id.clone())
        .filter(|id| !id.is_empty());
    let Some(session) = harness else {
        return relaunch_leave(app, cx, plan, done);
    };
    let runtime = Arc::clone(app.services.registry.local_harness());
    cx.spawn(
        "local-harness-close",
        move || {
            runtime
                .close_local_harness_session(Some(&session))
                .map_err(|error| error.message)
        },
        move |app, cx, closed| match closed {
            Ok(()) => relaunch_leave(app, cx, plan, done),
            Err(message) => relaunch_failed(app, cx, &message, done),
        },
    );
}

/// Gives up the conversation's lock and the workspace's lease, adds the notice and ends the
/// application with the plan for the new session. The notice is never seen: the reference
/// leaves before its next frame, so the last screen still holds the command.
fn relaunch_leave(
    app: &mut App,
    cx: &mut Cx<App>,
    plan: WorkspaceRelaunchPlan,
    done: Later<App, ()>,
) {
    if let Err(message) = release_for_relaunch(app) {
        return relaunch_failed(app, cx, &message, done);
    }
    app.state.screen.set(Screen::Main);
    app.append_event(
        Notice::System,
        "Opening saved workspace",
        &plan.target_workspace_root,
    );
    let return_resume_id = app
        .state
        .active_conversation
        .as_ref()
        .map(|conversation| conversation.metadata.id.clone());
    app.handoff = Some(WorkspaceHandoff {
        plan,
        return_resume_id,
    });
    cx.exit_undrawn(0);
    done.settle(cx, ());
}

fn release_for_relaunch(app: &mut App) -> Result<(), String> {
    app.state.conversation_store.release()?;
    if let Some(mut lease) = app.state.workspace_lease.take() {
        lease.release()?;
    }
    Ok(())
}

fn relaunch_failed(app: &mut App, cx: &mut Cx<App>, message: &str, done: Later<App, ()>) {
    app.state.recovery = false;
    app.append_event(Notice::Error, "Workspace resume failed", message);
    app.state.screen.set(Screen::Main);
    done.settle(cx, ());
}

/// Continues a session in the tool that saved it: Ubume gives up the terminal and takes it
/// back when the tool exits.
pub fn resume_external_session_native(
    app: &mut App,
    cx: &mut Cx<App>,
    session: ExternalSessionSummary,
) {
    if app.busy() || operation_active(app) {
        app.append_event(
            Notice::System,
            "Resume unavailable",
            "Finish the active run before opening another CLI.",
        );
        return;
    }
    // Leave the overlay first: its alternate screen is exited inside the next frame write,
    // which must land before the tool owns the terminal.
    app.state.external_viewer_session.set(None);
    app.state.screen.set(Screen::Main);
    app.state.recovery = true;
    let label = external_source_label(session.source);
    cx.next_turn(move |app, cx| {
        if let Err(message) = save_current_chat_or_throw(app) {
            return native_failed(app, cx, label, &message);
        }
        let providers = app
            .hooks
            .resume_flows
            .first_providers
            .clone()
            .unwrap_or_default();
        let paths = |pick: fn(&ProviderWorkspaceOverride) -> Option<String>, id: ProviderId| {
            providers
                .as_ref()
                .and_then(|providers| providers.get(&id))
                .and_then(pick)
        };
        let configured = ExternalSessionExecutablePaths {
            claude: paths(
                |settings| settings.claude_command_path.clone(),
                ProviderId::Anthropic,
            ),
            codex: paths(
                |settings| settings.codex_command_path.clone(),
                ProviderId::Openai,
            ),
            antigravity: paths(
                |settings| settings.antigravity_command_path.clone(),
                ProviderId::Google,
            ),
        };
        let host = Arc::clone(&app.services.host);
        let fallback_cwd = app.services.workspace_root.clone();
        let summary = session.clone();
        cx.spawn(
            "external-resume-launch",
            move || {
                build_external_resume_launch(
                    &summary,
                    &ResumeLaunchOptions {
                        fallback_cwd,
                        configured_paths: configured,
                        ..ResumeLaunchOptions::default()
                    },
                    &host,
                )
            },
            move |app, cx, prepared| match prepared {
                Err(message) => native_failed(app, cx, label, &message),
                Ok(ExternalResumeLaunchResult::Refused { message }) => {
                    app.append_event(
                        Notice::Error,
                        &format!("{label} resume unavailable"),
                        &message,
                    );
                    finish_recovery(app, cx);
                }
                Ok(ExternalResumeLaunchResult::Launch(launch)) => {
                    hand_over_to_tool(app, cx, label, &session, launch);
                }
            },
        );
    });
}

fn native_failed(app: &mut App, cx: &mut Cx<App>, label: &str, message: &str) {
    app.append_event(Notice::Error, &format!("{label} resume failed"), message);
    finish_recovery(app, cx);
}

/// The tool starts on a line of its own, with mouse reporting off (the terminal does that
/// when it is lent), and Ubume goes on when it exits.
fn hand_over_to_tool(
    app: &mut App,
    cx: &mut Cx<App>,
    label: &'static str,
    session: &ExternalSessionSummary,
    launch: ubume_core::external_sessions::index::ExternalResumeLaunch,
) {
    app.append_event(
        Notice::System,
        "Resume in native CLI",
        &format!(
            "Suspending Ubume and resuming \"{}\" in {label} ({}). Ubume will resume when {label} exits.",
            session.title, launch.cwd
        ),
    );
    let host = Arc::clone(&app.services.host);
    let seams = app.hooks.provider_route.seams.clone();
    let spec = ProviderLaunchSpec {
        executable: launch.executable,
        args: launch.args,
        cwd: launch.cwd,
    };
    let name = launch.display_name;
    // The tool starts on a line of its own. The reference writes that line only once the
    // executable is known to exist (its `beforeLaunch` hook runs after that check), so a
    // missing tool leaves the screen as it was.
    let available = match seams.command_exists.as_deref() {
        Some(exists) => exists(&spec.executable),
        None => command_exists_on_path(
            &spec.executable,
            &host,
            &ubume_core::process::process_validation::RealFiles,
        ),
    };
    if available {
        let _ = cx.terminal.write("\n");
    }
    let lent = cx.lend_terminal(
        "native-cli",
        move || {
            launch_cli_command(
                &name,
                &spec,
                LaunchCliOptions {
                    spawn: seams
                        .spawner
                        .as_deref()
                        .map(|spawner| spawner as &dyn CliSpawner),
                    command_exists: seams
                        .command_exists
                        .as_deref()
                        .map(|exists| exists as &dyn Fn(&str) -> bool),
                    ..LaunchCliOptions::default()
                },
                &host,
            )
        },
        move |app, cx, result: ProviderLaunchResult| {
            if matches!(result, ProviderLaunchResult::Completed { .. }) {
                app.append_event(Notice::System, "Resume in native CLI", result.message());
            } else {
                app.append_event(
                    Notice::Error,
                    &format!("{label} resume failed"),
                    result.message(),
                );
            }
            finish_recovery(app, cx);
        },
    );
    if let Err(error) = lent {
        let message = error.to_string();
        native_failed(app, cx, label, &message);
    }
}

// ─── Resuming a saved Ubume chat ─────────────────────────────────────────────────────────

/// Forgets everything about the previous chat's run so the resumed one starts clean.
fn reset_run_state_for_resume(app: &mut App) {
    let state = &mut app.state;
    state.pipeline_generation = state.pipeline_generation.wrapping_add(1);
    state.run_control = None;
    state.active_run_capture = None;
    state.active_run_lifecycle = None;
    state.active_run_timing = None;
    state.active_turn_id = None;
    if let Some(resolve) = state.tool_approval_resolver.take() {
        resolve(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
    }
    state.tool_approval.set(None);
}

/// Why a switch stops before its end.
enum Stop {
    /// It was canceled or overtaken: nothing to say.
    Stale,
    /// Something went wrong, to be reported if the switch is still the current one.
    Failed(String),
}

type Step<T> = Result<T, Stop>;

fn failed<T>(message: impl Into<String>) -> Step<T> {
    Err(Stop::Failed(message.into()))
}

/// What a switch carries from await to await.
struct ResumeJob {
    id: String,
    reference: Option<UbumeSessionRef>,
    operation: ResumeSwitch,
    lease: Option<PreparedLease>,
    done: Outcome,
}

impl ResumeJob {
    /// Fails quietly when the switch was canceled or overtaken.
    fn check(&self) -> Step<()> {
        if self.operation.is_current() {
            Ok(())
        } else {
            Err(Stop::Stale)
        }
    }
}

/// The conversation as the switch will show it.
struct Prepared {
    resumed: ConversationRecord,
    loaded_chars: u64,
    saved: Option<WorkbenchSnapshot>,
    events: Vec<TimelineEvent>,
}

/// Replaces the conversation on screen with a saved one. Known once it is restored or
/// refused.
pub fn resume_conversation(app: &mut App, cx: &mut Cx<App>, id: &str) -> Later<App, ()> {
    let outcome = resume_inner(app, cx, id.to_string(), None);
    outcome.map(cx, |app, _, result| {
        if let Err(message) = result {
            app.append_event(Notice::Error, "Resume failed", &message);
        }
    })
}

/// Resumes saved conversation `id` in this workspace: locks it, swaps the transcript and
/// composer state, recovers any interrupted file restore, and decides whether its saved route
/// can still be used. Fails only when no switch could begin.
fn resume_inner(
    app: &mut App,
    cx: &mut Cx<App>,
    id: String,
    reference: Option<UbumeSessionRef>,
) -> Outcome {
    if operation_active(app) {
        app.append_event(
            Notice::System,
            "Resume unavailable",
            "Stop the active operation before switching sessions.",
        );
        return Later::settled(Ok(()));
    }
    let operation = match app.hooks.resume_flows.transition.begin() {
        Ok(operation) => operation,
        Err(message) => return Later::settled(Err(message)),
    };
    app.state.recovery = true;
    app.state.resume_loading.set(true);
    app.state.screen.set(Screen::ResumePicker);
    let done: Outcome = Later::new();
    let job = ResumeJob {
        id,
        reference,
        operation,
        lease: None,
        done: done.clone(),
    };
    let stopping = app.state.stopping.clone();
    stopping.then(cx, move |app, cx, ()| step_load(app, cx, job));
    done
}

/// What ends every switch, whatever way it ended: the lease taken for the target is given up
/// unless it was committed, and the guards are released.
fn conclude(app: &mut App, cx: &mut Cx<App>, mut job: ResumeJob, result: Step<()>) {
    if let Err(Stop::Failed(message)) = result
        && job.operation.is_current()
    {
        app.append_event(Notice::Error, "Resume failed", &message);
        app.state.screen.set(Screen::Main);
    }
    if let Some(lease) = job.lease.as_mut() {
        let _ = lease.release();
    }
    job.operation.finish();
    app.state.resume_loading.set(false);
    finish_recovery(app, cx);
    job.done.settle(cx, Ok(()));
}

/// Loads the conversation: from its own folder, or by the id it was listed under.
fn step_load(app: &mut App, cx: &mut Cx<App>, mut job: ResumeJob) {
    let loaded: Step<Option<ConversationRecord>> = (|| {
        job.check()?;
        save_current_chat_or_throw(app).or_else(failed)?;
        let lease = app.state.conversation_store.prepare_lease(&job.id);
        job.lease = Some(lease.map_err(|error| Stop::Failed(error.message().to_string()))?);
        match &job.reference {
            Some(reference) => read_owned_conversation(&app.services.host, reference)
                .map(Some)
                .or_else(failed),
            None => Ok(app.state.conversation_store.load(&job.id)),
        }
    })();
    match loaded {
        Err(stop) => conclude(app, cx, job, Err(stop)),
        Ok(Some(loaded)) => step_prepare(app, cx, job, loaded),
        Ok(None) => {
            let host = Arc::clone(&app.services.host);
            let root = app.services.workspace_root.clone();
            cx.spawn(
                "session-catalog",
                move || {
                    list_session_catalog(
                        &host,
                        &root,
                        SessionScope::Workspace,
                        &SessionCatalogOptions {
                            sources: Some(Vec::new()),
                            ..SessionCatalogOptions::default()
                        },
                    )
                },
                move |app, cx, catalog| step_alias(app, cx, job, catalog),
            );
        }
    }
}

/// A conversation listed under another id: the catalog knows where it is saved.
fn step_alias(app: &mut App, cx: &mut Cx<App>, job: ResumeJob, catalog: SessionCatalogResult) {
    let alias = catalog
        .sessions
        .iter()
        .find_map(|entry| match &entry.session_ref {
            SessionRef::Ubume(reference) if reference.conversation_id == job.id => Some(reference),
            _ => None,
        });
    let loaded: Step<ConversationRecord> = (|| {
        let loaded = match alias {
            Some(reference) => {
                Some(read_owned_conversation(&app.services.host, reference).or_else(failed)?)
            }
            None => None,
        };
        job.check()?;
        loaded.map_or_else(|| failed("That conversation could not be loaded."), Ok)
    })();
    match loaded {
        Ok(loaded) => step_prepare(app, cx, job, loaded),
        Err(stop) => conclude(app, cx, job, Err(stop)),
    }
}

fn step_prepare(app: &mut App, cx: &mut Cx<App>, job: ResumeJob, loaded: ConversationRecord) {
    let saved = loaded.session.clone();
    let interrupted = saved
        .as_ref()
        .and_then(|saved| interrupted_run_message(&saved.events, &loaded.messages));
    let resumed = match interrupted {
        Some(message) => {
            let mut resumed = loaded.clone();
            resumed.messages.push(message);
            resumed
        }
        None => loaded.clone(),
    };
    let events = hydrate_conversation_events(&resumed, &app.services.ids, &*app.services.clock);
    app.services.ids.advance_ids_past(&events);
    let prepared = Prepared {
        loaded_chars: conversation_char_count(&loaded.messages),
        resumed,
        saved,
        events,
    };
    let metadata = &prepared.resumed.metadata;
    let local = app.services.provider_override.is_none()
        && resolve_provider_identity(
            metadata.provider_id.as_deref(),
            metadata.backend_kind.as_deref(),
            false,
        )
        .as_deref()
            == Some("local")
        && metadata.local_backend.is_some();
    if !local {
        return step_recover(app, cx, job, prepared);
    }
    // A cold Local server is checked first, so that the saved route is judged on what it
    // offers now.
    let registry = app.services.registry.clone();
    let options = LocalCheckOptions {
        override_config: app
            .state
            .provider_workspace_config
            .get()
            .providers
            .as_ref()
            .and_then(|providers| providers.get(&ProviderId::Local))
            .cloned(),
        local_backend: metadata.local_backend,
        ..LocalCheckOptions::default()
    };
    cx.spawn(
        "local-validation",
        move || {
            let _ = registry
                .local()
                .validate_local_provider(&options, true, None);
        },
        move |app, cx, ()| match job.check() {
            Ok(()) => step_recover(app, cx, job, prepared),
            Err(stop) => conclude(app, cx, job, Err(stop)),
        },
    );
}

/// Recovers a file restore that was interrupted. It may fail or yield; the active chat is not
/// replaced until it succeeds.
fn step_recover(app: &mut App, cx: &mut Cx<App>, job: ResumeJob, prepared: Prepared) {
    let provider_override = app.services.provider_override.clone();
    let assessment = assess_resumed_route(
        app,
        &prepared.resumed.metadata,
        provider_override.as_ref(),
        app.state.provider_workspace_config.get(),
    );
    let host = Arc::clone(&app.services.host);
    let workspace = app.services.workspace_root.clone();
    let execution = acquire_ownership(&host, &workspace, "execution", &*app.services.clock);
    let mut execution = match execution {
        Ok(lease) => lease,
        Err(error) => return conclude(app, cx, job, failed(error.message())),
    };
    let id = job.id.clone();
    cx.spawn(
        "checkpoint-recover",
        move || {
            let recovered = CheckpointStore::new(&host, &workspace, &id, None)
                .and_then(|store| store.recover());
            let _ = execution.release();
            recovered
        },
        move |app, cx, recovered| {
            let step = match recovered {
                Err(message) => failed(message),
                Ok(recovered) => job.check().map(|()| recovered),
            };
            match step {
                Ok(recovered) => step_commit(app, cx, job, prepared, assessment, recovered),
                Err(stop) => conclude(app, cx, job, Err(stop)),
            }
        },
    );
}

/// The switch takes over: from here nothing can cancel it.
fn step_commit(
    app: &mut App,
    cx: &mut Cx<App>,
    mut job: ResumeJob,
    prepared: Prepared,
    assessment: SavedRouteAssessment,
    recovered: bool,
) {
    let outcome: Step<()> = (|| {
        job.operation.commit(false).or_else(failed)?;
        if let Some(lease) = job.lease.as_mut() {
            lease
                .commit(&mut app.state.conversation_store)
                .or_else(failed)?;
        }
        Ok(())
    })();
    if let Err(stop) = outcome {
        return conclude(app, cx, job, Err(stop));
    }
    let previous_harness = app
        .state
        .active_conversation
        .as_ref()
        .and_then(|conversation| conversation.metadata.local_harness_session.as_ref())
        .map(|session| session.session_id.clone());
    swap_conversation(app, cx, &prepared, &assessment);
    let Prepared { resumed, .. } = prepared;
    let resumed_harness = resumed
        .metadata
        .local_harness_session
        .as_ref()
        .map(|session| session.session_id.clone());
    if let Some(previous) = previous_harness
        && Some(&previous) != resumed_harness.as_ref()
    {
        close_harness_after_stopping(app, cx, Some(previous));
    }
    if recovered {
        app.append_event(
            Notice::System,
            "File recovery",
            "Rolled back an interrupted restoration.",
        );
    }
    match &assessment {
        SavedRouteAssessment::Unavailable { message, .. } => app.append_event(
            Notice::System,
            "Original route unavailable",
            &format!("{message} History has been restored for viewing."),
        ),
        SavedRouteAssessment::Ready { .. } => app.append_event(
            Notice::System,
            "Conversation resumed",
            &format!(
                "{}\n{}",
                resumed.metadata.title,
                describe_continuation(&resumed)
            ),
        ),
    }
    app.state.screen.set(Screen::Main);
    app.focus(FocusTargetId::Composer);
    conclude(app, cx, job, Ok(()));
}

/// Puts the saved conversation in place of the one on screen.
fn swap_conversation(
    app: &mut App,
    _cx: &mut Cx<App>,
    prepared: &Prepared,
    assessment: &SavedRouteAssessment,
) {
    let route = match assessment {
        SavedRouteAssessment::Ready { route } => Some(route.clone()),
        SavedRouteAssessment::Unavailable { route, .. } => route.clone(),
    };
    let coordinator = &mut app.state.selection_coordinator;
    coordinator.cancel();
    coordinator.committed_local = None;
    coordinator.navigate(route.as_ref().map(|route| route.provider_id));
    app.state.model_selection_in_flight = false;
    app.state.model_picker_open = false;
    app.begin_transcript_replacement(RESUME_SOURCE);
    app.state.preserve_saved_route = true;
    app.state.active_conversation = Some(prepared.resumed.clone());
    app.state.conversation_chars.set(prepared.loaded_chars);
    reset_run_state_for_resume(app);
    restore_conversation_scratch_state(app, prepared.saved.as_ref());
    let plan = prepared
        .saved
        .as_ref()
        .map_or_else(create_initial_plan_flow_state, |saved| saved.plan.clone());
    app.state.plan_flow.set(plan);
    app.state.route_choice_required = match assessment {
        SavedRouteAssessment::Unavailable { message, .. } => Some(message.clone()),
        SavedRouteAssessment::Ready { .. } => None,
    };
    app.state.conversation_route_override.set(route);
    let saved = prepared.saved.as_ref();
    app.dispatch(SessionAction::RestoreSession {
        events: prepared.events.clone(),
        value: saved.map(|saved| saved.draft.clone()).unwrap_or_default(),
        cursor: saved.map_or(0, |saved| saved.cursor as usize),
        history: saved.map_or_else(
            || prompt_history_from_messages(&prepared.resumed.messages),
            |saved| saved.history.clone(),
        ),
        ui_state: saved.map(|saved| saved.ui_state.clone()),
    });
    app.bump_workbench();
}

// ─── Importing another tool's session ────────────────────────────────────────────────────

/// Continues a session of another tool as a conversation here. A session from another folder
/// starts Ubume there instead.
pub fn continue_external_session(
    app: &mut App,
    cx: &mut Cx<App>,
    session: ExternalSessionSummary,
) -> Later<App, ()> {
    let outcome = continue_inner(app, cx, session);
    outcome.map(cx, |app, _, result| {
        if let Err(message) = result {
            app.append_event(Notice::Error, "Resume failed", &message);
        }
    })
}

fn continue_inner(app: &mut App, cx: &mut Cx<App>, session: ExternalSessionSummary) -> Outcome {
    if operation_active(app) {
        app.append_event(
            Notice::System,
            "Resume unavailable",
            "Stop the active operation before importing history.",
        );
        return Later::settled(Ok(()));
    }
    let host = Arc::clone(&app.services.host);
    let cwd = match session.cwd.clone() {
        Some(cwd) if !cwd.is_empty() && host.flavor().is_absolute(&cwd) => cwd,
        _ => {
            app.append_event(
                Notice::Error,
                "Original workspace unknown",
                "This session does not record an absolute original folder. Open its transcript for viewing.",
            );
            return Later::settled(Ok(()));
        }
    };
    if !same_folder(&cwd, &app.services.workspace_root, &host) {
        let target = RelaunchTarget::Native {
            source: session.source.id().to_string(),
            session_id: session.id.clone(),
        };
        let relaunched = relaunch_saved_session(app, cx, &cwd, Some(target));
        return relaunched.map(cx, |_, _, ()| Ok(()));
    }
    let operation = match app.hooks.resume_flows.transition.begin() {
        Ok(operation) => operation,
        Err(message) => return Later::settled(Err(message)),
    };
    app.state.recovery = true;
    app.state.resume_loading.set(true);
    let done: Outcome = Later::new();
    let job = ImportJob {
        session,
        operation,
        done: done.clone(),
    };
    if let Err(message) = save_current_chat_or_throw(app) {
        report_continue_failure(app, &job, &message);
        end_import(app, cx, job, None, String::new());
        return done;
    }
    let read_session = job.session.clone();
    cx.spawn(
        "external-transcript",
        move || {
            let options = ExternalSessionOptions::default();
            read_external_transcript(&read_session, &ExternalSessionContext::new(&host, &options))
        },
        move |app, cx, transcript| {
            if transcript.is_ok() && !job.operation.is_current() {
                return end_import(app, cx, job, None, String::new());
            }
            let imported = transcript.map(|transcript| import_transcript(app, &transcript));
            match imported {
                Ok(import) => {
                    // The reference learns the new conversation's id before the store lets go
                    // of its lock: a lock that cannot be let go is reported, and the
                    // conversation is opened all the same, without the transcript's notice.
                    // A failure to let go replaces the import's own failure, as a `finally`
                    // that throws does.
                    let release_failed = import.release_error.is_some();
                    if let Some(message) = &import.release_error {
                        report_continue_failure(app, &job, message);
                    }
                    match import.result {
                        Ok(record_id) => {
                            let notice = if release_failed {
                                String::new()
                            } else {
                                import.notice
                            };
                            end_import(app, cx, job, Some(record_id), notice);
                        }
                        Err(message) => {
                            if !release_failed {
                                report_continue_failure(app, &job, &message);
                            }
                            end_import(app, cx, job, None, String::new());
                        }
                    }
                }
                Err(message) => {
                    report_continue_failure(app, &job, &message);
                    end_import(app, cx, job, None, String::new());
                }
            }
        },
    );
    done
}

/// What an import carries from await to await.
struct ImportJob {
    session: ExternalSessionSummary,
    operation: ResumeSwitch,
    done: Outcome,
}

fn report_continue_failure(app: &mut App, job: &ImportJob, message: &str) {
    if job.operation.is_current() {
        app.append_event(Notice::Error, "Continue failed", message);
    }
}

/// What saving an imported transcript came to.
struct Import {
    /// The id of the conversation made, or why it could not be.
    result: Result<String, String>,
    /// What the transcript says to the user.
    notice: String,
    /// Why the import's own lock could not be given up, when it could not.
    release_error: Option<String>,
}

/// Saves the transcript as a conversation of its own in this workspace. The import owns the
/// lease of the conversation it creates; it must not replace the active store's lease.
fn import_transcript(app: &mut App, transcript: &ExternalTranscript) -> Import {
    let services = &app.services;
    let provider = external_provider_id(transcript.summary.source);
    let model = find_provider(&app.derived.providers, provider).map_or_else(
        || "unknown".to_string(),
        |config| config.current_model.clone(),
    );
    let mut store = ConversationStore::new(
        &services.host,
        &services.workspace_root,
        ConversationStoreOptions {
            ownership: true,
            clock: Some(Arc::clone(&services.clock)),
            ..ConversationStoreOptions::default()
        },
    );
    let imported = import_native_conversation(
        &mut store,
        transcript,
        &model,
        &services.ids,
        &*services.clock,
    );
    let release_error = store.release().err();
    Import {
        result: imported.map(|record| record.metadata.id),
        notice: transcript.notice.clone().unwrap_or_default(),
        release_error,
    }
}

/// The end of an import, whatever way it ended. When a conversation was made, it is opened.
fn end_import(
    app: &mut App,
    cx: &mut Cx<App>,
    job: ImportJob,
    record_id: Option<String>,
    notice: String,
) {
    job.operation.finish();
    app.state.resume_loading.set(false);
    finish_recovery(app, cx);
    let Some(record_id) = record_id.filter(|_| !job.operation.signal().is_cancelled()) else {
        return job.done.settle(cx, Ok(()));
    };
    app.state.external_viewer_session.set(None);
    let resumed = resume_inner(app, cx, record_id.clone(), None);
    let ImportJob { session, done, .. } = job;
    resumed.then(cx, move |app, cx, result| {
        if result.is_ok()
            && app
                .state
                .active_conversation
                .as_ref()
                .is_some_and(|active| active.metadata.id == record_id)
        {
            app.append_event(
                Notice::System,
                "Continuing in Ubume",
                &format!(
                    "Imported \u{201c}{}\u{201d} from {}. Context is reconstructed from its transcript. {notice}",
                    session.title,
                    external_source_label(session.source)
                ),
            );
        }
        done.settle(cx, result);
    });
}

// ─── The picker's choices ────────────────────────────────────────────────────────────────

/// Opens an entry of the picker: here, in its own folder, or only for reading.
pub fn select_resume_session(app: &mut App, cx: &mut Cx<App>, session: SessionSummary) {
    let outcome = select_inner(app, cx, session);
    outcome.then(cx, |app, _, result| {
        if let Err(message) = result {
            app.append_event(Notice::Error, "Resume failed", &message);
        }
    });
}

/// Native sessions open in the viewer; Ubume chats resume here, start Ubume in their
/// workspace, or (when that folder is gone) open for reading only.
fn select_inner(app: &mut App, cx: &mut Cx<App>, session: SessionSummary) -> Outcome {
    if let Some(native) = session.native.clone() {
        open_external_session(app, cx, native);
        return Later::settled(Ok(()));
    }
    let SessionRef::Ubume(reference) = session.session_ref.clone() else {
        return Later::settled(Ok(()));
    };
    let host = Arc::clone(&app.services.host);
    let folder = session
        .workspace_root
        .clone()
        .filter(|root| !root.is_empty() && host.flavor().is_absolute(root) && is_directory(root));
    let Some(folder) = folder else {
        app.state.saved_viewer_session.replace(Some(session));
        app.state.screen.set(Screen::SavedSessionViewer);
        return Later::settled(Ok(()));
    };
    if !session_is_in_workspace(&session, &app.services.workspace_root, &host) {
        let target = RelaunchTarget::Conversation(reference.conversation_id.clone());
        let relaunched = relaunch_saved_session(app, cx, &folder, Some(target));
        return relaunched.map(cx, |_, _, ()| Ok(()));
    }
    resume_inner(app, cx, reference.conversation_id.clone(), Some(reference))
}

/// The user's answer to where a saved conversation's folder is now, or to whether it may
/// move there. The folder must exist; naming it asks for the word `RELOCATE`, and only then is
/// the conversation copied there.
pub fn locate_saved_workspace(app: &mut App, cx: &mut Cx<App>, value: &str) {
    let Some(session) = app.state.saved_viewer_session.get().clone() else {
        return;
    };
    let SessionRef::Ubume(reference) = session.session_ref.clone() else {
        return;
    };
    app.state.relocation_error.set(None);
    match locate(app, cx, value, session, reference) {
        Ok(Some(outcome)) => {
            outcome.then(cx, |app, _, result| {
                if let Err(message) = result {
                    app.state.relocation_error.set(Some(message));
                }
            });
        }
        Ok(None) => {}
        Err(message) => app.state.relocation_error.set(Some(message)),
    }
}

fn locate(
    app: &mut App,
    cx: &mut Cx<App>,
    value: &str,
    session: SessionSummary,
    reference: UbumeSessionRef,
) -> Result<Option<Outcome>, String> {
    let host = Arc::clone(&app.services.host);
    if let Some((folder, _)) = app.hooks.resume_flows.relocation.clone() {
        if ubume_text::js::trim(value) != "RELOCATE" {
            return Err("Type RELOCATE to confirm, or Escape to cancel.".to_string());
        }
        if operation_active(app) {
            return Err("Finish the active operation before relocating.".to_string());
        }
        save_current_chat_or_throw(app)?;
        let relocated = relocate_conversation(
            &host,
            &app.services.ids,
            &reference,
            &folder,
            RelocateOptions {
                clock: Some(Arc::clone(&app.services.clock)),
                ..RelocateOptions::default()
            },
        )?;
        app.hooks.resume_flows.relocation = None;
        app.state.relocation_target.set(None);
        if same_folder(&relocated.folder, &app.services.workspace_root, &host) {
            return Ok(Some(resume_inner(app, cx, relocated.id, None)));
        }
        let target = RelaunchTarget::Conversation(relocated.id);
        let relaunched = relaunch_saved_session(app, cx, &relocated.folder, Some(target));
        return Ok(Some(relaunched.map(cx, |_, _, ()| Ok(()))));
    }
    let normalized = normalize_workspace_root(value, &host);
    let resolved = std::fs::canonicalize(&normalized)
        .map_err(|error| path_error_message(&error, "lstat", &normalized))?;
    let folder = strip_verbatim_prefix(&resolved.to_string_lossy());
    let is_dir = std::fs::metadata(&folder)
        .map_err(|error| path_error_message(&error, "stat", &folder))?
        .is_dir();
    if !is_dir {
        return Err("Select an existing directory.".to_string());
    }
    if session
        .workspace_root
        .as_deref()
        .is_some_and(|root| same_folder(&folder, root, &host))
    {
        let moved = SessionSummary {
            workspace_root: Some(folder.clone()),
            session_ref: SessionRef::Ubume(UbumeSessionRef {
                workspace_root: Some(folder),
                ..reference
            }),
            ..session
        };
        return Ok(Some(select_inner(app, cx, moved)));
    }
    app.hooks.resume_flows.relocation = Some((folder.clone(), session));
    app.state.relocation_target.set(Some(folder));
    Ok(None)
}

// ─── Startup ─────────────────────────────────────────────────────────────────────────────

/// `--resume <id>` and `--import <source>:<session>` run once at startup.
fn resume_at_startup(app: &mut App, cx: &mut Cx<App>) {
    let args = &app.services.launch_args;
    let resume_id = args.resume_id.clone().filter(|id| !id.is_empty());
    let import = args.import_session.clone();
    if app.state.startup_resume_handled || (resume_id.is_none() && import.is_none()) {
        return;
    }
    app.state.startup_resume_handled = true;
    let report = |app: &mut App, result: Result<(), String>| {
        if let Err(message) = result {
            app.append_event(Notice::Error, "Startup resume failed", &message);
        }
    };
    if let Some(id) = resume_id {
        let outcome = resume_inner(app, cx, id, None);
        outcome.then(cx, move |app, _, result| report(app, result));
        return;
    }
    let Some(target) = import else {
        return;
    };
    let host = Arc::clone(&app.services.host);
    let root = app.services.workspace_root.clone();
    cx.spawn(
        "external-sessions",
        move || {
            let options = ExternalSessionOptions::default();
            list_external_sessions(
                target.source,
                &ExternalSessionScope::Workspace { root },
                &ExternalSessionContext::new(&host, &options),
            )
            .map(|sessions| (sessions, target.session_id))
        },
        move |app, cx, listed| {
            let found = listed.and_then(|(sessions, id)| {
                sessions
                    .into_iter()
                    .find(|entry| entry.id == id)
                    .ok_or_else(|| {
                        "The selected native session was not found in its original workspace."
                            .to_string()
                    })
            });
            match found {
                Ok(summary) => {
                    let outcome = continue_inner(app, cx, summary);
                    outcome.then(cx, move |app, _, result| report(app, result));
                }
                Err(message) => report(app, Err(message)),
            }
        },
    );
}
