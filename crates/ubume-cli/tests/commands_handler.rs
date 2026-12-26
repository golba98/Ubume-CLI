//! The slash command parser: `golden/cli/commands_handler.json` replayed (every command and
//! alias with many arguments, spacings, cases and hostile inputs, against generated command
//! contexts), the reference's own tests, and the suggestion list checked against the parser.

use std::collections::BTreeMap;

use serde::Deserialize;
use ubume_cli::commands::handler::{
    COMMAND_HANDLERS, CommandAction, CommandContext, CommandResult, format_writable_roots,
    handle_command,
};
use ubume_core::Platform;
use ubume_core::config::layered_config::{
    ConfigLayerReport, ConfigLayerStatus, FieldSources, LayeredConfigDiagnostics,
    LayeredConfigResult, RUNTIME_FIELD_PATHS, RuntimeFieldPath,
};
use ubume_core::config::runtime_config::{
    ApprovalPolicy, NetworkAccess, PartialRuntimeConfig, PartialRuntimePolicy,
    ResolvedRuntimeConfig, RuntimeConfig, SandboxMode, normalize_runtime_config,
    resolve_runtime_config,
};
use ubume_core::config::settings::{Mode, UserSettingValues, WorkspaceDisplayMode};
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, ModelCapabilitySource, ModelCapabilityStatus,
    ReasoningEffortCapability,
};
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_core::workspace::launch_context::WorkspaceCommandContext;
use ubume_core::workspace::project_instructions::{
    ProjectInstructions, ProjectInstructionsLoadResult,
};
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};
use ubume_ui::input::slash_commands::SLASH_COMMANDS;

// ─── Golden replay ───────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LayerJson {
    label: String,
    status: String,
    path: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticsJson {
    project_root: String,
    project_trusted: bool,
    selected_profile: Option<String>,
    selected_profile_source: Option<String>,
    cli_overrides: Vec<String>,
    layers: Vec<LayerJson>,
    ignored_entries: Vec<String>,
    field_sources: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ConfigJson {
    runtime: RuntimeConfig,
    diagnostics: DiagnosticsJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsJson {
    workspace_display_mode: String,
    terminal_title_mode: String,
    show_busy_loader: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceJson {
    root: String,
    summary_message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextJson {
    config: ConfigJson,
    runtime: RuntimeConfig,
    resolved_runtime: ResolvedRuntimeConfig,
    settings: SettingsJson,
    workspace: WorkspaceJson,
    tokens_used: Option<f64>,
    model_capabilities: Option<CodexModelCapabilities>,
    route_status_message: Option<String>,
    active_route_provider_label: Option<String>,
    project_instructions: Option<ProjectInstructionsLoadResult>,
}

#[derive(Deserialize)]
struct RootsCase {
    roots: Vec<String>,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    actions: Vec<String>,
    contexts: Vec<ContextJson>,
    inputs: Vec<String>,
    results: Vec<Object>,
    cases: Vec<Vec<i64>>,
    writable_roots: Vec<RootsCase>,
}

/// The owned values a [`CommandContext`] borrows.
struct OwnedContext {
    config: LayeredConfigResult,
    runtime: RuntimeConfig,
    resolved_runtime: ResolvedRuntimeConfig,
    settings: UserSettingValues,
    workspace: WorkspaceCommandContext,
    tokens_used: Option<f64>,
    model_capabilities: Option<CodexModelCapabilities>,
    route_status_message: Option<String>,
    active_route_provider_label: Option<String>,
    project_instructions: Option<ProjectInstructionsLoadResult>,
}

impl OwnedContext {
    fn borrow(&self) -> CommandContext<'_> {
        CommandContext {
            config: &self.config,
            runtime: &self.runtime,
            resolved_runtime: &self.resolved_runtime,
            settings: self.settings,
            workspace: &self.workspace,
            tokens_used: self.tokens_used,
            route_model_id: &self.runtime.model,
            model_capabilities: self.model_capabilities.as_ref(),
            route_status_message: self.route_status_message.as_deref(),
            active_route_provider_label: self.active_route_provider_label.as_deref(),
            project_instructions: self.project_instructions.as_ref(),
        }
    }
}

fn display_mode(id: &str) -> WorkspaceDisplayMode {
    WorkspaceDisplayMode::from_id(id).unwrap_or_else(|| panic!("display mode {id}"))
}

fn layered_config(config: ConfigJson) -> LayeredConfigResult {
    let diagnostics = config.diagnostics;
    let mut field_sources = FieldSources::new("");
    for field in RUNTIME_FIELD_PATHS {
        let source = diagnostics
            .field_sources
            .get(field.id())
            .unwrap_or_else(|| panic!("field source {}", field.id()));
        field_sources.set(*field, source);
    }
    assert_eq!(diagnostics.field_sources.len(), RUNTIME_FIELD_PATHS.len());
    LayeredConfigResult {
        runtime: config.runtime,
        diagnostics: LayeredConfigDiagnostics {
            project_root: diagnostics.project_root,
            project_trusted: diagnostics.project_trusted,
            selected_profile: diagnostics.selected_profile,
            selected_profile_source: diagnostics.selected_profile_source,
            cli_overrides: diagnostics.cli_overrides,
            layers: diagnostics
                .layers
                .into_iter()
                .map(|layer| ConfigLayerReport {
                    label: layer.label,
                    status: ConfigLayerStatus::from_id(&layer.status)
                        .unwrap_or_else(|| panic!("layer status {}", layer.status)),
                    path: layer.path,
                    reason: layer.reason,
                })
                .collect(),
            ignored_entries: diagnostics.ignored_entries,
            field_sources,
        },
    }
}

fn owned_context(context: ContextJson) -> OwnedContext {
    OwnedContext {
        config: layered_config(context.config),
        runtime: context.runtime,
        resolved_runtime: context.resolved_runtime,
        settings: UserSettingValues {
            workspace_display_mode: display_mode(&context.settings.workspace_display_mode),
            terminal_title_mode: display_mode(&context.settings.terminal_title_mode),
            show_busy_loader: context.settings.show_busy_loader,
        },
        workspace: WorkspaceCommandContext {
            root: context.workspace.root,
            summary_message: context.workspace.summary_message,
        },
        tokens_used: context.tokens_used,
        model_capabilities: context.model_capabilities,
        route_status_message: context.route_status_message,
        active_route_provider_label: context.active_route_provider_label,
        project_instructions: context.project_instructions,
    }
}

/// A result as the golden records it: every key and its text.
fn result_fields(result: &CommandResult) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    fields.insert("action".to_string(), result.action.id().to_string());
    if let Some(value) = &result.value {
        fields.insert("value".to_string(), value.clone());
    }
    if let Some(message) = &result.message {
        fields.insert("message".to_string(), message.clone());
    }
    fields
}

/// How `/help` says to run a local build, in the reference and here (DIVERGENCES 86).
const REFERENCE_LOCAL_BUILD: &str = "  npm run install:dev-bin  Install the ubume-dev command
  ubume-dev                Run this repo without replacing ubume
";
const LOCAL_BUILD: &str = "  cargo build --release --locked  Build the program from its repository
  ./target/release/ubume          Run that build without replacing ubume
";

/// `/help` says that `/reasoning` takes Default.
const REFERENCE_REASONING_HELP: &str =
    "  /reasoning [level] Set reasoning level (no arg opens picker)";
const REASONING_HELP: &str =
    "  /reasoning [level] Set reasoning level or default (no arg opens picker)";

fn golden_fields(record: &Object) -> BTreeMap<String, String> {
    record
        .iter()
        .map(|(key, value)| match value {
            Value::String(text) => (
                key.clone(),
                text.replace(REFERENCE_LOCAL_BUILD, LOCAL_BUILD)
                    .replace(REFERENCE_REASONING_HELP, REASONING_HELP),
            ),
            other => panic!("{key} is not text: {other}"),
        })
        .collect()
}

#[test]
fn every_command_matches_the_reference_under_every_context() {
    let golden: Golden = load_golden("cli", "commands_handler.json");
    let mut report = Report::default();
    report.check(
        || "the action names".to_string(),
        CommandAction::ALL
            .iter()
            .map(|action| action.id().to_string())
            .collect::<Vec<_>>(),
        golden.actions.clone(),
    );
    let contexts: Vec<OwnedContext> = golden.contexts.into_iter().map(owned_context).collect();
    let expected: Vec<BTreeMap<String, String>> =
        golden.results.iter().map(golden_fields).collect();
    assert_eq!(golden.cases.len(), golden.inputs.len());
    for (input, row) in golden.inputs.iter().zip(&golden.cases) {
        assert_eq!(row.len(), contexts.len());
        for (number, (context, index)) in contexts.iter().zip(row).enumerate() {
            let got = handle_command(input, &context.borrow()).map(|result| result_fields(&result));
            let want = usize::try_from(*index)
                .ok()
                .map(|index| expected[index].clone());
            report.check(|| format!("{input:?} under context {number}"), got, want);
        }
    }
    for case in &golden.writable_roots {
        report.check(
            || format!("writable roots {:?}", case.roots),
            format_writable_roots(&case.roots),
            case.text.clone(),
        );
    }
    report.finish("commands_handler");
}

// ─── Reference tests ─────────────────────────────────────────────────────────

fn runtime(partial: PartialRuntimeConfig) -> RuntimeConfig {
    normalize_runtime_config(&partial, Platform::Darwin)
}

fn base_runtime() -> RuntimeConfig {
    runtime(PartialRuntimeConfig {
        provider: Some("codex-subprocess".to_string()),
        model: Some("gpt-5.4".to_string()),
        mode: Some(Mode::Suggest),
        reasoning_level: Some("high".to_string()),
        ..PartialRuntimeConfig::default()
    })
}

fn base_context() -> OwnedContext {
    let base = base_runtime();
    let user_config = ConfigLayerReport {
        label: "User config".to_string(),
        status: ConfigLayerStatus::Missing,
        path: Some("C:\\Users\\Test\\.codex\\config.toml".to_string()),
        reason: None,
    };
    let defaults = ConfigLayerReport {
        label: "Built-in defaults".to_string(),
        status: ConfigLayerStatus::Loaded,
        path: None,
        reason: None,
    };
    OwnedContext {
        config: LayeredConfigResult {
            runtime: base.clone(),
            diagnostics: LayeredConfigDiagnostics {
                project_root: "C:\\Workspace".to_string(),
                project_trusted: false,
                selected_profile: None,
                selected_profile_source: None,
                cli_overrides: Vec::new(),
                layers: vec![defaults, user_config],
                ignored_entries: Vec::new(),
                field_sources: FieldSources::new("Built-in defaults"),
            },
        },
        resolved_runtime: resolve_runtime_config(&base, Platform::Darwin),
        runtime: base,
        settings: UserSettingValues {
            workspace_display_mode: WorkspaceDisplayMode::Dir,
            terminal_title_mode: WorkspaceDisplayMode::Dir,
            show_busy_loader: true,
        },
        workspace: WorkspaceCommandContext {
            root: "C:\\Workspace".to_string(),
            summary_message: [
                "Active workspace:",
                "  C:\\Workspace",
                "",
                "Launch mode: installed ubume",
            ]
            .join("\n"),
        },
        tokens_used: Some(1200.0),
        model_capabilities: None,
        route_status_message: None,
        active_route_provider_label: None,
        project_instructions: None,
    }
}

fn with_runtime(mut context: OwnedContext, next: RuntimeConfig) -> OwnedContext {
    context.resolved_runtime = resolve_runtime_config(&next, Platform::Darwin);
    context.runtime = next;
    context
}

fn run(command: &str, context: &OwnedContext) -> Option<CommandResult> {
    handle_command(command, &context.borrow())
}

fn run_base(command: &str) -> CommandResult {
    run(command, &base_context()).unwrap_or_else(|| panic!("{command} is a command"))
}

fn message(result: &CommandResult) -> &str {
    result.message.as_deref().unwrap_or("")
}

fn level(id: &str) -> ReasoningEffortCapability {
    ReasoningEffortCapability {
        id: id.to_string(),
        label: id.to_string(),
        description: None,
    }
}

fn capability(model: &str, levels: &[&str]) -> CodexModelCapability {
    CodexModelCapability {
        id: model.to_string(),
        model: model.to_string(),
        label: model.to_string(),
        description: None,
        available: true,
        hidden: false,
        is_default: false,
        default_reasoning_level: None,
        supported_reasoning_levels: Some(levels.iter().map(|id| level(id)).collect()),
        reasoning_level_count: Some(levels.len() as u64),
        reasoning_control: None,
        reasoning_preference: None,
        source: ModelCapabilitySource::Runtime,
        raw: Value::Null,
    }
}

fn capabilities(models: Vec<CodexModelCapability>) -> CodexModelCapabilities {
    CodexModelCapabilities {
        status: ModelCapabilityStatus::Ready,
        source: ModelCapabilitySource::Runtime,
        models,
        discovered_at: 0.0,
        executable: None,
        error: None,
    }
}

fn dynamic_capabilities() -> CodexModelCapabilities {
    capabilities(vec![
        capability("dynamic-four", &["low", "medium", "high", "xhigh"]),
        capability("dynamic-two", &["medium", "high"]),
    ])
}

fn with_capabilities(mut context: OwnedContext, value: CodexModelCapabilities) -> OwnedContext {
    context.model_capabilities = Some(value);
    context
}

fn model_runtime(model: &str, reasoning: Option<&str>) -> RuntimeConfig {
    runtime(PartialRuntimeConfig {
        model: Some(model.to_string()),
        reasoning_level: reasoning.map(str::to_string),
        ..PartialRuntimeConfig::default()
    })
}

#[test]
fn parses_login_command() {
    assert_eq!(run_base("/login").action, CommandAction::Login);
}

#[test]
fn parses_logout_command() {
    assert_eq!(run_base("/logout").action, CommandAction::Logout);
}

#[test]
fn parses_auth_status_as_auth_status_action() {
    assert_eq!(run_base("/auth status").action, CommandAction::AuthStatus);
}

#[test]
fn keeps_existing_model_command_behavior() {
    let result = run_base("/model gpt-5.4-mini");
    assert_eq!(result.action, CommandAction::Model);
    assert_eq!(result.value.as_deref(), Some("gpt-5.4-mini"));
}

#[test]
fn accepts_dynamically_detected_model_ids() {
    let context = with_capabilities(base_context(), dynamic_capabilities());
    let result = run("/model dynamic-two", &context).unwrap();
    assert_eq!(result.action, CommandAction::Model);
    assert_eq!(result.value.as_deref(), Some("dynamic-two"));
}

#[test]
fn resolves_canonical_and_aliased_mode_commands() {
    for (command, expected) in [
        ("/mode suggest", "suggest"),
        ("/mode auto-edit", "auto-edit"),
        ("/mode full-auto", "full-auto"),
        ("/mode default", "full-auto"),
        ("/mode ask", "suggest"),
        ("/mode auto", "auto-edit"),
    ] {
        let result = run_base(command);
        assert_eq!(result.action, CommandAction::Mode, "{command}");
        assert_eq!(result.value.as_deref(), Some(expected), "{command}");
    }
}

#[test]
fn uses_mode_without_an_overlay_and_supports_plan_directly() {
    let status = run_base("/mode");
    assert_eq!(status.action, CommandAction::Mode);
    assert!(message(&status).contains("Shift+Tab to rotate modes"));

    let plan = run_base("/mode plan");
    assert_eq!(plan.action, CommandAction::PlanMode);
    assert_eq!(plan.value.as_deref(), Some("on"));
}

#[test]
fn opens_the_reasoning_picker_when_reasoning_has_no_argument() {
    assert_eq!(
        run_base("/reasoning").action,
        CommandAction::OpenReasoningPicker
    );
}

/// What `/reasoning <typed>` asks to set.
fn asked(typed: &str, context: &OwnedContext) -> String {
    let result = run(&format!("/reasoning {typed}"), context).expect("a command");
    assert_eq!(result.action, CommandAction::Reasoning, "{typed}");
    result.value.expect("a value")
}

#[test]
fn reasoning_with_a_value_reads_it_and_leaves_the_deciding_to_the_app() {
    let context = with_capabilities(
        with_runtime(base_context(), model_runtime("dynamic-two", Some("medium"))),
        dynamic_capabilities(),
    );
    for (typed, value) in [
        ("medium", "medium"),
        ("HIGH", "high"),
        ("Default", "default"),
        ("extra high", "xhigh"),
        ("x-high", "xhigh"),
        // What the model does not offer is refused where it is set.
        ("ultra", "ultra"),
        ("8k", "8k"),
    ] {
        assert_eq!(asked(typed, &context), value);
        // Nothing is known about the model: the word is read the same.
        assert_eq!(asked(typed, &base_context()), value);
    }
}

#[test]
fn reasoning_reads_a_number_of_tokens_for_a_model_that_takes_a_budget() {
    let mut budgeted = capability("budgeted", &[]);
    budgeted.reasoning_control = Some(ReasoningControl::Budget {
        min: 1024,
        max: 32768,
        r#default: 8192,
        auto: true,
        can_disable: true,
    });
    let context = with_capabilities(
        with_runtime(base_context(), model_runtime("budgeted", None)),
        capabilities(vec![budgeted]),
    );
    for (typed, value) in [
        ("8000", "budget:8000"),
        ("8,000", "budget:8000"),
        ("8k", "budget:8000"),
        ("off", "budget:0"),
        ("auto", "auto"),
        ("default", "default"),
    ] {
        assert_eq!(asked(typed, &context), value, "{typed}");
    }
}

/// A Codex model that names Medium as its default.
fn with_known_default(level: Option<&str>) -> OwnedContext {
    let mut model = capability("known", &["low", "medium"]);
    model.default_reasoning_level = Some("medium".to_string());
    let mut context = with_capabilities(
        with_runtime(base_context(), model_runtime("known", level)),
        capabilities(vec![model]),
    );
    context.resolved_runtime.reasoning_level = context.runtime.reasoning_level.clone();
    context.config.runtime.reasoning_level = context.runtime.reasoning_level.clone();
    context.config.runtime.model = context.runtime.model.clone();
    context
}

#[test]
fn help_status_and_config_say_which_level_default_stands_for() {
    let context = with_known_default(Some(""));
    for (command, line) in [
        ("/help", "  Current reasoning: Default (Medium)"),
        ("/status", "  Reasoning: Default (Medium)"),
        ("/config", "    - reasoningLevel: Default (Medium) <- "),
    ] {
        let result = run(command, &context).expect("a command");
        assert!(message(&result).contains(line), "{}", message(&result));
    }
    // Where nothing is known about the model, only the word.
    let mut unknown = base_context();
    unknown.resolved_runtime.reasoning_level = String::new();
    let status = run("/status", &unknown).expect("a command");
    assert!(message(&status).contains("  Reasoning: Default\n"));
}

#[test]
fn shows_and_toggles_plan_mode() {
    let status = run_base("/plan");
    assert_eq!(status.action, CommandAction::PlanMode);
    assert_eq!(status.message.as_deref(), Some("Plan mode: Disabled."));

    // Only the runtime changes; the resolved runtime stays the base one, as in the reference.
    let mut planning = base_context();
    planning.runtime = runtime(PartialRuntimeConfig {
        plan_mode: Some(true),
        ..PartialRuntimeConfig::default()
    });
    let explicit = run("/plan status", &planning).unwrap();
    assert_eq!(explicit.action, CommandAction::PlanMode);
    assert_eq!(explicit.message.as_deref(), Some("Plan mode: Enabled."));

    let enable = run_base("/plan on");
    assert_eq!(enable.action, CommandAction::PlanMode);
    assert_eq!(enable.value.as_deref(), Some("on"));

    let disable = run_base("/plan off");
    assert_eq!(disable.action, CommandAction::PlanMode);
    assert_eq!(disable.value.as_deref(), Some("off"));
}

#[test]
fn rejects_invalid_plan_usage_with_a_short_hint() {
    let result = run_base("/plan maybe");
    assert_eq!(result.action, CommandAction::Unknown);
    assert_eq!(result.message.as_deref(), Some("Usage: /plan [on|off]"));
}

fn with_settings(
    mut context: OwnedContext,
    workspace: WorkspaceDisplayMode,
    terminal: WorkspaceDisplayMode,
    busy: bool,
) -> OwnedContext {
    context.settings = UserSettingValues {
        workspace_display_mode: workspace,
        terminal_title_mode: terminal,
        show_busy_loader: busy,
    };
    context
}

#[test]
fn opens_the_settings_panel_and_updates_workspace_and_busy_loader_settings() {
    let status = run_base("/setting");
    assert_eq!(status.action, CommandAction::OpenSettingsPanel);
    assert_eq!(status.message, None);

    let plural = run_base("/settings");
    assert_eq!(plural.action, CommandAction::OpenSettingsPanel);
    assert_eq!(plural.message, None);

    let context = with_settings(
        base_context(),
        WorkspaceDisplayMode::Simple,
        WorkspaceDisplayMode::Name,
        true,
    );
    let workspace = run("/setting workspace", &context).unwrap();
    assert_eq!(workspace.action, CommandAction::SettingWorkspaceDisplay);
    assert!(message(&workspace).contains("Simple (simple)"));
    assert!(message(&workspace).contains("Allowed values: dir, name, simple"));

    let set = run_base("/setting workspace name");
    assert_eq!(set.action, CommandAction::SettingWorkspaceDisplay);
    assert_eq!(set.value.as_deref(), Some("name"));

    let context = with_settings(
        base_context(),
        WorkspaceDisplayMode::Dir,
        WorkspaceDisplayMode::Simple,
        true,
    );
    let terminal = run("/setting terminal-title", &context).unwrap();
    assert_eq!(terminal.action, CommandAction::SettingTerminalTitle);
    assert!(message(&terminal).contains("Simple (simple)"));

    let set_terminal = run_base("/setting terminal-title name");
    assert_eq!(set_terminal.action, CommandAction::SettingTerminalTitle);
    assert_eq!(set_terminal.value.as_deref(), Some("name"));

    let legacy = run_base("/setting directory normal");
    assert_eq!(legacy.action, CommandAction::SettingWorkspaceDisplay);
    assert_eq!(legacy.value.as_deref(), Some("dir"));

    let busy = run_base("/setting busy-loader false");
    assert_eq!(busy.action, CommandAction::SettingBusyLoader);
    assert_eq!(busy.value.as_deref(), Some("false"));
}

#[test]
fn recognizes_settings_without_falling_through_to_unknown_command_handling() {
    let result = run_base("/settings");
    assert_eq!(result.action, CommandAction::OpenSettingsPanel);
    assert_ne!(result.action, CommandAction::Unknown);
    assert!(!message(&result).contains("Unknown command"));
}

#[test]
fn shows_busy_loader_setting_status() {
    let context = with_settings(
        base_context(),
        WorkspaceDisplayMode::Dir,
        WorkspaceDisplayMode::Dir,
        false,
    );
    let result = run("/setting busy-loader", &context).unwrap();
    assert_eq!(result.action, CommandAction::SettingBusyLoader);
    assert_eq!(result.message.as_deref(), Some("Busy loader: false"));
}

#[test]
fn rejects_invalid_setting_usage_with_a_short_hint() {
    let invalid_value = run_base("/setting directory compact");
    assert_eq!(invalid_value.action, CommandAction::Unknown);
    assert_eq!(
        invalid_value.message.as_deref(),
        Some("Usage: /setting workspace [dir|name|simple]")
    );

    let invalid_terminal = run_base("/setting terminal-title compact");
    assert_eq!(invalid_terminal.action, CommandAction::Unknown);
    assert_eq!(
        invalid_terminal.message.as_deref(),
        Some("Usage: /setting terminal-title [dir|name|simple]")
    );

    let invalid_busy = run_base("/setting busy-loader maybe");
    assert_eq!(invalid_busy.action, CommandAction::Unknown);
    assert_eq!(
        invalid_busy.message.as_deref(),
        Some("Usage: /setting busy-loader [true|false]")
    );

    let invalid_setting = run_base("/setting theme");
    assert_eq!(invalid_setting.action, CommandAction::Unknown);
    assert_eq!(
        invalid_setting.message.as_deref(),
        Some(
            "Usage: /setting, /setting workspace [dir|name|simple], /setting terminal-title [dir|name|simple], or /setting busy-loader [true|false]"
        )
    );
}

#[test]
fn shows_effective_runtime_status() {
    let result = run_base("/status");
    assert_eq!(result.action, CommandAction::Status);
    let text = message(&result);
    assert!(text.contains("Plan mode: Disabled"));
    assert!(text.contains("Approval policy: On request"));
    assert!(text.contains("Sandbox mode: Read only"));
    assert!(text.contains("Tokens used: ~1,200"));
}

#[test]
fn status_includes_active_provider_route_status_when_supplied() {
    let mut context = base_context();
    context.route_status_message = Some(
        [
            "Route status:",
            "  Active chat route: Google / gemini-3.5-flash",
            "  Backend kind: antigravity-cli-auth",
        ]
        .join("\n"),
    );
    let result = run("/status", &context).unwrap();
    assert_eq!(result.action, CommandAction::Status);
    assert!(message(&result).contains("Active chat route: Google / gemini-3.5-flash"));
    assert!(message(&result).contains("Backend kind: antigravity-cli-auth"));
}

#[test]
fn status_includes_project_instructions_status_when_supplied() {
    let mut context = base_context();
    context.project_instructions = Some(ProjectInstructionsLoadResult::Loaded {
        instructions: ProjectInstructions {
            path: "C:\\Workspace\\AGENTS.md".to_string(),
            content: String::new(),
        },
    });
    let result = run("/status", &context).unwrap();
    assert_eq!(result.action, CommandAction::Status);
    assert!(message(&result).contains("Project instructions: loaded"));
    assert!(message(&result).contains("AGENTS.md"));
}

#[test]
fn models_opens_the_model_picker() {
    let context = with_capabilities(base_context(), dynamic_capabilities());
    assert_eq!(
        run("/models", &context).unwrap().action,
        CommandAction::OpenModelPicker
    );
}

#[test]
fn shows_layered_config_status() {
    let result = run_base("/config");
    assert_eq!(result.action, CommandAction::ConfigStatus);
    assert!(message(&result).contains("Config status:"));
    assert!(message(&result).contains("Project trust: Untrusted"));
}

#[test]
fn parses_config_trust_commands() {
    let status = run_base("/config trust");
    assert_eq!(status.action, CommandAction::ConfigTrustStatus);
    assert!(message(&status).contains("Status: Untrusted"));

    let set = run_base("/config trust on");
    assert_eq!(set.action, CommandAction::ConfigTrustSet);
    assert_eq!(set.value.as_deref(), Some("on"));
}

#[test]
fn opens_the_permissions_panel_when_permissions_has_no_arguments() {
    assert_eq!(
        run_base("/permissions").action,
        CommandAction::OpenPermissionsPanel
    );
}

#[test]
fn reports_configured_and_effective_permissions_status() {
    let result = run_base("/permissions status");
    assert_eq!(result.action, CommandAction::PermissionsStatus);
    let text = message(&result);
    assert!(text.contains("Permissions status:"));
    assert!(text.contains("configured Inherit; effective On request"));
    assert!(text.contains("Network access: configured Inherit; effective Disabled"));
}

#[test]
fn parses_runtime_approval_policy_setters_and_status() {
    let set = run_base("/runtime approval-policy never");
    assert_eq!(set.action, CommandAction::RuntimeApprovalPolicy);
    assert_eq!(set.value.as_deref(), Some("never"));

    let status = run_base("/runtime approval-policy status");
    assert_eq!(status.action, CommandAction::RuntimeApprovalPolicy);
    assert!(message(&status).contains("configured Inherit; effective On request"));
}

#[test]
fn parses_runtime_sandbox_setters_and_status() {
    let set = run_base("/runtime sandbox danger-full-access");
    assert_eq!(set.action, CommandAction::RuntimeSandboxMode);
    assert_eq!(set.value.as_deref(), Some("danger-full-access"));

    let status = run_base("/runtime sandbox status");
    assert_eq!(status.action, CommandAction::RuntimeSandboxMode);
    assert!(message(&status).contains("configured Inherit; effective Read only"));
}

#[test]
fn parses_runtime_network_setters_including_inherit_resets() {
    let set = run_base("/runtime network on");
    assert_eq!(set.action, CommandAction::RuntimeNetworkAccess);
    assert_eq!(set.value.as_deref(), Some("enabled"));

    let inherit = run_base("/runtime network inherit");
    assert_eq!(inherit.action, CommandAction::RuntimeNetworkAccess);
    assert_eq!(inherit.value.as_deref(), Some("inherit"));
}

#[test]
fn parses_permissions_command_setters_through_the_runtime_action_path() {
    let approval = run_base("/permissions approval-policy never");
    assert_eq!(approval.action, CommandAction::RuntimeApprovalPolicy);
    assert_eq!(approval.value.as_deref(), Some("never"));

    let sandbox = run_base("/permissions sandbox workspace-write");
    assert_eq!(sandbox.action, CommandAction::RuntimeSandboxMode);
    assert_eq!(sandbox.value.as_deref(), Some("workspace-write"));

    let network = run_base("/permissions network on");
    assert_eq!(network.action, CommandAction::RuntimeNetworkAccess);
    assert_eq!(network.value.as_deref(), Some("enabled"));

    let roots = run_base("/permissions writable-roots add .\\tmp");
    assert_eq!(roots.action, CommandAction::RuntimeWritableRootsAdd);
    assert_eq!(roots.value.as_deref(), Some(".\\tmp"));
}

#[test]
fn status_reports_resolved_overrides_rather_than_raw_inherit_values() {
    let next = runtime(PartialRuntimeConfig {
        mode: Some(Mode::Suggest),
        policy: Some(PartialRuntimePolicy {
            approval_policy: Some(ApprovalPolicy::Never),
            sandbox_mode: Some(SandboxMode::WorkspaceWrite),
            network_access: Some(NetworkAccess::Enabled),
            writable_roots: Some(vec!["C:\\Extra\\".to_string()]),
            ..PartialRuntimePolicy::default()
        }),
        ..PartialRuntimeConfig::default()
    });
    let context = with_runtime(base_context(), next);
    let result = run("/status", &context).unwrap();
    assert_eq!(result.action, CommandAction::Status);
    let text = message(&result);
    assert!(text.contains("Approval policy: Never"));
    assert!(text.contains("Sandbox mode: Workspace write"));
    assert!(text.contains("Network access: Enabled"));
    assert!(text.contains("C:\\Extra"));
}

#[test]
fn parses_writable_root_list_add_remove_and_clear_commands() {
    let list = run_base("/runtime writable-roots list");
    assert_eq!(list.action, CommandAction::RuntimeWritableRootsList);
    assert!(message(&list).contains("none"));

    let add = run_base("/runtime writable-roots add .\\tmp");
    assert_eq!(add.action, CommandAction::RuntimeWritableRootsAdd);
    assert_eq!(add.value.as_deref(), Some(".\\tmp"));

    let remove = run_base("/runtime writable-roots remove .\\tmp");
    assert_eq!(remove.action, CommandAction::RuntimeWritableRootsRemove);
    assert_eq!(remove.value.as_deref(), Some(".\\tmp"));

    let clear = run_base("/runtime writable-roots clear");
    assert_eq!(clear.action, CommandAction::RuntimeWritableRootsClear);
}

#[test]
fn parses_runtime_service_tier_and_personality_setters() {
    let tier = run_base("/runtime service-tier fast");
    assert_eq!(tier.action, CommandAction::RuntimeServiceTier);
    assert_eq!(tier.value.as_deref(), Some("fast"));

    let personality = run_base("/runtime personality pragmatic");
    assert_eq!(personality.action, CommandAction::RuntimePersonality);
    assert_eq!(personality.value.as_deref(), Some("pragmatic"));
}

/// Whether some line of `text`, after `prefix`, has only spaces before `rest`.
fn has_line(text: &str, prefix: &str, rest: &str) -> bool {
    text.lines().any(|line| {
        line.find(prefix).is_some_and(|at| {
            let after = &line[at + prefix.len()..];
            let trimmed = after.trim_start();
            trimmed.len() < after.len() && trimmed.starts_with(rest)
        })
    })
}

#[test]
fn documents_runtime_commands_in_help() {
    let result = run_base("/help");
    assert_eq!(result.action, CommandAction::Help);
    let text = message(&result);
    assert!(has_line(
        text,
        "/status",
        "Show the effective runtime configuration"
    ));
    assert!(has_line(text, "/config", "Show layered config sources"));
    assert!(has_line(
        text,
        "/permissions",
        "Open or update permissions and sandbox controls"
    ));
    assert!(text.contains("/permissions approval-policy"));
    assert!(text.contains("/runtime approval-policy"));
    assert!(text.contains("/runtime writable-roots"));
    assert!(has_line(
        text,
        "/plan [on|off]",
        "Show or toggle session plan mode"
    ));
    assert!(text.contains("/setting, /settings Open the settings picker"));
    assert!(text.contains("/setting workspace [dir|name|simple]"));
    assert!(text.contains("/setting busy-loader [true|false]"));
    assert!(!text.contains("/mouse"));
    assert!(text.contains("Current plan mode: Disabled"));
    assert!(text.contains("Shift+Tab Rotate Plan → Read-only → Auto → Full Access"));
    assert!(has_line(text, "Ctrl+Y", "Restore deleted text"));
    assert!(has_line(text, "Ctrl+Alt+P", "Open provider picker"));
}

#[test]
fn shows_the_active_locked_workspace() {
    let context = base_context();
    let result = run("/workspace", &context).unwrap();
    assert_eq!(result.action, CommandAction::Workspace);
    assert_eq!(
        result.message.as_deref(),
        Some(context.workspace.summary_message.as_str())
    );
}

#[test]
fn parses_workspace_relaunch_commands() {
    let result = run_base("/workspace relaunch C:\\Next Workspace");
    assert_eq!(result.action, CommandAction::WorkspaceRelaunch);
    assert_eq!(result.value.as_deref(), Some("C:\\Next Workspace"));
}

#[test]
fn requires_a_target_path_for_workspace_relaunch() {
    let result = run_base("/workspace relaunch");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(message(&result).contains("Usage: /workspace relaunch <path>"));
}

#[test]
fn parses_theme_and_themes_commands() {
    let theme = run_base("/theme mono");
    assert_eq!(theme.action, CommandAction::Theme);
    assert_eq!(theme.value.as_deref(), Some("mono"));
    assert_eq!(run_base("/themes").action, CommandAction::OpenThemePicker);
}

#[test]
fn parses_clear_command() {
    assert_eq!(run_base("/clear").action, CommandAction::Clear);
}

#[test]
fn parses_resume_command() {
    assert_eq!(run_base("/resume").action, CommandAction::Resume);
}

#[test]
fn parses_model_without_args_as_open_model_picker() {
    assert_eq!(run_base("/model").action, CommandAction::OpenModelPicker);
}

#[test]
fn parses_providers_as_open_provider_picker() {
    assert_eq!(
        run_base("/providers").action,
        CommandAction::OpenProviderPicker
    );
}

#[test]
fn parses_provider_alias_as_open_provider_picker() {
    assert_eq!(
        run_base("/provider").action,
        CommandAction::OpenProviderPicker
    );
}

#[test]
fn parses_route_as_distinct_route_status() {
    let mut context = base_context();
    context.route_status_message = Some(
        [
            "Route status:",
            "  Workspace default: Anthropic",
            "  Active chat route: OpenAI / gpt-5.4",
            "  Active model: gpt-5.4",
            "  Active provider mode: Usable inside Ubume",
            "  Anthropic in-Ubume routing: not configured yet",
        ]
        .join("\n"),
    );
    let result = run("/route", &context).unwrap();
    assert_eq!(result.action, CommandAction::RouteStatus);
    assert!(message(&result).contains("Workspace default: Anthropic"));
    assert!(message(&result).contains("Active chat route: OpenAI / gpt-5.4"));
}

#[test]
fn models_is_a_model_picker_alias() {
    let mut context = with_capabilities(base_context(), dynamic_capabilities());
    context.active_route_provider_label = Some("OpenAI".to_string());
    assert_eq!(
        run("/models", &context).unwrap().action,
        CommandAction::OpenModelPicker
    );
}

#[test]
fn parses_reasoning_without_args_as_open_reasoning_picker() {
    assert_eq!(
        run_base("/reasoning").action,
        CommandAction::OpenReasoningPicker
    );
}

#[test]
fn parses_diagnose_github_command() {
    assert_eq!(
        run_base("/diagnose github").action,
        CommandAction::DiagnoseGithub
    );
}

#[test]
fn parses_diagnose_providers_command() {
    assert_eq!(
        run_base("/diagnose providers").action,
        CommandAction::DiagnoseProviders
    );
}

#[test]
fn parses_paste_image_as_a_clipboard_image_attachment_action() {
    assert_eq!(run_base("/paste-image").action, CommandAction::PasteImage);
}

#[test]
fn unknown_commands_show_help_suggestion() {
    let result = run_base("/unknown-cmd-123");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(message(&result).contains("Type /help for available commands"));
}

#[test]
fn help_says_how_to_run_a_local_build_of_this_program() {
    let result = run_base("/help");
    let help = message(&result);
    assert!(help.contains(&format!("Local development:\n{LOCAL_BUILD}")));
    assert!(!help.contains("npm run"));
    assert!(!help.contains("ubume-dev"));
}

/// The commands `/help` documents: `/name` at the start of an entry and after a comma.
fn documented_commands(help: &str) -> Vec<String> {
    let is_name = |character: char| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    };
    let name_at = |text: &str| -> Option<String> {
        let rest = text.strip_prefix('/')?;
        let first = rest.chars().next()?;
        if !first.is_ascii_lowercase() {
            return None;
        }
        let name: String = rest.chars().take_while(|c| is_name(*c)).collect();
        (name.len() >= 2).then_some(name)
    };
    let mut names = Vec::new();
    for line in help.lines() {
        let mut characters = line.chars();
        let indented = characters.next().is_some_and(char::is_whitespace)
            && characters.next().is_some_and(char::is_whitespace);
        if indented && let Some(name) = name_at(characters.as_str()) {
            names.push(name);
        }
        for (at, _) in line.match_indices(',') {
            if let Some(name) = name_at(line[at + 1..].trim_start()) {
                names.push(name);
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

#[test]
fn every_command_documented_in_help_is_recognized_by_the_parser() {
    let help = run_base("/help");
    assert_eq!(help.action, CommandAction::Help);
    let documented = documented_commands(message(&help));
    assert!(documented.contains(&"quit".to_string()));
    assert!(documented.contains(&"settings".to_string()));
    // /diagnose needs a target; bare /diagnose is unknown by design.
    for command in documented.iter().filter(|name| *name != "diagnose") {
        let result = run_base(&format!("/{command}"));
        assert_ne!(
            result.action,
            CommandAction::Unknown,
            "/{command} is documented in /help but the parser does not know it"
        );
    }
    for (command, expected) in [
        ("diagnose github", CommandAction::DiagnoseGithub),
        ("diagnose providers", CommandAction::DiagnoseProviders),
        ("config trust", CommandAction::ConfigTrustStatus),
        ("auth status", CommandAction::AuthStatus),
        ("workspace relaunch .", CommandAction::WorkspaceRelaunch),
        ("providers", CommandAction::OpenProviderPicker),
        ("route", CommandAction::RouteStatus),
        ("update check", CommandAction::Update),
    ] {
        assert_eq!(
            run_base(&format!("/{command}")).action,
            expected,
            "/{command}"
        );
    }
}

#[test]
fn question_mark_prefixed_command_like_input_is_treated_as_invalid_command_error() {
    let result = run_base("?clear");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(message(&result).starts_with("Invalid command syntax: ?clear."));
    assert!(message(&result).contains("Did you mean /clear"));
}

#[test]
fn question_mark_model_shows_command_error_not_model_picker() {
    let result = run_base("?model");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(message(&result).contains("Invalid command syntax"));
}

#[test]
fn non_command_text_without_slash_or_question_mark_prefix_returns_none() {
    assert_eq!(run("hello world", &base_context()), None);
}

#[test]
fn parses_update_update_check_and_update_status_commands() {
    let bare = run_base("/update");
    assert_eq!(bare.action, CommandAction::Update);
    assert_eq!(bare.value.as_deref(), Some("check"));

    let check = run_base("/update check");
    assert_eq!(check.action, CommandAction::Update);
    assert_eq!(check.value.as_deref(), Some("check"));

    let status = run_base("/update status");
    assert_eq!(status.action, CommandAction::Update);
    assert_eq!(status.value.as_deref(), Some("status"));
}

#[test]
fn usage_opens_the_usage_panel_locally_and_ignores_arguments() {
    let only_action = CommandResult {
        action: CommandAction::OpenUsagePanel,
        value: None,
        message: None,
    };
    assert_eq!(run_base("/usage"), only_action);
    assert_eq!(run_base("/USAGE now"), only_action);
}

#[test]
fn help_lists_usage() {
    let help = run_base("/help");
    assert!(has_line(
        message(&help),
        "/usage",
        "Show account usage limits for the active provider"
    ));
}

#[test]
fn parses_exit_and_quit_as_exit_actions() {
    assert_eq!(run_base("/exit").action, CommandAction::Exit);
    assert_eq!(run_base("/quit").action, CommandAction::Exit);
}

#[test]
fn rejects_an_unknown_model_and_points_to_models() {
    let without = run_base("/model not-a-real-model");
    assert_eq!(without.action, CommandAction::Unknown);
    assert!(message(&without).contains("Unknown model: not-a-real-model"));
    assert!(message(&without).contains("Use /models to list available models"));

    // A capabilities snapshot decides on its own: the static list is not consulted.
    let context = with_capabilities(base_context(), dynamic_capabilities());
    let with = run("/model not-a-real-model", &context).unwrap();
    assert_eq!(with.action, CommandAction::Unknown);
    let fallback_only = run("/model gpt-5.4-mini", &context).unwrap();
    assert_eq!(fallback_only.action, CommandAction::Unknown);
}

#[test]
fn keeps_permissions_limited_to_its_documented_controls() {
    let tier = run_base("/permissions service-tier fast");
    assert_eq!(tier.action, CommandAction::Unknown);
    assert!(
        message(&tier)
            .contains("Use /permissions <approval-policy|sandbox|network|writable-roots>")
    );

    let personality = run_base("/permissions personality friendly");
    assert_eq!(personality.action, CommandAction::Unknown);

    let unknown = run_base("/permissions frobnicate");
    assert_eq!(unknown.action, CommandAction::Unknown);
    assert_eq!(
        unknown.message.as_deref(),
        Some(
            "Unknown permissions command. Use /permissions <approval-policy|sandbox|network|writable-roots>."
        )
    );
}

#[test]
fn runtime_without_arguments_reports_the_effective_status() {
    let result = run_base("/runtime");
    assert_eq!(result.action, CommandAction::Status);
    assert!(message(&result).contains("Approval policy: On request"));
}

#[test]
fn reports_status_for_every_runtime_policy_control() {
    let tier = run_base("/runtime service-tier status");
    assert_eq!(tier.action, CommandAction::RuntimeServiceTier);
    assert!(message(&tier).contains("Service tier:"));

    let personality = run_base("/runtime personality status");
    assert_eq!(personality.action, CommandAction::RuntimePersonality);
    assert!(message(&personality).contains("Personality:"));
}

#[test]
fn rejects_invalid_runtime_policy_values_with_usage_hints() {
    let result = run_base("/runtime approval-policy maybe");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(
        message(&result).contains(
            "Usage: /runtime approval-policy [status|inherit|untrusted|on-request|never]"
        )
    );
}

#[test]
fn maps_runtime_network_off_to_the_disabled_value() {
    let result = run_base("/runtime network off");
    assert_eq!(result.action, CommandAction::RuntimeNetworkAccess);
    assert_eq!(result.value.as_deref(), Some("disabled"));
}

#[test]
fn requires_a_path_for_writable_roots_add_and_remove() {
    // Words are trimmed and collapsed first, so a bare "add" never reaches the add hint.
    for command in [
        "/runtime writable-roots add",
        "/runtime writable-roots remove",
    ] {
        let result = run_base(command);
        assert_eq!(result.action, CommandAction::Unknown, "{command}");
        assert!(
            message(&result)
                .contains("Usage: /runtime writable-roots [list|add <path>|remove <path>|clear]"),
            "{command}"
        );
    }
}

#[test]
fn requires_a_target_for_diagnose() {
    let result = run_base("/diagnose");
    assert_eq!(result.action, CommandAction::Unknown);
    assert_eq!(
        result.message.as_deref(),
        Some("Usage: /diagnose github|providers")
    );
}

#[test]
fn debug_renders_reports_render_counts_as_a_verbose_toggle() {
    let result = run_base("/debug renders");
    assert_eq!(result.action, CommandAction::VerboseToggle);
    assert!(
        message(&result).starts_with("Render counts:")
            || message(&result).starts_with("No render counts recorded")
    );

    let bare = run_base("/debug");
    assert_eq!(bare.action, CommandAction::VerboseToggle);
    assert_eq!(bare.message, None);
}

#[test]
fn disables_project_trust_with_config_trust_off() {
    let result = run_base("/config trust off");
    assert_eq!(result.action, CommandAction::ConfigTrustSet);
    assert_eq!(result.value.as_deref(), Some("off"));
    assert_eq!(result.message.as_deref(), Some("Project trust disabled."));
}

#[test]
fn enables_the_busy_loader_with_setting_busy_loader_true() {
    let result = run_base("/setting busy-loader true");
    assert_eq!(result.action, CommandAction::SettingBusyLoader);
    assert_eq!(result.value.as_deref(), Some("true"));
    assert_eq!(result.message.as_deref(), Some("Busy loader enabled."));
}

#[test]
fn parses_simple_panel_and_action_commands() {
    for (command, expected) in [
        ("/copy", CommandAction::Copy),
        ("/paste-image", CommandAction::PasteImage),
        ("/queue", CommandAction::Queue),
        ("/transcript", CommandAction::Transcript),
        ("/diff", CommandAction::Diff),
        ("/rewind", CommandAction::Rewind),
        ("/send-now", CommandAction::SendNow),
        ("/verbose", CommandAction::VerboseToggle),
        ("/themes", CommandAction::OpenThemePicker),
        ("/models", CommandAction::OpenModelPicker),
        ("/preferences", CommandAction::OpenPreferencesPanel),
    ] {
        assert_eq!(run_base(command).action, expected, "{command}");
    }
}

#[test]
fn route_falls_back_to_a_static_openai_route_summary() {
    let result = run_base("/route");
    assert_eq!(result.action, CommandAction::RouteStatus);
    assert!(message(&result).contains("Workspace default: OpenAI"));
    assert!(message(&result).contains("Active chat route: OpenAI / gpt-5.4"));
}

#[test]
fn parses_a_known_auth_preference_id() {
    let result = run_base("/auth chatgpt-login-goal");
    assert_eq!(result.action, CommandAction::Auth);
    assert_eq!(result.value.as_deref(), Some("chatgpt-login-goal"));
    assert!(message(&result).contains("Auth preference set to"));
}

#[test]
fn rejects_an_unknown_theme_and_points_to_themes() {
    let result = run_base("/theme unknown-theme-xyz");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(
        message(&result)
            .contains("Unknown theme: unknown-theme-xyz. Use /themes to list available themes.")
    );
}

#[test]
fn rejects_unknown_workspace_subcommands() {
    let result = run_base("/workspace frobnicate");
    assert_eq!(result.action, CommandAction::Unknown);
    assert!(
        message(&result)
            .contains("Unknown workspace command. Use /workspace or /workspace relaunch <path>.")
    );
}

// ─── Beyond the reference tests ──────────────────────────────────────────────

#[test]
fn every_suggested_command_and_alias_is_handled() {
    for suggestion in SLASH_COMMANDS {
        for spelling in std::iter::once(&suggestion.cmd).chain(suggestion.aliases) {
            let result = run_base(spelling);
            assert!(
                !message(&result).starts_with("Unknown command:"),
                "{spelling} is suggested but not handled"
            );
            let name = spelling.trim_start_matches('/');
            assert!(
                COMMAND_HANDLERS.iter().any(|(command, _)| *command == name),
                "{spelling} has no handler"
            );
        }
    }
}

#[test]
fn action_names_round_trip() {
    for action in CommandAction::ALL {
        assert_eq!(CommandAction::from_id(action.id()), Some(*action));
        assert_eq!(action.to_string(), action.id());
    }
    assert_eq!(CommandAction::ALL.len(), 61);
    assert_eq!(CommandAction::from_id("nope"), None);
}

#[test]
fn field_sources_cover_every_runtime_field() {
    // The golden contexts carry every tracked field; this pins the count they rely on.
    assert_eq!(RUNTIME_FIELD_PATHS.len(), 13);
    assert_eq!(
        RuntimeFieldPath::from_id("policy.personality"),
        Some(RuntimeFieldPath::Personality)
    );
}
