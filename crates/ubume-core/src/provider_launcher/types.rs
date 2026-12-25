//! Provider preferences saved per workspace, native launch commands and the records the
//! provider picker shows.
//!
//! A saved default and the active route are separate facts. The contracts for running and
//! discovering providers live in [`crate::provider_runtime`].

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use ubume_json::{Object, Tri};

use crate::clock::Millis;
use crate::provider_runtime::capability_profile::ModelCapabilityProfile;
use crate::provider_runtime::types::{Diagnostics, ProviderBackendKind};

crate::string_enum! {
    /// A provider the app can route prompts to or launch.
    pub enum ProviderId {
        Openai = "openai",
        Anthropic = "anthropic",
        Google = "google",
        Mistral = "mistral",
        Local = "local",
        CodexaNative = "codexa-native",
        CodexaCupy = "codexa-cupy",
    }
}

crate::string_enum! {
    /// A server the local provider can talk to.
    pub enum LocalBackendId {
        LmStudio = "lm-studio",
        Unsloth = "unsloth",
    }
}

crate::string_enum! {
    /// How a provider in the picker is reached and signed in to.
    pub enum ProviderBackendType {
        CodexCliAuth = "codex-cli-auth",
        ClaudeCodeAuth = "claude-code-auth",
        MistralVibeCliAuth = "mistral-vibe-cli-auth",
        AntigravityCliAuth = "antigravity-cli-auth",
        OpenaiApiKey = "openai-api-key",
        AnthropicApiKey = "anthropic-api-key",
        LocalOpenaiCompatible = "local-openai-compatible",
        CodexaNativePytorch = "codexa-native-pytorch",
        CodexaCupy = "codexa-cupy",
        Unavailable = "unavailable",
    }
}

crate::string_enum! {
    /// What the picker can do with a provider's own command-line tool.
    pub enum ProviderLaunchAction {
        Launch = "launch",
        SetDefault = "set-default",
        Cancel = "cancel",
    }
}

crate::string_enum! {
    /// What the picker can do with a provider's route inside the app.
    pub enum ProviderRouteAction {
        UseInUbume = "use-in-ubume",
        SelectModel = "select-model",
        RefreshModels = "refresh-models",
        RunDiagnostics = "run-diagnostics",
    }
}

crate::string_enum! {
    /// Any action the provider picker offers: a launch action or a route action.
    pub enum ProviderPickerAction {
        Launch = "launch",
        SetDefault = "set-default",
        Cancel = "cancel",
        UseInUbume = "use-in-ubume",
        SelectModel = "select-model",
        RefreshModels = "refresh-models",
        RunDiagnostics = "run-diagnostics",
    }
}

impl From<ProviderLaunchAction> for ProviderPickerAction {
    fn from(action: ProviderLaunchAction) -> ProviderPickerAction {
        match action {
            ProviderLaunchAction::Launch => ProviderPickerAction::Launch,
            ProviderLaunchAction::SetDefault => ProviderPickerAction::SetDefault,
            ProviderLaunchAction::Cancel => ProviderPickerAction::Cancel,
        }
    }
}

impl From<ProviderRouteAction> for ProviderPickerAction {
    fn from(action: ProviderRouteAction) -> ProviderPickerAction {
        match action {
            ProviderRouteAction::UseInUbume => ProviderPickerAction::UseInUbume,
            ProviderRouteAction::SelectModel => ProviderPickerAction::SelectModel,
            ProviderRouteAction::RefreshModels => ProviderPickerAction::RefreshModels,
            ProviderRouteAction::RunDiagnostics => ProviderPickerAction::RunDiagnostics,
        }
    }
}

crate::string_enum! {
    /// Whether a provider can run prompts inside the app or can only be launched on its own.
    pub enum ProviderRouteMode {
        InUbume = "in-ubume",
        LaunchOnly = "launch-only",
    }
}

/// The command that starts a provider's own command-line tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLaunchCommand {
    pub executable: String,
    pub args: Vec<String>,
}

/// One provider as the picker shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: ProviderId,
    pub display_name: String,
    pub current_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_profile: Option<ModelCapabilityProfile>,
    pub backend_type: ProviderBackendType,
    pub route_mode: ProviderRouteMode,
    pub enabled: bool,
    pub status_label: String,
    pub launch_command: Option<ProviderLaunchCommand>,
    /// Whether this is the workspace's saved default provider.
    pub is_default: bool,
    /// Whether prompts are currently routed to this provider.
    pub is_active_route: bool,
    /// Why the provider cannot run prompts inside the app; `None` when it can.
    pub route_unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_diagnostics: Option<Diagnostics>,
}

/// The provider choices saved for one workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderWorkspaceConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_default_provider_id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_route: Option<ProviderActiveRoute>,
    /// Per-provider settings, in the order they were saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<IndexMap<ProviderId, ProviderWorkspaceOverride>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_notice: Option<ProviderWorkspaceMigrationNotice>,
    /// Records of providers that no longer exist, kept on every save and never used to run
    /// anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_provider_data: Option<Object>,
    /// Whether the saved Google record still has to be moved to the Antigravity tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_migration_required: Option<bool>,
}

/// Tells the user that a saved provider no longer exists and which one replaced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderWorkspaceMigrationNotice {
    pub deprecated_provider_id: String,
    pub reverted_provider_id: ProviderId,
}

/// The provider and model a workspace's prompts were last routed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderActiveRoute {
    pub provider_id: ProviderId,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_kind: Option<ProviderBackendKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
}

/// The connection and model settings kept separately for each local server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalBackendSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Per-model settings by model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<IndexMap<String, ProviderModelWorkspaceOverride>>,
}

crate::string_enum! {
    /// Whether a provider acts as an agent with tools or only chats.
    pub enum ProviderInteractionMode {
        Agent = "agent",
        Chat = "chat",
    }
}

crate::string_enum! {
    /// The one backend a saved provider record can name for itself.
    pub enum ProviderOverrideBackendKind {
        AntigravityCliAuth = "antigravity-cli-auth",
    }
}

crate::string_enum! {
    /// The one kind of endpoint a saved provider record can declare.
    pub enum ProviderEndpointType {
        OpenaiCompatible = "openai-compatible",
    }
}

crate::string_enum! {
    /// Whether a configured endpoint runs on this machine or elsewhere.
    pub enum ProviderDeployment {
        Local = "local",
        Remote = "remote",
    }
}

/// A saved launch command: an executable on its own, or an executable with its arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderCommandOverride {
    Executable(String),
    Command(ProviderLaunchCommand),
}

/// The settings saved for one provider in a workspace. Every field is optional; an absent
/// field leaves the built-in behavior in place.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderWorkspaceOverride {
    /// Settings kept per local server, so switching servers restores each one's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backends: Option<IndexMap<LocalBackendId, LocalBackendSettings>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<ProviderInteractionMode>,
    /// The Codexa Native settings as they were saved. They are kept as written, so keys this
    /// version does not know survive a save and a mistyped value reaches the check that names
    /// it. A valid block has the shape of
    /// [`CodexaNativeOptions`](crate::provider_runtime::codexa_native_config::CodexaNativeOptions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codexa_native: Option<Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_kind: Option<ProviderOverrideBackendKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<ProviderEndpointType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<ProviderDeployment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
    /// Per-model settings by model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<IndexMap<String, ProviderModelWorkspaceOverride>>,
    /// The launch command to use instead of the built-in one; `null` means the provider has
    /// no launch command.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub command: Tri<ProviderCommandOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_command_path: Option<String>,
    /// The deadline for one direct Anthropic API request, from connecting to the end of the
    /// body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_timeout_ms: Option<Millis>,
    /// The deadline for a whole agent task. Zero or absent lets tasks run as long as they
    /// need.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_timeout_ms: Option<Millis>,
}

/// The settings saved for one model of a provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelWorkspaceOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_preference: Option<String>,
    /// The context window in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_streaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_system_prompt: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    /// Opts in to sending the active reasoning level to the server as `reasoning_effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_effort: Option<bool>,
}
