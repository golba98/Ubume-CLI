//! Replays `golden/cli/app_lifecycle_settings.json`: the settings file's contents for the
//! current preferences, the setters of the settings and permissions panels, and the commits of
//! the theme and the startup logo with their notices and timers.

mod app_support;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use app_support::{app, host, run_app, write};
use serde::Deserialize;
use ubume_cli::app::App;
use ubume_cli::app::settings::use_settings::{
    UiPreferences, add_writable_root_with_notice, build_settings_payload,
    clear_writable_roots_with_notice, handle_skip_update_for_session,
    remove_writable_root_with_notice, save_settings_from_panel, set_approval_policy_with_notice,
    set_auth_preference_with_notice, set_network_access_with_notice, set_personality_with_notice,
    set_project_trust_with_notice, set_sandbox_mode_with_notice, set_service_tier_with_notice,
    set_terminal_title_mode_with_notice, set_workspace_display_mode_with_notice,
};
use ubume_cli::app::settings::use_startup_logo_commit::commit_startup_logo_style;
use ubume_cli::app::settings::use_theme_commit::repaint_committed_theme;
use ubume_core::config::persistence::AppSettings;
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, Personality, SandboxMode, ServiceTier,
};
use ubume_core::config::settings::{
    AuthPreference, HeaderConfig, StartupHeaderMiddleLine, StartupLogoRendering, StartupLogoStyle,
    UserSettingValues, WorkspaceDisplayMode,
};
use ubume_core::env::Platform;
use ubume_core::session::types::TimelineEvent;
use ubume_json::{Value, to_value};
use ubume_testkit::{IsolatedEnv, Report, load_golden};

#[derive(Deserialize)]
struct PayloadCase {
    initial: Value,
    ui: Value,
    auth: String,
    header: Value,
    output: Value,
}

#[derive(Deserialize)]
struct SettingsCase {
    name: String,
    args: Vec<Value>,
    calls: Vec<Call>,
    notices: Vec<Notice>,
    policy: Value,
    trust: Option<String>,
}

#[derive(Deserialize)]
struct Call {
    name: String,
    value: Option<Value>,
}

#[derive(Deserialize, PartialEq, Debug)]
struct Notice {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    content: String,
}

#[derive(Deserialize)]
struct Step {
    at: u64,
    action: String,
    value: String,
    rerender: bool,
}

#[derive(Deserialize, PartialEq, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct Observed {
    committed_theme: String,
    preview_theme: Option<String>,
    startup_logo_style: String,
    theme_notice: Option<String>,
    repaints: u64,
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitCase {
    initial_file: Option<String>,
    steps: Vec<Step>,
    observed: Vec<Observed>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    payload_cases: Vec<PayloadCase>,
    settings_cases: Vec<SettingsCase>,
    commit_cases: Vec<CommitCase>,
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().expect("text").to_string()
}

fn flag(value: &Value, key: &str) -> bool {
    value[key].as_bool().expect("flag")
}

fn id<T>(value: &Value, key: &str, from_id: fn(&str) -> Option<T>) -> T {
    from_id(value[key].as_str().expect("text")).expect("a known value")
}

/// The reference writes an absent skipped version where the port writes `null`.
fn without_null_skipped_version(mut settings: Value) -> Value {
    if let Some(update) = settings
        .get_mut("updateCheck")
        .and_then(Value::as_object_mut)
        && update.get("skippedUpdateVersion") == Some(&Value::Null)
    {
        update.remove("skippedUpdateVersion");
    }
    settings
}

#[test]
fn the_settings_payload_matches_the_reference() {
    let golden: Golden = load_golden("cli", "app_lifecycle_settings.json");
    let mut report = Report::default();
    for (index, case) in golden.payload_cases.iter().enumerate() {
        let initial: AppSettings =
            AppSettings::deserialize(case.initial.clone()).expect("settings");
        let ui = &case.ui;
        let preferences = UiPreferences {
            theme: text(ui, "theme"),
            workspace_display_mode: id(ui, "workspaceDisplayMode", WorkspaceDisplayMode::from_id),
            terminal_title_mode: id(ui, "terminalTitleMode", WorkspaceDisplayMode::from_id),
            show_busy_loader: flag(ui, "showBusyLoader"),
            custom_theme: ui.get("customTheme").cloned(),
            startup_logo_style: id(ui, "startupLogoStyle", StartupLogoStyle::from_id),
            startup_animation: flag(ui, "startupAnimation"),
            startup_header_middle_line: ui.get("startupHeaderMiddleLine").map(|_| {
                id(
                    ui,
                    "startupHeaderMiddleLine",
                    StartupHeaderMiddleLine::from_id,
                )
            }),
            startup_logo_rendering: ui
                .get("startupLogoRendering")
                .map(|_| id(ui, "startupLogoRendering", StartupLogoRendering::from_id)),
        };
        let header = HeaderConfig::deserialize(case.header.clone()).expect("header");
        let auth = AuthPreference::from_id(&case.auth).expect("auth preference");
        let got = build_settings_payload(&initial, &preferences, auth, &header);
        let got = without_null_skipped_version(to_value(&got).expect("serializes"));
        // Numbers are compared as the reference writes them.
        report.check(
            || format!("payload case {index}"),
            ubume_json::stringify(&got),
            ubume_json::stringify(&case.output),
        );
    }
    report.finish("settings payload");
}

/// What the screen and the preferences should be after the calls the reference made.
#[derive(Debug, PartialEq, Clone)]
struct Preferences {
    auth: String,
    workspace: String,
    title: String,
    busy: bool,
    screen: String,
}

fn preferences(app: &App) -> Preferences {
    Preferences {
        auth: app.state.auth_preference.get().id().to_string(),
        workspace: app.state.workspace_display_mode.get().id().to_string(),
        title: app.state.terminal_title_mode.get().id().to_string(),
        busy: *app.state.show_busy_loader.get(),
        screen: app.state.screen.get().id().to_string(),
    }
}

fn expected_preferences(mut before: Preferences, calls: &[Call]) -> Preferences {
    for call in calls {
        let value = call.value.clone().unwrap_or(Value::Null);
        match call.name.as_str() {
            "setAuthPreference" => before.auth = value.as_str().unwrap_or_default().to_string(),
            "setWorkspaceDisplayMode" => {
                before.workspace = value.as_str().unwrap_or_default().to_string();
            }
            "setTerminalTitleMode" => before.title = value.as_str().unwrap_or_default().to_string(),
            "setShowBusyLoader" => before.busy = value.as_bool().unwrap_or_default(),
            "setScreen" => before.screen = value.as_str().unwrap_or_default().to_string(),
            "returnFromUpdateOverlay" => before.screen = "main".to_string(),
            _ => {}
        }
    }
    before
}

fn new_notices(app: &App, before: usize) -> Vec<Notice> {
    app.session.latest().static_events[before..]
        .iter()
        .map(|event| match event {
            TimelineEvent::System(event) => Notice {
                kind: "system".to_string(),
                title: event.title.clone(),
                content: event.content.clone(),
            },
            TimelineEvent::Error(event) => Notice {
                kind: "error".to_string(),
                title: event.title.clone(),
                content: event.content.clone(),
            },
            other => panic!("unexpected event {other:?}"),
        })
        .collect()
}

fn argument(case: &SettingsCase, index: usize) -> &Value {
    &case.args[index]
}

fn text_argument(case: &SettingsCase, index: usize) -> String {
    argument(case, index).as_str().expect("text").to_string()
}

fn run_setting(
    app: &mut App,
    cx: &mut ubume_cli::runtime::event_loop::Cx<App>,
    case: &SettingsCase,
) {
    let text = || text_argument(case, 0);
    match case.name.as_str() {
        "setAuthPreferenceWithNotice" => set_auth_preference_with_notice(
            app,
            cx,
            AuthPreference::from_id(&text()).expect("preference"),
        ),
        "setWorkspaceDisplayModeWithNotice" => set_workspace_display_mode_with_notice(
            app,
            cx,
            WorkspaceDisplayMode::from_id(&text()).expect("mode"),
        ),
        "setTerminalTitleModeWithNotice" => set_terminal_title_mode_with_notice(
            app,
            cx,
            WorkspaceDisplayMode::from_id(&text()).expect("mode"),
        ),
        "saveSettingsFromPanel" => {
            let values = argument(case, 0);
            save_settings_from_panel(
                app,
                cx,
                UserSettingValues {
                    workspace_display_mode: id(
                        values,
                        "workspaceDisplayMode",
                        WorkspaceDisplayMode::from_id,
                    ),
                    terminal_title_mode: id(
                        values,
                        "terminalTitleMode",
                        WorkspaceDisplayMode::from_id,
                    ),
                    show_busy_loader: values["showBusyLoader"] == "true",
                },
            );
        }
        "handleSkipUpdateForSession" => handle_skip_update_for_session(app, cx),
        "setApprovalPolicyWithNotice" => set_approval_policy_with_notice(
            app,
            cx,
            ApprovalPolicy::from_id(&text()).expect("policy"),
        ),
        "setSandboxModeWithNotice" => {
            set_sandbox_mode_with_notice(app, cx, SandboxMode::from_id(&text()).expect("mode"));
        }
        "setNetworkAccessWithNotice" => set_network_access_with_notice(
            app,
            cx,
            NetworkAccess::from_id(&text()).expect("access"),
        ),
        "setServiceTierWithNotice" => {
            set_service_tier_with_notice(app, cx, ServiceTier::from_id(&text()).expect("tier"));
        }
        "setPersonalityWithNotice" => {
            set_personality_with_notice(
                app,
                cx,
                Personality::from_id(&text()).expect("personality"),
            );
        }
        "addWritableRootWithNotice" => add_writable_root_with_notice(app, cx, &text()),
        "removeWritableRootWithNotice" => remove_writable_root_with_notice(app, cx, &text()),
        "clearWritableRootsWithNotice" => clear_writable_roots_with_notice(app, cx),
        "setProjectTrustWithNotice" => {
            set_project_trust_with_notice(app, cx, argument(case, 0).as_bool().expect("flag"));
        }
        other => panic!("unknown setter {other}"),
    }
}

#[test]
fn the_setters_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_lifecycle_settings.json");
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let trust_file = format!(
        "{}/ubume-trust.json",
        host.env.get("CODEX_HOME").expect("a folder")
    );
    let mut report = Report::default();
    let mut last_notice: Option<Notice> = None;
    for (index, case) in golden.settings_cases.into_iter().enumerate() {
        let before = preferences(&app);
        let notices_before = app.session.latest().static_events.len();
        let case = Rc::new(case);
        let step = Rc::clone(&case);
        run_app(&mut app, move |app, cx| run_setting(app, cx, &step));
        let name = format!("{index} {}({:?})", case.name, case.args);
        let workspace = app.services.workspace_root.clone();
        let project = app
            .state
            .base_layered_config
            .get()
            .diagnostics
            .project_root
            .clone();
        let is_trust = case.name == "setProjectTrustWithNotice";
        let (root, placeholder) = if is_trust {
            (project.clone(), "/ROOT/project")
        } else {
            (workspace.clone(), "/ROOT/work")
        };
        let notices: Vec<Notice> = new_notices(&app, notices_before)
            .into_iter()
            .map(|notice| Notice {
                content: notice
                    .content
                    .replace(&root, placeholder)
                    .replace(workspace_parent(&workspace), "/ROOT"),
                ..notice
            })
            .collect();
        // The transcript drops a notice that repeats the one before it.
        let wanted: Vec<Notice> = case
            .notices
            .iter()
            .filter(|notice| last_notice.as_ref() != Some(*notice))
            .map(|notice| Notice {
                kind: notice.kind.clone(),
                title: notice.title.clone(),
                content: notice.content.clone(),
            })
            .collect();
        if let Some(last) = case.notices.last() {
            last_notice = Some(Notice {
                kind: last.kind.clone(),
                title: last.title.clone(),
                content: last.content.clone(),
            });
        }
        report.check(|| format!("{name}: notices"), notices, wanted);
        report.check(
            || format!("{name}: preferences"),
            preferences(&app),
            expected_preferences(before, &case.calls),
        );
        let policy =
            ubume_json::stringify(&to_value(&app.derived.runtime().policy).expect("policy"));
        let parent = workspace_parent(&workspace);
        let policy = policy
            .replace(&workspace, "/ROOT/work")
            .replace(parent, "/ROOT");
        let policy: Value = ubume_json::from_str(&policy).expect("json");
        let mut want = case.policy.clone();
        // The reference's sample configuration has no external-import fields of its own.
        for key in ["allowExternalFileImport", "attachmentDir"] {
            want[key] = policy[key].clone();
        }
        report.check(|| format!("{name}: policy"), policy, want);
        // Trusted roots are saved in lower case on macOS and Windows, as on the Mac the golden
        // comes from (where the placeholder is folded too), and as they are elsewhere.
        let saved_project = match host.platform {
            Platform::Darwin | Platform::Win32 => project.to_lowercase(),
            _ => project.clone(),
        };
        let trust = std::fs::read_to_string(&trust_file)
            .ok()
            .map(|text| text.replace(&saved_project, "/root/project"));
        report.check(|| format!("{name}: trust file"), trust, case.trust.clone());
    }
    report.finish("settings setters");
}

/// The folder the workspace is in.
fn workspace_parent(workspace: &str) -> &str {
    workspace.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn commit_case(case: &CommitCase) -> Vec<Observed> {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let file = format!("{}/.ubume-settings.json", host.home);
    // The sandbox starts with a settings file of its own.
    match &case.initial_file {
        Some(initial) => write(&file, initial),
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
    let mut app = app(&host, &[]);
    let observed = Rc::new(RefCell::new(Vec::new()));
    // Actions without a drawing between them belong to one batch.
    let mut batches: Vec<(u64, Vec<(String, String)>)> = Vec::new();
    let mut open: Vec<(String, String)> = Vec::new();
    for step in &case.steps {
        open.push((step.action.clone(), step.value.clone()));
        if step.rerender {
            batches.push((step.at, std::mem::take(&mut open)));
        }
    }
    let observe = {
        let observed = Rc::clone(&observed);
        let file = file.clone();
        move |app: &App| {
            let state = &app.state;
            observed.borrow_mut().push(Observed {
                committed_theme: state.theme_selection.get().committed_theme.clone(),
                preview_theme: state.theme_selection.get().preview_theme.clone(),
                startup_logo_style: state.startup_logo_style.get().id().to_string(),
                theme_notice: state.theme_notice.get().clone(),
                repaints: *state.home_repaint_tick.get(),
                file: std::fs::read_to_string(&file).ok(),
            });
        }
    };
    run_app(&mut app, move |_, cx| {
        for (at, actions) in batches {
            let observe = observe.clone();
            cx.set_timeout(Duration::from_millis(at), move |app, cx| {
                for (action, value) in actions {
                    if action == "theme" {
                        repaint_committed_theme(app, cx, &value);
                    } else {
                        let style = StartupLogoStyle::from_id(&value).expect("style");
                        commit_startup_logo_style(app, cx, style);
                    }
                }
            });
            let observe = observe.clone();
            cx.set_timeout(Duration::from_millis(at + 1), move |app, _| observe(app));
        }
        cx.set_timeout(Duration::from_millis(10_000), move |app, _| observe(app));
    });
    observed.take()
}

#[test]
fn the_theme_and_logo_commits_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_lifecycle_settings.json");
    let mut report = Report::default();
    for (index, case) in golden.commit_cases.iter().enumerate() {
        let got = commit_case(case);
        report.check(
            || format!("commit case {index}: how many observations"),
            got.len(),
            case.observed.len(),
        );
        for (step, (got, want)) in got.iter().zip(&case.observed).enumerate() {
            report.check(
                || format!("commit case {index} step {step}"),
                got.clone(),
                want.clone(),
            );
        }
    }
    report.finish("appearance commits");
}
