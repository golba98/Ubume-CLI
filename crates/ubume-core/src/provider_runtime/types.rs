//! Routes, model discovery, reasoning controls and run requests shared by every provider.
//!
//! Whether a provider is reachable, how fresh its model list is, and what is known about the
//! selected model are separate facts. Nothing here may be inferred from a display label.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use ubume_json::{Tri, Value};

use super::failures::ProviderFailure;
use crate::clock::Millis;
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::provider_launcher::types::{LocalBackendId, ProviderWorkspaceOverride};
use crate::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationMessage, LocalHarnessSessionMetadata,
    NativeSessionReference,
};
use crate::workspace::project_instructions::ProjectInstructions;

pub use crate::config::runtime_types::ResolvedRuntimeConfig;
pub use crate::provider_launcher::types::ProviderId;

crate::string_enum! {
    /// Whether the active provider can be reached, shown while local endpoints are probed.
    pub enum RuntimeAvailability {
        Available = "available",
        Checking = "checking",
        Reconnecting = "reconnecting",
        Unavailable = "unavailable",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// How a provider is reached and signed in to when it runs a prompt.
    pub enum ProviderBackendKind {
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

/// One value of a diagnostics record: nothing, a flag, a number or text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DiagnosticValue {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// Named facts gathered while checking a provider, in the order they were recorded.
pub type Diagnostics = IndexMap<String, DiagnosticValue>;

crate::string_enum! {
    /// How Mistral Vibe would run a model.
    pub enum MistralExecutionClass {
        NativeVibe = "native-vibe",
        CustomVibe = "custom-vibe",
        LocalVibe = "local-vibe",
        DirectMistralApi = "direct-mistral-api",
        Unsupported = "unsupported",
    }
}

crate::string_enum! {
    /// Where a listed model runs.
    pub enum ModelDeployment {
        Local = "local",
        Remote = "remote",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// Where a model entry came from.
    pub enum ProviderModelSource {
        Discovered = "discovered",
        ClaudeCode = "claude-code",
        ClaudeCodeCommand = "claude-code-command",
        ClaudeCodePackage = "claude-code-package",
        ClaudeCodeCache = "claude-code-cache",
        ClaudeCodeConfig = "claude-code-config",
        Settings = "settings",
        Config = "config",
        Fallback = "fallback",
    }
}

crate::string_enum! {
    /// Whether a discovered entry is a concrete model or a name that stands for one.
    pub enum ModelDiscoveryKind {
        Models = "models",
        Aliases = "aliases",
    }
}

crate::string_enum! {
    /// Where a model's reasoning levels came from.
    pub enum ReasoningEffortSource {
        ClaudeCode = "claude-code",
        ClaudeCodeCommand = "claude-code-command",
        ClaudeCodePackage = "claude-code-package",
        ClaudeCodeCache = "claude-code-cache",
        ClaudeCodeConfig = "claude-code-config",
        Settings = "settings",
        Config = "config",
        Fallback = "fallback",
    }
}

/// What a listed model can do; `None` where the provider does not say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelCapabilities {
    pub chat: Option<bool>,
    pub tools: Option<bool>,
    pub vision: Option<bool>,
    pub reasoning: Option<bool>,
}

/// One model a provider offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    /// How Mistral Vibe would run this model; absent for other providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mistral_execution_class: Option<MistralExecutionClass>,
    /// Whether the model has processed a request. Being listed does not prove that it can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<ProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<ModelDeployment>,
    /// When the entry was last confirmed by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<Millis>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub available: Tri<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ProviderModelCapabilities>,
    /// The context window in tokens.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub context_window: Tri<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_control: Option<ReasoningControl>,
    /// The identity used in pickers and saved settings.
    pub id: String,
    /// The name sent to the provider.
    pub model_id: String,
    pub label: String,
    pub description: Option<String>,
    pub default_reasoning_level: Option<String>,
    pub supported_reasoning_levels: Option<Vec<ReasoningEffortCapability>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ProviderModelSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fallback: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_kind: Option<ModelDiscoveryKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_source: Option<ReasoningEffortSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_verified: Option<bool>,
    /// The provider's own record of the model, unchanged.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub raw: Tri<Value>,
}

crate::string_enum! {
    /// How a reasoning level reaches the provider: as a request parameter, or by choosing a
    /// differently named model.
    pub enum ReasoningTransport {
        Parameter = "parameter",
        Variant = "variant",
    }
}

/// The reasoning control a model advertises. Unknown support must never be treated as a
/// supported level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ReasoningControl {
    Unknown,
    Unsupported,
    /// Reasoning cannot be changed; `label` names what the model does.
    Fixed {
        label: String,
    },
    /// A list of named levels.
    Levels {
        levels: Vec<ReasoningEffortCapability>,
        r#default: String,
        transport: ReasoningTransport,
    },
    /// A token budget within a range. A `default` of -1 with `auto` set means the model
    /// chooses its own budget.
    #[serde(rename_all = "camelCase")]
    Budget {
        min: i64,
        max: i64,
        r#default: i64,
        auto: bool,
        can_disable: bool,
    },
}

crate::string_enum! {
    /// Whether a provider is set up to be used.
    pub enum RouteReadiness {
        Ready = "ready",
        NotConfigured = "not-configured",
    }
}

crate::string_enum! {
    /// Whether a model list was confirmed by the provider in this process.
    pub enum InventoryFreshness {
        Verified = "verified",
        Unverified = "unverified",
    }
}

crate::string_enum! {
    /// How the last refresh of a model list went.
    pub enum ModelRefreshState {
        Loading = "loading",
        Refreshed = "refreshed",
        Empty = "empty",
        AuthRequired = "auth-required",
        Unavailable = "unavailable",
        Failed = "failed",
        Cached = "cached",
    }
}

/// A provider's model list and where it came from. This says nothing about whether the route
/// is ready or whether any single request will succeed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelDiscoveryResult {
    /// Whether the list is the provider's whole live inventory. Only then does a model's
    /// absence prove that the provider rejects it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    pub status: RouteReadiness,
    pub provider_id: ProviderId,
    pub backend_kind: ProviderBackendKind,
    pub models: Vec<ProviderModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Diagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<InventoryFreshness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_state: Option<ModelRefreshState>,
    /// When the provider last confirmed the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<Millis>,
}

// ─── Key order of written listings ───────────────────────────────────────────────────────
//
// JavaScript writes an object's keys in the order they were added: the order of the literal
// that built it, then the keys a later spread adds. The typed structs above write one fixed
// order, so a listing that is printed (`ubume models`) or saved (`.ubume-model-cache.json`) is
// put back in the order of the reference's code for its provider before it is written. These
// orders only move keys: a key a layout does not name is kept, after the named ones, and nothing
// here changes a value or what two results compare as.

/// Puts the keys of `value` named in `order` first, in that order; the others follow in their
/// present order.
fn put_in_order(value: &mut Value, order: &[&str]) {
    let Value::Object(object) = value else {
        return;
    };
    let mut rebuilt = ubume_json::Object::new();
    for key in order {
        if let Some((key, entry)) = object.shift_remove_entry(*key) {
            rebuilt.insert(key, entry);
        }
    }
    rebuilt.extend(std::mem::take(object));
    *object = rebuilt;
}

/// The order of a model entry as the provider's discovery builds it, and then the catalog adds
/// `providerId` and `verifiedAt` to every entry it publishes (`modelCatalog.ts`
/// `{ ...model, providerId: id, verifiedAt }`: a key the entry already has keeps its place).
fn model_layout(provider: &str, model: &Value) -> &'static [&'static str] {
    match provider {
        // `anthropicDiscovery.ts` entries from the Messages API (they carry a deployment).
        "anthropic" if model.get("deployment").is_some() => &[
            "id",
            "modelId",
            "providerId",
            "deployment",
            "available",
            "label",
            "description",
            "source",
            "family",
            "contextWindow",
            "capabilities",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "reasoningControl",
            "raw",
            "verifiedAt",
        ],
        // `mistralDiscovery.ts` `parseMistralModels` literal (API models carry a deployment).
        "mistral" if model.get("deployment").is_some() => &[
            "id",
            "modelId",
            "providerId",
            "deployment",
            "available",
            "mistralExecutionClass",
            "executionVerified",
            "label",
            "description",
            "source",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "capabilities",
            "contextWindow",
            "reasoningControl",
            "raw",
            "verifiedAt",
        ],
        // `mistralVibe.ts` `parseVibeEffectiveModels`: the entry, then `reasoningControl` is
        // added after it.
        "mistral" => &[
            "id",
            "modelId",
            "label",
            "description",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "available",
            "mistralExecutionClass",
            "executionVerified",
            "source",
            "raw",
            "reasoningControl",
            "providerId",
            "verifiedAt",
        ],
        // `antigravity.ts` model entries (`modelId: selector` literal); the older plain-list
        // format builds the entry without a deployment, in the general order below.
        "google" if model.get("deployment").is_some() => &[
            "id",
            "modelId",
            "canonicalId",
            "label",
            "description",
            "providerId",
            "deployment",
            "source",
            "available",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "reasoningControl",
            "raw",
            "verifiedAt",
        ],
        // `local.ts`: `capabilities` sits right after the description.
        "local" => &[
            "id",
            "modelId",
            "label",
            "description",
            "capabilities",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "source",
            "raw",
            "providerId",
            "verifiedAt",
        ],
        // `claudeCodeDiscovery.ts` (version, isFallback and discoveryKind before the effort
        // fields) and `anthropicDiscovery.ts` (the same without those three).
        "anthropic" => &[
            "id",
            "modelId",
            "label",
            "description",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "reasoningControl",
            "source",
            "canonicalId",
            "family",
            "version",
            "isFallback",
            "discoveryKind",
            "effortSource",
            "effortVerified",
            "providerId",
            "verifiedAt",
        ],
        // The Codex, Vibe and every other entry: `models.ts`, `mistralVibe.ts`.
        _ => &[
            "id",
            "modelId",
            "label",
            "description",
            "defaultReasoningLevel",
            "supportedReasoningLevels",
            "available",
            "mistralExecutionClass",
            "executionVerified",
            "reasoningControl",
            "source",
            "canonicalId",
            "family",
            "effortSource",
            "effortVerified",
            "raw",
            "providerId",
            "verifiedAt",
        ],
    }
}

/// Puts every model of a `models` array in the order of `provider`'s entries.
pub fn order_models_value(provider: &str, models: &mut Value) {
    if let Value::Array(models) = models {
        for model in models {
            let layout = model_layout(provider, model);
            put_in_order(model, layout);
        }
    }
}

/// The order of a whole result: the literal of the provider's own discovery, then what
/// `registry.ts` and `modelCatalog.ts` spread over it (`freshness`, `refreshState`,
/// `verifiedAt` go last unless the literal had them).
fn result_layout(result: &Value) -> Vec<&'static str> {
    let has = |key: &str| result.get(key).is_some();
    let text = |key: &str| result.get(key).and_then(Value::as_str).unwrap_or("");
    let failed = text("refreshState") == "failed";
    match text("providerId") {
        // `registry.ts` `refreshModels` of the Codex runtime.
        "openai" if has("complete") => vec![
            "status",
            "providerId",
            "backendKind",
            "freshness",
            "complete",
            "models",
            "message",
            "diagnostics",
            "refreshState",
            "verifiedAt",
        ],
        // `antigravity.ts` refresh result.
        "google" if has("complete") => vec![
            "status",
            "providerId",
            "backendKind",
            "models",
            "freshness",
            "complete",
            "verifiedAt",
            "message",
            "diagnostics",
            "refreshState",
        ],
        // `antigravity.ts` when the tool is missing: unverified, then the refresh state.
        "google" => vec![
            "status",
            "providerId",
            "backendKind",
            "models",
            "freshness",
            "refreshState",
            "message",
            "diagnostics",
            "verifiedAt",
        ],
        // `anthropic.ts` Messages API refresh: `{ providerId, backendKind, models }` first,
        // then `status` and the rest spread over it.
        "anthropic" if text("backendKind") == "anthropic-api-key" && has("complete") => vec![
            "providerId",
            "backendKind",
            "models",
            "status",
            "freshness",
            "complete",
            "refreshState",
            "message",
            "diagnostics",
            "verifiedAt",
        ],
        // `anthropic.ts` Claude Code refresh.
        "anthropic" if has("complete") => vec![
            "status",
            "providerId",
            "backendKind",
            "models",
            "freshness",
            "complete",
            "refreshState",
            "message",
            "diagnostics",
            "verifiedAt",
        ],
        // The same API refresh when it failed (no diagnostics, unlike a missing setup).
        "anthropic" if failed && !has("diagnostics") => vec![
            "providerId",
            "backendKind",
            "models",
            "status",
            "freshness",
            "refreshState",
            "message",
            "diagnostics",
            "verifiedAt",
        ],
        // `mistralVibe.ts` effective configuration: `parseVibeEffectiveModels`, then `complete`
        // from `refreshModels`, then the refresh state and time from the catalog.
        "mistral" if has("complete") => vec![
            "status",
            "providerId",
            "backendKind",
            "models",
            "freshness",
            "diagnostics",
            "complete",
            "message",
            "refreshState",
            "verifiedAt",
        ],
        // `mistralVibe.ts` when the effective configuration could not be read.
        "mistral" if failed => vec![
            "status",
            "providerId",
            "backendKind",
            "models",
            "diagnostics",
            "freshness",
            "message",
            "refreshState",
            "verifiedAt",
        ],
        // `local.ts` and every result no refresh has amended.
        _ => {
            let failed_without_message = failed && !has("diagnostics");
            let mut order = vec![
                "status",
                "providerId",
                "complete",
                "localBackend",
                "backendKind",
                "models",
            ];
            if failed_without_message {
                order.extend(["freshness", "refreshState", "message"]);
            } else {
                order.extend(["message", "diagnostics", "freshness", "refreshState"]);
            }
            order.push("verifiedAt");
            order
        }
    }
}

impl ProviderModelDiscoveryResult {
    /// The result as the reference writes it: keys in the order of its code for this provider.
    pub fn to_listing_value(&self) -> Value {
        let mut value = ubume_json::to_value(self).unwrap_or(Value::Null);
        let order = result_layout(&value);
        put_in_order(&mut value, &order);
        let provider = self.provider_id.id();
        if let Some(models) = value.get_mut("models") {
            order_models_value(provider, models);
        }
        value
    }
}

/// Where a prompt goes: a provider, one of its models and how it is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRoute {
    pub provider_id: ProviderId,
    pub model_id: String,
    pub backend_kind: ProviderBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
}

/// The route prompts are currently sent to.
pub type ActiveProviderRoute = ProviderRoute;

/// The connection to a local server for one request. It holds a secret and is never saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLocalAgentConfig {
    pub local_backend: LocalBackendId,
    pub base_url: String,
    pub api_key: String,
    pub model_id: String,
    /// The context window in tokens.
    pub context_window: u64,
    /// The most tokens one reply may use.
    pub max_tokens: u64,
    pub supports_streaming: Option<bool>,
    pub supports_tool_calls: Option<bool>,
    pub supports_system_prompt: Option<bool>,
    pub supports_vision: bool,
}

/// What to check before prompts are sent along a route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRouteValidationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_refresh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_config: Option<ProviderWorkspaceOverride>,
    pub route: ProviderRoute,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub claude_command_path: Tri<String>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub antigravity_command_path: Tri<String>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub local_config: Tri<ProviderWorkspaceOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
}

/// Whether a route can be used, with the evidence gathered while checking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRouteValidationResult {
    /// The model list confirmed by this check. Later cache refreshes do not change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<ProviderModelDiscoveryResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ProviderFailure>,
    pub status: RouteReadiness,
    pub provider_id: ProviderId,
    pub backend_kind: ProviderBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Diagnostics>,
}

crate::string_enum! {
    /// Whether a prompt is sent as typed or wrapped in the app's own instructions.
    pub enum PromptPolicy {
        Raw = "raw",
        Wrapped = "wrapped",
    }
}

crate::string_enum! {
    /// What a run is for: an ordinary turn, drafting a plan, or carrying out an approved plan.
    pub enum RunIntent {
        Normal = "normal",
        Plan = "plan",
        ApprovedExecution = "approved-execution",
    }
}

crate::string_enum! {
    /// Whether a person is present to answer tool approvals.
    pub enum ApprovalSurface {
        Interactive = "interactive",
        None = "none",
    }
}

/// One request to run a prompt, with the restored dialogue and whatever is known for resuming
/// a native or local session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChatRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_descriptor: Option<ProviderModel>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_policy: Option<PromptPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_command_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_attachments: Option<Vec<ProviderImageAttachment>>,
    pub route: ProviderRoute,
    pub runtime: ResolvedRuntimeConfig,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub project_instructions: Tri<ProjectInstructions>,
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub local_config: Tri<ProviderWorkspaceOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_local_agent_config: Option<ResolvedLocalAgentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_intent: Option<RunIntent>,
    /// `Interactive` when a person can answer tool approvals; absent means nobody can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_surface: Option<ApprovalSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_history: Option<Vec<ConversationMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_context_checkpoint: Option<ConversationContextCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_harness_session: Option<LocalHarnessSessionMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_sessions: Option<Vec<NativeSessionReference>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_config: Option<ProviderWorkspaceOverride>,
}

crate::string_enum! {
    /// The image formats that can be attached to a prompt.
    pub enum ImageMediaType {
        Png = "image/png",
        Jpeg = "image/jpeg",
        Webp = "image/webp",
        Gif = "image/gif",
    }
}

/// An image file attached to a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderImageAttachment {
    pub path: String,
    pub media_type: ImageMediaType,
    pub name: String,
    /// The file's size in bytes.
    pub bytes: u64,
}

// ─── The provider runtime contract ───────────────────────────────────────────────────────

use crate::cancel::CancelToken;
use crate::providers::types::SharedRunHandlers;

/// What a live model refresh is asked for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RefreshModelsOptions {
    pub cwd: String,
    pub local_config: Tri<ProviderWorkspaceOverride>,
    pub local_backend: Option<LocalBackendId>,
    pub provider_config: Option<ProviderWorkspaceOverride>,
    pub force_refresh: Option<bool>,
}

/// One provider behind the shared interface: what it is, whether its route is usable, which
/// models it offers, and how to run a prompt on it.
///
/// The reference's optional methods return `None` here when a provider does not have them.
/// Methods that the reference awaits block the calling thread and take a cancel token.
pub trait ProviderRuntime: Send + Sync {
    fn provider_id(&self) -> ProviderId;
    fn label(&self) -> String;
    fn model_picker_label(&self) -> Option<String> {
        None
    }
    fn backend_kind(&self) -> ProviderBackendKind;
    fn route_available(&self) -> bool;
    fn route_status(&self) -> String;
    fn route_setup_message(&self) -> Option<String> {
        None
    }
    fn launch_available(&self) -> bool;

    /// Whether the route is configured; `None` when the provider has no such notion.
    fn is_route_configured(&self) -> Option<bool> {
        None
    }

    /// Checks a route against the live provider. `None` when the provider cannot validate.
    fn validate_route(
        &self,
        _request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        None
    }

    /// The models known right now, without any live lookup: this is called while drawing.
    fn discover_models(&self) -> ProviderModelDiscoveryResult;

    /// Asks the provider for its models. `None` when the provider has no live discovery.
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        None
    }

    /// Starts a run and returns at once with the token that cancels it; everything else is
    /// reported through `handlers`. `None` when this provider cannot run prompts.
    fn run(
        &self,
        _request: ProviderChatRequest,
        _handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        None
    }
}
