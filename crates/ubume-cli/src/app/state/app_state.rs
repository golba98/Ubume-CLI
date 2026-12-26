//! What more than one part of the application shares: a port of the reference's
//! `useAppState` and `useRunRefs`, and of the refs its `App` component hands around.
//!
//! [`Services`] holds what is fixed for the life of the application: where it runs, what it
//! was started with, and the stores and registries. [`AppState`] holds the rest. Its `state`
//! fields redraw the screen when they change and handlers read them as last drawn; its `refs`
//! are seen at once by everyone and never redraw. Files read at startup are read once.
//!
//! Where the reference keeps a function in a ref so that earlier code can call later code
//! (`saveWorkbenchRef`, `snapshotRef`, `captureFinalRef`, `providerActionRef`), the port calls
//! the function; a ref that mirrors a drawn value is [`State::get`](crate::runtime::state::State::get).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;
use ubume_core::Host;
use ubume_core::clock::Clock;
use ubume_core::codex::codex_auth::CodexAuthProbeResult;
use ubume_core::config::launch_args::LaunchArgs;
use ubume_core::config::layered_config::{
    LayeredConfigResult, ResolveLayeredConfigOptions, resolve_layered_config,
};
use ubume_core::config::persistence::{AppSettings, SettingsStore};
use ubume_core::config::runtime_types::PartialRuntimeConfig;
use ubume_core::config::settings::{
    AuthPreference, StartupHeaderMiddleLine, StartupLogoRendering, StartupLogoStyle,
    TerminalTitleMode, WorkspaceDisplayMode,
};
use ubume_core::external_sessions::types::ExternalSessionSummary;
use ubume_core::models::codex_model_capabilities::CodexModelCapabilities;
use ubume_core::models::model_cache::{SeedOptions, load_seeded_codex_capabilities};
use ubume_core::models::selection_coordinator::SelectionCoordinator;
use ubume_core::perf::bench_trace;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_launcher::workspace_config::load_provider_workspace_config;
use ubume_core::provider_runtime::context_metadata::ModelContextMetadata;
use ubume_core::provider_runtime::registry::{ProviderRegistry, is_provider_routable_in_ubume};
use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::providers::types::{
    BackendProvider, GenerationMetadata, ProviderRunControl, ToolApprovalRequest,
    ToolApprovalResult,
};
use ubume_core::session::event_ids::{EventIds, create_initial_auth_status};
use ubume_core::session::persisted_response::PersistedFileActivity;
use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::prompt_queue::PromptQueue;
use ubume_core::session::prompt_run_timing::PromptRunTiming;
use ubume_core::session::session_catalog::{SessionCatalogResult, SessionSummary};
use ubume_core::session::types::Screen;
use ubume_core::session::workbench_snapshot::FileAttachment;
use ubume_core::version::update_check::{
    UpdateCheckResult, UpdateSource, UpdateStatus, is_cache_for_running_version,
    load_update_check_cache, should_run_startup_update_check,
};
use ubume_core::workspace::checkpoints::{CheckpointStore, FileBoundary, FileCheckpoint};
use ubume_core::workspace::conversation_store::{
    ConversationListEntry, ConversationRecord, ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::launch_context::{
    LaunchContext, ResolveLaunchContextOptions, WorkspaceCommandContext,
    build_workspace_command_context, resolve_launch_context,
};
use ubume_core::workspace::ownership::OwnershipLease;
use ubume_core::workspace::project_instructions::{
    ProjectInstructionsLoadResult, load_project_instructions,
};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_json::Value;
use ubume_ui::chrome::composer::composer_model::InterruptHint;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::input::pasted_content::{ImageAttachmentRegistry, PastedContentRegistry};
use ubume_ui::layout::TerminalViewport;
use ubume_ui::panels::attachment_import_panel::PendingImportFile;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses,
};
use ubume_ui::panels::resume_picker_rows::{ExternalListScope, ResumePickerPosition};
use ubume_ui::panels::workbench_panel::WorkbenchView;
use ubume_ui::theme::ThemeSelection;

use crate::app::App;
use crate::app::run::prompt_run_prep::PromptRunLifecycle;
use crate::runtime::event_loop::{Cx, TimerId};
use crate::runtime::later::Later;
use crate::stateful;

/// What the application knows of the terminal it draws to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub is_tty: bool,
    /// The bits of color it shows, for drawing the logo as an image.
    pub color_bits: Option<u32>,
}

/// What the application was started with, fixed for its life.
pub struct Services {
    pub host: Arc<Host>,
    /// The time of day.
    pub clock: Arc<dyn Clock>,
    /// The ids of events and turns, shared by everything that makes events.
    pub ids: Arc<EventIds>,
    pub workspace_root: String,
    pub launch_args: LaunchArgs,
    pub launch_context: LaunchContext,
    pub workspace_command_context: WorkspaceCommandContext,
    pub project_instructions: ProjectInstructionsLoadResult,
    /// Every provider's runtime, the model catalog and the caches. Clones share them.
    pub registry: ProviderRegistry,
    /// Runs every prompt instead of the selected provider, in tests.
    pub provider_override: Option<Arc<dyn BackendProvider>>,
    /// What is known of the output.
    pub output: Output,
    /// Whether this start looks for updates.
    pub startup_update_enabled: bool,
}

/// A prompt that mentions files outside the workspace, waiting for the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImport {
    pub prompt: String,
    pub provider_prompt: String,
    pub files: Vec<PendingImportFile>,
    pub attachments_dir: String,
}

/// The files as they were before the run under way.
pub struct ActiveCheckpoint {
    pub run_id: i64,
    pub checkpoint: FileCheckpoint,
    pub store: Arc<CheckpointStore>,
}

/// What the run under way has produced so far, to save with the conversation.
#[derive(Debug, Clone, Default)]
pub struct RunCapture {
    pub run_id: i64,
    pub text: String,
    /// Tool summaries by tool id, in the order the tools started.
    pub tools: Vec<(String, String)>,
    /// File changes by path, in the order they were first seen.
    pub files: Vec<(String, PersistedFileActivity)>,
    pub generation_metadata: Option<GenerationMetadata>,
}

/// The run under way and when its prompt was submitted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveRunTiming {
    pub run_id: i64,
    pub turn_id: i64,
    pub timing: PromptRunTiming,
}

/// Something to do once with the application, such as ending the run under way.
pub type Action = Box<dyn FnOnce(&mut App, &mut Cx<App>)>;

/// Answers the provider that asked whether a tool may run.
pub type ToolApprovalResolver = Box<dyn FnOnce(ToolApprovalResult)>;

/// Writes the live updates of one run to the session at once.
pub struct FinalFlush {
    pub run_id: i64,
    pub flush: Action,
}

/// What the keys go to: the chat's composer or the model picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Chat,
    ModelPicker,
}

stateful! {
    /// The state and refs several parts of the application share. See the module
    /// documentation; the conversation itself is in a
    /// [`SessionCell`](super::session_cell::SessionCell).
    pub struct AppState from AppStart {
        state {
            viewport: TerminalViewport,
            /// Counts the repaints of the whole transcript.
            static_repaint_generation: u64,

            // Configuration.
            base_layered_config: LayeredConfigResult,
            /// What this session changed on top of the configuration files.
            session_runtime_override: PartialRuntimeConfig,

            // Preferences, saved when they change.
            auth_preference: AuthPreference,
            workspace_display_mode: WorkspaceDisplayMode,
            terminal_title_mode: TerminalTitleMode,
            show_busy_loader: bool,
            startup_logo_style: StartupLogoStyle,
            startup_header_middle_line: StartupHeaderMiddleLine,
            startup_logo_rendering: StartupLogoRendering,
            startup_animation: bool,

            // Provider routing.
            provider_workspace_config: ProviderWorkspaceConfig,
            local_backend_statuses: LocalBackendStatuses,
            /// The provider whose models the picker shows before it is switched to.
            pending_route_provider_id: Option<ProviderId>,
            /// The provider the setup screen is for.
            provider_setup: Option<ProviderId>,

            // Theme.
            theme_selection: ThemeSelection,
            theme_notice: Option<String>,
            /// The user's own colors, as the settings file has them.
            custom_theme: Option<Value>,

            // Screens.
            screen: Screen,
            pending_import: Option<PendingImport>,
            /// The tool the user is asked about.
            tool_approval: Option<ToolApprovalRequest>,
            /// Counts changes to what providers report, which the provider list shows.
            registry_nonce: u64,
            /// Counts returns to the main screen: a new composer each time.
            composer_instance_key: u64,

            // Workbench.
            /// Counts changes to the queue, the checkpoints and the attachments.
            workbench_version: u64,
            workbench_view: WorkbenchView,

            // Resuming.
            interrupt_hint: Option<InterruptHint>,
            /// The route of a resumed conversation, instead of the workspace's.
            conversation_route_override: Option<ProviderRoute>,
            resume_conversations: Vec<ConversationListEntry>,
            external_viewer_session: Option<ExternalSessionSummary>,
            /// The saved conversation shown without being opened: its folder is gone.
            saved_viewer_session: Option<SessionSummary>,
            /// A saved conversation is being opened.
            resume_loading: bool,
            /// The folder a saved conversation would move to, once the user confirms.
            relocation_target: Option<String>,
            relocation_error: Option<String>,

            // Sign-in, usage and models.
            auth_status: CodexAuthProbeResult,
            auth_status_busy: bool,
            /// Characters in the conversation, from which its tokens are estimated.
            conversation_chars: u64,
            model_capabilities: Option<CodexModelCapabilities>,
            model_capabilities_busy: bool,
            provider_model_loading: HashMap<ProviderId, bool>,
            provider_model_errors: HashMap<ProviderId, String>,
            active_context_metadata: Option<ModelContextMetadata>,

            // The reference's `App` component keeps these itself.
            verbose_mode: bool,
            plan_flow: PlanFlowState,
            /// The screen the theme picker returns to.
            theme_picker_return_screen: Screen,
            initial_revision_text: String,
            update_check_result: Option<UpdateCheckResult>,
            /// Counts requests to repaint the home screen after a change of appearance.
            home_repaint_tick: u64,
        }
        refs {
            /// The settings as loaded, which every writer of a preference starts from.
            settings: AppSettings,
            settings_store: SettingsStore,
            selection_coordinator: SelectionCoordinator,

            // Attachments.
            pasted_contents: PastedContentRegistry,
            image_attachments: ImageAttachmentRegistry,
            /// Files attached to the draft, by chip, in the order they were added.
            file_attachments: Vec<(String, FileAttachment)>,
            tool_approval_resolver: Option<ToolApprovalResolver>,

            // The conversation and its files.
            conversation_store: ConversationStore,
            active_conversation: Option<ConversationRecord>,
            prompt_queue: PromptQueue,
            checkpoints: Vec<FileCheckpoint>,
            restored_file_boundary: Option<FileBoundary>,
            workspace_lease: Option<OwnershipLease>,
            /// Keeps the route a resumed conversation was saved with.
            preserve_saved_route: bool,
            /// Why the user must choose a route before sending.
            route_choice_required: Option<String>,
            /// Whether reasoning was picked in this session. Until then the level given on
            /// the command line counts.
            reasoning_picked: bool,
            startup_resume_handled: bool,
            /// The sessions listed for the picker since it was opened, by what it lists.
            catalog_lists: HashMap<ExternalListScope, Later<App, Arc<SessionCatalogResult>>>,
            /// Where the picker was left, for going back to it.
            resume_picker_position: Option<ResumePickerPosition>,
            /// Characters of the response a conversation rolled over with.
            rollover_response_chars: u64,
            last_save_error: Option<String>,

            // Guards that keep submissions, switches and cancellation apart.
            submission: bool,
            recovery: bool,
            pending_quit: Option<Action>,
            /// Differs after every cancellation, so that work begun before it stops.
            pipeline_generation: u64,

            // Known once the last provider and the last shell command have stopped.
            stopping: Later<App, ()>,
            process_stopped: Later<App, ()>,

            // The run under way.
            active_run_id: Option<i64>,
            active_turn_id: Option<i64>,
            active_run_lifecycle: Option<PromptRunLifecycle>,
            active_run_timing: Option<ActiveRunTiming>,
            active_run_capture: Option<RunCapture>,
            active_checkpoint: Option<ActiveCheckpoint>,
            run_control: Option<ProviderRunControl>,
            pending_capture: Later<App, ()>,
            final_flush: Option<FinalFlush>,
            /// Ends the run under way.
            cleanup: Option<Action>,
            /// The harness session to close once its run has stopped.
            deferred_route_close: Option<String>,

            // Where keys go.
            intended_input_mode: InputMode,
            intended_focus_target: FocusTargetId,
            /// Set only by opening and closing the picker, so that late results do not close it.
            model_picker_open: bool,
            model_selection_in_flight: bool,
            provider_launch_bypass: bool,
            previous_screen: Screen,
            theme_preview_timer: Option<TimerId>,
            theme_notice_timer: Option<TimerId>,

            // What is known of the providers.
            model_discovery: Option<Later<App, Arc<CodexModelCapabilities>>>,
            model_discovery_announce: bool,
            provider_models_loaded: HashSet<ProviderId>,
            provider_route_errors: IndexMap<String, String>,
            provider_diagnostics: IndexMap<String, ubume_core::provider_runtime::types::Diagnostics>,
            provider_migration_notice_shown: bool,
            initial_prompt_submitted: bool,
        }
    }
}

/// What is decided outside the application before it starts.
pub struct Startup {
    pub host: Arc<Host>,
    pub clock: Arc<dyn Clock>,
    pub launch_args: LaunchArgs,
    pub launch_context: ResolveLaunchContextOptions,
    pub registry: ProviderRegistry,
    pub provider_override: Option<Arc<dyn BackendProvider>>,
    pub viewport: TerminalViewport,
    /// What is known of the output.
    pub output: Output,
    /// This build's version, which a saved update notice must have been written for.
    pub version: String,
}

/// Reads what the application starts from.
pub fn start(startup: Startup) -> (Services, AppState) {
    let Startup {
        host,
        clock,
        launch_args,
        launch_context,
        registry,
        provider_override,
        viewport,
        output,
        version,
    } = startup;
    bench_trace::startup_mark_once("app-state-init", None);
    let workspace_root = resolve_workspace_root(&host);
    let project_instructions = load_project_instructions(&workspace_root, host.flavor());
    let mut settings_store = SettingsStore::new();
    let settings = settings_store.load_settings(&host);
    let startup_update_enabled = should_run_startup_update_check(
        &host.env,
        provider_override.is_none() && settings.update_check.enabled,
    );
    let update_check_result = startup_update_enabled
        .then(|| cached_update_for(&version, &host))
        .flatten();
    let provider_workspace_config = load_provider_workspace_config(&host, &workspace_root, false);
    let base_layered_config = resolve_layered_config(
        &host,
        ResolveLayeredConfigOptions {
            workspace_root: &workspace_root,
            launch_args: &launch_args,
        },
    );
    bench_trace::startup_mark_once("app-config-loaded", None);
    let launch_context = resolve_launch_context(
        &ResolveLaunchContextOptions {
            workspace_root: Some(workspace_root.clone()),
            forward_args: launch_args.passthrough_args.clone(),
            ..launch_context
        },
        &host,
    );
    let not_checked = || {
        Some(LocalBackendStatus {
            state: LocalBackendState::Idle,
            label: "Not checked".to_string(),
        })
    };
    let state = AppState::new(AppStart {
        viewport,
        static_repaint_generation: 0,
        base_layered_config,
        session_runtime_override: initial_runtime_override(
            &provider_workspace_config,
            &launch_args,
            &host,
        ),
        auth_preference: settings.auth.preference,
        workspace_display_mode: settings.ui.workspace_display_mode,
        terminal_title_mode: settings.ui.terminal_title_mode,
        show_busy_loader: settings.ui.show_busy_loader,
        startup_logo_style: settings.ui.startup_logo_style,
        startup_header_middle_line: settings.ui.startup_header_middle_line,
        startup_logo_rendering: settings.ui.startup_logo_rendering,
        startup_animation: settings.ui.startup_animation,
        local_backend_statuses: LocalBackendStatuses {
            lm_studio: not_checked(),
            unsloth: not_checked(),
        },
        pending_route_provider_id: None,
        provider_setup: None,
        theme_selection: ThemeSelection::committed(settings.ui.theme.clone()),
        theme_notice: None,
        custom_theme: settings.ui.custom_theme.clone(),
        screen: Screen::Main,
        pending_import: None,
        tool_approval: None,
        registry_nonce: 0,
        composer_instance_key: 0,
        workbench_version: 0,
        workbench_view: WorkbenchView::Transcript,
        interrupt_hint: None,
        conversation_route_override: None,
        resume_conversations: Vec::new(),
        external_viewer_session: None,
        saved_viewer_session: None,
        resume_loading: false,
        relocation_target: None,
        relocation_error: None,
        auth_status: create_initial_auth_status(),
        auth_status_busy: false,
        conversation_chars: 0,
        model_capabilities: load_seeded_codex_capabilities(&host, &SeedOptions::default()),
        model_capabilities_busy: false,
        provider_model_loading: HashMap::new(),
        provider_model_errors: HashMap::new(),
        active_context_metadata: None,
        verbose_mode: false,
        plan_flow: PlanFlowState::Idle,
        theme_picker_return_screen: Screen::Main,
        initial_revision_text: String::new(),
        update_check_result,
        home_repaint_tick: 0,
        settings,
        settings_store,
        selection_coordinator: SelectionCoordinator::new(Arc::clone(&clock)),
        pasted_contents: PastedContentRegistry::new(),
        image_attachments: ImageAttachmentRegistry::new(),
        file_attachments: Vec::new(),
        tool_approval_resolver: None,
        conversation_store: ConversationStore::new(
            &host,
            &workspace_root,
            ConversationStoreOptions {
                ownership: true,
                clock: Some(Arc::clone(&clock)),
                ..ConversationStoreOptions::default()
            },
        ),
        active_conversation: None,
        prompt_queue: PromptQueue::new(),
        checkpoints: Vec::new(),
        restored_file_boundary: None,
        workspace_lease: None,
        preserve_saved_route: false,
        route_choice_required: None,
        reasoning_picked: false,
        startup_resume_handled: false,
        catalog_lists: HashMap::new(),
        resume_picker_position: None,
        rollover_response_chars: 0,
        last_save_error: None,
        submission: false,
        recovery: false,
        pending_quit: None,
        pipeline_generation: 0,
        stopping: Later::settled(()),
        process_stopped: Later::settled(()),
        active_run_id: None,
        active_turn_id: None,
        active_run_lifecycle: None,
        active_run_timing: None,
        active_run_capture: None,
        active_checkpoint: None,
        run_control: None,
        pending_capture: Later::settled(()),
        final_flush: None,
        cleanup: None,
        deferred_route_close: None,
        intended_input_mode: InputMode::Chat,
        intended_focus_target: FocusTargetId::Composer,
        model_picker_open: false,
        model_selection_in_flight: false,
        provider_launch_bypass: false,
        previous_screen: Screen::Main,
        theme_preview_timer: None,
        theme_notice_timer: None,
        model_discovery: None,
        model_discovery_announce: false,
        provider_models_loaded: HashSet::new(),
        provider_route_errors: IndexMap::new(),
        provider_diagnostics: IndexMap::new(),
        provider_migration_notice_shown: provider_workspace_config.migration_notice.is_some(),
        initial_prompt_submitted: false,
        provider_workspace_config,
    });
    let services = Services {
        workspace_command_context: build_workspace_command_context(&launch_context),
        host,
        clock,
        ids: Arc::new(EventIds::new()),
        workspace_root,
        launch_args,
        launch_context,
        project_instructions,
        registry,
        provider_override,
        output,
        startup_update_enabled,
    };
    (services, state)
}

/// The saved route's model, as if chosen in this session. A model given on the command line
/// wins over the saved one. The route's reasoning is worked out for every frame, in
/// [`Derived`](super::derived::Derived).
fn initial_runtime_override(
    config: &ProviderWorkspaceConfig,
    launch_args: &LaunchArgs,
    host: &Host,
) -> PartialRuntimeConfig {
    let Some(route) = config
        .active_route
        .as_ref()
        .filter(|route| is_provider_routable_in_ubume(route.provider_id, &host.env))
    else {
        return PartialRuntimeConfig::default();
    };
    PartialRuntimeConfig {
        model: Some(
            launch_args
                .model_override
                .clone()
                .unwrap_or_else(|| route.model_id.clone()),
        ),
        ..PartialRuntimeConfig::default()
    }
}

/// The update found by an earlier check, if that check was made by the version running now:
/// after an upgrade an older finding means nothing.
pub fn cached_update_for(version: &str, host: &Host) -> Option<UpdateCheckResult> {
    let cache = load_update_check_cache(host)?;
    let latest = cache
        .latest_version
        .clone()
        .filter(|latest| cache.update_available && !latest.is_empty())?;
    is_cache_for_running_version(&cache, version).then_some(UpdateCheckResult {
        status: UpdateStatus::UpdateAvailable,
        current_version: cache.current_version,
        latest_version: Some(latest),
        error_message: None,
        checked_at: cache.last_checked,
        source: Some(UpdateSource::Cache),
    })
}
