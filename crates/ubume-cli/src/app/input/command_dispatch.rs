//! Port of `src/app/input/commandDispatch.ts`: applies the result of a parsed slash command.
//!
//! [`handle_command`](crate::commands::handler::handle_command) parses `/command args` into a
//! [`CommandResult`] without side effects. [`plan`] maps each action to the calls it makes, as
//! a list of [`Call`]s in the order the reference makes them, so that the table can be tested
//! without an application; [`dispatch_command`] performs them.
//!
//! Most setting commands share one shape: with a value they apply it, and without one they
//! post the parser's message (usually the current value or the usage text) under a fixed
//! title, or do nothing when the command has no title.

use ubume_core::codex::codex_auth::{get_login_guidance, get_logout_guidance};
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, Personality, SandboxMode, ServiceTier,
};
use ubume_core::config::settings::{AuthPreference, Mode, TerminalTitleMode, WorkspaceDisplayMode};
use ubume_core::session::types::Screen;
use ubume_core::shared::github_diagnostics::{
    DiagnosticResult, DiagnosticStatus, check_gh_cli, check_local_git_remote,
    check_local_git_write, classify_diagnostics, get_local_git_remote_url, parse_repo_identity,
};
use ubume_core::version::channel::is_local_dev_channel;
use ubume_core::version::package_manager::{detect_global_package_manager, get_update_command};
use ubume_core::version::update_check::{
    UpdateCheckResult, UpdateStatus, format_local_dev_update_status, format_update_instructions,
};

use super::use_composer_editing::handle_paste_image;
use crate::app::conversation::use_clear_conversation::handle_clear;
use crate::app::conversation::use_resume_flows::{handle_workspace_relaunch, open_resume_picker};
use crate::app::lifecycle::use_update_check::request_update_check;
use crate::app::models::use_model_catalog::{refresh_auth_status, refresh_model_capabilities};
use crate::app::models::use_model_selection::{
    set_mode_with_notice, set_model_with_notice, set_plan_mode_with_notice,
    set_reasoning_with_notice,
};
use crate::app::overlays::use_overlay_routing::{
    open_auth_panel, open_mode_picker, open_model_picker, open_permissions_panel,
    open_preferences_panel, open_reasoning_picker, open_settings_panel, open_theme_picker,
};
use crate::app::providers::use_provider_route::open_provider_picker;
use crate::app::providers::use_provider_usage::open_usage_panel;
use crate::app::run::use_run_lifecycle::{handle_copy, handle_quit};
use crate::app::settings::use_settings::{
    add_writable_root_with_notice, clear_writable_roots_with_notice,
    remove_writable_root_with_notice, set_approval_policy_with_notice,
    set_auth_preference_with_notice, set_network_access_with_notice, set_personality_with_notice,
    set_project_trust_with_notice, set_sandbox_mode_with_notice, set_service_tier_with_notice,
    set_terminal_title_mode_with_notice, set_workspace_display_mode_with_notice,
};
use crate::app::settings::use_theme_commit::repaint_committed_theme;
use crate::app::{App, Notice};
use crate::commands::diagnostics_format::{format_github_diagnostics, format_provider_diagnostics};
use crate::commands::handler::{CommandAction, CommandResult};
use crate::runtime::event_loop::Cx;
use crate::runtime::later::Later;

/// One thing a command does, in the reference's own words. A value is the command's text,
/// as the parser gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// Posts a system notice (`appendEvent("system", …)`).
    Notice {
        /// The notice's title.
        title: &'static str,
        /// The notice's text.
        content: String,
    },
    /// `handleQuit()`.
    Quit,
    /// `handleClear()`.
    Clear,
    /// `openResumePicker()`.
    OpenResumePicker,
    /// `handleCopy()`.
    Copy,
    /// `handlePasteImage(true)`.
    PasteImage,
    /// `handleWorkspaceRelaunch(path)`.
    WorkspaceRelaunch(String),
    /// `setModelWithNotice(model)`.
    SetModel(String),
    /// `setModeWithNotice(mode)`.
    SetMode(String),
    /// `setReasoningWithNotice(level)`.
    SetReasoning(String),
    /// `setPlanModeWithNotice(enabled)`.
    SetPlanMode(bool),
    /// `refreshModelCapabilities(false, true)`.
    RefreshModelCapabilities,
    /// `setApprovalPolicyWithNotice(value)`.
    SetApprovalPolicy(String),
    /// `setSandboxModeWithNotice(value)`.
    SetSandboxMode(String),
    /// `setNetworkAccessWithNotice(value)`.
    SetNetworkAccess(String),
    /// `setServiceTierWithNotice(value)`.
    SetServiceTier(String),
    /// `setPersonalityWithNotice(value)`.
    SetPersonality(String),
    /// `addWritableRootWithNotice(path)`.
    AddWritableRoot(String),
    /// `removeWritableRootWithNotice(path)`.
    RemoveWritableRoot(String),
    /// `clearWritableRootsWithNotice()`.
    ClearWritableRoots,
    /// `setProjectTrustWithNotice(trusted)`.
    SetProjectTrust(bool),
    /// `setWorkspaceDisplayModeWithNotice(mode)`.
    SetWorkspaceDisplayMode(String),
    /// `setTerminalTitleModeWithNotice(mode)`.
    SetTerminalTitleMode(String),
    /// `setShowBusyLoader(shown)`.
    SetShowBusyLoader(bool),
    /// `repaintCommittedTheme(theme)`.
    RepaintCommittedTheme(String),
    /// `setVerboseMode(current => !current)`.
    ToggleVerboseMode,
    /// `setAuthPreferenceWithNotice(preference)`.
    SetAuthPreference(String),
    /// `refreshAuthStatus(true)`.
    RefreshAuthStatus,
    /// `openProviderPicker()`.
    OpenProviderPicker,
    /// `openModelPicker()`.
    OpenModelPicker,
    /// `openModePicker()`.
    OpenModePicker,
    /// `openReasoningPicker()`.
    OpenReasoningPicker,
    /// `openSettingsPanel()`.
    OpenSettingsPanel,
    /// `openThemePicker()`.
    OpenThemePicker,
    /// `openPreferencesPanel()`.
    OpenPreferencesPanel,
    /// `openPermissionsPanel()`.
    OpenPermissionsPanel,
    /// `openAuthPanel()`.
    OpenAuthPanel,
    /// `openUsagePanel()`.
    OpenUsagePanel,
    /// The GitHub diagnostics notice, which needs the machine's Git and GitHub tools.
    DiagnoseGithub,
    /// The notice with the provider diagnostics recorded so far.
    DiagnoseProviders,
    /// `/update [check|status]`; the argument is `status` when none was given.
    Update(String),
}

/// What the dispatch reads from the application besides the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// The models of the active route have been discovered.
    pub models_known: bool,
    /// Verbose mode, as drawn.
    pub verbose_mode: bool,
}

/// The calls a command makes, in order.
pub fn plan(result: &CommandResult, facts: Facts) -> Vec<Call> {
    use CommandAction as A;
    // An empty value or message counts as none, as in the reference's `if (value)`.
    let value = result.value.as_deref().filter(|value| !value.is_empty());
    let message = result
        .message
        .as_deref()
        .filter(|message| !message.is_empty());
    let notify = |title: &'static str| -> Vec<Call> {
        message
            .map(|message| Call::Notice {
                title,
                content: message.to_string(),
            })
            .into_iter()
            .collect()
    };
    // A handler that applies the value, or posts the message under `title`, if there is one.
    let apply_or_notify = |apply: &dyn Fn(&str) -> Call, title: Option<&'static str>| match value {
        Some(value) => vec![apply(value)],
        None => title.map_or_else(Vec::new, notify),
    };
    let own = |value: &str| value.to_string();
    match result.action {
        A::Exit => vec![Call::Quit],
        A::Clear => vec![Call::Clear],
        A::Resume => vec![Call::OpenResumePicker],
        A::Copy => vec![Call::Copy],
        A::PasteImage => vec![Call::PasteImage],
        A::WorkspaceRelaunch => apply_or_notify(&|v| Call::WorkspaceRelaunch(own(v)), None),
        A::Status => notify("Runtime status"),
        A::Workspace | A::Help => notify("Command"),

        A::Model => apply_or_notify(&|v| Call::SetModel(own(v)), None),
        A::Mode => apply_or_notify(&|v| Call::SetMode(own(v)), Some("Mode")),
        A::Reasoning => apply_or_notify(&|v| Call::SetReasoning(own(v)), None),
        A::PlanMode => apply_or_notify(&|v| Call::SetPlanMode(v == "on"), Some("Plan mode")),
        A::Models => {
            let mut calls = Vec::new();
            if !facts.models_known {
                calls.push(Call::RefreshModelCapabilities);
            }
            calls.extend(notify("Command"));
            calls
        }
        A::Backends => notify("Command"),

        A::RuntimeApprovalPolicy => {
            apply_or_notify(&|v| Call::SetApprovalPolicy(own(v)), Some("Runtime policy"))
        }
        A::RuntimeSandboxMode => {
            apply_or_notify(&|v| Call::SetSandboxMode(own(v)), Some("Runtime policy"))
        }
        A::RuntimeNetworkAccess => {
            apply_or_notify(&|v| Call::SetNetworkAccess(own(v)), Some("Runtime policy"))
        }
        A::RuntimeServiceTier => {
            apply_or_notify(&|v| Call::SetServiceTier(own(v)), Some("Runtime policy"))
        }
        A::RuntimePersonality => {
            apply_or_notify(&|v| Call::SetPersonality(own(v)), Some("Runtime policy"))
        }
        A::RuntimeWritableRootsList => notify("Runtime status"),
        A::RuntimeWritableRootsAdd => apply_or_notify(&|v| Call::AddWritableRoot(own(v)), None),
        A::RuntimeWritableRootsRemove => {
            apply_or_notify(&|v| Call::RemoveWritableRoot(own(v)), None)
        }
        A::RuntimeWritableRootsClear => vec![Call::ClearWritableRoots],
        A::PermissionsStatus => notify("Permissions"),

        A::RouteStatus => notify("Route status"),
        A::ConfigStatus => notify("Config"),
        A::ConfigTrustStatus => notify("Config trust"),
        A::ConfigTrustSet => apply_or_notify(&|v| Call::SetProjectTrust(v == "on"), None),

        A::SettingStatus => notify("Settings"),
        A::SettingWorkspaceDisplay => {
            apply_or_notify(&|v| Call::SetWorkspaceDisplayMode(own(v)), Some("Settings"))
        }
        A::SettingTerminalTitle => {
            apply_or_notify(&|v| Call::SetTerminalTitleMode(own(v)), Some("Settings"))
        }
        A::SettingBusyLoader => match value {
            Some(value) => {
                let shown = value == "true";
                vec![
                    Call::SetShowBusyLoader(shown),
                    Call::Notice {
                        title: "Settings",
                        content: format!(
                            "Busy loader {}.",
                            if shown { "enabled" } else { "disabled" }
                        ),
                    },
                ]
            }
            None => notify("Settings"),
        },
        A::Theme => apply_or_notify(&|v| Call::RepaintCommittedTheme(own(v)), None),
        A::Themes => notify("Themes"),
        A::VerboseToggle => {
            if let Some(message) = message {
                return vec![Call::Notice {
                    title: "Debug",
                    content: message.to_string(),
                }];
            }
            vec![
                Call::ToggleVerboseMode,
                Call::Notice {
                    title: "Verbose mode",
                    content: if facts.verbose_mode {
                        "Verbose mode disabled — showing concise output."
                    } else {
                        "Verbose mode enabled — showing detailed processing info."
                    }
                    .to_string(),
                },
            ]
        }

        A::Auth => apply_or_notify(&|v| Call::SetAuthPreference(own(v)), None),
        A::AuthStatus => vec![Call::RefreshAuthStatus],
        A::Login => vec![Call::Notice {
            title: "Login guidance",
            content: get_login_guidance(),
        }],
        A::Logout => vec![Call::Notice {
            title: "Logout guidance",
            content: get_logout_guidance(),
        }],

        A::OpenProviderPicker => vec![Call::OpenProviderPicker],
        A::OpenModelPicker => vec![Call::OpenModelPicker],
        A::OpenModePicker => vec![Call::OpenModePicker],
        A::OpenReasoningPicker => vec![Call::OpenReasoningPicker],
        A::OpenSettingsPanel => vec![Call::OpenSettingsPanel],
        A::OpenThemePicker => vec![Call::OpenThemePicker],
        A::OpenPreferencesPanel => vec![Call::OpenPreferencesPanel],
        A::OpenPermissionsPanel => vec![Call::OpenPermissionsPanel],
        A::OpenAuthPanel => vec![Call::OpenAuthPanel],
        A::OpenUsagePanel => vec![Call::OpenUsagePanel],

        A::DiagnoseGithub => vec![Call::DiagnoseGithub],
        A::DiagnoseProviders => vec![Call::DiagnoseProviders],

        A::Update => vec![Call::Update(value.unwrap_or("status").to_string())],

        A::Unknown => notify("Command"),

        // The queue, the workbench views and `/send-now` are answered before the parser
        // (see `submit_steps::match_direct_command`); the parser's own result for them has
        // no handler here, nor have the two pickers nobody can reach.
        A::Queue
        | A::Transcript
        | A::Diff
        | A::Rewind
        | A::SendNow
        | A::Backend
        | A::OpenBackendPicker => Vec::new(),
    }
}

/// Applies a parsed command: makes each call of its [`plan`].
pub fn dispatch_command(app: &mut App, cx: &mut Cx<App>, result: &CommandResult) {
    let facts = Facts {
        models_known: app.state.model_capabilities.get().is_some(),
        verbose_mode: *app.state.verbose_mode.get(),
    };
    for call in plan(result, facts) {
        perform(app, cx, call);
    }
}

/// Makes one call. A value the parser should have refused is ignored.
fn perform(app: &mut App, cx: &mut Cx<App>, call: Call) {
    match call {
        Call::Notice { title, content } => app.append_event(Notice::System, title, &content),
        Call::Quit => handle_quit(app, cx),
        Call::Clear => handle_clear(app, cx),
        Call::OpenResumePicker => open_resume_picker(app, cx),
        Call::Copy => handle_copy(app, cx),
        Call::PasteImage => handle_paste_image(app, cx, true),
        Call::WorkspaceRelaunch(path) => handle_workspace_relaunch(app, cx, &path),
        Call::SetModel(model) => set_model_with_notice(app, cx, &model),
        Call::SetMode(mode) => {
            if let Some(mode) = Mode::from_id(&mode) {
                set_mode_with_notice(app, cx, mode);
            }
        }
        Call::SetReasoning(level) => set_reasoning_with_notice(app, cx, &level),
        Call::SetPlanMode(enabled) => set_plan_mode_with_notice(app, cx, enabled),
        Call::RefreshModelCapabilities => {
            refresh_model_capabilities(app, cx, false, true);
        }
        Call::SetApprovalPolicy(value) => {
            if let Some(value) = ApprovalPolicy::from_id(&value) {
                set_approval_policy_with_notice(app, cx, value);
            }
        }
        Call::SetSandboxMode(value) => {
            if let Some(value) = SandboxMode::from_id(&value) {
                set_sandbox_mode_with_notice(app, cx, value);
            }
        }
        Call::SetNetworkAccess(value) => {
            if let Some(value) = NetworkAccess::from_id(&value) {
                set_network_access_with_notice(app, cx, value);
            }
        }
        Call::SetServiceTier(value) => {
            if let Some(value) = ServiceTier::from_id(&value) {
                set_service_tier_with_notice(app, cx, value);
            }
        }
        Call::SetPersonality(value) => {
            if let Some(value) = Personality::from_id(&value) {
                set_personality_with_notice(app, cx, value);
            }
        }
        Call::AddWritableRoot(path) => add_writable_root_with_notice(app, cx, &path),
        Call::RemoveWritableRoot(path) => remove_writable_root_with_notice(app, cx, &path),
        Call::ClearWritableRoots => clear_writable_roots_with_notice(app, cx),
        Call::SetProjectTrust(trusted) => set_project_trust_with_notice(app, cx, trusted),
        Call::SetWorkspaceDisplayMode(value) => {
            if let Some(value) = WorkspaceDisplayMode::from_id(&value) {
                set_workspace_display_mode_with_notice(app, cx, value);
            }
        }
        Call::SetTerminalTitleMode(value) => {
            if let Some(value) = TerminalTitleMode::from_id(&value) {
                set_terminal_title_mode_with_notice(app, cx, value);
            }
        }
        Call::SetShowBusyLoader(shown) => app.state.show_busy_loader.set(shown),
        Call::RepaintCommittedTheme(theme) => repaint_committed_theme(app, cx, &theme),
        Call::ToggleVerboseMode => app.state.verbose_mode.update(|current| !current),
        Call::SetAuthPreference(value) => {
            if let Some(value) = AuthPreference::from_id(&value) {
                set_auth_preference_with_notice(app, cx, value);
            }
        }
        Call::RefreshAuthStatus => refresh_auth_status(app, cx, true),
        Call::OpenProviderPicker => open_provider_picker(app, cx),
        Call::OpenModelPicker => open_model_picker(app, cx),
        Call::OpenModePicker => open_mode_picker(app, cx),
        Call::OpenReasoningPicker => open_reasoning_picker(app, cx),
        Call::OpenSettingsPanel => open_settings_panel(app, cx),
        Call::OpenThemePicker => open_theme_picker(app, cx),
        Call::OpenPreferencesPanel => open_preferences_panel(app, cx),
        Call::OpenPermissionsPanel => open_permissions_panel(app, cx),
        Call::OpenAuthPanel => open_auth_panel(app, cx),
        Call::OpenUsagePanel => open_usage_panel(app, cx),
        Call::DiagnoseGithub => diagnose_github(app, cx),
        Call::DiagnoseProviders => {
            let text = format_provider_diagnostics(|id| app.state.provider_diagnostics.get(id));
            app.append_event(Notice::System, "Provider diagnostics", &text);
        }
        Call::Update(mode) => update(app, cx, &mode),
    }
}

/// The GitHub diagnostics report. The probes run the machine's Git and GitHub tools, so they
/// run on a thread of their own and the notice follows when they are done.
fn diagnose_github(app: &mut App, cx: &mut Cx<App>) {
    let host = std::sync::Arc::clone(&app.services.host);
    cx.spawn(
        "github-diagnostics",
        move || github_diagnostics_text(&host),
        |app, _, text| app.append_event(Notice::System, "GitHub Diagnostics", &text),
    );
}

/// Summarizes GitHub access paths. The TUI cannot probe the connector itself.
pub fn github_diagnostics_text(host: &ubume_core::Host) -> String {
    let remote_url = get_local_git_remote_url(host);
    let repo = parse_repo_identity(remote_url.as_deref());
    let gh_cli = check_gh_cli(host);
    let local_git = check_local_git_remote(host);
    let local_git_write = check_local_git_write(host);
    let connector = DiagnosticResult {
        path: "GitHub connector/MCP".to_string(),
        status: DiagnosticStatus::Fail,
        evidence: "TUI cannot directly probe MCP".to_string(),
        blocker: Some("Run /diagnose through the agent for a full probe".to_string()),
        recommended_use: false,
    };
    let flow = classify_diagnostics(
        repo.as_ref(),
        &gh_cli,
        &local_git,
        &local_git_write,
        &connector,
    );
    format_github_diagnostics(
        repo.as_ref(),
        &gh_cli,
        &local_git,
        &local_git_write,
        &connector,
        flow.id(),
    )
}

/// `/update [check|status]`. On the development channel only `check` looks anything up; the
/// rest says so. Otherwise the answer is the update prompt when an update is there, or the
/// instructions; the check runs in the background and does not hold up the submission.
fn update(app: &mut App, cx: &mut Cx<App>, mode: &str) {
    if is_local_dev_channel(&app.services.host.env) && mode != "check" {
        app.append_event(Notice::System, "Update", &format_local_dev_update_status());
        return;
    }
    let known = app.state.update_check_result.get().clone();
    // Shares the background checker's in-flight request and state rules: a failed check is
    // reported here but never clears a detected update.
    let result: Later<App, Option<UpdateCheckResult>> = if mode == "check" || known.is_none() {
        request_update_check(app, cx).map(cx, |_, _, result| Some(result))
    } else {
        Later::settled(known)
    };
    result.then(cx, |app, _, result| {
        if let Some(found) = &result
            && found.status == UpdateStatus::UpdateAvailable
            && found
                .latest_version
                .as_deref()
                .is_some_and(|v| !v.is_empty())
        {
            app.state.screen.set(Screen::UpdatePrompt);
            return;
        }
        let manager = detect_global_package_manager(&app.services.host.env, None);
        let command = get_update_command(manager).display_command;
        app.append_event(
            Notice::System,
            "Update",
            &format_update_instructions(result.as_ref(), Some(&command)),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(action: CommandAction, value: Option<&str>, message: Option<&str>) -> CommandResult {
        CommandResult {
            action,
            value: value.map(str::to_string),
            message: message.map(str::to_string),
        }
    }

    fn planned(action: CommandAction, value: Option<&str>, message: Option<&str>) -> Vec<Call> {
        plan(
            &result(action, value, message),
            Facts {
                models_known: false,
                verbose_mode: false,
            },
        )
    }

    fn notice(title: &'static str, content: &str) -> Call {
        Call::Notice {
            title,
            content: content.to_string(),
        }
    }

    #[test]
    fn panels_open_without_notices() {
        assert_eq!(
            planned(CommandAction::OpenUsagePanel, None, None),
            [Call::OpenUsagePanel]
        );
        assert_eq!(
            planned(CommandAction::OpenPreferencesPanel, None, None),
            [Call::OpenPreferencesPanel]
        );
    }

    type Make = fn(String) -> Call;

    #[test]
    fn setters_apply_their_value_or_post_the_message() {
        use CommandAction as A;
        let table: Vec<(CommandAction, &str, Make, Option<&str>)> = vec![
            (A::Mode, "auto-edit", Call::SetMode, Some("Mode")),
            (
                A::RuntimeApprovalPolicy,
                "never",
                Call::SetApprovalPolicy,
                Some("Runtime policy"),
            ),
            (
                A::RuntimeSandboxMode,
                "read-only",
                Call::SetSandboxMode,
                Some("Runtime policy"),
            ),
            (
                A::RuntimeNetworkAccess,
                "enabled",
                Call::SetNetworkAccess,
                Some("Runtime policy"),
            ),
            (
                A::RuntimeServiceTier,
                "flex",
                Call::SetServiceTier,
                Some("Runtime policy"),
            ),
            (
                A::RuntimePersonality,
                "none",
                Call::SetPersonality,
                Some("Runtime policy"),
            ),
            (
                A::SettingWorkspaceDisplay,
                "full",
                Call::SetWorkspaceDisplayMode,
                Some("Settings"),
            ),
            (
                A::SettingTerminalTitle,
                "off",
                Call::SetTerminalTitleMode,
                Some("Settings"),
            ),
            (A::Model, "gpt-x", Call::SetModel, None),
            (A::Reasoning, "high", Call::SetReasoning, None),
            (A::Auth, "api-key", Call::SetAuthPreference, None),
            (A::Theme, "dark", Call::RepaintCommittedTheme, None),
            (
                A::RuntimeWritableRootsAdd,
                "/tmp/a",
                Call::AddWritableRoot,
                None,
            ),
            (
                A::RuntimeWritableRootsRemove,
                "/tmp/a",
                Call::RemoveWritableRoot,
                None,
            ),
            (
                A::WorkspaceRelaunch,
                "/tmp/w",
                Call::WorkspaceRelaunch,
                None,
            ),
        ];
        for (action, value, make, title) in table {
            assert_eq!(
                planned(action, Some(value), Some("ignored")),
                [make(value.to_string())],
                "{action} applies its value"
            );
            let expected: Vec<Call> = title.map(|title| notice(title, "m")).into_iter().collect();
            assert_eq!(
                planned(action, None, Some("m")),
                expected,
                "{action} without a value"
            );
        }
        assert_eq!(
            planned(A::PlanMode, Some("on"), Some("ignored")),
            [Call::SetPlanMode(true)]
        );
        assert_eq!(
            planned(A::PlanMode, None, Some("m")),
            [notice("Plan mode", "m")]
        );
        assert_eq!(
            planned(A::ConfigTrustSet, Some("off"), Some("ignored")),
            [Call::SetProjectTrust(false)]
        );
        assert_eq!(planned(A::ConfigTrustSet, None, Some("m")), []);
    }

    #[test]
    fn report_commands_post_their_message_under_a_fixed_title() {
        use CommandAction as A;
        let table = [
            (A::RuntimeWritableRootsList, "Runtime status"),
            (A::RouteStatus, "Route status"),
            (A::ConfigStatus, "Config"),
            (A::ConfigTrustStatus, "Config trust"),
            (A::PermissionsStatus, "Permissions"),
            (A::SettingStatus, "Settings"),
            (A::Themes, "Themes"),
            (A::Backends, "Command"),
            (A::Unknown, "Command"),
            (A::Status, "Runtime status"),
            (A::Workspace, "Command"),
            (A::Help, "Command"),
        ];
        for (action, title) in table {
            assert_eq!(
                planned(action, None, Some("m")),
                [notice(title, "m")],
                "{action}"
            );
            assert_eq!(planned(action, None, None), [], "{action} is silent");
        }
    }

    #[test]
    fn direct_actions_make_their_one_call() {
        use CommandAction as A;
        let table = [
            (A::Exit, Call::Quit),
            (A::Clear, Call::Clear),
            (A::Resume, Call::OpenResumePicker),
            (A::RuntimeWritableRootsClear, Call::ClearWritableRoots),
            (A::AuthStatus, Call::RefreshAuthStatus),
            (A::OpenProviderPicker, Call::OpenProviderPicker),
            (A::OpenModelPicker, Call::OpenModelPicker),
            (A::OpenModePicker, Call::OpenModePicker),
            (A::OpenReasoningPicker, Call::OpenReasoningPicker),
            (A::OpenSettingsPanel, Call::OpenSettingsPanel),
            (A::OpenThemePicker, Call::OpenThemePicker),
            (A::OpenPermissionsPanel, Call::OpenPermissionsPanel),
            (A::OpenAuthPanel, Call::OpenAuthPanel),
            (A::Copy, Call::Copy),
            (A::PasteImage, Call::PasteImage),
        ];
        for (action, call) in table {
            assert_eq!(planned(action, None, None), [call], "{action}");
        }
    }

    #[test]
    fn actions_without_a_handler_do_nothing() {
        use CommandAction as A;
        for action in [
            A::Queue,
            A::Transcript,
            A::Diff,
            A::Rewind,
            A::SendNow,
            A::Backend,
            A::OpenBackendPicker,
        ] {
            assert_eq!(planned(action, Some("x"), Some("m")), [], "{action}");
        }
    }

    #[test]
    fn every_action_is_in_the_table() {
        for action in CommandAction::ALL {
            // No action may panic, with or without its value and message.
            planned(*action, None, None);
            planned(*action, Some("v"), Some("m"));
        }
    }

    #[test]
    fn busy_loader_applies_the_flag_and_announces_it() {
        assert_eq!(
            planned(CommandAction::SettingBusyLoader, Some("false"), None),
            [
                Call::SetShowBusyLoader(false),
                notice("Settings", "Busy loader disabled.")
            ]
        );
        assert_eq!(
            planned(CommandAction::SettingBusyLoader, Some("true"), None),
            [
                Call::SetShowBusyLoader(true),
                notice("Settings", "Busy loader enabled.")
            ]
        );
        assert_eq!(
            planned(CommandAction::SettingBusyLoader, None, Some("m")),
            [notice("Settings", "m")]
        );
    }

    #[test]
    fn verbose_toggle_flips_the_flag_and_describes_the_new_state() {
        let toggle = CommandAction::VerboseToggle;
        assert_eq!(
            planned(toggle, None, None),
            [
                Call::ToggleVerboseMode,
                notice(
                    "Verbose mode",
                    "Verbose mode enabled — showing detailed processing info."
                )
            ]
        );
        let on = plan(
            &result(toggle, None, None),
            Facts {
                models_known: false,
                verbose_mode: true,
            },
        );
        assert_eq!(
            on,
            [
                Call::ToggleVerboseMode,
                notice(
                    "Verbose mode",
                    "Verbose mode disabled — showing concise output."
                )
            ]
        );
        assert_eq!(planned(toggle, None, Some("dbg")), [notice("Debug", "dbg")]);
    }

    #[test]
    fn models_refreshes_capabilities_only_when_none_are_loaded() {
        assert_eq!(
            planned(CommandAction::Models, None, Some("m")),
            [Call::RefreshModelCapabilities, notice("Command", "m")]
        );
        let loaded = plan(
            &result(CommandAction::Models, None, Some("m")),
            Facts {
                models_known: true,
                verbose_mode: false,
            },
        );
        assert_eq!(loaded, [notice("Command", "m")]);
    }

    #[test]
    fn an_empty_value_is_no_value() {
        assert_eq!(
            planned(CommandAction::Mode, Some(""), Some("m")),
            [notice("Mode", "m")]
        );
        assert_eq!(planned(CommandAction::Unknown, None, Some("")), []);
    }

    #[test]
    fn update_defaults_to_status() {
        assert_eq!(
            planned(CommandAction::Update, None, None),
            [Call::Update("status".to_string())]
        );
        assert_eq!(
            planned(CommandAction::Update, Some("check"), None),
            [Call::Update("check".to_string())]
        );
    }

    #[test]
    fn login_and_logout_post_the_guidance() {
        assert_eq!(
            planned(CommandAction::Login, None, None),
            [notice("Login guidance", &get_login_guidance())]
        );
        assert_eq!(
            planned(CommandAction::Logout, None, None),
            [notice("Logout guidance", &get_logout_guidance())]
        );
    }
}
