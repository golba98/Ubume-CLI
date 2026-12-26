//! Parses the interactive app's slash commands.
//!
//! [`handle_command`] turns a line like `/mode auto-edit` into a [`CommandResult`]: the action
//! the app should perform, an optional value to apply, and an optional message to show. It
//! changes no state, does no I/O and calls no provider; applying a result is the command
//! dispatcher's job, so parsing stays synchronous and testable. The one thing it reads beyond
//! its arguments is the process's render counts, for `/debug renders`.
//!
//! Commands live in [`COMMAND_HANDLERS`], a table from command name to a handler receiving the
//! raw argument, its lowercased form, and the shared [`CommandContext`]. Aliases (`/quit`,
//! `/provider`, `/settings`, ...) reuse the handler of their canonical command.

use std::cmp::Ordering;

use ubume_core::config::layered_config::{LayeredConfigResult, format_layered_config_status};
use ubume_core::config::runtime_config::{
    ApprovalPolicy, NetworkAccess, Personality, ResolvedRuntimeConfig, RuntimeConfig,
    RuntimeStatusContext, SandboxMode, ServiceTier, format_network_access_flag_label,
    format_permissions_status, format_runtime_status,
};
use ubume_core::config::settings::{
    AVAILABLE_THEMES, AuthPreference, LEGACY_FALLBACK_MODELS, LegacyDirectoryDisplayMode,
    UserSettingValues, WorkspaceDisplayMode, format_auth_preference_label,
    format_mode_command_help, format_mode_label, format_theme_label,
    format_workspace_display_mode_label, normalize_legacy_directory_display_mode,
    resolve_mode_command,
};
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, find_model_capability, get_selectable_model_capabilities,
};
use ubume_core::models::reasoning_control::KnownReasoning;
use ubume_core::workspace::launch_context::WorkspaceCommandContext;
use ubume_core::workspace::project_instructions::ProjectInstructionsLoadResult;
use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_ui::input::input_buffer::js_to_lower_case;

/// Declares [`CommandAction`] with the name each action is known by outside the parser.
macro_rules! command_actions {
    ($($(#[$meta:meta])* $variant:ident = $id:literal),+ $(,)?) => {
        /// What the app must perform after a command was parsed.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum CommandAction {
            $($(#[$meta])* $variant),+
        }

        impl CommandAction {
            /// Every action, in declaration order.
            pub const ALL: &'static [CommandAction] = &[$(CommandAction::$variant),+];

            /// The action's name, such as `open_model_picker`.
            pub const fn id(self) -> &'static str {
                match self {
                    $(CommandAction::$variant => $id),+
                }
            }

            /// The action named `id`, if there is one.
            pub fn from_id(id: &str) -> Option<CommandAction> {
                match id {
                    $($id => Some(CommandAction::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

command_actions! {
    /// Leave the app, cancelling the active run.
    Exit = "exit",
    /// Clear the transcript and cancel the active run.
    Clear = "clear",
    /// Open the conversation browser.
    Resume = "resume",
    /// Open the queued prompts.
    Queue = "queue",
    /// Open the tool activity transcript.
    Transcript = "transcript",
    /// Open the change review.
    Diff = "diff",
    /// Open the recovery preview.
    Rewind = "rewind",
    /// Interrupt the run and send the queued instructions.
    SendNow = "send_now",
    /// Show the login steps.
    Login = "login",
    /// Show the logout steps.
    Logout = "logout",
    /// Probe the authentication status.
    AuthStatus = "auth_status",
    /// Switch backend (no command produces it).
    Backend = "backend",
    /// Open the provider picker.
    OpenProviderPicker = "open_provider_picker",
    /// Show the route report.
    RouteStatus = "route_status",
    /// Switch to the model in `value`.
    Model = "model",
    /// Switch to the mode in `value`, or report the mode.
    Mode = "mode",
    /// Set the auth preference in `value`.
    Auth = "auth",
    /// Open the backend picker (no command produces it).
    OpenBackendPicker = "open_backend_picker",
    /// Open the model picker.
    OpenModelPicker = "open_model_picker",
    /// Open the mode picker (no command produces it).
    OpenModePicker = "open_mode_picker",
    /// Switch to the reasoning level in `value`.
    Reasoning = "reasoning",
    /// Open the reasoning picker.
    OpenReasoningPicker = "open_reasoning_picker",
    /// Turn plan mode to `value`, or report it.
    PlanMode = "plan_mode",
    /// Open the settings panel.
    OpenSettingsPanel = "open_settings_panel",
    /// Report a setting (no command produces it).
    SettingStatus = "setting_status",
    /// Set or report the header's workspace label.
    SettingWorkspaceDisplay = "setting_workspace_display",
    /// Set or report the terminal title.
    SettingTerminalTitle = "setting_terminal_title",
    /// Set or report the busy footer animation.
    SettingBusyLoader = "setting_busy_loader",
    /// Switch to the theme in `value`.
    Theme = "theme",
    /// Show the help text.
    Help = "help",
    /// Copy the last response.
    Copy = "copy",
    /// Attach the clipboard image.
    PasteImage = "paste_image",
    /// List backends (no command produces it).
    Backends = "backends",
    /// List models (no command produces it).
    Models = "models",
    /// Show the locked workspace.
    Workspace = "workspace",
    /// Restart the app in the folder in `value`.
    WorkspaceRelaunch = "workspace_relaunch",
    /// Show the layered configuration.
    ConfigStatus = "config_status",
    /// Show whether the project configuration may load.
    ConfigTrustStatus = "config_trust_status",
    /// Trust (`on`) or distrust (`off`) the project configuration.
    ConfigTrustSet = "config_trust_set",
    /// Open the auth panel.
    OpenAuthPanel = "open_auth_panel",
    /// Open the theme picker.
    OpenThemePicker = "open_theme_picker",
    /// Open the preferences panel.
    OpenPreferencesPanel = "open_preferences_panel",
    /// Open the permissions panel.
    OpenPermissionsPanel = "open_permissions_panel",
    /// List themes (no command produces it).
    Themes = "themes",
    /// Toggle verbose mode.
    VerboseToggle = "verbose_toggle",
    /// Show the runtime status.
    Status = "status",
    /// Show the permissions status.
    PermissionsStatus = "permissions_status",
    /// Set or report the approval policy.
    RuntimeApprovalPolicy = "runtime_approval_policy",
    /// Set or report the sandbox mode.
    RuntimeSandboxMode = "runtime_sandbox_mode",
    /// Set or report network access.
    RuntimeNetworkAccess = "runtime_network_access",
    /// Add the writable root in `value`.
    RuntimeWritableRootsAdd = "runtime_writable_roots_add",
    /// Remove the writable root in `value`.
    RuntimeWritableRootsRemove = "runtime_writable_roots_remove",
    /// Remove every writable root.
    RuntimeWritableRootsClear = "runtime_writable_roots_clear",
    /// List the writable roots.
    RuntimeWritableRootsList = "runtime_writable_roots_list",
    /// Set or report the service tier.
    RuntimeServiceTier = "runtime_service_tier",
    /// Set or report the personality.
    RuntimePersonality = "runtime_personality",
    /// Run the GitHub connectivity diagnostics.
    DiagnoseGithub = "diagnose_github",
    /// Show the provider diagnostics.
    DiagnoseProviders = "diagnose_providers",
    /// Check for updates; `value` is `check`, `status` or what was typed.
    Update = "update",
    /// Open the usage panel.
    OpenUsagePanel = "open_usage_panel",
    /// Not a command, or a command used wrongly; `message` says why.
    Unknown = "unknown",
}

impl std::fmt::Display for CommandAction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.id())
    }
}

/// A parsed command: what the app should do, plus what to apply and what to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    /// What the app must perform.
    pub action: CommandAction,
    /// The value to apply: a new setting value, a model id, a path, ...
    pub value: Option<String>,
    /// The message to show: status text, a confirmation, or a usage hint.
    pub message: Option<String>,
}

impl CommandResult {
    /// A result with only an action.
    fn action(action: CommandAction) -> CommandResult {
        CommandResult {
            action,
            value: None,
            message: None,
        }
    }

    /// A result with an action and a message.
    fn message(action: CommandAction, message: impl Into<String>) -> CommandResult {
        CommandResult {
            action,
            value: None,
            message: Some(message.into()),
        }
    }

    /// A result with an action, a value and a message.
    fn applied(
        action: CommandAction,
        value: impl Into<String>,
        message: impl Into<String>,
    ) -> CommandResult {
        CommandResult {
            action,
            value: Some(value.into()),
            message: Some(message.into()),
        }
    }

    /// An `unknown` result carrying a usage hint or an error.
    fn unknown(message: impl Into<String>) -> CommandResult {
        CommandResult::message(CommandAction::Unknown, message)
    }
}

/// What the commands may read about the session, borrowed from the app's state for one call.
#[derive(Debug, Clone, Copy)]
pub struct CommandContext<'a> {
    /// The effective layered configuration and where each value came from.
    pub config: &'a LayeredConfigResult,
    /// The runtime configuration as chosen.
    pub runtime: &'a RuntimeConfig,
    /// The runtime configuration with every inherited value settled.
    pub resolved_runtime: &'a ResolvedRuntimeConfig,
    /// The persisted interface settings.
    pub settings: UserSettingValues,
    /// The workspace locked for this session.
    pub workspace: &'a WorkspaceCommandContext,
    /// The approximate token usage of the active conversation.
    pub tokens_used: Option<f64>,
    /// The model of the route in use. A resumed conversation has its own, which the
    /// configuration does not name.
    pub route_model_id: &'a str,
    /// The models of the active route, once discovery has run.
    pub model_capabilities: Option<&'a CodexModelCapabilities>,
    /// The live route report: it replaces the static one of `/route` and follows `/status`.
    pub route_status_message: Option<&'a str>,
    /// The display name of the active route's provider.
    pub active_route_provider_label: Option<&'a str>,
    /// The outcome of loading the project's instructions, once it was looked for.
    pub project_instructions: Option<&'a ProjectInstructionsLoadResult>,
}

/// The ids `approval-policy` accepts.
const APPROVAL_POLICY_VALUES: &[&str] = &["inherit", "untrusted", "on-request", "never"];
/// The ids `sandbox` accepts.
const SANDBOX_MODE_VALUES: &[&str] = &[
    "inherit",
    "read-only",
    "workspace-write",
    "danger-full-access",
];
/// The words `network` accepts; "on" and "off" stand for "enabled" and "disabled".
const NETWORK_ACCESS_VALUES: &[&str] = &["inherit", "on", "off"];
/// The ids `service-tier` accepts.
const SERVICE_TIER_VALUES: &[&str] = &["flex", "fast"];
/// The ids `personality` accepts.
const PERSONALITY_VALUES: &[&str] = &["none", "friendly", "pragmatic"];
/// The values `/setting busy-loader` accepts.
const BUSY_LOADER_SETTING_VALUES: &[&str] = &["true", "false"];

/// Writable roots for a status message, one per line; an empty list shows "none".
pub fn format_writable_roots(roots: &[String]) -> String {
    if roots.is_empty() {
        return "  - none".to_string();
    }
    roots
        .iter()
        .map(|root| format!("  - {root}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What is known about the reasoning of `model`.
fn known_reasoning<'a>(context: &CommandContext<'a>, model: &str) -> KnownReasoning<'a> {
    KnownReasoning::from(find_model_capability(context.model_capabilities, model))
}

/// `report` with the level's words after `start`. The formatters write a level's bare name,
/// and only what is known about the model has the words for a default and for a budget.
fn with_reasoning_words(report: String, start: &str, words: &str) -> String {
    let lines: Vec<String> = report
        .split('\n')
        .map(|line| match line.strip_prefix(start) {
            Some(rest) => {
                let source = rest.find(" <- ").map_or("", |at| &rest[at..]);
                format!("{start}{words}{source}")
            }
            None => line.to_string(),
        })
        .collect();
    lines.join("\n")
}

/// A runtime policy control that only knows `<control>`, `<control> status` and
/// `<control> <value>`: approval policy, sandbox, service tier and personality.
struct SimplePolicySpec {
    /// The action of both the status and the set form.
    action: CommandAction,
    /// The values the set form accepts.
    values: &'static [&'static str],
    /// The message of the status form and of a bare control.
    status_message: String,
    /// The confirmation for an accepted value.
    applied_message: fn(&str) -> String,
    /// The usage hint for anything else.
    usage_message: String,
}

/// Turns a simple policy control request into a status, set or usage result.
fn run_simple_policy_command(
    rest: &str,
    normalized_rest: &str,
    spec: SimplePolicySpec,
) -> CommandResult {
    if rest.is_empty() || normalized_rest == "status" {
        return CommandResult::message(spec.action, spec.status_message);
    }
    if spec.values.contains(&normalized_rest) {
        return CommandResult::applied(
            spec.action,
            normalized_rest,
            (spec.applied_message)(normalized_rest),
        );
    }
    CommandResult::unknown(spec.usage_message)
}

/// The label of an approval policy id.
fn approval_policy_label(id: &str) -> &str {
    ApprovalPolicy::from_id(id).map_or(id, |known| known.label())
}

/// The label of a sandbox mode id.
fn sandbox_mode_label(id: &str) -> &str {
    SandboxMode::from_id(id).map_or(id, |known| known.label())
}

/// The label of a service tier id.
fn service_tier_label(id: &str) -> &str {
    ServiceTier::from_id(id).map_or(id, |known| known.label())
}

/// The label of a personality id.
fn personality_label(id: &str) -> &str {
    Personality::from_id(id).map_or(id, |known| known.label())
}

/// The configuration value for accepted network input, with "on" and "off" mapped.
fn to_network_access_value(normalized_value: &str) -> NetworkAccess {
    match normalized_value {
        "on" => NetworkAccess::Enabled,
        "off" => NetworkAccess::Disabled,
        _ => NetworkAccess::Inherit,
    }
}

/// The words of `text`, split on runs of JavaScript whitespace as `text.split(/\s+/)` does for
/// text with no whitespace at either end. Empty text has no words.
fn split_words(text: &str) -> Vec<&str> {
    text.split(js::is_whitespace)
        .filter(|word| !word.is_empty())
        .collect()
}

/// The first word, lowercased, and the other words joined by single spaces.
fn first_word_and_rest(text: &str) -> (String, String) {
    let words = split_words(text);
    let first = js_to_lower_case(words.first().copied().unwrap_or(""));
    let rest = words.get(1..).unwrap_or(&[]).join(" ");
    (first, js::trim(&rest).to_string())
}

/// The policy subcommands shared by `/runtime` and `/permissions`.
///
/// `command_prefix` names the command in usage messages. Without the extended controls (the
/// `/permissions` surface), service tier and personality report as unknown so each command
/// keeps its documented surface.
fn handle_policy_command(
    command_prefix: &str,
    arg: &str,
    context: &CommandContext<'_>,
    include_extended_controls: bool,
) -> CommandResult {
    let (subcommand, rest) = first_word_and_rest(arg);
    let rest = rest.as_str();
    let normalized_rest = js_to_lower_case(rest);
    let command_name = command_prefix.strip_prefix('/').unwrap_or(command_prefix);
    let restricted_message = || {
        format!(
            "Unknown {command_name} command. Use {command_prefix} <approval-policy|sandbox|network|writable-roots>."
        )
    };
    let runtime_policy = &context.runtime.policy;
    let resolved_policy = &context.resolved_runtime.policy;

    match subcommand.as_str() {
        "approval-policy" => run_simple_policy_command(
            rest,
            &normalized_rest,
            SimplePolicySpec {
                action: CommandAction::RuntimeApprovalPolicy,
                values: APPROVAL_POLICY_VALUES,
                status_message: format!(
                    "Approval policy: configured {}; effective {}.",
                    runtime_policy.approval_policy.label(),
                    resolved_policy.approval_policy.label()
                ),
                applied_message: |value| {
                    format!("Approval policy set to {}.", approval_policy_label(value))
                },
                usage_message: format!(
                    "Usage: {command_prefix} approval-policy [status|inherit|untrusted|on-request|never]"
                ),
            },
        ),
        "sandbox" => run_simple_policy_command(
            rest,
            &normalized_rest,
            SimplePolicySpec {
                action: CommandAction::RuntimeSandboxMode,
                values: SANDBOX_MODE_VALUES,
                status_message: format!(
                    "Sandbox mode: configured {}; effective {}.",
                    runtime_policy.sandbox_mode.label(),
                    resolved_policy.sandbox_mode.label()
                ),
                applied_message: |value| {
                    format!("Sandbox mode set to {}.", sandbox_mode_label(value))
                },
                usage_message: format!(
                    "Usage: {command_prefix} sandbox [status|inherit|read-only|workspace-write|danger-full-access]"
                ),
            },
        ),
        "network" => {
            if rest.is_empty() || normalized_rest == "status" {
                return CommandResult::message(
                    CommandAction::RuntimeNetworkAccess,
                    format!(
                        "Network access: configured {}; effective {}.",
                        runtime_policy.network_access.label(),
                        format_network_access_flag_label(resolved_policy.network_access)
                    ),
                );
            }
            if NETWORK_ACCESS_VALUES.contains(&normalized_rest.as_str()) {
                let value = to_network_access_value(&normalized_rest);
                return CommandResult::applied(
                    CommandAction::RuntimeNetworkAccess,
                    value.id(),
                    format!("Network access set to {}.", value.label()),
                );
            }
            CommandResult::unknown(format!(
                "Usage: {command_prefix} network [status|inherit|on|off]"
            ))
        }
        "writable-roots" => {
            // A bare control, "list" or "status" shows the current roots.
            if rest.is_empty() || normalized_rest == "list" || normalized_rest == "status" {
                return CommandResult::message(
                    CommandAction::RuntimeWritableRootsList,
                    format!(
                        "Writable roots:\n{}",
                        format_writable_roots(&runtime_policy.writable_roots)
                    ),
                );
            }
            if normalized_rest == "clear" {
                return CommandResult::message(
                    CommandAction::RuntimeWritableRootsClear,
                    "Writable roots cleared.",
                );
            }
            // "add" and "remove" carry the path as typed, case kept, in `value`.
            if normalized_rest.starts_with("add ") {
                let path_value = js::trim(js::slice(rest, 3, i64::MAX));
                if path_value.is_empty() {
                    return CommandResult::unknown(format!(
                        "Usage: {command_prefix} writable-roots add <path>"
                    ));
                }
                return CommandResult::applied(
                    CommandAction::RuntimeWritableRootsAdd,
                    path_value,
                    format!("Writable root added: {path_value}"),
                );
            }
            if normalized_rest.starts_with("remove ") {
                let path_value = js::trim(js::slice(rest, 6, i64::MAX));
                if path_value.is_empty() {
                    return CommandResult::unknown(format!(
                        "Usage: {command_prefix} writable-roots remove <path>"
                    ));
                }
                return CommandResult::applied(
                    CommandAction::RuntimeWritableRootsRemove,
                    path_value,
                    format!("Writable root removed: {path_value}"),
                );
            }
            CommandResult::unknown(format!(
                "Usage: {command_prefix} writable-roots [list|add <path>|remove <path>|clear]"
            ))
        }
        "service-tier" => {
            if !include_extended_controls {
                return CommandResult::unknown(restricted_message());
            }
            run_simple_policy_command(
                rest,
                &normalized_rest,
                SimplePolicySpec {
                    action: CommandAction::RuntimeServiceTier,
                    values: SERVICE_TIER_VALUES,
                    status_message: format!(
                        "Service tier: {}.",
                        runtime_policy.service_tier.label()
                    ),
                    applied_message: |value| {
                        format!("Service tier set to {}.", service_tier_label(value))
                    },
                    usage_message: format!(
                        "Usage: {command_prefix} service-tier [status|flex|fast]"
                    ),
                },
            )
        }
        "personality" => {
            if !include_extended_controls {
                return CommandResult::unknown(restricted_message());
            }
            run_simple_policy_command(
                rest,
                &normalized_rest,
                SimplePolicySpec {
                    action: CommandAction::RuntimePersonality,
                    values: PERSONALITY_VALUES,
                    status_message: format!("Personality: {}.", runtime_policy.personality.label()),
                    applied_message: |value| {
                        format!("Personality set to {}.", personality_label(value))
                    },
                    usage_message: format!(
                        "Usage: {command_prefix} personality [status|none|friendly|pragmatic]"
                    ),
                },
            )
        }
        _ => CommandResult::unknown(if include_extended_controls {
            format!(
                "Unknown {command_name} command. Use /status or {command_prefix} <approval-policy|sandbox|network|writable-roots|service-tier|personality>."
            )
        } else {
            format!(
                "Unknown {command_name} command. Use /permissions <approval-policy|sandbox|network|writable-roots>."
            )
        }),
    }
}

/// Recorded render counts, highest first (equal counts keep their order); when there are
/// none, how to turn the counting on. `counts` maps a component name to its render count, in
/// the order the render diagnostics list them.
pub fn format_render_counts(counts: &Object) -> String {
    let count_of = |value: &Value| value.as_f64().unwrap_or(0.0);
    let mut entries: Vec<(&String, &Value)> = counts.iter().collect();
    entries.sort_by(|(_, a), (_, b)| {
        count_of(b)
            .partial_cmp(&count_of(a))
            .unwrap_or(Ordering::Equal)
    });
    if entries.is_empty() {
        return "No render counts recorded. Set UBUME_RENDER_DEBUG=1 to enable.".to_string();
    }
    let lines = entries
        .iter()
        .map(|(name, count)| format!("  {name}: {}", js_number_text(count)))
        .collect::<Vec<_>>();
    format!("Render counts:\n{}", lines.join("\n"))
}

/// A count as JavaScript writes a number into text.
fn js_number_text(value: &Value) -> String {
    match value {
        Value::Number(number) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        other => ubume_json::stringify(other),
    }
}

/// The `/help` text for the current runtime state.
fn build_help_message(context: &CommandContext<'_>) -> String {
    let mode_line = format!(
        "  /mode [name]       Switch execution mode ({})",
        format_mode_command_help()
    );
    let reasoning_line = format!(
        "  Current reasoning: {}",
        known_reasoning(context, context.route_model_id).label(&context.runtime.reasoning_level)
    );
    let plan_line = format!(
        "  Current plan mode: {}",
        if context.runtime.plan_mode {
            "Enabled"
        } else {
            "Disabled"
        }
    );
    [
        "Shell execution:",
        "  !<command>         Run any shell command directly  e.g. !ls -la",
        "                     Output streams live in a terminal block",
        "                     Esc cancels a running command",
        "",
        "Commands:",
        "  /exit, /quit       Quit the application and cancel active run",
        "  /clear             Clear the chat window and cancel the active run",
        "  /resume [id]       Resume a conversation; ←/→ browse Claude Code, Codex, Google and Mistral Vibe sessions",
        "  /queue             Inspect, edit, reorder, or continue queued prompts",
        "  /transcript        Inspect detailed tool activity",
        "  /diff              Review session or turn changes",
        "  /rewind            Preview conversation/file recovery",
        "  /send-now          Interrupt and send queued instructions",
        "  /diagnose github|providers   Run diagnostics",
        "  /providers         Open provider picker (/provider alias)",
        "  /route             Show workspace default and active chat route",
        "  /model [name]      Switch model (no arg opens picker)",
        &mode_line,
        "                     suggest = read-only-style prompting, auto-edit = file edits, full-auto = strongest autonomy",
        "  /reasoning [level] Set reasoning level or default (no arg opens picker)",
        "  /plan [on|off]     Show or toggle session plan mode",
        "  /setting, /settings Open the settings picker",
        "  /setting workspace [dir|name|simple] Control the header workspace label",
        "  /setting terminal-title [dir|name|simple] Control the terminal tab title",
        "  /setting busy-loader [true|false] Control the busy footer animation",
        "  /status            Show the effective runtime configuration",
        "  /usage             Show account usage limits for the active provider",
        "  /config            Show layered config sources and winning values",
        "  /config trust [status|on|off] Manage whether project config is allowed to load",
        "  /permissions       Open or update permissions and sandbox controls",
        "  /permissions status",
        "  /permissions approval-policy [status|inherit|untrusted|on-request|never]",
        "  /permissions sandbox [status|inherit|read-only|workspace-write|danger-full-access]",
        "  /permissions network [status|inherit|on|off]",
        "  /permissions writable-roots [list|add <path>|remove <path>|clear]",
        "  /runtime ...       Inspect or update runtime policy controls",
        "                     Compatibility surface; /permissions is the primary entry point",
        "  /runtime approval-policy [status|inherit|untrusted|on-request|never]",
        "  /runtime sandbox [status|inherit|read-only|workspace-write|danger-full-access]",
        "  /runtime network [status|inherit|on|off]",
        "  /runtime writable-roots [list|add <path>|remove <path>|clear]",
        "  /runtime service-tier [status|flex|fast]",
        "  /runtime personality [status|none|friendly|pragmatic]",
        "  /theme [name]      Switch theme directly (no arg opens picker)",
        "  /themes            Open visual theme picker (Up/Down + Enter)",
        "  /preferences       Open the preferences panel (startup logo, color theme)",
        "  /verbose           Toggle verbose mode (shows detailed processing info)",
        "  /auth [option]     Open auth panel or set auth preference",
        "  /auth status       Probe Ubume auth status",
        "  /login             Show guided ChatGPT subscription login steps",
        "  /logout            Show guided logout steps",
        "  /models            Open model picker",
        "  /workspace         Show the locked workspace for this session",
        "  /workspace relaunch <path> Restart the app in another workspace folder",
        &reasoning_line,
        &plan_line,
        "  /copy              Copy last response to clipboard",
        "  /paste-image       Attach the image currently on the clipboard",
        "  /update [status]   Check for updates and install the latest Ubume (status: cached result only)",
        "  /help              Show this help",
        "",
        "Local development:",
        "  cargo build --release --locked  Build the program from its repository",
        "  ./target/release/ubume          Run that build without replacing ubume",
        "",
        "Shortcuts:",
        "  Ctrl+B/F  Move cursor left/right",
        "  Ctrl+O    Open model picker · Alt+P also works",
        "  Ctrl+T    Inspect transcript (/transcript)",
        "  Shift+Tab Rotate Plan → Read-only → Auto → Full Access",
        "  Ctrl+Alt+P Open provider picker",
        "  Ctrl+A/E  Move to line start/end",
        "  Ctrl+V    Attach clipboard image (when forwarded by the terminal)",
        "  Ctrl+L    Redraw screen without clearing history",
        "  Esc       Cancel active run or shell command",
        "  Ctrl+Y    Restore deleted text · Shift+Tab cycle mode",
        "  Ctrl+C    Stop run or clear draft · twice to exit · Ctrl+Q quit",
        "  ↑ / ↓    Move within prompt, then navigate history",
        "  Ctrl+R    Search history · Ctrl+_ undo input",
        "  Ctrl+G    Edit prompt in VISUAL/EDITOR",
        "  Ctrl+X Ctrl+S Send queued instructions now",
    ]
    .join("\n")
}

/// "Enabled" or "Disabled".
fn enabled_label(enabled: bool) -> &'static str {
    if enabled { "Enabled" } else { "Disabled" }
}

// ─── Command handlers ────────────────────────────────────────────────────────

/// One command's implementation: the raw argument, its lowercased form, and the context.
pub type CommandHandler = fn(&str, &str, &CommandContext<'_>) -> CommandResult;

/// A handler for a command that only names an action and ignores its argument.
macro_rules! plain {
    ($action:expr) => {{
        fn handler(
            _arg: &str,
            _normalized_arg: &str,
            _context: &CommandContext<'_>,
        ) -> CommandResult {
            CommandResult::action($action)
        }
        handler as CommandHandler
    }};
}

/// `/exit` and `/quit`: leave the app, cancelling the active run.
fn handle_exit(_arg: &str, _normalized_arg: &str, _context: &CommandContext<'_>) -> CommandResult {
    CommandResult::action(CommandAction::Exit)
}

/// `/providers` and `/provider`: open the provider picker.
fn handle_open_provider_picker(
    _arg: &str,
    _normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    CommandResult::action(CommandAction::OpenProviderPicker)
}

/// `/route`: the workspace default and the active chat route. The app's live report wins
/// over the static fallback.
fn handle_route_command(
    _arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    let message = match context.route_status_message {
        Some(message) => message.to_string(),
        None => {
            let model = &context.runtime.model;
            [
                "Route status:".to_string(),
                "  Workspace default: OpenAI".to_string(),
                format!("  Active chat route: OpenAI / {model}"),
                format!("  Active model: {model}"),
                "  Active provider mode: Usable inside Ubume".to_string(),
            ]
            .join("\n")
        }
    };
    CommandResult::message(CommandAction::RouteStatus, message)
}

/// `/model`: without an argument opens the model picker. With one, accepts a model of the
/// capabilities snapshot that is not hidden; the static list is consulted only when there is
/// no snapshot at all, so it never overrides live discovery.
fn handle_model_command(
    arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenModelPicker);
    }
    let requested = context.model_capabilities.and_then(|capabilities| {
        get_selectable_model_capabilities(capabilities)
            .into_iter()
            .find(|model| model.model == arg || model.id == arg)
    });
    if let Some(requested) = requested {
        return CommandResult::applied(
            CommandAction::Model,
            requested.model.as_str(),
            format!("Model switched to {}", requested.model),
        );
    }
    // Without a capabilities snapshot, a static fallback list keeps /model usable.
    if context.model_capabilities.is_none() && LEGACY_FALLBACK_MODELS.contains(&arg) {
        return CommandResult::applied(
            CommandAction::Model,
            arg,
            format!("Model switched to {arg}"),
        );
    }
    CommandResult::unknown(format!(
        "Unknown model: {arg}. Use /models to list available models."
    ))
}

/// `/mode`: without an argument reports the current mode. `/mode plan` turns plan mode on;
/// any other value must name an execution mode or one of its aliases.
fn handle_mode_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        let label = if context.runtime.plan_mode {
            "Plan".to_string()
        } else {
            format_mode_label(context.runtime.mode.id())
        };
        return CommandResult::message(
            CommandAction::Mode,
            format!("Mode: {label}. Use Shift+Tab to rotate modes."),
        );
    }
    if normalized_arg == "plan" {
        return CommandResult::applied(CommandAction::PlanMode, "on", "Plan mode enabled.");
    }
    if let Some(mode) = resolve_mode_command(arg) {
        return CommandResult::applied(
            CommandAction::Mode,
            mode.id(),
            format!("Mode switched to {}", format_mode_label(mode.id())),
        );
    }
    CommandResult::unknown(format!(
        "Unknown mode: {arg}. Valid: {}",
        format_mode_command_help()
    ))
}

/// `/reasoning`: without an argument opens the reasoning picker. With one, reads the value;
/// whether the model takes it is decided where it is set.
fn handle_reasoning_command(
    arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenReasoningPicker);
    }
    let mut level = known_reasoning(context, context.route_model_id).read(&js_to_lower_case(arg));
    // An empty value counts as none at all, so Default keeps its word.
    if level.is_empty() {
        level = "default".to_string();
    }
    CommandResult::applied(CommandAction::Reasoning, level, "")
}

/// `/plan`: shows the plan mode, or turns it `on` or `off`.
fn handle_plan_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() || normalized_arg == "status" {
        return CommandResult::message(
            CommandAction::PlanMode,
            format!("Plan mode: {}.", enabled_label(context.runtime.plan_mode)),
        );
    }
    if normalized_arg == "on" || normalized_arg == "off" {
        let state = if normalized_arg == "on" {
            "enabled"
        } else {
            "disabled"
        };
        return CommandResult::applied(
            CommandAction::PlanMode,
            normalized_arg,
            format!("Plan mode {state}."),
        );
    }
    CommandResult::unknown("Usage: /plan [on|off]")
}

/// The usage help shared by the workspace-display and terminal-title settings.
const DISPLAY_MODE_ALLOWED_VALUES: [&str; 4] = [
    "Allowed values: dir, name, simple",
    "dir = show the current workspace folder name",
    "name = show Ubume",
    "simple = show only the final folder name",
];

/// The status of a display-mode setting: its value and the values allowed.
fn display_mode_status_message(setting_label: &str, mode: WorkspaceDisplayMode) -> String {
    let mut lines = vec![format!(
        "{setting_label}: {} ({})",
        format_workspace_display_mode_label(mode),
        mode.id()
    )];
    lines.extend(
        DISPLAY_MODE_ALLOWED_VALUES
            .iter()
            .map(|line| (*line).to_string()),
    );
    lines.join("\n")
}

/// The part of `text` after the first of `prefixes` it starts with, trimmed.
fn after_prefix<'t>(text: &'t str, prefixes: &[&str]) -> Option<&'t str> {
    prefixes
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .map(js::trim)
}

/// `/setting workspace` (also `workspace-display` and `directory`): shows or sets how the
/// header names the workspace. The older value "normal" means "dir". `None` for the
/// arguments of other settings.
fn handle_workspace_display_setting(
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> Option<CommandResult> {
    if ["workspace", "workspace-display", "directory"].contains(&normalized_arg) {
        return Some(CommandResult::message(
            CommandAction::SettingWorkspaceDisplay,
            display_mode_status_message(
                "Workspace display",
                context.settings.workspace_display_mode,
            ),
        ));
    }
    let requested_value = after_prefix(
        normalized_arg,
        &["workspace ", "workspace-display ", "directory "],
    )?;
    // "normal" was the label of the default before "dir" existed.
    let mapped_value = if requested_value == "normal" {
        normalize_legacy_directory_display_mode(LegacyDirectoryDisplayMode::Normal).id()
    } else {
        requested_value
    };
    Some(match WorkspaceDisplayMode::from_id(mapped_value) {
        Some(mode) => CommandResult::applied(
            CommandAction::SettingWorkspaceDisplay,
            mode.id(),
            format!(
                "Workspace display set to {} ({}).",
                format_workspace_display_mode_label(mode),
                mode.id()
            ),
        ),
        None => CommandResult::unknown("Usage: /setting workspace [dir|name|simple]"),
    })
}

/// `/setting terminal-title` (also `terminal`): shows or sets the terminal tab title. `None`
/// for the arguments of other settings.
fn handle_terminal_title_setting(
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> Option<CommandResult> {
    if normalized_arg == "terminal-title" || normalized_arg == "terminal" {
        return Some(CommandResult::message(
            CommandAction::SettingTerminalTitle,
            display_mode_status_message("Terminal title", context.settings.terminal_title_mode),
        ));
    }
    let requested_value = after_prefix(normalized_arg, &["terminal-title ", "terminal "])?;
    Some(match WorkspaceDisplayMode::from_id(requested_value) {
        Some(mode) => CommandResult::applied(
            CommandAction::SettingTerminalTitle,
            mode.id(),
            format!(
                "Terminal title set to {} ({}).",
                format_workspace_display_mode_label(mode),
                mode.id()
            ),
        ),
        None => CommandResult::unknown("Usage: /setting terminal-title [dir|name|simple]"),
    })
}

/// `/setting busy-loader`: shows or switches the busy footer animation. `None` for the
/// arguments of other settings.
fn handle_busy_loader_setting(
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> Option<CommandResult> {
    if normalized_arg == "busy-loader" {
        let value = if context.settings.show_busy_loader {
            "true"
        } else {
            "false"
        };
        return Some(CommandResult::message(
            CommandAction::SettingBusyLoader,
            format!("Busy loader: {value}"),
        ));
    }
    let requested_value = after_prefix(normalized_arg, &["busy-loader "])?;
    if !BUSY_LOADER_SETTING_VALUES.contains(&requested_value) {
        return Some(CommandResult::unknown(
            "Usage: /setting busy-loader [true|false]",
        ));
    }
    let state = if requested_value == "true" {
        "enabled"
    } else {
        "disabled"
    };
    Some(CommandResult::applied(
        CommandAction::SettingBusyLoader,
        requested_value,
        format!("Busy loader {state}."),
    ))
}

/// `/setting` (also `/settings`): without an argument opens the settings panel; otherwise
/// the named setting reports its status or takes a new value.
fn handle_setting_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenSettingsPanel);
    }
    handle_workspace_display_setting(normalized_arg, context)
        .or_else(|| handle_terminal_title_setting(normalized_arg, context))
        .or_else(|| handle_busy_loader_setting(normalized_arg, context))
        .unwrap_or_else(|| {
            CommandResult::unknown(
                "Usage: /setting, /setting workspace [dir|name|simple], /setting terminal-title [dir|name|simple], or /setting busy-loader [true|false]",
            )
        })
}

/// `/theme`: without an argument opens the theme picker; otherwise switches themes.
fn handle_theme_command(
    arg: &str,
    _normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenThemePicker);
    }
    if AVAILABLE_THEMES.iter().any(|(id, _)| *id == arg) {
        return CommandResult::applied(
            CommandAction::Theme,
            arg,
            format!("Theme switched to {}", format_theme_label(arg)),
        );
    }
    CommandResult::unknown(format!(
        "Unknown theme: {arg}. Use /themes to list available themes."
    ))
}

/// `/workspace`: shows the locked workspace, or relaunches into another folder.
fn handle_workspace_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::message(
            CommandAction::Workspace,
            context.workspace.summary_message.as_str(),
        );
    }
    if normalized_arg == "relaunch" {
        return CommandResult::unknown("Usage: /workspace relaunch <path>");
    }
    if normalized_arg.starts_with("relaunch ") {
        return CommandResult {
            action: CommandAction::WorkspaceRelaunch,
            value: Some(js::trim(js::slice(arg, 8, i64::MAX)).to_string()),
            message: None,
        };
    }
    CommandResult::unknown(
        "Unknown workspace command. Use /workspace or /workspace relaunch <path>.",
    )
}

/// `/config`: shows the layered configuration sources. `/config trust` reports whether the
/// project configuration may load, and `trust on|off` changes that.
fn handle_config_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() || normalized_arg == "status" {
        return CommandResult::message(
            CommandAction::ConfigStatus,
            with_reasoning_words(
                format_layered_config_status(context.config),
                "    - reasoningLevel: ",
                &known_reasoning(context, &context.config.runtime.model)
                    .label(&context.config.runtime.reasoning_level),
            ),
        );
    }
    if normalized_arg == "trust" || normalized_arg == "trust status" {
        let diagnostics = &context.config.diagnostics;
        let status = if diagnostics.project_trusted {
            "Trusted"
        } else {
            "Untrusted"
        };
        return CommandResult::message(
            CommandAction::ConfigTrustStatus,
            format!(
                "Project trust:\n  Root: {}\n  Status: {status}",
                diagnostics.project_root
            ),
        );
    }
    if normalized_arg == "trust on" || normalized_arg == "trust off" {
        let enable = normalized_arg == "trust on";
        return CommandResult::applied(
            CommandAction::ConfigTrustSet,
            if enable { "on" } else { "off" },
            format!(
                "Project trust {}.",
                if enable { "enabled" } else { "disabled" }
            ),
        );
    }
    CommandResult::unknown(
        "Unknown config command. Use /config, /config status, or /config trust [status|on|off].",
    )
}

/// `/auth`: opens the auth panel, probes the status, or sets the auth preference.
fn handle_auth_command(
    arg: &str,
    _normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenAuthPanel);
    }
    if arg == "status" {
        return CommandResult::action(CommandAction::AuthStatus);
    }
    if AuthPreference::from_id(arg).is_some() {
        return CommandResult::applied(
            CommandAction::Auth,
            arg,
            format!(
                "Auth preference set to {}",
                format_auth_preference_label(arg)
            ),
        );
    }
    CommandResult::unknown(
        "Unknown auth option. Use /auth, /auth status, or one of the documented preference ids.",
    )
}

/// The runtime status text, with or without the project instructions.
fn runtime_status_text(
    context: &CommandContext<'_>,
    project_instructions: Option<&ProjectInstructionsLoadResult>,
) -> String {
    let report = format_runtime_status(
        context.resolved_runtime,
        &RuntimeStatusContext {
            workspace_root: context.workspace.root.clone(),
            tokens_used: context.tokens_used,
            project_instructions: project_instructions.cloned(),
        },
    );
    let level = &context.resolved_runtime.reasoning_level;
    with_reasoning_words(
        report,
        "  Reasoning: ",
        &known_reasoning(context, context.route_model_id).label(level),
    )
}

/// `/status`: the effective runtime configuration, followed by the route report when there
/// is one.
fn handle_status_command(
    _arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    let runtime_status = runtime_status_text(context, context.project_instructions);
    let message = [Some(runtime_status.as_str()), context.route_status_message]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    CommandResult::message(CommandAction::Status, message)
}

/// `/permissions`: opens the permissions panel, reports their status, or applies a policy
/// change. Service tier and personality belong to `/runtime` and are unknown here.
fn handle_permissions_command(
    arg: &str,
    normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::action(CommandAction::OpenPermissionsPanel);
    }
    if normalized_arg == "status" {
        return CommandResult::message(
            CommandAction::PermissionsStatus,
            format_permissions_status(
                context.runtime,
                context.resolved_runtime,
                &context.workspace.root,
            ),
        );
    }
    handle_policy_command("/permissions", arg, context, false)
}

/// `/runtime`: the older surface for the policy controls. Without an argument it reports the
/// effective runtime status; otherwise it works as `/permissions` and also accepts service
/// tier and personality.
fn handle_runtime_command(
    arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    if arg.is_empty() {
        return CommandResult::message(CommandAction::Status, runtime_status_text(context, None));
    }
    handle_policy_command("/runtime", arg, context, true)
}

/// `/debug`: toggles verbose mode; `renders` also reports the recorded render counts.
fn handle_debug_command(
    _arg: &str,
    normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    if normalized_arg == "renders" {
        let counts = ubume_core::perf::render_debug::dump_render_counts();
        return CommandResult::message(CommandAction::VerboseToggle, format_render_counts(&counts));
    }
    CommandResult::action(CommandAction::VerboseToggle)
}

/// `/diagnose`: starts the GitHub connectivity or the provider diagnostics.
fn handle_diagnose_command(
    _arg: &str,
    normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    match normalized_arg {
        "github" => CommandResult::message(
            CommandAction::DiagnoseGithub,
            "Running GitHub connectivity diagnostics...",
        ),
        "providers" => CommandResult::message(
            CommandAction::DiagnoseProviders,
            "Collecting provider diagnostics...",
        ),
        _ => CommandResult::unknown("Usage: /diagnose github|providers"),
    }
}

/// `/help`: the command reference for the current state.
fn handle_help_command(
    _arg: &str,
    _normalized_arg: &str,
    context: &CommandContext<'_>,
) -> CommandResult {
    CommandResult::message(CommandAction::Help, build_help_message(context))
}

/// `/update`: checks for updates. Bare or `check` forces a fresh check; `status` reuses the
/// cached result. Any other argument is passed on lowercased.
fn handle_update_command(
    _arg: &str,
    normalized_arg: &str,
    _context: &CommandContext<'_>,
) -> CommandResult {
    let value = if normalized_arg.is_empty() {
        "check"
    } else {
        normalized_arg
    };
    CommandResult {
        action: CommandAction::Update,
        value: Some(value.to_string()),
        message: None,
    }
}

/// Every command name the parser knows, lowercased, with its handler. Aliases share the
/// handler of their canonical command.
pub const COMMAND_HANDLERS: &[(&str, CommandHandler)] = &[
    ("exit", handle_exit),
    ("quit", handle_exit),
    ("clear", plain!(CommandAction::Clear)),
    ("resume", plain!(CommandAction::Resume)),
    ("queue", plain!(CommandAction::Queue)),
    ("transcript", plain!(CommandAction::Transcript)),
    ("diff", plain!(CommandAction::Diff)),
    ("rewind", plain!(CommandAction::Rewind)),
    ("send-now", plain!(CommandAction::SendNow)),
    ("login", plain!(CommandAction::Login)),
    ("logout", plain!(CommandAction::Logout)),
    ("copy", plain!(CommandAction::Copy)),
    ("paste-image", plain!(CommandAction::PasteImage)),
    ("providers", handle_open_provider_picker),
    ("provider", handle_open_provider_picker),
    ("route", handle_route_command),
    ("model", handle_model_command),
    ("models", plain!(CommandAction::OpenModelPicker)),
    ("mode", handle_mode_command),
    ("reasoning", handle_reasoning_command),
    ("plan", handle_plan_command),
    ("setting", handle_setting_command),
    ("settings", handle_setting_command),
    ("preferences", plain!(CommandAction::OpenPreferencesPanel)),
    ("theme", handle_theme_command),
    ("themes", plain!(CommandAction::OpenThemePicker)),
    ("workspace", handle_workspace_command),
    ("config", handle_config_command),
    ("auth", handle_auth_command),
    ("status", handle_status_command),
    ("permissions", handle_permissions_command),
    ("runtime", handle_runtime_command),
    ("verbose", plain!(CommandAction::VerboseToggle)),
    ("debug", handle_debug_command),
    ("diagnose", handle_diagnose_command),
    ("help", handle_help_command),
    ("update", handle_update_command),
    ("usage", plain!(CommandAction::OpenUsagePanel)),
];

/// The handler registered under the lowercased command name `name`.
pub fn find_command_handler(name: &str) -> Option<CommandHandler> {
    COMMAND_HANDLERS
        .iter()
        .find(|(command, _)| *command == name)
        .map(|(_, handler)| *handler)
}

/// Parses `text` as a slash command and returns what the app should do, without doing it.
///
/// `None` for ordinary input that is not a command. A line starting with `?`, a common
/// mistype of `/`, is an `unknown` result suggesting the corrected command.
pub fn handle_command(text: &str, context: &CommandContext<'_>) -> Option<CommandResult> {
    if let Some(body) = text.strip_prefix('/') {
        let (cmd, arg) = first_word_and_rest(js::trim(body));
        let normalized_arg = js_to_lower_case(&arg);
        return Some(match find_command_handler(&cmd) {
            Some(handler) => handler(&arg, &normalized_arg, context),
            None => CommandResult::unknown(format!(
                "Unknown command: /{cmd}. Type /help for available commands."
            )),
        });
    }

    // "?cmd" is a common mistype of "/cmd": suggest the corrected form.
    if let Some(body) = text.strip_prefix('?') {
        let (potential_cmd, _) = first_word_and_rest(js::trim(body));
        return Some(CommandResult::unknown(format!(
            "Invalid command syntax: {text}. Use /help for available commands. Did you mean /{potential_cmd}?"
        )));
    }

    None
}
