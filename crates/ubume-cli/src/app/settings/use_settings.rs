//! Port of `src/app/settings/useSettings.ts`: the setters behind the slash commands and the
//! settings and permissions panels, and the settings file's contents for the current
//! preferences.
//!
//! Preferences (theme, workspace display, terminal title, busy loader, sign-in preference) are
//! state of the application; [`use_app_lifecycle_effects`](crate::app::lifecycle::use_app_lifecycle_effects)
//! saves them whenever one changes. Changes to the runtime policy are session overrides and
//! are never saved.

use ubume_core::config::persistence::AppSettings;
use ubume_core::config::runtime_config::{
    add_writable_root, clear_writable_roots, remove_writable_root,
    resolve_writable_root_command_path,
};
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, Personality, SandboxMode, ServiceTier,
};
use ubume_core::config::settings::{
    AuthPreference, HeaderConfig, StartupHeaderMiddleLine, StartupLogoRendering, StartupLogoStyle,
    TerminalTitleMode, UserSettingValues, WorkspaceDisplayMode, format_auth_preference_label,
    format_workspace_display_mode_label,
};
use ubume_core::config::trust_store::set_project_trust;
use ubume_json::Value;

use super::use_runtime_settings::{
    reload_base_layered_config, update_runtime_config, update_runtime_policy,
};
use crate::app::lifecycle::use_focus_routing::return_from_update_overlay;
use crate::app::{App, Notice};
use crate::runtime::event_loop::Cx;
use ubume_core::session::types::Screen;

/// The preferences of the interface that go into the settings file. The optional ones are the
/// callers that leave them out: the value of the settings as loaded then stays in the file.
#[derive(Debug, Clone, PartialEq)]
pub struct UiPreferences {
    pub theme: String,
    pub workspace_display_mode: WorkspaceDisplayMode,
    pub terminal_title_mode: TerminalTitleMode,
    pub show_busy_loader: bool,
    /// The custom theme; `None` removes it from the file.
    pub custom_theme: Option<Value>,
    pub startup_logo_style: StartupLogoStyle,
    pub startup_animation: bool,
    pub startup_header_middle_line: Option<StartupHeaderMiddleLine>,
    pub startup_logo_rendering: Option<StartupLogoRendering>,
}

/// The settings file's contents for the current preferences. What the app does not edit while
/// it runs (the layout style, the update-check settings) is carried over from the file as it
/// was loaded at startup.
pub fn build_settings_payload(
    initial: &AppSettings,
    ui: &UiPreferences,
    auth_preference: AuthPreference,
    header: &HeaderConfig,
) -> AppSettings {
    let mut next = initial.clone();
    next.ui.theme = ui.theme.clone();
    next.ui.workspace_display_mode = ui.workspace_display_mode;
    next.ui.terminal_title_mode = ui.terminal_title_mode;
    next.ui.show_busy_loader = ui.show_busy_loader;
    next.ui.custom_theme = ui.custom_theme.clone();
    next.ui.startup_logo_style = ui.startup_logo_style;
    next.ui.startup_animation = ui.startup_animation;
    if let Some(line) = ui.startup_header_middle_line {
        next.ui.startup_header_middle_line = line;
    }
    if let Some(rendering) = ui.startup_logo_rendering {
        next.ui.startup_logo_rendering = rendering;
    }
    next.auth.preference = auth_preference;
    next.header = *header;
    next
}

/// The preferences as drawn, with `theme` and `startup_logo_style` replaced when given. The
/// header line and the logo rendering are left out, as the commits of the theme and the logo
/// leave them out.
pub fn drawn_ui_preferences(
    app: &App,
    theme: Option<&str>,
    startup_logo_style: Option<StartupLogoStyle>,
) -> UiPreferences {
    let state = &app.state;
    UiPreferences {
        theme: theme.map_or_else(
            || state.theme_selection.get().committed_theme.clone(),
            str::to_string,
        ),
        workspace_display_mode: *state.workspace_display_mode.get(),
        terminal_title_mode: *state.terminal_title_mode.get(),
        show_busy_loader: *state.show_busy_loader.get(),
        custom_theme: state.custom_theme.get().clone(),
        startup_logo_style: startup_logo_style.unwrap_or(*state.startup_logo_style.get()),
        startup_animation: *state.startup_animation.get(),
        startup_header_middle_line: None,
        startup_logo_rendering: None,
    }
}

/// Saves the settings file for `ui` and the drawn sign-in preference. A failed save is ignored:
/// preferences are best effort.
pub fn save_preferences(app: &mut App, ui: &UiPreferences) {
    let payload = build_settings_payload(
        &app.state.settings,
        ui,
        *app.state.auth_preference.get(),
        &app.state.settings.header,
    );
    let host = std::sync::Arc::clone(&app.services.host);
    app.state.settings_store.save_settings(&host, &payload);
}

/// Changes the preferred way to sign in and says so.
pub fn set_auth_preference_with_notice(app: &mut App, _cx: &mut Cx<App>, next: AuthPreference) {
    app.state.auth_preference.set(next);
    app.append_event(
        Notice::System,
        "Auth preference updated",
        &format!(
            "Preference set to {}.",
            format_auth_preference_label(next.id())
        ),
    );
}

/// Changes how the workspace is named. There is no notice: the header's label changes at once.
pub fn set_workspace_display_mode_with_notice(
    app: &mut App,
    _cx: &mut Cx<App>,
    next: WorkspaceDisplayMode,
) {
    app.state.workspace_display_mode.set(next);
}

/// Changes what the window title names and says so.
pub fn set_terminal_title_mode_with_notice(
    app: &mut App,
    _cx: &mut Cx<App>,
    next: TerminalTitleMode,
) {
    app.state.terminal_title_mode.set(next);
    app.append_event(
        Notice::System,
        "Settings",
        &format!(
            "Terminal title set to {} ({}).",
            format_workspace_display_mode_label(next),
            next.id()
        ),
    );
}

/// Applies the settings panel. Unlike the slash commands the panel posts no notices: it
/// changes what differs from what is drawn, and closes.
pub fn save_settings_from_panel(app: &mut App, _cx: &mut Cx<App>, next: UserSettingValues) {
    if next.workspace_display_mode != *app.state.workspace_display_mode.get() {
        app.state
            .workspace_display_mode
            .set(next.workspace_display_mode);
    }
    if next.terminal_title_mode != *app.state.terminal_title_mode.get() {
        app.state.terminal_title_mode.set(next.terminal_title_mode);
    }
    if next.show_busy_loader != *app.state.show_busy_loader.get() {
        app.state.show_busy_loader.set(next.show_busy_loader);
    }
    app.state.screen.set(Screen::Main);
}

/// Hides the update until the next start.
pub fn handle_skip_update_for_session(app: &mut App, _cx: &mut Cx<App>) {
    return_from_update_overlay(app);
}

fn policy_notice(app: &mut App, label: &str, value: &str) {
    app.append_event(
        Notice::System,
        "Runtime policy",
        &format!("{label} set to {value}."),
    );
}

/// Changes when tools ask and says so.
pub fn set_approval_policy_with_notice(app: &mut App, _cx: &mut Cx<App>, next: ApprovalPolicy) {
    update_runtime_policy(app, |policy| policy.approval_policy = next);
    policy_notice(app, "Approval policy", next.label());
}

/// Changes what commands may touch and says so.
pub fn set_sandbox_mode_with_notice(app: &mut App, _cx: &mut Cx<App>, next: SandboxMode) {
    update_runtime_policy(app, |policy| policy.sandbox_mode = next);
    policy_notice(app, "Sandbox mode", next.label());
}

/// Changes whether commands may use the network and says so.
pub fn set_network_access_with_notice(app: &mut App, _cx: &mut Cx<App>, next: NetworkAccess) {
    update_runtime_policy(app, |policy| policy.network_access = next);
    policy_notice(app, "Network access", next.label());
}

/// Changes the service tier and says so.
pub fn set_service_tier_with_notice(app: &mut App, _cx: &mut Cx<App>, next: ServiceTier) {
    update_runtime_policy(app, |policy| policy.service_tier = next);
    policy_notice(app, "Service tier", next.label());
}

/// Changes the tone of replies and says so.
pub fn set_personality_with_notice(app: &mut App, _cx: &mut Cx<App>, next: Personality) {
    update_runtime_policy(app, |policy| policy.personality = next);
    policy_notice(app, "Personality", next.label());
}

/// The folder `path` names, as `/permissions` shows it: relative to the workspace.
fn writable_root_path(app: &App, path: &str) -> String {
    resolve_writable_root_command_path(
        path,
        &app.services.workspace_root,
        app.services.host.platform,
    )
}

/// Adds a folder that may be written to and says so.
pub fn add_writable_root_with_notice(app: &mut App, _cx: &mut Cx<App>, path: &str) {
    let resolved = writable_root_path(app, path);
    let platform = app.services.host.platform;
    update_runtime_config(app, |runtime| {
        *runtime = add_writable_root(runtime, &resolved, platform);
    });
    app.append_event(
        Notice::System,
        "Runtime policy",
        &format!("Writable root added: {resolved}."),
    );
}

/// Removes a writable folder and says so.
pub fn remove_writable_root_with_notice(app: &mut App, _cx: &mut Cx<App>, path: &str) {
    let resolved = writable_root_path(app, path);
    let platform = app.services.host.platform;
    update_runtime_config(app, |runtime| {
        *runtime = remove_writable_root(runtime, &resolved, platform);
    });
    app.append_event(
        Notice::System,
        "Runtime policy",
        &format!("Writable root removed: {resolved}."),
    );
}

/// Removes every writable folder and says so.
pub fn clear_writable_roots_with_notice(app: &mut App, _cx: &mut Cx<App>) {
    update_runtime_config(app, |runtime| *runtime = clear_writable_roots(runtime));
    app.append_event(Notice::System, "Runtime policy", "Writable roots cleared.");
}

/// Trusts this project's own configuration, or no longer, and says so. The configuration is
/// read again, so the project's `.codex/config.toml` takes effect (or stops applying) now.
pub fn set_project_trust_with_notice(app: &mut App, _cx: &mut Cx<App>, trusted: bool) {
    let project_root = app
        .state
        .base_layered_config
        .get()
        .diagnostics
        .project_root
        .clone();
    set_project_trust(&app.services.host, &project_root, trusted);
    reload_base_layered_config(app);
    app.append_event(
        Notice::System,
        "Config trust",
        &format!(
            "{} project root: {project_root}.",
            if trusted { "Trusted" } else { "Untrusted" }
        ),
    );
}
