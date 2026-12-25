//! The runtime configuration a run is started with: provider, model, mode and policy.
//!
//! A [`RuntimeConfig`] is what the user chose and may say "inherit"; a
//! [`ResolvedRuntimeConfig`] has every inherited value settled from the mode.

use serde::{Deserialize, Serialize};
use ubume_json::Tri;

use super::settings::{DEFAULT_BACKEND, DEFAULT_MODEL, DEFAULT_REASONING_LEVEL, Mode};

crate::string_enum! {
    /// When a provider must ask before acting.
    pub enum ApprovalPolicy {
        Inherit = "inherit" => "Inherit",
        Untrusted = "untrusted" => "Untrusted",
        OnRequest = "on-request" => "On request",
        Never = "never" => "Never",
    }
}

crate::string_enum! {
    /// An approval policy with nothing left to inherit.
    pub enum ResolvedApprovalPolicy {
        Untrusted = "untrusted" => "Untrusted",
        OnRequest = "on-request" => "On request",
        Never = "never" => "Never",
    }
}

crate::string_enum! {
    /// What a provider may write to.
    pub enum SandboxMode {
        Inherit = "inherit" => "Inherit",
        ReadOnly = "read-only" => "Read only",
        WorkspaceWrite = "workspace-write" => "Workspace write",
        DangerFullAccess = "danger-full-access" => "Danger full access",
    }
}

crate::string_enum! {
    /// A sandbox mode with nothing left to inherit.
    pub enum ResolvedSandboxMode {
        ReadOnly = "read-only" => "Read only",
        WorkspaceWrite = "workspace-write" => "Workspace write",
        DangerFullAccess = "danger-full-access" => "Danger full access",
    }
}

crate::string_enum! {
    /// Whether a sandboxed provider may use the network.
    pub enum NetworkAccess {
        Inherit = "inherit" => "Inherit",
        Enabled = "enabled" => "Enabled",
        Disabled = "disabled" => "Disabled",
    }
}

crate::string_enum! {
    pub enum ServiceTier {
        Flex = "flex" => "Flex",
        Fast = "fast" => "Fast",
    }
}

crate::string_enum! {
    pub enum Personality {
        None = "none" => "None",
        Friendly = "friendly" => "Friendly",
        Pragmatic = "pragmatic" => "Pragmatic",
    }
}

impl ApprovalPolicy {
    /// The same policy as a settled value; `None` for "inherit".
    pub fn resolved(self) -> Option<ResolvedApprovalPolicy> {
        ResolvedApprovalPolicy::from_id(self.id())
    }
}

impl SandboxMode {
    /// The same mode as a settled value; `None` for "inherit".
    pub fn resolved(self) -> Option<ResolvedSandboxMode> {
        ResolvedSandboxMode::from_id(self.id())
    }
}

/// The permission and service choices of a runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePolicyConfig {
    pub approval_policy: ApprovalPolicy,
    pub sandbox_mode: SandboxMode,
    pub network_access: NetworkAccess,
    pub writable_roots: Vec<String>,
    pub service_tier: ServiceTier,
    pub personality: Personality,
    pub allow_external_file_import: bool,
    pub attachment_dir: String,
}

impl Default for RuntimePolicyConfig {
    fn default() -> RuntimePolicyConfig {
        RuntimePolicyConfig {
            approval_policy: ApprovalPolicy::Inherit,
            sandbox_mode: SandboxMode::Inherit,
            network_access: NetworkAccess::Inherit,
            writable_roots: Vec::new(),
            service_tier: ServiceTier::Flex,
            personality: Personality::None,
            allow_external_file_import: true,
            attachment_dir: "attachments".to_string(),
        }
    }
}

/// What a run is started with, as the user configured it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    pub provider: String,
    pub model: String,
    pub reasoning_level: String,
    pub mode: Mode,
    pub plan_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_command_path: Option<String>,
    pub policy: RuntimePolicyConfig,
}

impl Default for RuntimeConfig {
    fn default() -> RuntimeConfig {
        RuntimeConfig {
            provider: DEFAULT_BACKEND.to_string(),
            model: DEFAULT_MODEL.to_string(),
            reasoning_level: DEFAULT_REASONING_LEVEL.to_string(),
            mode: Mode::DEFAULT,
            plan_mode: false,
            antigravity_command_path: None,
            codex_command_path: None,
            policy: RuntimePolicyConfig::default(),
        }
    }
}

/// A partial policy: only the fields a configuration layer sets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialRuntimePolicy {
    pub approval_policy: Option<ApprovalPolicy>,
    pub sandbox_mode: Option<SandboxMode>,
    pub network_access: Option<NetworkAccess>,
    pub writable_roots: Option<Vec<String>>,
    pub service_tier: Option<ServiceTier>,
    pub personality: Option<Personality>,
    pub allow_external_file_import: Option<bool>,
    pub attachment_dir: Option<String>,
}

/// A partial runtime configuration: only the fields a configuration layer sets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartialRuntimeConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_level: Option<String>,
    pub mode: Option<Mode>,
    pub plan_mode: Option<bool>,
    /// Absent leaves the path as it is; null clears it, which is how a patch says that a
    /// configured path was removed.
    pub antigravity_command_path: Tri<String>,
    /// As for the Antigravity path.
    pub codex_command_path: Tri<String>,
    pub policy: Option<PartialRuntimePolicy>,
}

/// A policy with every inherited value settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRuntimePolicy {
    pub approval_policy: ResolvedApprovalPolicy,
    pub sandbox_mode: ResolvedSandboxMode,
    pub network_access: bool,
    pub writable_roots: Vec<String>,
    pub service_tier: ServiceTier,
    pub personality: Personality,
    pub allow_external_file_import: bool,
    pub attachment_dir: String,
}

/// A runtime configuration with every inherited value settled. Fields are in the order the
/// reference writes them, which is not the order of [`RuntimeConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRuntimeConfig {
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    pub plan_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_command_path: Option<String>,
    pub reasoning_level: String,
    pub policy: ResolvedRuntimePolicy,
}

/// The labels of a runtime configuration as the status line and panels show them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeSummary {
    pub provider_label: String,
    pub model: String,
    pub model_label: Option<String>,
    pub reasoning_label: String,
    pub context_label: Option<String>,
    pub mode_label: String,
    pub sandbox_label: String,
    pub approval_label: String,
    pub network_label: String,
    pub writable_roots_label: String,
}
