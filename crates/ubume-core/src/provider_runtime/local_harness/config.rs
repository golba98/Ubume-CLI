//! Local Harness configuration, environment and fingerprints.
//!
//! The route and transcript fingerprints that are saved with a conversation leave every
//! credential out. A separate fingerprint, salted afresh in every process, notices when the
//! credential changes so a running harness is not reused with the wrong key.

use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use ubume_json::{Object, Value};
use ubume_text::js;

use crate::config::runtime_types::ResolvedSandboxMode;
use crate::env::Env;
use crate::models::reasoning_control::reconcile_reasoning;
use crate::provider_launcher::types::{
    LocalBackendId, ProviderInteractionMode, ProviderModelWorkspaceOverride,
    ProviderWorkspaceOverride,
};
use crate::provider_runtime::anthropic_discovery::{anthropic_output_limit, anthropic_thinking};
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderId, RunIntent,
};
use crate::workspace::conversation_store::ConversationMessage;

/// The version of the harness whose sessions these are; it is part of their folder's name.
pub const HARNESS_VERSION: &str = "0.1.2-rc.1";

/// The resident memory at which a harness process is stopped: 1 GiB.
pub const HARNESS_MAX_RSS_BYTES: u64 = 1024 * 1024 * 1024;

/// The Node heap limit in the runtime's environment, in MiB. The runtime itself has no use for
/// it, but the commands a model runs inherit it, as they do from the harness.
pub const HARNESS_HEAP_LIMIT_MIB: u64 = 768;

/// How long the harness waits for the next piece of a model's stream before giving up. A
/// local server that stalls this long is overloaded (commonly paging model weights from disk
/// once RAM runs out), so the profile does not retry on that timeout: sending the same request
/// to a stalled server only adds more silent waits of the same length.
pub const LOCAL_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;

/// The provider name the profile gives the local endpoint.
pub const INTERNAL_PROVIDER: &str = "ubume-local";

/// The smallest output budget given to a model that states none of its own.
pub const MIN_DEFAULT_MAX_OUTPUT_TOKENS: u64 = 8_192;

/// The largest output budget given to a model that states none of its own.
pub const MAX_DEFAULT_MAX_OUTPUT_TOKENS: u64 = 32_768;

/// The levels a Local server is asked for.
const LOCAL_LEVELS: [&str; 3] = ["low", "medium", "high"];

const DEFAULT_CONTEXT_WINDOW: u64 = 32_768;
/// The most of a Claude model's context window the agent fills before it summarizes.
const MAX_ANTHROPIC_CONTEXT_WINDOW: u64 = 200_000;

/// Whether `name` can be sent as a reasoning level: a short name of lower-case letters,
/// digits, `-` and `_`.
pub fn is_level_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

crate::string_enum! {
    /// How a model on the Anthropic messages API is asked to think when a level is chosen.
    pub enum HarnessThinking {
        /// The model decides how much to think; the level is its `effort`.
        Adaptive = "adaptive",
        /// An older model: a token budget for each level.
        Budget = "budget",
        /// A model that does not think.
        Unsupported = "unsupported",
        /// Adaptive thinking that cannot be switched off.
        AlwaysOn = "always",
    }
}

/// How the harness talks to the model endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessProtocol {
    /// An OpenAI-compatible chat completions endpoint (the default).
    OpenaiCompletions,
    /// The Anthropic messages API.
    AnthropicMessages,
}

impl HarnessProtocol {
    /// The name the harness profile uses for this protocol.
    pub const fn id(self) -> &'static str {
        match self {
            HarnessProtocol::OpenaiCompletions => "openai-completions",
            HarnessProtocol::AnthropicMessages => "anthropic-messages",
        }
    }
}

/// What the harness is started with for one request: the endpoint, the model and its limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessConfig {
    /// Set only for the Anthropic messages API; absent means OpenAI-compatible completions.
    pub protocol: Option<HarnessProtocol>,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub supports_vision: bool,
    pub streaming: bool,
    pub tools: bool,
    /// The reasoning level to request; `None` sends nothing, so the server's default applies.
    pub reasoning_effort: Option<String>,
    /// Only the Anthropic messages API reads it.
    pub thinking: HarnessThinking,
}

impl HarnessConfig {
    /// The protocol name, defaulting to OpenAI-compatible completions.
    pub fn protocol_id(&self) -> &'static str {
        self.protocol
            .unwrap_or(HarnessProtocol::OpenaiCompletions)
            .id()
    }
}

/// The request's local settings, when it has any.
pub(crate) fn local_config(request: &ProviderChatRequest) -> Option<&ProviderWorkspaceOverride> {
    request.local_config.value()
}

/// The saved settings of one local model, looked up by id.
pub(crate) fn model_config<'a>(
    local: Option<&'a ProviderWorkspaceOverride>,
    model: &str,
) -> Option<&'a ProviderModelWorkspaceOverride> {
    local?.models.as_ref()?.get(model)
}

/// Whether the harness talks to Anthropic itself for this request.
fn is_claude(request: &ProviderChatRequest) -> bool {
    request.route.provider_id == ProviderId::Anthropic
        && request.route.backend_kind == ProviderBackendKind::AnthropicApiKey
}

/// The reasoning level to request. A Local model gets one only when it has opted in through
/// its settings; a Claude model gets the route's level, or the next lower one it offers. One
/// that nobody described gets none: for a level it does not know, the API would refuse the
/// whole request.
pub fn resolve_harness_reasoning_effort(
    request: &ProviderChatRequest,
    model: &str,
) -> Option<String> {
    if is_claude(request) {
        let picked = request
            .route
            .reasoning
            .as_deref()
            .filter(|level| !level.is_empty())?;
        let control = request
            .model_descriptor
            .as_ref()?
            .reasoning_control
            .as_ref();
        let level = reconcile_reasoning(control, picked);
        return Some(level).filter(|level| is_level_name(level));
    }
    let opted_in = model_config(local_config(request), model)
        .and_then(|config| config.supports_reasoning_effort)
        == Some(true);
    let level = request.runtime.reasoning_level.as_str();
    (opted_in && LOCAL_LEVELS.contains(&level)).then(|| level.to_string())
}

/// The harness sandbox for a request: planning is always read-only, otherwise the runtime
/// policy's own sandbox.
pub fn resolve_harness_sandbox_mode(request: &ProviderChatRequest) -> ResolvedSandboxMode {
    if request.run_intent == Some(RunIntent::Plan) || request.runtime.plan_mode {
        return ResolvedSandboxMode::ReadOnly;
    }
    request.runtime.policy.sandbox_mode
}

/// The SHA-256, in hex, of a value's `JSON.stringify` text. Used for route, transcript and
/// grant fingerprints, so the bytes hashed follow the value's key order exactly.
pub fn hash_json(value: &Value) -> String {
    hash_text(&ubume_json::stringify(value))
}

/// The SHA-256 of `text`, in hex.
pub(crate) fn hash_text(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// An endpoint address with its credentials, query and fragment removed, safe to show or
/// hash. Text that is not a URL becomes `configured Local endpoint`.
pub fn sanitized_endpoint(value: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(value) else {
        return "configured Local endpoint".to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    let text = url.to_string();
    text.strip_suffix('/').unwrap_or(&text).to_string()
}

/// One message of the history as the reference builds it for a provider: `role`, then the
/// submitted text when there is one, then `content`, then whatever else the message carries.
pub(crate) fn message_value(message: &ConversationMessage) -> Value {
    let mut object = Object::new();
    object.insert("role".into(), Value::from(message.role.id()));
    if let Some(submitted) = &message.submitted_content {
        object.insert("submittedContent".into(), Value::from(submitted.as_str()));
    }
    object.insert("content".into(), Value::from(message.content.as_str()));
    if let Some(metadata) = &message.generation_metadata
        && let Ok(value) = ubume_json::to_value(metadata)
    {
        object.insert("generationMetadata".into(), value);
    }
    if let Some(summary) = &message.activity_summary {
        object.insert("activitySummary".into(), Value::from(summary.as_str()));
    }
    if let Some(turn) = message.turn_id {
        object.insert("turnId".into(), Value::from(turn));
    }
    if let Some(created) = message.created_at {
        object.insert("createdAt".into(), Value::from(created));
    }
    Value::Object(object)
}

/// The history of a request as JSON values in the reference's key order.
pub(crate) fn history_values(request: &ProviderChatRequest) -> Vec<Value> {
    request
        .conversation_history
        .iter()
        .flatten()
        .map(message_value)
        .collect()
}

/// Fingerprints the restored history, so saved harness state is resumed only with the same
/// dialogue.
pub fn transcript_hash(request: &ProviderChatRequest) -> String {
    hash_json(&Value::Array(history_values(request)))
}

/// The local server a request names: the route's, else the settings', else LM Studio.
fn route_local_backend(request: &ProviderChatRequest) -> &'static str {
    request
        .route
        .local_backend
        .or_else(|| local_config(request).and_then(|local| local.local_backend))
        .map_or("lm-studio", LocalBackendId::id)
}

/// The window and output limit the person or a local server set for a model, where they did.
fn set_limits(request: &ProviderChatRequest, model: &str) -> (Option<u64>, Option<u64>) {
    let resolved = request.resolved_local_agent_config.as_ref();
    let settings = model_config(local_config(request), model);
    (
        resolved
            .map(|resolved| resolved.context_window)
            .or_else(|| settings.and_then(|config| config.context_length)),
        resolved
            .map(|resolved| resolved.max_tokens)
            .or_else(|| settings.and_then(|config| config.max_output_tokens)),
    )
}

/// Hashes the execution settings and policy (never the credential) that decide whether saved
/// harness state can be resumed.
pub fn route_fingerprint(config: &HarnessConfig, request: &ProviderChatRequest) -> String {
    let mut object = Object::new();
    let mut put = |key: &str, value: Value| {
        object.insert(key.to_string(), value);
    };
    put(
        "workspaceRoot",
        Value::from(request.workspace_root.as_str()),
    );
    put("providerId", Value::from(request.route.provider_id.id()));
    put("protocol", Value::from(config.protocol_id()));
    put("baseUrl", Value::from(sanitized_endpoint(&config.base_url)));
    put("localBackend", Value::from(route_local_backend(request)));
    put("model", Value::from(config.model.as_str()));
    // A Claude model's limits and level follow what the API reports and what was picked, and a
    // saved chat fits all of them: these three are hashed as before there was either.
    let (context_window, max_tokens, level) = if is_claude(request) {
        let (window, limit) = set_limits(request, &config.model);
        let limit = limit.unwrap_or_else(|| {
            resolve_default_max_output_tokens(window.map(|window| window as f64))
        });
        (window.unwrap_or(DEFAULT_CONTEXT_WINDOW), limit, None)
    } else {
        let level = config.reasoning_effort.as_deref();
        (config.context_window, config.max_tokens, level)
    };
    put("contextWindow", Value::from(context_window));
    put("maxTokens", Value::from(max_tokens));
    put("supportsVision", Value::from(config.supports_vision));
    put("streaming", Value::from(config.streaming));
    put("tools", Value::from(config.tools));
    put("reasoningEffort", level.map_or(Value::Null, Value::from));
    put(
        "sandbox",
        Value::from(resolve_harness_sandbox_mode(request).id()),
    );
    put(
        "writableRoots",
        Value::Array(
            request
                .runtime
                .policy
                .writable_roots
                .iter()
                .map(|root| Value::from(root.as_str()))
                .collect(),
        ),
    );
    hash_json(&Value::Object(object))
}

/// Whether a session saved under `saved` can go on with these settings. The level is left
/// aside: chats saved before Default existed hold one, and picking another must not throw the
/// history away.
pub fn session_fits(saved: &str, config: &HarnessConfig, request: &ProviderChatRequest) -> bool {
    if saved == route_fingerprint(config, request) {
        return true;
    }
    let mut other = config.clone();
    std::iter::once(None)
        .chain(LOCAL_LEVELS.into_iter().map(Some))
        .any(|level| {
            other.reasoning_effort = level.map(str::to_string);
            saved == route_fingerprint(&other, request)
        })
}

/// What the runtime is started with and cannot change while it runs, beyond the fingerprint.
pub fn process_settings(config: &HarnessConfig) -> String {
    format!(
        "{}:{}:{}:{}",
        config.reasoning_effort.as_deref().unwrap_or_default(),
        config.thinking.id(),
        config.context_window,
        config.max_tokens
    )
}

/// The salt of this process's credential fingerprints, drawn once per process.
static PROCESS_FINGERPRINT_SALT: LazyLock<[u8; 16]> = LazyLock::new(|| {
    let mut salt = [0u8; 16];
    if getrandom::fill(&mut salt).is_err() {
        // Without a random source the salt still differs between processes and runs.
        let seed = format!("{}:{:?}", std::process::id(), std::time::SystemTime::now());
        let digest = Sha256::digest(seed.as_bytes());
        salt.copy_from_slice(&digest[..16]);
    }
    salt
});

/// A fingerprint of a credential that only tells whether it changed during this process.
/// It is salted per process and memory-hard, so an exposed fingerprint is no use as an offline
/// oracle for the key; it is not a lasting identity.
pub fn secret_fingerprint(value: &str) -> String {
    secret_fingerprint_with_salt(value, &PROCESS_FINGERPRINT_SALT[..])
}

/// [`secret_fingerprint`] with a given salt: scrypt with Node's defaults (N = 16384, r = 8,
/// p = 1) and a 32-byte output, in hex.
pub fn secret_fingerprint_with_salt(value: &str, salt: &[u8]) -> String {
    let mut output = [0u8; 32];
    let derived = scrypt::Params::new(14, 8, 1)
        .ok()
        .and_then(|params| scrypt::scrypt(value.as_bytes(), salt, &params, &mut output).ok());
    if derived.is_none() {
        // The parameters are fixed and valid, so this is never reached; it keeps the result a
        // salted fingerprint all the same.
        let salt_hex: String = salt.iter().map(|byte| format!("{byte:02x}")).collect();
        return hash_text(&format!("{salt_hex}:{value}"));
    }
    output.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The output budget for a local model that states no cap of its own: a quarter of its
/// context window, at least 8,192 and at most 32,768 tokens. Reasoning models spend output
/// tokens thinking before they answer, so a flat budget on a large window could be used up
/// before the answer starts.
pub fn resolve_default_max_output_tokens(context_window: Option<f64>) -> u64 {
    let Some(window) = context_window.filter(|window| window.is_finite() && *window > 0.0) else {
        return MIN_DEFAULT_MAX_OUTPUT_TOKENS;
    };
    let scaled = (window / 4.0).floor();
    scaled.clamp(1.0, MAX_DEFAULT_MAX_OUTPUT_TOKENS as f64) as u64
}

/// The execution settings for a request, after checking the model can run in the harness.
/// An Unsloth route must already carry its resolved connection. `env` supplies the
/// `UBUME_LOCAL_BASE_URL` and `UBUME_LOCAL_API_KEY` fallbacks.
pub fn resolve_harness_config(
    request: &ProviderChatRequest,
    env: &Env,
) -> Result<HarnessConfig, String> {
    let resolved = request.resolved_local_agent_config.as_ref();
    let local = local_config(request);
    let selected_backend = request
        .route
        .local_backend
        .or_else(|| local.and_then(|local| local.local_backend));
    if selected_backend == Some(LocalBackendId::Unsloth) && resolved.is_none() {
        return Err("Local agent request failed: the selected Unsloth connection was not resolved before Harness startup.".to_string());
    }
    let non_empty = |value: Option<&String>| value.filter(|text| !text.is_empty()).cloned();
    let model = match resolved {
        Some(resolved) => resolved.model_id.clone(),
        None => non_empty(Some(&request.route.model_id))
            .or_else(|| non_empty(local.and_then(|local| local.pinned_model.as_ref())))
            .or_else(|| non_empty(local.and_then(|local| local.current_model.as_ref())))
            .or_else(|| non_empty(local.and_then(|local| local.default_model.as_ref())))
            .unwrap_or_default(),
    };
    if model.is_empty() {
        return Err("Local agent request failed: no Local model is selected.".to_string());
    }
    let model_settings = model_config(local, &model);
    let interaction = local.and_then(|local| local.interaction_mode);
    if interaction == Some(ProviderInteractionMode::Agent)
        && (resolved.and_then(|resolved| resolved.supports_tool_calls) == Some(false)
            || model_settings.and_then(|config| config.supports_tool_calls) == Some(false))
    {
        return Err(format!(
            "Local agent request failed: this model has no tool support.\n\nModel: {model}\n\nThe selected model is configured without tool/function-calling support required by the Local agent harness. Choose a tool-capable model or explicitly configure interaction_mode: chat (no file or command access)."
        ));
    }
    if resolved.and_then(|resolved| resolved.supports_system_prompt) == Some(false)
        || model_settings.and_then(|config| config.supports_system_prompt) == Some(false)
    {
        return Err(format!(
            "Local agent request failed.\n\nModel: {model}\n\nThe selected model is configured without system-prompt support required by the Local agent harness."
        ));
    }
    let base_url = resolved
        .map(|resolved| resolved.base_url.clone())
        .or_else(|| local.and_then(|local| local.base_url.clone()))
        .or_else(|| env.get("UBUME_LOCAL_BASE_URL").map(str::to_string))
        .unwrap_or_else(|| "http://localhost:1234/v1".to_string());
    let api_key = resolved
        .map(|resolved| resolved.api_key.clone())
        .or_else(|| local.and_then(|local| local.api_key.clone()))
        .or_else(|| env.get("UBUME_LOCAL_API_KEY").map(str::to_string))
        .unwrap_or_else(|| "lm-studio".to_string());
    let streaming = resolved
        .and_then(|resolved| resolved.supports_streaming)
        .or_else(|| model_settings.and_then(|config| config.supports_streaming))
        != Some(false);
    let tools = interaction != Some(ProviderInteractionMode::Chat)
        && resolved
            .and_then(|resolved| resolved.supports_tool_calls)
            .or_else(|| model_settings.and_then(|config| config.supports_tool_calls))
            != Some(false);
    // What the API reports about a Claude model. Thinking counts towards the output limit, so
    // a guess for a small local model would leave no room for the answer.
    let claude = request
        .model_descriptor
        .as_ref()
        .filter(|_| is_claude(request));
    let (set_window, set_limit) = set_limits(request, &model);
    let window = set_window.or_else(|| {
        claude?
            .context_window
            .value()
            .map(|window| (*window).min(MAX_ANTHROPIC_CONTEXT_WINDOW))
    });
    let max_tokens = set_limit
        .or_else(|| {
            anthropic_output_limit(claude?).map(|limit| limit.min(MAX_DEFAULT_MAX_OUTPUT_TOKENS))
        })
        .unwrap_or_else(|| resolve_default_max_output_tokens(window.map(|window| window as f64)));
    let supports_vision = match resolved {
        Some(resolved) => resolved.supports_vision,
        None => model_settings.and_then(|config| config.supports_vision) == Some(true),
    };
    Ok(HarnessConfig {
        protocol: (request.route.backend_kind == ProviderBackendKind::AnthropicApiKey)
            .then_some(HarnessProtocol::AnthropicMessages),
        base_url: base_url.trim_end_matches('/').to_string(),
        api_key,
        reasoning_effort: resolve_harness_reasoning_effort(request, &model),
        thinking: claude.map_or(HarnessThinking::Adaptive, anthropic_thinking),
        model,
        context_window: window.unwrap_or(DEFAULT_CONTEXT_WINDOW),
        max_tokens,
        supports_vision,
        streaming,
        tools,
    })
}

/// The harness child's environment: the host's, plus the connection, permission and memory
/// settings. The parent's environment is left alone. It holds the credential, so it must
/// never be logged as it is.
pub fn build_harness_env(
    request: &ProviderChatRequest,
    config: &HarnessConfig,
    dsh_home: &str,
    host_env: &Env,
) -> Env {
    let sandbox = resolve_harness_sandbox_mode(request).id();
    let mut env = host_env.clone();
    // Set below or not at all: a value inherited from outside must not choose for the person.
    env.remove("UBUME_DSH_REASONING_EFFORT");
    env.remove("UBUME_DSH_THINKING");
    let heap = format!("--max-old-space-size={HARNESS_HEAP_LIMIT_MIB}");
    let node_options = match host_env.get("NODE_OPTIONS").map(js::trim) {
        Some(existing) if !existing.is_empty() => format!("{existing} {heap}"),
        _ => heap,
    };
    let flag = |on: bool| if on { "1" } else { "0" };
    let approval = if sandbox == "danger-full-access" {
        "never"
    } else {
        "ask"
    };
    let pairs: [(&str, String); 15] = [
        ("NODE_OPTIONS", node_options),
        ("UBUME_DSH_MAX_RSS_BYTES", HARNESS_MAX_RSS_BYTES.to_string()),
        ("DSH_HOME", dsh_home.to_string()),
        ("DSH_TELEMETRY_DISABLED", "1".to_string()),
        ("DSH_PERMISSION_MODE", sandbox.to_string()),
        ("UBUME_DSH_PERMISSION_PRESET", sandbox.to_string()),
        ("UBUME_DSH_APPROVAL_POLICY", approval.to_string()),
        ("UBUME_DSH_BASE_URL", config.base_url.clone()),
        ("UBUME_DSH_API_KEY", config.api_key.clone()),
        ("UBUME_DSH_MODEL", config.model.clone()),
        (
            "UBUME_DSH_CONTEXT_WINDOW",
            config.context_window.to_string(),
        ),
        ("UBUME_DSH_MAX_TOKENS", config.max_tokens.to_string()),
        ("UBUME_DSH_STREAMING", flag(config.streaming).to_string()),
        ("UBUME_DSH_TOOLS", flag(config.tools).to_string()),
        ("UBUME_DSH_VISION", flag(config.supports_vision).to_string()),
    ];
    for (name, value) in pairs {
        env.set(name, &value);
    }
    // The Messages API agent checks saved thinking by how the model thinks, at Default too.
    if config.protocol.is_some() {
        env.set("UBUME_DSH_THINKING", config.thinking.id());
    }
    if let Some(effort) = &config.reasoning_effort {
        env.set("UBUME_DSH_REASONING_EFFORT", effort);
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_output_budget_scales_with_the_window_within_bounds() {
        assert_eq!(resolve_default_max_output_tokens(None), 8_192);
        assert_eq!(resolve_default_max_output_tokens(Some(0.0)), 8_192);
        assert_eq!(resolve_default_max_output_tokens(Some(-4.0)), 8_192);
        assert_eq!(resolve_default_max_output_tokens(Some(f64::NAN)), 8_192);
        assert_eq!(
            resolve_default_max_output_tokens(Some(f64::INFINITY)),
            8_192
        );
        assert_eq!(resolve_default_max_output_tokens(Some(2.0)), 1);
        assert_eq!(resolve_default_max_output_tokens(Some(131_072.0)), 32_768);
        assert_eq!(resolve_default_max_output_tokens(Some(40_000.0)), 10_000);
    }

    #[test]
    fn the_salt_is_fixed_for_the_process() {
        assert_eq!(secret_fingerprint("key"), secret_fingerprint("key"));
        assert_ne!(secret_fingerprint("key"), secret_fingerprint("other"));
    }
}
