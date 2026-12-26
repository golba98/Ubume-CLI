//! Port of `src/app/input/useAppComposer.tsx`: what the composer slot of the screen holds.
//!
//! The slot holds one of three components. While a plan awaits review it is the plan action
//! picker; while the user writes a note on the plan it is the text entry panel; otherwise it
//! is the prompt composer. The composer is mounted anew whenever
//! [`AppState::composer_instance_key`](crate::app::state::app_state::AppState) changes (the
//! reference's `key`), and each component is mounted anew when the slot switches to it.
//!
//! The screen drives this module in the order of the reference's render: [`mount`] before the
//! frame is built, [`view`] to build the slot's element, [`mounted`] for the focus manager, and
//! [`drawn`] once the frame is on screen. A key reads the props of the last drawing (the
//! reference's handlers close over the props of their render), so those are kept in
//! [`ComposerPart`].

use ubume_core::Millis;
use ubume_core::config::settings::estimate_tokens;
use ubume_core::perf::debug_log::StdinDebugState;
use ubume_core::session::plan_flow::{PlanFeedbackMode, PlanFlowState, cancel_plan_feedback};
use ubume_core::session::types::Screen;
use ubume_core::session::workbench_snapshot::FileAttachment;
use ubume_core::workspace::workspace_files::list_workspace_files;
use ubume_layout::Element;
use ubume_term::input::KeyInput;
use ubume_ui::chrome::bottom_composer;
use ubume_ui::chrome::composer::composer_model::BottomComposerProps;
use ubume_ui::chrome::composer::use_composer_input::{
    ComposerLive, ComposerRequest, ComposerState,
};
use ubume_ui::chrome::status_indicators::StatusAnimationFlags;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::input::pasted_content::AtomicTokenIds;
use ubume_ui::panels::plan_action_picker::{
    self, PlanActionPickerAction, PlanActionPickerProps, PlanActionPickerState,
};
use ubume_ui::panels::text_entry_panel::{
    self, TextEntryPanelAction, TextEntryPanelProps, TextEntryPanelState,
};
use ubume_ui::panels::workbench_panel::WorkbenchView;

use super::use_app_input::handle_submit;
use super::use_composer_editing::{
    ClipboardBridge, handle_change_input, handle_history_down, handle_history_up,
    handle_paste_image, handle_register_paste,
};
use super::use_workbench_actions::{
    handle_external_editor, handle_redraw, handle_send_now, open_workbench,
};
use crate::app::App;
use crate::app::models::use_model_selection::cycle_mode_with_notice;
use crate::app::overlays::use_overlay_routing::open_model_picker;
use crate::app::providers::use_provider_route::open_provider_picker;
use crate::app::run::use_plan_flow::{handle_plan_action, handle_plan_feedback_submit};
use crate::app::run::use_run_lifecycle::{handle_cancel, handle_quit};
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The title of the box that asks what should change in a plan.
const FEEDBACK_TITLE: &str = "Update plan";
/// The line under that title.
const FEEDBACK_SUBTITLE: &str = "Describe what should change. Enter regenerates the plan.";
/// The label before the input.
const FEEDBACK_INPUT_LABEL: &str = "Update";
/// The hint under the input.
const FEEDBACK_FOOTER_HINT: &str = "Esc to close · Enter to confirm";
/// The example for a note that revises the plan.
const REVISE_PLACEHOLDER: &str = "e.g. keep it to one file and add tests";
/// The example for a note that asks for a redo.
const REDO_PLACEHOLDER: &str = "e.g. keep it minimal and avoid touching other files";

/// Which component the slot holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// The prompt composer, mounted under its instance key.
    Composer(u64),
    /// The plan action picker.
    Picker,
    /// The box for a note on the plan.
    Entry,
}

/// The composer, or the part of the plan that stands in for it, between keys.
#[derive(Default)]
pub struct ComposerPart {
    held: Option<Held>,
    /// Counts the mounts, so an answer meant for a component that left is told apart.
    mounts: u64,
    composer: Option<ComposerState>,
    /// The composer's props as last drawn: what its handlers read.
    props: Option<BottomComposerProps>,
    picker: PlanActionPickerState,
    picker_drawn: PlanActionPickerState,
    entry: Option<TextEntryPanelState>,
    entry_drawn: Option<TextEntryPanelState>,
    /// The counter of chip ids that the composer, image paste and queue editing share (the
    /// reference's process-wide counter), seeded by the clock when first used.
    ids: Option<AtomicTokenIds>,
    /// Stands in for the system clipboard when set, so a test never reads the real one.
    pub clipboard_bridge: Option<ClipboardBridge>,
}

impl ComposerPart {
    /// The shared chip counter, started from `now` on first use.
    pub fn token_ids(&mut self, now: Millis) -> &mut AtomicTokenIds {
        self.ids.get_or_insert_with(|| AtomicTokenIds::new(now))
    }
}

/// The component the state asks the slot to hold.
fn wanted(app: &App) -> Held {
    match app.state.plan_flow.get() {
        PlanFlowState::AwaitingAction { .. } => Held::Picker,
        PlanFlowState::CollectingFeedback { .. } => Held::Entry,
        _ => Held::Composer(*app.state.composer_instance_key.get()),
    }
}

/// Whether the composer takes keys: not while a tool approval holds the keyboard.
fn input_enabled(app: &App) -> bool {
    app.state.tool_approval.get().is_none()
}

/// The composer's props for the state as drawn.
fn composer_props(app: &App) -> BottomComposerProps {
    let viewport = app.state.viewport.get();
    let session = app.session.get();
    let display = &app.derived.runtime_display;
    let runtime = app.derived.runtime();
    let mut props = BottomComposerProps::new(viewport.layout(), session.ui_state.clone());
    props.input_enabled = input_enabled(app);
    props.permission_pending = !props.input_enabled;
    props.width = if *app.state.screen.get() == Screen::Main {
        viewport.cols
    } else {
        viewport.content_width
    };
    props.interrupt_hint = *app.state.interrupt_hint.get();
    props.theme_name = app.derived.theme_name.clone();
    props.mode = runtime.mode.id().to_string();
    props.model = display.model_display.clone();
    props.footer_model_display = Some(display.footer_model_display.clone());
    // The footer shows reasoning through the runtime display.
    props.reasoning_level = String::new();
    props.context_display = Some(display.context_display.clone());
    props.show_context = display.show_context;
    props.plan_mode = runtime.plan_mode;
    props.show_busy_loader = *app.state.show_busy_loader.get();
    props.tokens_used =
        estimate_tokens(usize::try_from(*app.state.conversation_chars.get()).unwrap_or(usize::MAX))
            as f64;
    props.model_spec = display.model_spec.clone();
    props.value = session.input_value.clone();
    props.cursor = session.cursor;
    props.workspace_root = Some(app.services.workspace_root.clone());
    props.history = session.history.clone();
    props.queue_count = app.state.prompt_queue.items.len();
    props.queue_paused = app.state.prompt_queue.paused;
    props.active_provider_id = app.derived.active_route.provider_id.id().to_string();
    props.external_cli_status = Some(session.external_cli_status);
    props.focused = app.is_focused(FocusTargetId::Composer);
    props.status_flags = StatusAnimationFlags::from_env(&app.services.host.env);
    props
}

/// The text entry panel's props for the state as drawn.
fn entry_props(app: &App) -> TextEntryPanelProps<'static> {
    let revise = matches!(
        app.state.plan_flow.get(),
        PlanFlowState::CollectingFeedback {
            mode: PlanFeedbackMode::Revise,
            ..
        }
    );
    TextEntryPanelProps {
        title: FEEDBACK_TITLE,
        subtitle: FEEDBACK_SUBTITLE,
        placeholder: if revise {
            REVISE_PLACEHOLDER
        } else {
            REDO_PLACEHOLDER
        },
        input_label: FEEDBACK_INPUT_LABEL,
        footer_hint: FEEDBACK_FOOTER_HINT,
        focused: app.is_focused(FocusTargetId::Composer),
    }
}

/// The plan picker's props for the state as drawn.
fn picker_props(app: &App) -> PlanActionPickerProps {
    PlanActionPickerProps {
        cols: app.state.viewport.get().cols,
        focused: app.is_focused(FocusTargetId::Composer),
    }
}

/// Mounts the component the state asks for and unmounts the one it replaces.
pub fn mount(app: &mut App, _cx: &mut Cx<App>) {
    let wanted = wanted(app);
    if app.screen.composer.held == Some(wanted) {
        return;
    }
    // The composer's first drawing reads these before it has been drawn at all.
    let props = (matches!(wanted, Held::Composer(_))).then(|| composer_props(app));
    let revision = app.state.initial_revision_text.get().clone();
    let part = &mut app.screen.composer;
    if let Some(composer) = &mut part.composer {
        composer.unmount();
    }
    part.picker.unmount();
    part.composer = None;
    part.props = None;
    part.entry = None;
    part.entry_drawn = None;
    part.mounts += 1;
    part.held = Some(wanted);
    match wanted {
        Held::Composer(_) => {
            part.composer = props.as_ref().map(ComposerState::new);
        }
        Held::Picker => {
            part.picker = PlanActionPickerState::default();
            part.picker_drawn = PlanActionPickerState::default();
        }
        Held::Entry => {
            let state = TextEntryPanelState::new(&revision);
            part.entry_drawn = Some(state.clone());
            part.entry = Some(state);
        }
    }
}

/// The focusable components on screen, in tree order.
pub fn mounted(app: &App) -> Vec<Mounted> {
    match app.screen.composer.held {
        Some(Held::Composer(key)) => {
            let enabled = input_enabled(app);
            vec![Mounted {
                key: format!("bottom-composer:{key}"),
                id: FocusTargetId::Composer.id().to_string(),
                auto_focus: enabled,
                is_active: enabled,
            }]
        }
        Some(Held::Picker) => vec![Mounted {
            key: "plan-action-picker".to_string(),
            ..Mounted::new(FocusTargetId::Composer.id(), true)
        }],
        Some(Held::Entry) => vec![Mounted {
            key: "text-entry-panel".to_string(),
            ..Mounted::new(FocusTargetId::Composer.id(), true)
        }],
        None => Vec::new(),
    }
}

/// The composer, the plan's choices or the entry for changes to the plan.
pub fn view(app: &App) -> Element {
    let part = &app.screen.composer;
    let theme = &app.derived.theme;
    match part.held {
        Some(Held::Composer(_)) => match &part.composer {
            Some(state) => bottom_composer::view(
                &composer_props(app),
                state,
                theme,
                app.services.clock.now_ms(),
            ),
            None => ubume_layout::BoxNode::new().into(),
        },
        Some(Held::Picker) => plan_action_picker::view(&picker_props(app), &part.picker, theme),
        Some(Held::Entry) => match &part.entry {
            Some(state) => text_entry_panel::view(&entry_props(app), state, theme),
            None => ubume_layout::BoxNode::new().into(),
        },
        None => ubume_layout::BoxNode::new().into(),
    }
}

/// After a drawing: the component's state becomes the drawn one and its effects run.
pub fn drawn(app: &mut App, cx: &mut Cx<App>) {
    let now = app.services.clock.now_ms();
    match app.screen.composer.held {
        Some(Held::Composer(_)) => {
            let props = composer_props(app);
            let part = &mut app.screen.composer;
            let again = part
                .composer
                .as_mut()
                .is_some_and(|composer| composer.commit(&props, now));
            part.props = Some(props);
            if again {
                app.redraw();
            }
        }
        Some(Held::Picker) => {
            let focused = app.is_focused(FocusTargetId::Composer);
            let part = &mut app.screen.composer;
            part.picker_drawn = part.picker.clone();
            if let Some(action) = part.picker.focus_effect(focused) {
                run_picker_action(app, cx, action);
            }
        }
        Some(Held::Entry) => {
            let part = &mut app.screen.composer;
            part.entry_drawn = part.entry.clone();
        }
        None => {}
    }
}

/// Text from the terminal before it is split into keys.
pub fn chunk(app: &mut App, _cx: &mut Cx<App>, text: &str) {
    let now = app.services.clock.now_ms();
    let part = &mut app.screen.composer;
    match part.held {
        Some(Held::Composer(_)) => {
            if let Some(composer) = &mut part.composer {
                composer.on_raw_chunk(text, now);
            }
        }
        Some(Held::Picker) => part.picker.on_raw_chunk(text, now),
        _ => {}
    }
}

/// One key, against the state as last drawn.
pub fn input(app: &mut App, cx: &mut Cx<App>, key: &KeyInput) {
    let now = app.services.clock.now_ms();
    match app.screen.composer.held {
        Some(Held::Composer(_)) => composer_key(app, cx, key, now),
        Some(Held::Picker) => {
            let props = picker_props(app);
            let part = &mut app.screen.composer;
            let actions = part.picker.input(
                &part.picker_drawn.clone(),
                &key.input,
                &key.key,
                &props,
                now,
            );
            for action in actions {
                run_picker_action(app, cx, action);
            }
            app.redraw();
        }
        Some(Held::Entry) => {
            let props = entry_props(app);
            let part = &mut app.screen.composer;
            let (Some(state), Some(drawn)) = (part.entry.as_mut(), part.entry_drawn.as_ref())
            else {
                return;
            };
            let actions = state.input(drawn, &key.input, &key.key, &props);
            for action in actions {
                run_entry_action(app, cx, action);
            }
            app.redraw();
        }
        None => {}
    }
}

/// A key for the prompt composer, with what it asks for carried out in order.
fn composer_key(app: &mut App, cx: &mut Cx<App>, key: &KeyInput, now: Millis) {
    let live = ComposerLive {
        now,
        input_blocked: app.state.tool_approval_resolver.is_some(),
        stdin: StdinDebugState::default(),
    };
    let part = &mut app.screen.composer;
    let ComposerPart {
        composer,
        props,
        ids,
        ..
    } = part;
    let (Some(composer), Some(props)) = (composer.as_mut(), props.as_ref()) else {
        return;
    };
    let ids = ids.get_or_insert_with(|| AtomicTokenIds::new(now));
    let requests = composer.key(props, &key.input, &key.key, live, ids);
    run_requests(app, cx, requests);
    // A key may have started a timer (a paste burst settling): the drawing that follows sets
    // the screen's timer for it.
    app.redraw();
}

/// Carries out what the composer asked for, in the order it asked.
fn run_requests(app: &mut App, cx: &mut Cx<App>, requests: Vec<ComposerRequest>) {
    for request in requests {
        match request {
            ComposerRequest::ChangeInput { value, cursor } => {
                handle_change_input(app, cx, value, cursor);
            }
            ComposerRequest::RegisterPaste { label, content } => {
                handle_register_paste(app, cx, label, content);
            }
            ComposerRequest::PasteImage => handle_paste_image(app, cx, false),
            ComposerRequest::Submit => handle_submit(app, cx),
            // The reference passes no handler for it.
            ComposerRequest::Interrupt => {}
            ComposerRequest::Redraw => handle_redraw(app, cx),
            ComposerRequest::Transcript => open_workbench(app, cx, WorkbenchView::Transcript),
            ComposerRequest::ExternalEditor => handle_external_editor(app, cx),
            ComposerRequest::SendNow => handle_send_now(app, cx),
            ComposerRequest::RegisterFile { token, path } => register_file(app, token, path),
            ComposerRequest::Cancel => handle_cancel(app, cx),
            ComposerRequest::HistoryUp => handle_history_up(app, cx),
            ComposerRequest::HistoryDown => handle_history_down(app, cx),
            ComposerRequest::OpenProviderPicker => open_provider_picker(app, cx),
            ComposerRequest::OpenModelPicker => open_model_picker(app, cx),
            ComposerRequest::CycleMode => cycle_mode_with_notice(app, cx),
            ComposerRequest::Quit => handle_quit(app, cx),
            ComposerRequest::ListWorkspaceFiles { root, request } => {
                list_files(app, cx, root, request);
            }
        }
    }
}

/// Remembers that `token` stands for the file at `path`, replacing an earlier entry for the
/// token and otherwise adding one.
fn register_file(app: &mut App, token: String, path: String) {
    let attachment = FileAttachment {
        path,
        content: None,
        hash: None,
    };
    let files = &mut app.state.file_attachments;
    match files.iter_mut().find(|(existing, _)| *existing == token) {
        Some(entry) => entry.1 = attachment,
        None => files.push((token, attachment)),
    }
}

/// Lists the workspace's files off the main thread and gives the answer to the composer, if
/// that composer is still the one that asked.
fn list_files(app: &mut App, cx: &mut Cx<App>, root: String, request: u64) {
    let flavor = app.services.host.flavor();
    let mount = app.screen.composer.mounts;
    cx.spawn(
        "list-workspace-files",
        move || list_workspace_files(&root, flavor),
        move |app, _cx, files| {
            let part = &mut app.screen.composer;
            if part.mounts != mount {
                return;
            }
            if let Some(composer) = &mut part.composer {
                composer.receive_workspace_files(request, files);
                app.redraw();
            }
        },
    );
}

/// Carries out what the plan picker asked for.
fn run_picker_action(app: &mut App, cx: &mut Cx<App>, action: PlanActionPickerAction) {
    match action {
        PlanActionPickerAction::Select(value) => handle_plan_action(app, cx, value),
        PlanActionPickerAction::Cancel => handle_cancel(app, cx),
        // Takes the keys back without changing which target is meant to have them.
        PlanActionPickerAction::Focus(target) => app.focus.focus(target.id()),
    }
}

/// Carries out what the plan note box asked for.
fn run_entry_action(app: &mut App, cx: &mut Cx<App>, action: TextEntryPanelAction) {
    match action {
        TextEntryPanelAction::Submit(value) => {
            app.state.initial_revision_text.set(String::new());
            handle_plan_feedback_submit(app, cx, &value);
        }
        TextEntryPanelAction::Cancel => {
            app.state.plan_flow.update(cancel_plan_feedback);
        }
    }
}

/// The time of day at which the component next changes by itself.
pub fn next_deadline(app: &App) -> Option<Millis> {
    let part = &app.screen.composer;
    match part.held {
        Some(Held::Composer(_)) => {
            let props = part.props.as_ref()?;
            part.composer
                .as_ref()?
                .next_deadline(props, app.services.clock.now_ms())
        }
        Some(Held::Picker) => part.picker.next_deadline(),
        _ => None,
    }
}

/// Makes the change that is due.
pub fn poll(app: &mut App, cx: &mut Cx<App>) {
    let now = app.services.clock.now_ms();
    match app.screen.composer.held {
        Some(Held::Composer(_)) => {
            let live = ComposerLive {
                now,
                input_blocked: app.state.tool_approval_resolver.is_some(),
                stdin: StdinDebugState::default(),
            };
            let ComposerPart {
                composer,
                props,
                ids,
                ..
            } = &mut app.screen.composer;
            let (Some(composer), Some(props)) = (composer.as_mut(), props.as_ref()) else {
                return;
            };
            let ids = ids.get_or_insert_with(|| AtomicTokenIds::new(now));
            let requests = composer.poll(props, live, ids);
            run_requests(app, cx, requests);
            app.redraw();
        }
        Some(Held::Picker) => {
            let actions = app.screen.composer.picker.poll(now);
            for action in actions {
                run_picker_action(app, cx, action);
            }
            app.redraw();
        }
        _ => {}
    }
}
