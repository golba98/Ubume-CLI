//! The overlays around a run: the workbench, the question whether a tool may run, the import
//! of files from outside the workspace, the usage and the update prompt.
//!
//! Each screen is one [`Panel`]: the component's state (as it is now and as last drawn), the
//! props the reference gives the component, and what each action it asks for does in the
//! application. The sources are the matching parts of `OverlayPanels.tsx`.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use ubume_core::Millis;
use ubume_core::process::command_runner::{Canceler, CommandResult, CommandStreamHandlers};
use ubume_core::providers::tool_approval::tool_approval_request_id;
use ubume_core::providers::types::{ToolApprovalRequest, ToolApprovalResult};
use ubume_core::session::prompt_queue::QueuedPrompt;
use ubume_core::session::types::{Screen, TimelineEvent};
use ubume_core::time::Zone;
use ubume_core::usage::usage_service::UsageViewState;
use ubume_core::version::package_manager::{
    GlobalPackageManager, detect_global_package_manager, run_update_command,
};
use ubume_core::version::update_check::UpdateStatus;
use ubume_core::workspace::checkpoints::{CheckpointStore, FileBoundary, FileCheckpoint};
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, TextNode};
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::attachment_import_panel::{
    AttachmentImportAction, AttachmentImportProps, AttachmentImportState, view as import_view,
};
use ubume_ui::panels::selection_panel::{
    SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState,
    view as selection_view,
};
use ubume_ui::panels::tool_approval_panel::{
    ToolApprovalPanelAction, ToolApprovalPanelLayout, ToolApprovalPanelProps,
    ToolApprovalPanelState, view as approval_view,
};
use ubume_ui::panels::update_prompt_panel::{
    UpdatePromptAction, UpdatePromptPanelProps, UpdatePromptPanelState, view as update_view,
};
use ubume_ui::panels::usage_panel::{
    UsagePanelAction, UsagePanelProps, UsagePanelState, view as usage_view_element,
};
use ubume_ui::panels::workbench_panel::{
    ChangedFiles, WorkbenchAction, WorkbenchProps, WorkbenchState, view as workbench_view,
};
use ubume_ui::theme::ThemeToken;

use super::overlay_panels::{answer, next_mount};
use super::panel::Panel;
use crate::app::App;
use crate::app::conversation::conversation_metadata::rewind_checkpoints;
use crate::app::input::use_workbench_actions::{
    handle_import_cancel, handle_import_confirm, handle_queue_action, rewind,
};
use crate::app::providers::use_provider_usage::{
    refresh_usage, usage_refresh_available_at, usage_view,
};
use crate::app::settings::use_settings::handle_skip_update_for_session;
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The key the component of `screen` is given, when the screen is one of this file's and its
/// component has one. A condition that fails (no request, no pending import, no update
/// result) gives a key of its own, so the component is made anew when it holds again.
pub fn key(app: &App, screen: Screen) -> Option<String> {
    match screen {
        Screen::WorkbenchPanel => Some(app.state.workbench_view.get().id().to_string()),
        Screen::ToolApproval => Some(
            if app.state.tool_approval.get().is_some() {
                "request"
            } else {
                "none"
            }
            .to_string(),
        ),
        Screen::ImportConfirmation => Some(
            if app.state.pending_import.get().is_some() {
                "files"
            } else {
                "none"
            }
            .to_string(),
        ),
        Screen::UsagePanel => Some("usage".to_string()),
        Screen::UpdatePrompt => Some(update_form(app).name().to_string()),
        _ => None,
    }
}

/// The panel `screen` shows, when it is one of this file's.
pub fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    let mount = next_mount(app);
    match screen {
        Screen::WorkbenchPanel => Some(Box::new(Workbench::new(mount))),
        Screen::ToolApproval => {
            app.state.tool_approval.get().as_ref()?;
            Some(Box::new(ToolApproval {
                state: ToolApprovalPanelState::default(),
                drawn: ToolApprovalPanelState::default(),
                identified: None,
                expected: None,
            }))
        }
        Screen::ImportConfirmation => {
            app.state.pending_import.get().as_ref()?;
            Some(Box::new(ImportConfirmation {
                state: AttachmentImportState::new(),
                drawn: AttachmentImportState::new(),
            }))
        }
        Screen::UsagePanel => {
            let mut state = UsagePanelState::default();
            state.mount(app.services.clock.now_ms());
            Some(Box::new(Usage {
                drawn: state.clone(),
                state,
            }))
        }
        Screen::UpdatePrompt => UpdatePrompt::open(app, mount),
        _ => None,
    }
}

/// The zone times are shown in: what the process's `TZ` makes of it. The host's own `TZ`
/// counts, as the process environment does in the reference.
fn zone(app: &App) -> Zone {
    if app.services.host.env.get("TZ") == Some("UTC") {
        Zone::UTC
    } else {
        Zone::Local
    }
}

fn layout_of(room: Option<&PanelContexts>) -> Option<&PanelLayout> {
    room.map(|room| &room.panel_layout)
}

// ─── Workbench ────────────────────────────────────────────────────────────────────────────

/// What the reference's render reads from refs and from the queue: the values the panel's
/// handlers see until the next drawing.
struct Snapshot {
    queue: Vec<QueuedPrompt>,
    paused: bool,
    checkpoints: Vec<FileCheckpoint>,
    restored: Option<FileBoundary>,
    conversation: Option<String>,
}

fn snapshot(app: &App) -> Snapshot {
    let messages = app
        .state
        .active_conversation
        .as_ref()
        .map(|record| record.messages.as_slice())
        .unwrap_or_default();
    Snapshot {
        queue: app.state.prompt_queue.items.clone(),
        paused: app.state.prompt_queue.paused,
        checkpoints: rewind_checkpoints(&app.state.checkpoints, messages),
        restored: app.state.restored_file_boundary.clone(),
        conversation: app
            .state
            .active_conversation
            .as_ref()
            .map(|record| record.metadata.id.clone()),
    }
}

fn events(app: &App) -> Vec<TimelineEvent> {
    app.session
        .drawn_static_events()
        .iter()
        .chain(app.session.drawn_active_events())
        .cloned()
        .collect()
}

/// The checkpoint store of one conversation, the way the reference memoizes it.
struct Store {
    conversation: String,
    store: CheckpointStore,
}

impl ChangedFiles for Store {
    fn changed(&self, before: &FileBoundary, after: &FileBoundary) -> Vec<String> {
        self.store.changed(before, after)
    }
}

/// The workbench: the queue, the transcript, the changed files and the rewind.
struct Workbench {
    mount: u64,
    state: WorkbenchState,
    drawn: WorkbenchState,
    seen: Option<Snapshot>,
    store: Option<Store>,
}

impl Workbench {
    fn new(mount: u64) -> Workbench {
        let state = WorkbenchState::new();
        Workbench {
            mount,
            drawn: state.clone(),
            state,
            seen: None,
            store: None,
        }
    }

    /// Reads what the reference's render reads: done in every drawing.
    fn refresh(&mut self, app: &App) {
        let seen = snapshot(app);
        let same = self
            .store
            .as_ref()
            .map(|store| &store.conversation)
            .zip(seen.conversation.as_ref())
            .is_some_and(|(have, want)| have == want);
        if !same {
            self.store = seen.conversation.as_ref().and_then(|id| {
                CheckpointStore::new(&app.services.host, &app.services.workspace_root, id, None)
                    .ok()
                    .map(|store| Store {
                        conversation: id.clone(),
                        store,
                    })
            });
        }
        self.seen = Some(seen);
    }
}

/// The props of the workbench from what it saw and the events as drawn.
fn workbench_props<'a>(
    app: &App,
    seen: &'a Snapshot,
    store: &'a Option<Store>,
    events: &'a [TimelineEvent],
) -> WorkbenchProps<'a> {
    WorkbenchProps {
        view: *app.state.workbench_view.get(),
        events,
        queue: &seen.queue,
        paused: seen.paused,
        checkpoints: &seen.checkpoints,
        restored_file_boundary: seen.restored.as_ref(),
        store: store.as_ref().map(|store| store as &dyn ChangedFiles),
        zone: zone(app),
        focused: app.is_focused(FocusTargetId::Workbench),
    }
}

impl Panel for Workbench {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::Workbench.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        self.refresh(app);
        let events = events(app);
        let Some(seen) = &self.seen else {
            return BoxNode::new().into();
        };
        let props = workbench_props(app, seen, &self.store, &events);
        workbench_view(
            &props,
            &self.state,
            &app.derived.theme,
            Some(&room.panel_layout),
        )
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        if self.seen.is_none() {
            self.refresh(app);
        }
        let events = events(app);
        let shown =
            |state: &WorkbenchState| (state.index(), state.notice().to_string(), state.working());
        let before = shown(&self.state);
        if let Some(seen) = &self.seen {
            let props = workbench_props(app, seen, &self.store, &events);
            // The effect never asks for anything.
            let _ = self.state.settle(&props, layout_of(room));
        }
        if shown(&self.state) != before {
            app.redraw();
        }
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        if self.seen.is_none() {
            self.refresh(app);
        }
        let events = events(app);
        let actions = {
            let Some(seen) = &self.seen else { return };
            let props = workbench_props(app, seen, &self.store, &events);
            self.state
                .input(&self.drawn, &key.input, &key.key, &props, layout_of(room))
        };
        for action in actions {
            self.run(app, cx, action);
        }
    }
}

impl Workbench {
    fn run(&mut self, app: &mut App, cx: &mut Cx<App>, action: WorkbenchAction) {
        let mount = self.mount;
        match action {
            WorkbenchAction::Queue { action, id } => {
                handle_queue_action(app, cx, action, id.as_deref());
            }
            WorkbenchAction::Close => app.state.screen.set(Screen::Main),
            WorkbenchAction::Rewind {
                token,
                checkpoint,
                mode,
                operations,
            } => {
                let outcome = rewind(app, cx, *checkpoint, mode, operations);
                outcome.then(cx, move |app, cx, result| {
                    // `.then(onClose)` closes whatever screen is open, even when the panel
                    // has been replaced since.
                    let delivered = Rc::new(Cell::new(false));
                    let flag = Rc::clone(&delivered);
                    let ok = result.is_ok();
                    answer::<Workbench>(app, cx, mount, move |panel, app, cx| {
                        flag.set(true);
                        for action in panel.state.rewound(token, result) {
                            panel.run(app, cx, action);
                        }
                    });
                    if ok && !delivered.get() {
                        app.state.screen.set(Screen::Main);
                    }
                });
            }
            WorkbenchAction::Preview { token, checkpoints } => {
                let host = app.services.host.clone();
                let workspace = app.services.workspace_root.clone();
                let conversation = self.store.as_ref().map(|store| store.conversation.clone());
                cx.spawn(
                    "checkpoint-preview",
                    move || {
                        let id = conversation
                            .ok_or_else(|| "File recovery is unavailable.".to_string())?;
                        CheckpointStore::new(&host, &workspace, &id, None)?.preview(&checkpoints)
                    },
                    move |app, cx, result| {
                        answer::<Workbench>(app, cx, mount, move |panel, _, _| {
                            panel.state.previewed(token, result);
                        });
                    },
                );
            }
            WorkbenchAction::Patch {
                token,
                before,
                after,
                path,
            } => {
                let host = app.services.host.clone();
                let workspace = app.services.workspace_root.clone();
                let conversation = self.store.as_ref().map(|store| store.conversation.clone());
                cx.spawn(
                    "checkpoint-patch",
                    move || {
                        let id = conversation
                            .ok_or_else(|| "File recovery is unavailable.".to_string())?;
                        CheckpointStore::new(&host, &workspace, &id, None)?
                            .patch(&before, &after, &path)
                    },
                    move |app, cx, result| {
                        answer::<Workbench>(app, cx, mount, move |panel, _, _| {
                            panel.state.patched(token, result);
                        });
                    },
                );
            }
        }
    }
}

// ─── Tool approval ────────────────────────────────────────────────────────────────────────

/// Where the pending resolver lives: what the reference compares by identity.
fn resolver_address(app: &App) -> Option<usize> {
    app.state.tool_approval_resolver.as_ref().map(|resolver| {
        std::ptr::from_ref::<dyn FnOnce(ToolApprovalResult)>(&**resolver)
            .cast::<()>()
            .addr()
    })
}

/// The question whether a tool may run.
struct ToolApproval {
    state: ToolApprovalPanelState,
    drawn: ToolApprovalPanelState,
    /// The request the panel was given and the same request with its identity.
    identified: Option<(ToolApprovalRequest, ToolApprovalRequest)>,
    /// The resolver pending when the panel was last drawn (`expectedResolver`).
    expected: Option<usize>,
}

impl ToolApproval {
    /// The request with the identity answers to it carry.
    fn request(&mut self, app: &App) -> Option<ToolApprovalRequest> {
        let given = app.state.tool_approval.get().as_ref()?;
        if let Some((from, made)) = &self.identified
            && from == given
        {
            return Some(made.clone());
        }
        let mut made = given.clone();
        tool_approval_request_id(&mut made);
        self.identified = Some((given.clone(), made.clone()));
        Some(made)
    }

    fn layout(app: &App, room: Option<&PanelContexts>) -> ToolApprovalPanelLayout {
        let viewport = app.state.viewport.get();
        ToolApprovalPanelLayout {
            active: room.map(|room| room.active_panel_layout),
            columns: viewport.cols,
            rows: viewport.rows,
        }
    }
}

impl Panel for ToolApproval {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ToolApprovalPanel.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        self.expected = resolver_address(app);
        let Some(request) = self.request(app) else {
            return BoxNode::new().into();
        };
        approval_view(
            &ToolApprovalPanelProps { request: &request },
            &self.state,
            &app.derived.theme,
            &Self::layout(app, Some(room)),
        )
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        _cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let Some(request) = self.request(app) else {
            return;
        };
        let expected = self.expected;
        let props = ToolApprovalPanelProps { request: &request };
        let layout = Self::layout(app, room);
        let actions = self
            .state
            .input(&self.drawn, &key.input, &key.key, &props, &layout);
        for action in actions {
            let ToolApprovalPanelAction::Select(selection) = action;
            if Some(selection.request_id.as_str()) != request.request_id.as_deref() {
                continue;
            }
            resolve_tool_approval(app, expected, ToolApprovalResult::Selection(selection));
        }
    }
}

/// Answers the pending tool approval and closes the approval overlay, when the resolver is
/// still the one the panel was drawn with.
fn resolve_tool_approval(app: &mut App, expected: Option<usize>, decision: ToolApprovalResult) {
    let current = resolver_address(app);
    // A request set since the last drawing replaced the resolver too.
    let replaced = app.state.tool_approval.latest() != app.state.tool_approval.get();
    if current.is_none() || current != expected || replaced {
        return;
    }
    let Some(resolve) = app.state.tool_approval_resolver.take() else {
        return;
    };
    app.state.tool_approval.set(None);
    app.state.screen.set(Screen::Main);
    resolve(decision);
}

// ─── Import confirmation ──────────────────────────────────────────────────────────────────

/// The question whether files from outside the workspace may be copied in.
struct ImportConfirmation {
    state: AttachmentImportState,
    drawn: AttachmentImportState,
}

/// Runs `with` on the import's props, when there is something to import.
fn with_import_props<R>(
    app: &App,
    with: impl FnOnce(&AttachmentImportProps<'_>) -> R,
) -> Option<R> {
    let pending = app.state.pending_import.get().as_ref()?;
    let host = &app.services.host;
    let vision = app
        .derived
        .active_provider()
        .and_then(|provider| provider.capability_profile.as_ref())
        .and_then(|profile| profile.supports_vision);
    Some(with(&AttachmentImportProps {
        files: &pending.files,
        attachments_dir: &pending.attachments_dir,
        workspace_root: &app.services.workspace_root,
        home_dir: &host.home,
        cwd: &host.cwd,
        flavor: host.flavor(),
        model_supports_vision: vision,
        focused: app.is_focused(FocusTargetId::ImportConfirmationPanel),
    }))
}

impl Panel for ImportConfirmation {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(
            FocusTargetId::ImportConfirmationPanel.id(),
            true,
        )]
    }

    fn view(&mut self, app: &App, _room: &PanelContexts) -> Element {
        with_import_props(app, |props| {
            import_view(props, &self.state, &app.derived.theme)
        })
        .unwrap_or_else(|| BoxNode::new().into())
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.drawn = self.state;
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        _room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let actions =
            with_import_props(app, |props| self.state.input(&self.drawn, &key.key, props))
                .unwrap_or_default();
        for action in actions {
            match action {
                AttachmentImportAction::Confirm => handle_import_confirm(app, cx),
                AttachmentImportAction::Cancel => handle_import_cancel(app, cx),
            }
        }
    }
}

// ─── Usage ────────────────────────────────────────────────────────────────────────────────

/// The `/usage` screen.
struct Usage {
    state: UsagePanelState,
    drawn: UsagePanelState,
}

/// Runs `with` on the usage panel's props.
fn with_usage_props<R>(app: &App, with: impl FnOnce(&UsagePanelProps<'_>) -> R) -> R {
    let view: UsageViewState = usage_view(app);
    with(&UsagePanelProps {
        view: &view,
        refresh_available_at: usage_refresh_available_at(app),
        zone: zone(app),
        focused: app.is_focused(FocusTargetId::UsagePanel),
    })
}

impl Panel for Usage {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::UsagePanel.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        with_usage_props(app, |props| {
            usage_view_element(
                props,
                &self.state,
                &app.derived.theme,
                Some(&room.panel_layout),
            )
        })
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let actions = with_usage_props(app, |props| {
            self.state
                .input(&self.drawn, &key.input, &key.key, props, layout_of(room))
        });
        for action in actions {
            match action {
                UsagePanelAction::Refresh => refresh_usage(app, cx),
                UsagePanelAction::Close => app.state.screen.set(Screen::Main),
            }
        }
    }

    fn next_deadline(&self, _app: &App) -> Option<Millis> {
        self.state.next_deadline()
    }

    fn poll(&mut self, app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.state.tick(app.services.clock.now_ms());
    }

    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {
        self.state.unmount();
    }
}

// ─── Update prompt ────────────────────────────────────────────────────────────────────────

/// Which of the components the update screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// An update is known: the question and the install.
    Prompt,
    /// The check ended without an update: one choice to leave.
    Selection,
    /// The check has not ended.
    Checking,
    /// An update is known without a version: nothing shows.
    Nothing,
}

impl Form {
    fn name(self) -> &'static str {
        match self {
            Form::Prompt => "prompt",
            Form::Selection => "selection",
            Form::Checking => "checking",
            Form::Nothing => "nothing",
        }
    }
}

fn update_form(app: &App) -> Form {
    match app.state.update_check_result.get() {
        None => Form::Checking,
        Some(result) if result.status == UpdateStatus::UpdateAvailable => {
            if result
                .latest_version
                .as_deref()
                .is_some_and(|version| !version.is_empty())
            {
                Form::Prompt
            } else {
                Form::Nothing
            }
        }
        Some(_) => Form::Selection,
    }
}

enum UpdateBody {
    Prompt {
        state: UpdatePromptPanelState,
        drawn: UpdatePromptPanelState,
        /// The commands of the attempts that have not settled.
        running: HashMap<u64, Canceler>,
    },
    Selection {
        state: SelectionPanelState,
        drawn: SelectionPanelState,
    },
    Checking,
}

/// The update screen.
struct UpdatePrompt {
    mount: u64,
    manager: GlobalPackageManager,
    body: UpdateBody,
}

fn leave_items() -> Vec<SelectionItem> {
    vec![SelectionItem::new("Return to chat", "close")]
}

/// The title of the panel shown when the check found no update.
fn leave_title(app: &App) -> &'static str {
    match app.state.update_check_result.get() {
        Some(result) if result.status == UpdateStatus::UpToDate => "Ubume is up to date",
        _ => "Update check unavailable",
    }
}

impl UpdatePrompt {
    fn open(app: &App, mount: u64) -> Option<Box<dyn Panel>> {
        let body = match update_form(app) {
            Form::Prompt => UpdateBody::Prompt {
                state: UpdatePromptPanelState::default(),
                drawn: UpdatePromptPanelState::default(),
                running: HashMap::new(),
            },
            Form::Selection => {
                let state = SelectionPanelState::new(&leave_items(), None);
                UpdateBody::Selection {
                    drawn: state.clone(),
                    state,
                }
            }
            Form::Checking => UpdateBody::Checking,
            Form::Nothing => return None,
        };
        Some(Box::new(UpdatePrompt {
            mount,
            manager: detect_global_package_manager(&app.services.host.env, None),
            body,
        }))
    }

    fn run(&mut self, app: &mut App, cx: &mut Cx<App>, actions: Vec<UpdatePromptAction>) {
        for action in actions {
            match action {
                UpdatePromptAction::Skip => handle_skip_update_for_session(app, cx),
                UpdatePromptAction::Restart => cx.exit(0),
                UpdatePromptAction::Focus => app.focus(FocusTargetId::UpdatePrompt),
                UpdatePromptAction::StartUpdate {
                    attempt,
                    package_manager,
                } => self.start(app, cx, attempt, package_manager),
                UpdatePromptAction::CancelUpdate { attempt } => {
                    if let UpdateBody::Prompt { running, .. } = &mut self.body
                        && let Some(canceler) = running.get(&attempt)
                    {
                        canceler.cancel();
                    }
                }
            }
        }
    }

    /// Starts the package manager. Its output arrives as it is written, and its result once.
    fn start(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        attempt: u64,
        package_manager: GlobalPackageManager,
    ) {
        let mount = self.mount;
        let output = |poster: crate::runtime::event_loop::Poster<App>| {
            move |text: &str| {
                let text = text.to_string();
                poster.post(move |app, cx| {
                    answer::<UpdatePrompt>(app, cx, mount, move |panel, _, _| {
                        if let UpdateBody::Prompt { state, .. } = &mut panel.body {
                            state.on_output(attempt, &text);
                        }
                    });
                });
            }
        };
        let handlers = CommandStreamHandlers {
            on_stdout: Some(Box::new(output(cx.poster()))),
            on_stderr: Some(Box::new(output(cx.poster()))),
            on_process_lifecycle: None,
        };
        let started = run_update_command(package_manager, handlers, &app.services.host);
        let finished = move |app: &mut App, cx: &mut Cx<App>, result: CommandResult| {
            answer::<UpdatePrompt>(app, cx, mount, move |panel, _, _| {
                if let UpdateBody::Prompt { state, running, .. } = &mut panel.body {
                    running.remove(&attempt);
                    state.on_finished(attempt, &result, package_manager);
                }
            });
        };
        match started {
            Ok(command) => {
                if let UpdateBody::Prompt { running, .. } = &mut self.body {
                    running.insert(attempt, command.canceler());
                }
                cx.spawn("update-command", move || command.wait(), finished);
            }
            Err(message) => {
                let mut failed = CommandResult::completed();
                failed.exit_code = Some(1);
                failed.user_message = message;
                finished(app, cx, failed);
            }
        }
    }
}

impl Panel for UpdatePrompt {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        match self.body {
            UpdateBody::Checking => Vec::new(),
            _ => vec![Mounted::new(FocusTargetId::UpdatePrompt.id(), true)],
        }
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let theme = &app.derived.theme;
        let focused = app.is_focused(FocusTargetId::UpdatePrompt);
        match &self.body {
            UpdateBody::Prompt { state, .. } => {
                let Some(result) = app.state.update_check_result.get() else {
                    return BoxNode::new().into();
                };
                let props = UpdatePromptPanelProps {
                    current_version: &result.current_version,
                    latest_version: result.latest_version.as_deref().unwrap_or(""),
                    package_manager: self.manager,
                    focused,
                };
                update_view(&props, state, theme)
            }
            UpdateBody::Selection { state, .. } => {
                let items = leave_items();
                let props = SelectionPanelProps {
                    title: leave_title(app),
                    subtitle: "",
                    items: &items,
                    replay: false,
                    focused,
                };
                selection_view(&props, state, theme, Some(&room.panel_layout))
            }
            UpdateBody::Checking => {
                let mut card = BoxNode::new().border_style(BorderStyle::Round);
                if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
                    card = card.border_color(color);
                }
                let mut text = TextNode::new("Checking for Ubume updates...");
                if let Some(color) = theme.raw(ThemeToken::TextMuted) {
                    text = text.color(color);
                }
                card.padding_x(2)
                    .padding_y(1)
                    .width(Dimension::percent(100))
                    .margin_top(1)
                    .child(text)
                    .into()
            }
        }
    }

    fn drawn(&mut self, app: &mut App, cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let focused = app.is_focused(FocusTargetId::UpdatePrompt);
        let mut changed = false;
        let actions = match &mut self.body {
            UpdateBody::Prompt { state, drawn, .. } => {
                let Some(result) = app.state.update_check_result.get() else {
                    return;
                };
                let props = UpdatePromptPanelProps {
                    current_version: &result.current_version,
                    latest_version: result.latest_version.as_deref().unwrap_or(""),
                    package_manager: self.manager,
                    focused,
                };
                let actions = state.sync_effects(&props);
                *drawn = state.clone();
                actions
            }
            UpdateBody::Selection { state, drawn } => {
                let items = leave_items();
                let props = SelectionPanelProps {
                    title: leave_title(app),
                    subtitle: "",
                    items: &items,
                    replay: false,
                    focused,
                };
                let before = state.clone();
                state.sync_effects(&props, layout_of(room));
                changed = *state != before;
                *drawn = state.clone();
                Vec::new()
            }
            UpdateBody::Checking => return,
        };
        if changed {
            app.redraw();
        }
        self.run(app, cx, actions);
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let focused = app.is_focused(FocusTargetId::UpdatePrompt);
        let actions = match &mut self.body {
            UpdateBody::Prompt { state, drawn, .. } => {
                let Some(result) = app.state.update_check_result.get() else {
                    return;
                };
                let props = UpdatePromptPanelProps {
                    current_version: &result.current_version,
                    latest_version: result.latest_version.as_deref().unwrap_or(""),
                    package_manager: self.manager,
                    focused,
                };
                state.input(drawn, &key.input, &key.key, &props)
            }
            UpdateBody::Selection { state, drawn } => {
                let items = leave_items();
                let props = SelectionPanelProps {
                    title: leave_title(app),
                    subtitle: "",
                    items: &items,
                    replay: false,
                    focused,
                };
                let chosen = state.input(drawn, &key.input, &key.key, &props, layout_of(room));
                for action in chosen {
                    if matches!(
                        action,
                        SelectionPanelAction::Select(_) | SelectionPanelAction::Cancel
                    ) {
                        handle_skip_update_for_session(app, cx);
                    }
                }
                Vec::new()
            }
            UpdateBody::Checking => Vec::new(),
        };
        self.run(app, cx, actions);
    }

    fn chunk(&mut self, _app: &mut App, _cx: &mut Cx<App>, text: &str) {
        if let UpdateBody::Prompt { state, .. } = &mut self.body {
            state.on_raw_chunk(text);
        }
    }

    fn unmount(&mut self, app: &mut App, cx: &mut Cx<App>) {
        let actions = match &mut self.body {
            UpdateBody::Prompt { state, .. } => state.unmount(),
            _ => Vec::new(),
        };
        self.run(app, cx, actions);
    }
}
