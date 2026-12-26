//! The overlays that choose who answers: the providers and their setup, the models, the
//! reasoning level and the sign-in. Port of the parts of `OverlayPanels.tsx` that render
//! `ProviderPicker`, `ProviderSetupPrompt`, `ModelPickerScreen`, `ReasoningPicker` and
//! `AuthPanel`, with the callbacks the reference hands them.
//!
//! None of these panels waits for an answer of its own: probes, model discovery and the
//! sign-in check write into the application's state, and the panels show what is there at
//! each drawing. A component that keeps layout-dependent state (the provider and model
//! pickers) makes it when it is first drawn, as the reference's first render does, because
//! only then is the room the shell gives it known.

use std::sync::Arc;

use ubume_core::config::settings::AuthPreference;
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_core::provider_launcher::local_backend::resolve_local_backend;
use ubume_core::provider_launcher::registry::find_provider;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderConfig, ProviderId, ProviderPickerAction,
};
use ubume_core::provider_runtime::registry::get_provider_setup_plan;
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_core::providers::registry::get_backend_provider;
use ubume_core::providers::types::BackendProvider;
use ubume_core::session::types::Screen;
use ubume_core::time::Zone;
use ubume_layout::{BoxNode, Element};
use ubume_term::input::KeyInput;
use ubume_ui::chrome::app_shell::PanelContexts;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::auth_panel::{
    AuthPanelAction, AuthPanelProps, AuthPanelProvider, input as auth_input, view as auth_view,
};
use ubume_ui::panels::model_picker_screen::{
    ModelPickerAction, ModelPickerProps, ModelPickerState, PickerLayout, view as model_view,
};
use ubume_ui::panels::provider_picker::{
    ProviderPickerEvent, ProviderPickerProps, ProviderPickerState, view as provider_view,
};
use ubume_ui::panels::provider_setup_prompt::{ProviderSetupEvent, ProviderSetupPrompt};
use ubume_ui::panels::reasoning_budget_picker::{
    ReasoningBudgetPickerAction, ReasoningBudgetPickerProps, ReasoningBudgetPickerState,
    view as budget_view,
};
use ubume_ui::panels::selection_panel::{
    SelectionPanelAction, SelectionPanelState, view as selection_view,
};
use ubume_ui::panels::simple_pickers::{
    PickerSpec, ReasoningPicker, ReasoningPickerInputs, reasoning_picker,
};

use super::panel::Panel;
use crate::app::App;
use crate::app::lifecycle::use_focus_routing::return_to_chat_mode;
use crate::app::models::use_active_model_metadata::{
    current_reasoning_capabilities, current_reasoning_source_label,
};
use crate::app::models::use_model_catalog::refresh_auth_status;
use crate::app::models::use_model_picker_model::{ModelPicker, model_picker};
use crate::app::models::use_model_selection::{
    set_model_and_reasoning_with_notice, set_reasoning_with_notice,
};
use crate::app::providers::use_provider_route::{
    cancel_local_selection, handle_provider_action, probe_local_backends, run_provider_setup,
};
use crate::app::settings::use_settings::set_auth_preference_with_notice;
use crate::runtime::effects::Effect;
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// The key the component of `screen` is given, when the screen is one of this file's and its
/// component has one. Where the reference writes `screen === x && thing && <Panel/>`, or shows
/// one of two components, the key says which case holds.
pub fn key(app: &App, screen: Screen) -> Option<String> {
    match screen {
        Screen::ProviderSetup => Some(
            if app.state.provider_setup.get().is_some() {
                "set-up"
            } else {
                "nothing"
            }
            .to_string(),
        ),
        Screen::ReasoningPicker => Some(
            match reasoning_inputs(app, reasoning_picker) {
                ReasoningPicker::Budget { .. } => "budget",
                ReasoningPicker::Levels(_) => "levels",
            }
            .to_string(),
        ),
        _ => None,
    }
}

/// The panel `screen` shows, when it is one of this file's.
pub fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    match screen {
        Screen::ProviderPicker => Some(Box::new(ProviderPickerPanel::default())),
        Screen::ProviderSetup => {
            let provider = (*app.state.provider_setup.get())?;
            let state = setup_prompt(app, provider).state();
            Some(Box::new(ProviderSetupPanel {
                drawn: state.clone(),
                state,
            }))
        }
        Screen::ModelPicker => Some(Box::new(ModelPickerPanel::default())),
        Screen::ReasoningPicker => Some(match reasoning_inputs(app, reasoning_picker) {
            ReasoningPicker::Budget { control, value } => {
                let state = ReasoningBudgetPickerState::new(&control, &value);
                Box::new(ReasoningBudgetPanel {
                    drawn: state.clone(),
                    state,
                })
            }
            ReasoningPicker::Levels(spec) => {
                let state = spec.state();
                Box::new(ReasoningLevelsPanel {
                    drawn: state.clone(),
                    state,
                })
            }
        }),
        Screen::AuthPanel => Some(Box::new(AuthPanelView)),
        _ => None,
    }
}

/// Where a picker gets its size: the terminal, and what the shell gives the panel once it is
/// known.
fn picker_layout(app: &App, room: Option<&PanelContexts>) -> PickerLayout {
    let viewport = app.state.viewport.get();
    PickerLayout {
        layout: Some(viewport.layout()),
        content_width: Some(viewport.content_width),
        panel_layout: None,
        shell_panel_layout: room.map(|room| room.panel_layout),
        active_panel_layout: room.map(|room| room.active_panel_layout),
        available_rows: room.map(|room| room.available_rows),
        app_layout_budget: room.map(|room| room.budget),
        no_ascii_logo: app.services.host.env.get("UBUME_NO_ASCII_LOGO") == Some("1"),
    }
}

// ─── Provider picker ─────────────────────────────────────────────────────────────────────

/// What the provider picker is drawn from, besides the list.
struct ProviderPickerInputs {
    active_local_backend: LocalBackendId,
    local_selection_message: Option<String>,
    debug_layout: bool,
}

fn provider_inputs(app: &App) -> ProviderPickerInputs {
    let config = app.state.provider_workspace_config.get();
    let route_backend = config
        .active_route
        .as_ref()
        .filter(|route| route.provider_id == ProviderId::Local)
        .and_then(|route| route.local_backend);
    ProviderPickerInputs {
        active_local_backend: resolve_local_backend(config, route_backend),
        local_selection_message: app
            .state
            .selection_coordinator
            .candidate
            .as_ref()
            .and_then(|candidate| candidate.local())
            .and_then(|local| local.message),
        debug_layout: app.services.host.env.get("UBUME_DEBUG_LAYOUT") == Some("1"),
    }
}

fn provider_props<'a>(
    app: &'a App,
    inputs: &'a ProviderPickerInputs,
    focused: bool,
) -> ProviderPickerProps<'a> {
    ProviderPickerProps {
        providers: &app.derived.providers,
        active_local_backend: inputs.active_local_backend,
        local_backend_statuses: app.state.local_backend_statuses.get(),
        local_selection_message: inputs.local_selection_message.as_deref(),
        focused,
        debug_layout: inputs.debug_layout,
    }
}

/// The provider picker: its state as it is now and as last drawn.
#[derive(Default)]
struct ProviderPickerPanel {
    shown: Option<(ProviderPickerState, ProviderPickerState)>,
    /// What the list was last taken in from: the providers and the Local backend.
    seen: Option<(Vec<ProviderConfig>, LocalBackendId)>,
}

/// What closing the provider picker does, in the reference's order.
fn close_provider_picker(app: &mut App, cx: &mut Cx<App>) {
    handle_provider_action(
        app,
        cx,
        ProviderId::Local,
        ProviderPickerAction::Cancel,
        None,
    );
    app.state.model_picker_open = false;
    app.state.pending_route_provider_id.set(None);
    app.state.screen.set(Screen::Main);
}

impl Panel for ProviderPickerPanel {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        match self.shown {
            Some(_) => vec![Mounted::new(FocusTargetId::ProviderPicker.id(), true)],
            None => Vec::new(),
        }
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let layout = picker_layout(app, Some(room));
        let inputs = provider_inputs(app);
        let focused = app.is_focused(FocusTargetId::ProviderPicker);
        let props = provider_props(app, &inputs, focused);
        if self.shown.is_none() {
            let initial = *app.state.pending_route_provider_id.get();
            let state = ProviderPickerState::new(&props, initial, &layout);
            self.seen = Some((app.derived.providers.clone(), inputs.active_local_backend));
            self.shown = Some((state.clone(), state));
        }
        let Some((state, _)) = &self.shown else {
            return BoxNode::new().into();
        };
        provider_view(&props, state, &app.derived.theme, &layout)
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let Some((state, drawn)) = &mut self.shown else {
            return;
        };
        let layout = picker_layout(app, room);
        let inputs = provider_inputs(app);
        let focused = app.is_focused(FocusTargetId::ProviderPicker);
        let props = provider_props(app, &inputs, focused);
        let before = state.clone();
        let unchanged = self.seen.as_ref().is_some_and(|(providers, backend)| {
            *providers == app.derived.providers && *backend == inputs.active_local_backend
        });
        if unchanged {
            state.sync_effects(&layout);
        } else {
            self.seen = Some((app.derived.providers.clone(), inputs.active_local_backend));
            state.sync(&props, &layout);
        }
        let changed = *state != before;
        *drawn = state.clone();
        if changed {
            app.redraw();
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let Some((state, drawn)) = &mut self.shown else {
            return;
        };
        let layout = picker_layout(app, room);
        let inputs = provider_inputs(app);
        let focused = app.is_focused(FocusTargetId::ProviderPicker);
        let events = state.input(
            drawn,
            &key.input,
            &key.key,
            &provider_props(app, &inputs, focused),
            &layout,
        );
        for event in events {
            match event {
                ProviderPickerEvent::Action {
                    provider_id,
                    action,
                    local_backend,
                    with_local_backend,
                } => handle_provider_action(
                    app,
                    cx,
                    provider_id,
                    action,
                    with_local_backend.then_some(local_backend).flatten(),
                ),
                ProviderPickerEvent::Cancel => close_provider_picker(app, cx),
                ProviderPickerEvent::LocalBackendsOpen => probe_local_backends(app, cx),
                ProviderPickerEvent::LocalBackendsLeave => cancel_local_selection(app, cx),
            }
        }
    }
}

// ─── Provider setup ──────────────────────────────────────────────────────────────────────

/// The prompt for `provider`: its name, the executable that was not found and the plan for
/// this platform.
fn setup_prompt(app: &App, provider: ProviderId) -> ProviderSetupPrompt {
    let found = find_provider(&app.derived.providers, provider);
    let plan = get_provider_setup_plan(provider, app.services.host.platform.is_windows());
    ProviderSetupPrompt::new(
        found.map_or(provider.id(), |found| found.display_name.as_str()),
        found
            .and_then(|found| found.launch_command.as_ref())
            .map_or(provider.id(), |command| command.executable.as_str()),
        plan.install_command.as_deref(),
        &plan.setup_command,
    )
}

/// The prompt that offers to install a provider's tool.
struct ProviderSetupPanel {
    state: SelectionPanelState,
    drawn: SelectionPanelState,
}

impl Panel for ProviderSetupPanel {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ProviderSetup.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let Some(provider) = *app.state.provider_setup.get() else {
            return BoxNode::new().into();
        };
        setup_prompt(app, provider).view(
            &self.state,
            &app.derived.theme,
            Some(&room.panel_layout),
            app.is_focused(FocusTargetId::ProviderSetup),
        )
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        if let Some(provider) = *app.state.provider_setup.get() {
            let prompt = setup_prompt(app, provider);
            let props = prompt.props(app.is_focused(FocusTargetId::ProviderSetup));
            let before = self.state.clone();
            self.state
                .sync_effects(&props, room.map(|room| &room.panel_layout));
            if self.state != before {
                app.redraw();
            }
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
        let Some(provider) = *app.state.provider_setup.get() else {
            return;
        };
        let prompt = setup_prompt(app, provider);
        let props = prompt.props(app.is_focused(FocusTargetId::ProviderSetup));
        let actions = self.state.input(
            &self.drawn,
            &key.input,
            &key.key,
            &props,
            room.map(|room| &room.panel_layout),
        );
        for action in actions {
            match prompt.event(action) {
                Some(ProviderSetupEvent::Install) => run_provider_setup(app, cx, provider),
                Some(ProviderSetupEvent::Cancel) => {
                    app.state.provider_setup.set(None);
                    app.state.screen.set(Screen::ProviderPicker);
                }
                None => {}
            }
        }
    }
}

// ─── Model picker ────────────────────────────────────────────────────────────────────────

/// What the model picker is drawn from, worked out as `OverlayPanels` does.
struct ModelInputs {
    picker: ModelPicker,
    is_loading: bool,
    refresh_message: Option<String>,
}

fn model_inputs(app: &App) -> ModelInputs {
    let picker = model_picker(app);
    let refreshing = app
        .state
        .provider_model_loading
        .get()
        .get(&picker.provider_id)
        .copied()
        == Some(true);
    let is_loading = picker.models.is_empty()
        && ((picker.provider_id == ProviderId::Openai && *app.state.model_capabilities_busy.get())
            || refreshing);
    let refresh_message = refresh_message(refreshing, &picker.empty_message);
    ModelInputs {
        picker,
        is_loading,
        refresh_message,
    }
}

/// Text under the model list explaining an empty or stale inventory: a refresh in progress,
/// or a discovery problem worth repeating. Generic "no models" text is not repeated.
fn refresh_message(refreshing: bool, empty_message: &str) -> Option<String> {
    if refreshing {
        return Some("Refreshing model inventory…".to_string());
    }
    // `/fail|unverified|…/i`: the words are ASCII, which folds the way ASCII lowercasing does.
    let lowered = empty_message.to_ascii_lowercase();
    [
        "fail",
        "unverified",
        "cached",
        "credentials",
        "unable",
        "timed",
        "removed",
        "unavailable",
        "unsupported",
    ]
    .iter()
    .any(|word| lowered.contains(word))
    .then(|| empty_message.to_string())
}

fn model_props(inputs: &ModelInputs, focused: bool) -> ModelPickerProps<'_> {
    let picker = &inputs.picker;
    ModelPickerProps {
        models: &picker.models,
        current_model: &picker.current_model,
        current_reasoning: &picker.current_reasoning,
        active_provider_label: &picker.provider_label,
        is_loading: inputs.is_loading,
        empty_message: Some(&picker.empty_message),
        route_text_override: None,
        refresh: true,
        refresh_message: inputs.refresh_message.as_deref(),
        focused,
    }
}

/// Whether the picker groups Gemini effort variants for this provider label.
fn groups_gemini_variants(label: &str) -> bool {
    label == "Google" || label.to_lowercase().contains("antigravity")
}

/// What the draft of the model picker is kept valid for.
type ModelSyncDependencies = (Vec<CodexModelCapability>, String, String, bool);

fn model_dependencies(picker: &ModelPicker) -> ModelSyncDependencies {
    (
        picker.models.clone(),
        picker.current_model.clone(),
        picker.current_reasoning.clone(),
        groups_gemini_variants(&picker.provider_label),
    )
}

/// The model picker: its state as it is now and as last drawn.
#[derive(Default)]
struct ModelPickerPanel {
    shown: Option<(ModelPickerState, ModelPickerState)>,
    /// Keeps the draft valid when the list or the active choice changes.
    sync: Effect<ModelSyncDependencies>,
}

/// What choosing a model does: the picker no longer counts as open, then the change starts.
fn select_picked_model(
    app: &mut App,
    cx: &mut Cx<App>,
    provider: ProviderId,
    model: &str,
    reasoning: &str,
) {
    app.state.model_picker_open = false;
    set_model_and_reasoning_with_notice(app, cx, model, reasoning, Some(provider), None);
}

/// What closing the model picker does, in the reference's order.
fn close_model_picker(app: &mut App, cx: &mut Cx<App>, provider: ProviderId) {
    handle_provider_action(app, cx, provider, ProviderPickerAction::Cancel, None);
    app.state.model_picker_open = false;
    app.state.pending_route_provider_id.set(None);
    return_to_chat_mode(app, "unknown");
}

impl Panel for ModelPickerPanel {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        match self.shown {
            Some(_) => vec![Mounted::new(FocusTargetId::ModelPicker.id(), true)],
            None => Vec::new(),
        }
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let layout = picker_layout(app, Some(room));
        let inputs = model_inputs(app);
        let props = model_props(&inputs, app.is_focused(FocusTargetId::ModelPicker));
        if self.shown.is_none() {
            let state = ModelPickerState::new(&props, &layout);
            // The effect's first run is the state's creation.
            self.sync.due(model_dependencies(&inputs.picker));
            self.shown = Some((state.clone(), state));
        }
        let Some((state, _)) = &self.shown else {
            return BoxNode::new().into();
        };
        model_view(&props, state, &app.derived.theme, &layout)
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        let Some((state, drawn)) = &mut self.shown else {
            return;
        };
        let layout = picker_layout(app, room);
        let inputs = model_inputs(app);
        let props = model_props(&inputs, app.is_focused(FocusTargetId::ModelPicker));
        let before = state.clone();
        if self.sync.due(model_dependencies(&inputs.picker)) {
            state.sync(&props, &layout);
        } else {
            state.sync_effects(&props, &layout);
        }
        let changed = *state != before;
        *drawn = state.clone();
        if changed {
            app.redraw();
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let Some((state, drawn)) = &mut self.shown else {
            return;
        };
        let layout = picker_layout(app, room);
        let inputs = model_inputs(app);
        let provider = inputs.picker.provider_id;
        let props = model_props(&inputs, app.is_focused(FocusTargetId::ModelPicker));
        let actions = state.input(drawn, &key.input, &key.key, &props, &layout);
        for action in actions {
            match action {
                ModelPickerAction::Select { model, reasoning } => {
                    select_picked_model(app, cx, provider, &model, &reasoning);
                }
                ModelPickerAction::Refresh => handle_provider_action(
                    app,
                    cx,
                    provider,
                    ProviderPickerAction::RefreshModels,
                    None,
                ),
                ModelPickerAction::Cancel(_) => close_model_picker(app, cx, provider),
            }
        }
    }

    fn unmount(&mut self, _app: &mut App, _cx: &mut Cx<App>) {
        if let Some((state, _)) = &self.shown {
            state.unmount();
        }
    }
}

// ─── Reasoning picker ────────────────────────────────────────────────────────────────────

/// Works `f` out for the reasoning picker's props as `OverlayPanels` gives them.
fn reasoning_inputs<T>(app: &App, f: impl FnOnce(&ReasoningPickerInputs<'_>) -> T) -> T {
    let route = &app.derived.active_route;
    let capability = app.derived.model_capability();
    let current = route
        .reasoning
        .clone()
        .unwrap_or_else(|| app.derived.runtime().reasoning_level.clone());
    f(&ReasoningPickerInputs {
        control: capability.and_then(|capability| capability.reasoning_control.as_ref()),
        current_reasoning: &current,
        current_model: &route.model_id,
        reasoning_levels: current_reasoning_capabilities(app),
        default_reasoning: capability
            .and_then(|capability| capability.default_reasoning_level.as_deref()),
        source_label: current_reasoning_source_label(app),
    })
}

/// The level list of the reasoning picker, as the application's data gives it now.
fn levels_spec(app: &App) -> Option<PickerSpec> {
    match reasoning_inputs(app, reasoning_picker) {
        ReasoningPicker::Levels(spec) => Some(spec),
        ReasoningPicker::Budget { .. } => None,
    }
}

/// The list of reasoning levels.
struct ReasoningLevelsPanel {
    state: SelectionPanelState,
    drawn: SelectionPanelState,
}

impl Panel for ReasoningLevelsPanel {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ReasoningPicker.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        match levels_spec(app) {
            Some(spec) => {
                let props = spec.props(app.is_focused(spec.focus_id));
                selection_view(
                    &props,
                    &self.state,
                    &app.derived.theme,
                    Some(&room.panel_layout),
                )
            }
            None => BoxNode::new().into(),
        }
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        if let Some(spec) = levels_spec(app) {
            let props = spec.props(app.is_focused(spec.focus_id));
            let before = self.state.clone();
            self.state
                .sync_effects(&props, room.map(|room| &room.panel_layout));
            if self.state != before {
                app.redraw();
            }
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
        let Some(spec) = levels_spec(app) else {
            return;
        };
        let props = spec.props(app.is_focused(spec.focus_id));
        let actions = self.state.input(
            &self.drawn,
            &key.input,
            &key.key,
            &props,
            room.map(|room| &room.panel_layout),
        );
        for action in actions {
            match action {
                SelectionPanelAction::Select(value) => set_reasoning_with_notice(app, cx, &value),
                SelectionPanelAction::Cancel => app.state.screen.set(Screen::Main),
                SelectionPanelAction::Highlight(_) | SelectionPanelAction::Replay => {}
            }
        }
    }
}

/// The control of the active model when it is a token budget.
fn budget_control(app: &App) -> Option<ReasoningControl> {
    reasoning_inputs(app, |inputs| inputs.control.cloned())
        .filter(|control| matches!(control, ReasoningControl::Budget { .. }))
}

/// The editor of a token budget.
struct ReasoningBudgetPanel {
    state: ReasoningBudgetPickerState,
    drawn: ReasoningBudgetPickerState,
}

impl Panel for ReasoningBudgetPanel {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::ReasoningPicker.id(), true)]
    }

    fn view(&mut self, app: &App, _room: &PanelContexts) -> Element {
        match budget_control(app) {
            Some(control) => budget_view(
                &ReasoningBudgetPickerProps {
                    control: &control,
                    focused: app.is_focused(FocusTargetId::ReasoningPicker),
                },
                &self.state,
            ),
            None => BoxNode::new().into(),
        }
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {
        self.drawn = self.state.clone();
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        _room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let Some(control) = budget_control(app) else {
            return;
        };
        let props = ReasoningBudgetPickerProps {
            control: &control,
            focused: app.is_focused(FocusTargetId::ReasoningPicker),
        };
        let actions = self.state.input(&self.drawn, &key.input, &key.key, &props);
        for action in actions {
            match action {
                ReasoningBudgetPickerAction::Select(value) => {
                    set_reasoning_with_notice(app, cx, &value);
                }
                ReasoningBudgetPickerAction::Cancel => app.state.screen.set(Screen::Main),
            }
        }
    }
}

// ─── Auth panel ──────────────────────────────────────────────────────────────────────────

/// The three texts of the backend prompts go to now, as the sign-in panel shows them.
fn auth_provider(app: &App) -> AuthPanelProvider {
    let backend: Arc<dyn BackendProvider> = match &app.services.provider_override {
        Some(provider) => Arc::clone(provider),
        None => {
            let backend: Arc<dyn BackendProvider> = Arc::from(get_backend_provider(
                &app.derived.runtime().provider,
                &app.services.host,
            ));
            app.services.registry.create_routed_provider(
                app.derived.active_route.clone(),
                backend,
                app.state.provider_workspace_config.get().clone(),
                None,
                None,
            )
        }
    };
    AuthPanelProvider::from_backend(&*backend)
}

/// The sign-in panel: it keeps no state of its own.
struct AuthPanelView;

fn with_auth_props<T>(
    app: &App,
    room: Option<&PanelContexts>,
    f: impl FnOnce(&AuthPanelProps<'_>) -> T,
) -> T {
    let provider = auth_provider(app);
    f(&AuthPanelProps {
        provider: &provider,
        auth_preference: app.state.auth_preference.get().id(),
        auth_status: app.state.auth_status.get(),
        auth_status_busy: *app.state.auth_status_busy.get(),
        panel_layout: room.map(|room| room.panel_layout),
        zone: Zone::Local,
        focused: app.is_focused(FocusTargetId::AuthPanel),
    })
}

impl Panel for AuthPanelView {
    fn mounted(&self, _app: &App) -> Vec<Mounted> {
        vec![Mounted::new(FocusTargetId::AuthPanel.id(), true)]
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        with_auth_props(app, Some(room), |props| {
            auth_view(props, &app.derived.theme)
        })
    }

    fn drawn(&mut self, _app: &mut App, _cx: &mut Cx<App>, _room: Option<&PanelContexts>) {}

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        let actions = with_auth_props(app, room, |props| auth_input(&key.input, &key.key, props));
        for action in actions {
            match action {
                AuthPanelAction::SetPreference(value) => {
                    if let Some(preference) = AuthPreference::from_id(&value) {
                        set_auth_preference_with_notice(app, cx, preference);
                    }
                }
                AuthPanelAction::RefreshAuthStatus => refresh_auth_status(app, cx, false),
                AuthPanelAction::Close => app.state.screen.set(Screen::Main),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_message_is_shown_while_refreshing_and_for_problems_only() {
        assert_eq!(
            refresh_message(true, "anything").as_deref(),
            Some("Refreshing model inventory…")
        );
        assert_eq!(refresh_message(false, "No models available."), None);
        assert_eq!(
            refresh_message(false, "Discovery FAILED: timeout").as_deref(),
            Some("Discovery FAILED: timeout")
        );
        for word in [
            "unverified",
            "cached",
            "credentials",
            "unable",
            "timed out",
            "removed",
            "unavailable",
            "unsupported",
        ] {
            assert!(
                refresh_message(false, &format!("The list is {word}.")).is_some(),
                "{word}"
            );
        }
        // The Kelvin sign does not fold to an ASCII letter in a pattern without the u flag.
        assert_eq!(refresh_message(false, "No \u{212a}nown models"), None);
    }

    #[test]
    fn gemini_variants_are_grouped_for_google_and_antigravity_only() {
        assert!(groups_gemini_variants("Google"));
        assert!(groups_gemini_variants("Google Antigravity"));
        assert!(!groups_gemini_variants("google"));
        assert!(!groups_gemini_variants("OpenAI"));
    }
}
