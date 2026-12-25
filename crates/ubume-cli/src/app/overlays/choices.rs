//! The overlays that are one list of choices or one line of text: the mode, the theme, the
//! permissions and the startup logo, header and animation.

use ubume_core::config::runtime_types::{ApprovalPolicy, NetworkAccess, SandboxMode};
use ubume_core::config::settings::{Mode, StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::session::types::Screen;
use ubume_json::{Object, Value};
use ubume_layout::{BoxNode, Element};
use ubume_term::input::KeyInput;
use ubume_text::js;
use ubume_ui::chrome::app_shell::PanelContexts;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::permissions_panel::{PermissionsPanel, PermissionsPanelEvent};
use ubume_ui::panels::selection_panel::{
    SelectionItem, SelectionPanelAction, SelectionPanelState, view as selection_view,
};
use ubume_ui::panels::simple_pickers::{PickerSpec, mode_picker, theme_picker};
use ubume_ui::panels::text_entry_panel::{
    TextEntryPanelAction, TextEntryPanelProps, TextEntryPanelState, view as entry_view,
};
use ubume_ui::theme::{Theme, ThemeToken};

use super::panel::Panel;
use super::use_overlay_routing::handle_permissions_panel_action;
use crate::app::models::use_model_selection::{set_mode_with_notice, set_plan_mode_with_notice};
use crate::app::settings::use_settings::{
    add_writable_root_with_notice, remove_writable_root_with_notice,
    set_approval_policy_with_notice, set_network_access_with_notice, set_sandbox_mode_with_notice,
};
use crate::app::settings::use_startup_logo_commit::commit_startup_logo_style;
use crate::app::settings::use_theme_commit::repaint_committed_theme;
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use crate::runtime::focus::Mounted;

/// What a panel of this file keeps between keys.
enum Body {
    /// A selection list: its state now and as last drawn.
    Select {
        state: SelectionPanelState,
        drawn: SelectionPanelState,
    },
    /// The one-line text prompt.
    Entry {
        state: TextEntryPanelState,
        drawn: TextEntryPanelState,
    },
}

/// A list of choices, or the prompt for one line of text.
struct Choices {
    screen: Screen,
    body: Body,
}

/// The panel `screen` shows, when it is one of this file's.
pub fn open(app: &App, screen: Screen) -> Option<Box<dyn Panel>> {
    let body = if screen == Screen::PermissionsAddWritableRoot {
        let state = TextEntryPanelState::new("");
        Body::Entry {
            drawn: state.clone(),
            state,
        }
    } else {
        let state = spec(app, screen)?.state();
        Body::Select {
            drawn: state.clone(),
            state,
        }
    };
    Some(Box::new(Choices { screen, body }))
}

fn policy_items<T: Copy + PartialEq>(
    all: &[T],
    current: T,
    label: impl Fn(T) -> &'static str,
    id: impl Fn(T) -> &'static str,
) -> Vec<SelectionItem> {
    all.iter()
        .map(|&item| {
            let text = if item == current {
                format!("{}  ✓", label(item))
            } else {
                label(item).to_string()
            };
            SelectionItem::new(text, id(item))
        })
        .collect()
}

/// A picker whose highlight starts on `initial` and whose current choice is marked.
fn startup_picker(
    focus_id: FocusTargetId,
    title: &'static str,
    subtitle: &str,
    items: Vec<SelectionItem>,
    initial: &str,
) -> PickerSpec {
    PickerSpec {
        initial_value: Some(initial.to_string()),
        ..policy_picker(focus_id, title, subtitle, items)
    }
}

fn policy_picker(
    focus_id: FocusTargetId,
    title: &'static str,
    subtitle: &str,
    items: Vec<SelectionItem>,
) -> PickerSpec {
    PickerSpec {
        focus_id,
        title,
        subtitle: subtitle.to_string(),
        items,
        initial_value: None,
        previews: false,
    }
}

fn provider_managed(app: &App) -> bool {
    app.derived.active_route.provider_id.id() == "google"
}

/// The selection list a screen shows, from the application as last drawn.
fn spec(app: &App, screen: Screen) -> Option<PickerSpec> {
    let runtime = app.derived.runtime();
    let policy = &runtime.policy;
    Some(match screen {
        Screen::ModePicker => mode_picker(runtime.mode.id(), runtime.plan_mode),
        Screen::ThemePicker => theme_picker(&app.state.theme_selection.get().committed_theme),
        Screen::PermissionsPanel => {
            let panel =
                PermissionsPanel::new(runtime, &app.derived.resolved_config, provider_managed(app));
            PickerSpec {
                focus_id: panel.focus_id(),
                title: panel.title,
                subtitle: panel.subtitle.to_string(),
                items: panel.items,
                initial_value: None,
                previews: false,
            }
        }
        Screen::PermissionsApprovalPicker => policy_picker(
            FocusTargetId::PermissionsApprovalPicker,
            "Approval Policy",
            "Choose how Ubume should handle approval prompts.",
            policy_items(
                &[
                    ApprovalPolicy::Inherit,
                    ApprovalPolicy::Untrusted,
                    ApprovalPolicy::OnRequest,
                    ApprovalPolicy::Never,
                ],
                policy.approval_policy,
                ApprovalPolicy::label,
                ApprovalPolicy::id,
            ),
        ),
        Screen::PermissionsSandboxPicker => policy_picker(
            FocusTargetId::PermissionsSandboxPicker,
            "Sandbox Mode",
            "Choose the effective filesystem sandbox for future runs.",
            policy_items(
                &[
                    SandboxMode::Inherit,
                    SandboxMode::ReadOnly,
                    SandboxMode::WorkspaceWrite,
                    SandboxMode::DangerFullAccess,
                ],
                policy.sandbox_mode,
                SandboxMode::label,
                SandboxMode::id,
            ),
        ),
        Screen::PermissionsNetworkPicker => policy_picker(
            FocusTargetId::PermissionsNetworkPicker,
            "Network Access",
            "Choose whether network access is enabled for future runs.",
            policy_items(
                &[
                    NetworkAccess::Inherit,
                    NetworkAccess::Enabled,
                    NetworkAccess::Disabled,
                ],
                policy.network_access,
                NetworkAccess::label,
                NetworkAccess::id,
            ),
        ),
        Screen::PermissionsRemoveWritableRoot => policy_picker(
            FocusTargetId::PermissionsRemoveWritableRoot,
            "Remove Writable Root",
            "Select a configured writable root to remove.",
            policy
                .writable_roots
                .iter()
                .map(|root| SelectionItem::new(root.clone(), root.clone()))
                .collect(),
        ),
        Screen::StartupLogoPicker => {
            let current = *app.state.startup_logo_style.get();
            startup_picker(
                FocusTargetId::StartupLogoPicker,
                "Startup Logo",
                "Choose how Ubume presents itself on startup",
                policy_items(
                    &[
                        StartupLogoStyle::Normal,
                        StartupLogoStyle::Minimal,
                        StartupLogoStyle::Simple,
                    ],
                    current,
                    StartupLogoStyle::label,
                    StartupLogoStyle::id,
                ),
                current.id(),
            )
        }
        Screen::StartupHeaderPicker => {
            let current = *app.state.startup_header_middle_line.get();
            // The mark follows the label here, as the reference builds these labels.
            startup_picker(
                FocusTargetId::StartupHeaderPicker,
                "Middle Line",
                "Startup header only; the bottom model status stays visible",
                policy_items(
                    &[
                        StartupHeaderMiddleLine::Provider,
                        StartupHeaderMiddleLine::Model,
                        StartupHeaderMiddleLine::ProviderModel,
                        StartupHeaderMiddleLine::Usage,
                        StartupHeaderMiddleLine::Hidden,
                    ],
                    current,
                    StartupHeaderMiddleLine::label,
                    StartupHeaderMiddleLine::id,
                ),
                current.id(),
            )
        }
        Screen::StartupAnimationPicker => {
            let on = *app.state.startup_animation.get();
            let mark = |label: &str, current: bool| {
                if current {
                    format!("{label}  ✓")
                } else {
                    label.to_string()
                }
            };
            startup_picker(
                FocusTargetId::StartupAnimationPicker,
                "Startup Animation",
                "Play the logo assembly animation when Ubume starts",
                vec![
                    SelectionItem::new(mark("Enabled", on), "on"),
                    SelectionItem::new(mark("Disabled", !on), "off"),
                ],
                if on { "on" } else { "off" },
            )
        }
        _ => return None,
    })
}

/// The text prompt's props.
fn entry_props(focused: bool) -> TextEntryPanelProps<'static> {
    TextEntryPanelProps {
        title: "Add Writable Root",
        subtitle: "Enter an absolute path or a path relative to the locked workspace.",
        // A JSX attribute string takes its backslashes literally.
        placeholder: "relative\\\\or\\\\absolute\\\\path",
        input_label: "Path",
        footer_hint: "Esc to close · Enter to confirm",
        focused,
    }
}

impl Panel for Choices {
    fn mounted(&self, app: &App) -> Vec<Mounted> {
        let id = match &self.body {
            Body::Entry { .. } => Some(FocusTargetId::PermissionsAddWritableRoot),
            Body::Select { .. } => spec(app, self.screen).map(|spec| spec.focus_id),
        };
        id.map(|id| Mounted::new(id.id(), true))
            .into_iter()
            .collect()
    }

    fn view(&mut self, app: &App, room: &PanelContexts) -> Element {
        let theme: &Theme = &app.derived.theme;
        match &self.body {
            Body::Entry { state, .. } => {
                let focused = app.is_focused(FocusTargetId::PermissionsAddWritableRoot);
                entry_view(&entry_props(focused), state, theme)
            }
            Body::Select { state, .. } => match spec(app, self.screen) {
                Some(spec) => {
                    let props = spec.props(app.is_focused(spec.focus_id));
                    selection_view(&props, state, theme, Some(&room.panel_layout))
                }
                None => BoxNode::new().into(),
            },
        }
    }

    fn drawn(&mut self, app: &mut App, _cx: &mut Cx<App>, room: Option<&PanelContexts>) {
        match &mut self.body {
            Body::Select { state, drawn } => {
                if let Some(spec) = spec(app, self.screen) {
                    let props = spec.props(app.is_focused(spec.focus_id));
                    let before = state.clone();
                    state.sync_effects(&props, room.map(|room| &room.panel_layout));
                    if *state != before {
                        app.redraw();
                    }
                }
                *drawn = state.clone();
            }
            Body::Entry { state, drawn } => *drawn = state.clone(),
        }
    }

    fn input(
        &mut self,
        app: &mut App,
        cx: &mut Cx<App>,
        room: Option<&PanelContexts>,
        key: &KeyInput,
    ) {
        match &mut self.body {
            Body::Select { state, drawn } => {
                let Some(spec) = spec(app, self.screen) else {
                    return;
                };
                let props = spec.props(app.is_focused(spec.focus_id));
                let layout = room.map(|room| &room.panel_layout);
                for action in state.input(drawn, &key.input, &key.key, &props, layout) {
                    run_selection(app, cx, self.screen, action);
                }
            }
            Body::Entry { state, drawn } => {
                let props = entry_props(app.is_focused(FocusTargetId::PermissionsAddWritableRoot));
                for action in state.input(drawn, &key.input, &key.key, &props) {
                    run_entry(app, cx, action);
                }
            }
        }
    }
}

fn run_entry(app: &mut App, cx: &mut Cx<App>, action: TextEntryPanelAction) {
    if let TextEntryPanelAction::Submit(value) = action {
        if js::trim(&value).is_empty() {
            app.append_event(
                Notice::System,
                "Runtime policy",
                "Writable root path cannot be empty.",
            );
            return;
        }
        add_writable_root_with_notice(app, cx, &value);
    }
    app.state.screen.set(Screen::PermissionsPanel);
}

fn run_selection(app: &mut App, cx: &mut Cx<App>, screen: Screen, action: SelectionPanelAction) {
    match screen {
        Screen::ModePicker => match action {
            SelectionPanelAction::Select(value) if value == "plan" => {
                set_plan_mode_with_notice(app, cx, true);
                app.state.screen.set(Screen::Main);
            }
            SelectionPanelAction::Select(value) => {
                if let Some(mode) = Mode::from_id(&value) {
                    set_mode_with_notice(app, cx, mode);
                }
            }
            SelectionPanelAction::Cancel => app.state.screen.set(Screen::Main),
            _ => {}
        },
        Screen::PermissionsPanel => {
            let panel = PermissionsPanel::new(
                app.derived.runtime(),
                &app.derived.resolved_config,
                provider_managed(app),
            );
            match panel.event(action) {
                Some(PermissionsPanelEvent::Select(choice)) => {
                    handle_permissions_panel_action(app, cx, choice);
                }
                Some(PermissionsPanelEvent::Cancel) => app.state.screen.set(Screen::Main),
                None => {}
            }
        }
        Screen::PermissionsApprovalPicker
        | Screen::PermissionsSandboxPicker
        | Screen::PermissionsNetworkPicker
        | Screen::PermissionsRemoveWritableRoot => match action {
            SelectionPanelAction::Select(value) => {
                match screen {
                    Screen::PermissionsApprovalPicker => {
                        if let Some(next) = ApprovalPolicy::from_id(&value) {
                            set_approval_policy_with_notice(app, cx, next);
                        }
                    }
                    Screen::PermissionsSandboxPicker => {
                        if let Some(next) = SandboxMode::from_id(&value) {
                            set_sandbox_mode_with_notice(app, cx, next);
                        }
                    }
                    Screen::PermissionsNetworkPicker => {
                        if let Some(next) = NetworkAccess::from_id(&value) {
                            set_network_access_with_notice(app, cx, next);
                        }
                    }
                    _ => remove_writable_root_with_notice(app, cx, &value),
                }
                app.state.screen.set(Screen::PermissionsPanel);
            }
            SelectionPanelAction::Cancel => app.state.screen.set(Screen::PermissionsPanel),
            _ => {}
        },
        Screen::ThemePicker => run_theme_picker(app, cx, action),
        Screen::StartupLogoPicker
        | Screen::StartupHeaderPicker
        | Screen::StartupAnimationPicker => match action {
            SelectionPanelAction::Select(value) => {
                match screen {
                    Screen::StartupLogoPicker => commit_startup_logo_style(
                        app,
                        cx,
                        StartupLogoStyle::from_id(&value).unwrap_or(StartupLogoStyle::DEFAULT),
                    ),
                    Screen::StartupHeaderPicker => {
                        if let Some(line) = StartupHeaderMiddleLine::from_id(&value) {
                            app.state.startup_header_middle_line.set(line);
                        }
                    }
                    _ => app.state.startup_animation.set(value == "on"),
                }
                app.state.screen.set(Screen::Preferences);
            }
            SelectionPanelAction::Cancel => app.state.screen.set(Screen::Preferences),
            _ => {}
        },
        _ => {}
    }
}

fn run_theme_picker(app: &mut App, cx: &mut Cx<App>, action: SelectionPanelAction) {
    match action {
        SelectionPanelAction::Select(value) => {
            cx.clear_timer_in(&mut app.state.theme_preview_timer);
            repaint_committed_theme(app, cx, &value);
            let back = *app.state.theme_picker_return_screen.get();
            app.state.screen.set(back);
            app.state.theme_picker_return_screen.set(Screen::Main);
            // The custom theme starts from Purple the first time it is chosen.
            if value == "custom" && app.state.custom_theme.get().is_none() {
                app.state.custom_theme.set(Some(purple()));
            }
        }
        SelectionPanelAction::Highlight(value) => {
            cx.clear_timer_in(&mut app.state.theme_preview_timer);
            let next = app.state.theme_selection.latest().previewing(value);
            app.state.theme_selection.replace(next);
        }
        SelectionPanelAction::Cancel => {
            cx.clear_timer_in(&mut app.state.theme_preview_timer);
            let next = app.state.theme_selection.latest().cancelled();
            app.state.theme_selection.replace(next);
            let back = *app.state.theme_picker_return_screen.get();
            app.state.screen.set(back);
            app.state.theme_picker_return_screen.set(Screen::Main);
        }
        SelectionPanelAction::Replay => {}
    }
}

/// The built-in Purple theme as a custom theme's values.
fn purple() -> Value {
    let theme = Theme::built_in("purple");
    let mut values = Object::new();
    for token in ThemeToken::ALL {
        if let Some(color) = theme.and_then(|theme| theme.raw(token)) {
            values.insert(token.key().to_string(), Value::from(color));
        }
    }
    Value::Object(values)
}
