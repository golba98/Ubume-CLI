//! The calls each slash command makes: `golden/cli/app_input_command_dispatch.json` replayed
//! against [`plan`], which is the table the dispatch performs.

use serde::Deserialize;
use ubume_cli::app::input::command_dispatch::{Call, Facts, plan};
use ubume_cli::commands::handler::{CommandAction, CommandResult};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Case {
    action: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    message: Option<String>,
    known: bool,
    verbose: bool,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Golden {
    actions: Vec<String>,
    cases: Vec<Case>,
}

/// The call as the reference's recording context writes it down.
fn recorded(call: &Call) -> Value {
    match call {
        Call::Notice { title, content } => json!(["appendEvent", "system", title, content]),
        Call::Quit => json!(["handleQuit"]),
        Call::Clear => json!(["handleClear"]),
        Call::OpenResumePicker => json!(["openResumePicker"]),
        Call::Copy => json!(["handleCopy"]),
        Call::PasteImage => json!(["handlePasteImage", true]),
        Call::WorkspaceRelaunch(path) => json!(["handleWorkspaceRelaunch", path]),
        Call::SetModel(value) => json!(["setModelWithNotice", value]),
        Call::SetMode(value) => json!(["setModeWithNotice", value]),
        Call::SetReasoning(value) => json!(["setReasoningWithNotice", value]),
        Call::SetPlanMode(value) => json!(["setPlanModeWithNotice", value]),
        Call::RefreshModelCapabilities => json!(["refreshModelCapabilities", false, true]),
        Call::SetApprovalPolicy(value) => json!(["setApprovalPolicyWithNotice", value]),
        Call::SetSandboxMode(value) => json!(["setSandboxModeWithNotice", value]),
        Call::SetNetworkAccess(value) => json!(["setNetworkAccessWithNotice", value]),
        Call::SetServiceTier(value) => json!(["setServiceTierWithNotice", value]),
        Call::SetPersonality(value) => json!(["setPersonalityWithNotice", value]),
        Call::AddWritableRoot(value) => json!(["addWritableRootWithNotice", value]),
        Call::RemoveWritableRoot(value) => json!(["removeWritableRootWithNotice", value]),
        Call::ClearWritableRoots => json!(["clearWritableRootsWithNotice"]),
        Call::SetProjectTrust(value) => json!(["setProjectTrustWithNotice", value]),
        Call::SetWorkspaceDisplayMode(value) => {
            json!(["setWorkspaceDisplayModeWithNotice", value])
        }
        Call::SetTerminalTitleMode(value) => json!(["setTerminalTitleModeWithNotice", value]),
        Call::SetShowBusyLoader(value) => json!(["setShowBusyLoader", value]),
        Call::RepaintCommittedTheme(value) => json!(["repaintCommittedTheme", value]),
        Call::ToggleVerboseMode => json!(["setVerboseMode", "toggle"]),
        Call::SetAuthPreference(value) => json!(["setAuthPreferenceWithNotice", value]),
        Call::RefreshAuthStatus => json!(["refreshAuthStatus", true]),
        Call::OpenProviderPicker => json!(["openProviderPicker"]),
        Call::OpenModelPicker => json!(["openModelPicker"]),
        Call::OpenModePicker => json!(["openModePicker"]),
        Call::OpenReasoningPicker => json!(["openReasoningPicker"]),
        Call::OpenSettingsPanel => json!(["openSettingsPanel"]),
        Call::OpenThemePicker => json!(["openThemePicker"]),
        Call::OpenPreferencesPanel => json!(["openPreferencesPanel"]),
        Call::OpenPermissionsPanel => json!(["openPermissionsPanel"]),
        Call::OpenAuthPanel => json!(["openAuthPanel"]),
        Call::OpenUsagePanel => json!(["openUsagePanel"]),
        Call::DiagnoseGithub | Call::DiagnoseProviders | Call::Update(_) => {
            unreachable!("the golden does not cover commands that read the machine")
        }
    }
}

#[test]
fn every_command_makes_the_calls_the_reference_makes() {
    let golden: Golden = load_golden("cli", "app_input_command_dispatch.json");
    let mut report = Report::default();
    for (number, case) in golden.cases.iter().enumerate() {
        let action = CommandAction::from_id(&case.action).expect("a known action");
        let result = CommandResult {
            action,
            value: case.value.clone(),
            message: case.message.clone(),
        };
        let facts = Facts {
            models_known: case.known,
            verbose_mode: case.verbose,
        };
        let got: Vec<Value> = plan(&result, facts).iter().map(recorded).collect();
        report.check(
            || {
                format!(
                    "{} value={:?} message={:?} known={} verbose={} (case {number})",
                    case.action, case.value, case.message, case.known, case.verbose
                )
            },
            Value::Array(got),
            Value::Array(case.calls.clone()),
        );
    }
    report.finish("app_input_command_dispatch");
}

#[test]
fn the_golden_names_every_action_with_a_handler() {
    let golden: Golden = load_golden("cli", "app_input_command_dispatch.json");
    for action in CommandAction::ALL {
        let id = action.id();
        let covered = golden.actions.iter().any(|name| name == id);
        let skipped = matches!(
            id,
            "update"
                | "diagnose_github"
                | "diagnose_providers"
                | "queue"
                | "transcript"
                | "diff"
                | "rewind"
                | "send_now"
                | "backend"
                | "open_backend_picker"
        );
        assert!(
            covered || skipped,
            "{id} is neither in the golden nor known to be left out"
        );
    }
}
