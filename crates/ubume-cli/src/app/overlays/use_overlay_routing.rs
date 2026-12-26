//! Port of `src/app/overlays/useOverlayRouting.ts`: opening the model, mode, reasoning,
//! theme, preferences, settings, auth and permissions screens, and routing what is chosen
//! on the permissions screen.
//!
//! The model picker opens at once and shows a loading state while its provider's models are
//! discovered. It targets the pending provider when one is set. Whether it is open is kept
//! in [`AppState::model_picker_open`](crate::app::state::app_state::AppState), so late work
//! never infers it.

use ubume_core::models::reasoning_control::{KnownReasoning, reasoning_tool};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::session::types::Screen;
use ubume_json::Value;
use ubume_ui::input::focus::FocusTargetId;
use ubume_ui::panels::permissions_panel::PermissionsPanelAction;

use crate::app::lifecycle::use_focus_routing::trace_input;
use crate::app::models::use_model_catalog::{ensure_provider_models, refresh_model_capabilities};
use crate::app::settings::use_settings::clear_writable_roots_with_notice;
use crate::app::state::app_state::InputMode;
use crate::app::{App, Notice};
use crate::commands::handler::format_writable_roots;
use crate::runtime::event_loop::Cx;

/// Opens (or focuses again) the model picker for the pending provider, or the active one. It
/// takes navigation ownership: a selection still validating no longer owns navigation, so if
/// it fails it cannot reopen a picker over this one or move focus.
pub fn open_model_picker(app: &mut App, cx: &mut Cx<App>) {
    let target = (*app.state.pending_route_provider_id.get())
        .unwrap_or(app.derived.active_route.provider_id);
    app.state.selection_coordinator.navigate(Some(target));
    let screen = *app.state.screen.get();
    trace_input(
        app,
        "model_picker_open_request",
        vec![
            ("handler", Value::from("openModelPicker")),
            ("currentScreen", Value::from(screen.id())),
        ],
    );

    if screen == Screen::ModelPicker {
        app.state.model_picker_open = true;
        app.state.intended_input_mode = InputMode::ModelPicker;
        app.state.intended_focus_target = FocusTargetId::ModelPicker;
        trace_input(
            app,
            "model_picker_open_duplicate",
            vec![
                ("handler", Value::from("openModelPicker")),
                ("focusTarget", Value::from(FocusTargetId::ModelPicker.id())),
            ],
        );
        app.focus(FocusTargetId::ModelPicker);
        return;
    }

    // Discovery starts when the capabilities are not known. It is single-flight, so a picker
    // opened again while it runs shares the answer instead of starting a second job. The
    // picker shows a loading state until the answer is drawn.
    app.state.model_picker_open = true;
    if target == ProviderId::Openai && app.state.model_capabilities.get().is_none() {
        trace_input(
            app,
            "model_picker_loading_trigger",
            vec![("handler", Value::from("openModelPicker"))],
        );
        let _ = refresh_model_capabilities(app, cx, false, false);
    }
    let _ = ensure_provider_models(app, cx, target, false);

    app.state.intended_input_mode = InputMode::ModelPicker;
    app.state.intended_focus_target = FocusTargetId::ModelPicker;
    app.state.screen.set(Screen::ModelPicker);
    trace_input(
        app,
        "model_picker_opened",
        vec![
            ("handler", Value::from("openModelPicker")),
            ("nextScreen", Value::from(Screen::ModelPicker.id())),
            ("focusTarget", Value::from(FocusTargetId::ModelPicker.id())),
        ],
    );
}

/// Opens the mode picker.
pub fn open_mode_picker(app: &mut App, _cx: &mut Cx<App>) {
    app.state.screen.set(Screen::ModePicker);
}

/// Opens the reasoning picker, but only when there is something to choose: Ubume never shows
/// guessed levels. Otherwise it says why, and asks for the models again when the provider has
/// not described this one.
pub fn open_reasoning_picker(app: &mut App, cx: &mut Cx<App>) {
    let route = &app.derived.active_route;
    let provider = route.provider_id;
    let known = KnownReasoning::from(app.derived.model_capability());
    let tool = reasoning_tool(provider, route.local_backend);
    let sent = route.reasoning.as_deref().unwrap_or_default();
    let Some(mut why) = known.no_choice(tool, &route.model_id, sent) else {
        app.state.screen.set(Screen::ReasoningPicker);
        return;
    };
    // A level that goes out unasked about is the one the user can take back.
    if known.is_unknown() && !sent.is_empty() && !app.derived.picked_reasoning.is_empty() {
        why.push_str(" /reasoning default takes it back.");
    }
    if known.is_unknown() {
        if provider != ProviderId::Openai {
            let _ = ensure_provider_models(app, cx, provider, true);
        } else if !*app.state.model_capabilities_busy.get() {
            let _ = refresh_model_capabilities(app, cx, true, true);
        }
    }
    app.append_event(Notice::System, "Reasoning unavailable", &why);
}

/// Opens the theme picker. Opened directly (command or shortcut) it returns to the main
/// screen once the picker commits or cancels; the preferences panel sets the return screen to
/// itself, so Color Theme feels native inside it.
pub fn open_theme_picker(app: &mut App, _cx: &mut Cx<App>) {
    app.state.theme_picker_return_screen.set(Screen::Main);
    app.state.screen.set(Screen::ThemePicker);
}

/// Opens the preferences.
pub fn open_preferences_panel(app: &mut App, _cx: &mut Cx<App>) {
    app.state.screen.set(Screen::Preferences);
}

/// Opens the settings.
pub fn open_settings_panel(app: &mut App, _cx: &mut Cx<App>) {
    app.state.screen.set(Screen::SettingsPanel);
}

/// Opens the sign-in screen, unless a run is under way.
pub fn open_auth_panel(app: &mut App, _cx: &mut Cx<App>) {
    if app.busy() {
        app.append_event(
            Notice::System,
            "Busy",
            "Finish the current run before opening auth guidance.",
        );
        return;
    }
    app.state.screen.set(Screen::AuthPanel);
}

/// Opens the permissions.
pub fn open_permissions_panel(app: &mut App, _cx: &mut Cx<App>) {
    app.state.screen.set(Screen::PermissionsPanel);
}

/// Opens the list of approval policies.
pub fn open_permissions_approval_picker(app: &mut App) {
    app.state.screen.set(Screen::PermissionsApprovalPicker);
}

/// Opens the list of sandbox modes.
pub fn open_permissions_sandbox_picker(app: &mut App) {
    app.state.screen.set(Screen::PermissionsSandboxPicker);
}

/// Opens the list of network access values.
pub fn open_permissions_network_picker(app: &mut App) {
    app.state.screen.set(Screen::PermissionsNetworkPicker);
}

/// Opens the entry for a new writable root.
pub fn open_permissions_add_writable_root(app: &mut App) {
    app.state.screen.set(Screen::PermissionsAddWritableRoot);
}

/// Opens the list of writable roots to remove, or says there are none.
pub fn open_permissions_remove_writable_root(app: &mut App) {
    if app.derived.runtime().policy.writable_roots.is_empty() {
        app.append_event(
            Notice::System,
            "Runtime policy",
            "No writable roots are configured.",
        );
        return;
    }
    app.state.screen.set(Screen::PermissionsRemoveWritableRoot);
}

/// Does what was chosen on the permissions screen: opens the sub-picker or the entry,
/// prints the writable roots, or clears them.
pub fn handle_permissions_panel_action(
    app: &mut App,
    cx: &mut Cx<App>,
    action: PermissionsPanelAction,
) {
    match action {
        PermissionsPanelAction::ApprovalPolicy => open_permissions_approval_picker(app),
        PermissionsPanelAction::Sandbox => open_permissions_sandbox_picker(app),
        PermissionsPanelAction::Network => open_permissions_network_picker(app),
        PermissionsPanelAction::WritableRootsSummary => {
            let roots = format_writable_roots(&app.derived.runtime().policy.writable_roots);
            app.append_event(
                Notice::System,
                "Runtime policy",
                &format!("Writable roots:\n{roots}"),
            );
        }
        PermissionsPanelAction::WritableRootsAdd => open_permissions_add_writable_root(app),
        PermissionsPanelAction::WritableRootsRemove => open_permissions_remove_writable_root(app),
        PermissionsPanelAction::WritableRootsClear => clear_writable_roots_with_notice(app, cx),
    }
}
