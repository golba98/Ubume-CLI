//! The two development-only local model routes, each a Python worker with its own protocol.
//!
//! - Codexa Native (PyTorch) checks the identity of the checkpoint and tokenizer the worker
//!   loaded and streams each answer as ordered events.
//! - CuPy keeps a plain request/response bridge.
//!
//! Neither route offers agent tools, and both are only available on the development channel.
//! Each runtime owns its loaded worker; the reference keeps the same state at module level.

mod cupy;
pub(crate) mod js_json;
mod native;
mod sys;
mod worker;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use ubume_json::{Object, Tri, Value, json};

use self::cupy::CupyShared;
pub use self::cupy::{
    CUPY_GENERATION_TIMEOUT_MS, CUPY_READY_TIMEOUT_MS, CodexaCupyConfig, missing_cupy_paths,
    resolve_codexa_cupy_config,
};
use self::native::{NativeShared, discovery_unavailable, missing_native_paths};
use super::codexa_native_config::{CODEXA_MODELS, CodexaNativeConfig, exists};
pub use super::codexa_native_config::{
    default_codexa_native_model_root, resolve_codexa_native_config,
    resolve_codexa_native_config_value,
};
use super::types::{
    DiagnosticValue, Diagnostics, ModelDeployment, ProviderBackendKind, ProviderChatRequest,
    ProviderId, ProviderModel, ProviderModelCapabilities, ProviderModelDiscoveryResult,
    ProviderModelSource, ProviderRouteValidationRequest, ProviderRouteValidationResult,
    ProviderRuntime, RefreshModelsOptions, RouteReadiness,
};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::env::Env;
use crate::host::Host;
use crate::latch::Latch;
use crate::providers::types::SharedRunHandlers;
use crate::version::channel::is_local_dev_channel;
use crate::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};

/// The model a new Codexa Native route starts with: none, so a checkpoint is always chosen
/// explicitly.
pub const CODEXA_NATIVE_MODEL_ID: &str = "";
/// The protocol the PyTorch worker speaks; every line either way carries it.
pub const CODEXA_PROTOCOL: &str = "codexa-native-jsonl-v2";
/// The one model of the CuPy route.
pub const CODEXA_CUPY_MODEL_ID: &str = "codexa-250m-cupy";
/// The message a native worker is stopped with when no other reason is given.
pub const DEFAULT_UNLOAD_MESSAGE: &str = "Codexa Native unloaded.";

/// One message of the dialogue sent to the native worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeChatMessage {
    /// `user` or `assistant`.
    pub role: String,
    pub content: String,
}

/// The restored dialogue the native worker accepts, and how many messages were left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeHistory {
    pub messages: Vec<NativeChatMessage>,
    pub omitted: usize,
}

/// Keeps only complete turns, a user message answered by a non-blank assistant message;
/// requests that failed or went unanswered are counted as omitted instead.
pub fn native_complete_history(history: &[ConversationMessage]) -> NativeHistory {
    let mut messages = Vec::new();
    let mut omitted = 0;
    let mut index = 0;
    while index < history.len() {
        let user = &history[index];
        let assistant = history.get(index + 1);
        match assistant {
            Some(assistant)
                if user.role == ConversationMessageRole::User
                    && assistant.role == ConversationMessageRole::Assistant
                    && !ubume_text::js::trim(&user.content).is_empty()
                    && !ubume_text::js::trim(&assistant.content).is_empty() =>
            {
                messages.push(NativeChatMessage {
                    role: "user".to_string(),
                    content: user.content.clone(),
                });
                messages.push(NativeChatMessage {
                    role: "assistant".to_string(),
                    content: assistant.content.clone(),
                });
                index += 1;
            }
            _ => omitted += 1,
        }
        index += 1;
    }
    NativeHistory { messages, omitted }
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

/// The native checkpoints the configuration offers. Every known checkpoint is listed; one
/// that cannot run is marked unavailable with the reason, and none is chosen implicitly.
/// `runtime_loaded` says whether a worker is loaded now.
pub fn discover_codexa_native_models(
    host: &Host,
    config: &CodexaNativeConfig,
    env: &Env,
    runtime_loaded: bool,
) -> ProviderModelDiscoveryResult {
    if !is_local_dev_channel(env) {
        return discovery_unavailable(
            "Codexa Native is only available on ubume-dev.",
            ProviderId::CodexaNative,
        );
    }
    let missing = missing_native_paths(host, config);
    let runtime_error = config.configuration_error.clone().or_else(|| {
        (!missing.is_empty())
            .then(|| format!("Missing native runtime files: {}", missing.join(", ")))
    });
    let models: Vec<ProviderModel> = CODEXA_MODELS
        .iter()
        .map(|model| {
            let path = config.checkpoints.get(model.id);
            let reason = runtime_error.clone().or_else(|| match path {
                Some(path) if exists(host, path) => (!exists(host, &format!("{path}.sha256")))
                    .then(|| "Checkpoint checksum sidecar is missing.".to_string()),
                _ => Some("Checkpoint unavailable in local registry.".to_string()),
            });
            ProviderModel {
                mistral_execution_class: None,
                execution_verified: Some(false),
                provider_id: None,
                deployment: Some(ModelDeployment::Local),
                verified_at: None,
                available: Tri::Value(reason.is_none()),
                capabilities: Some(ProviderModelCapabilities {
                    chat: Some(true),
                    tools: Some(false),
                    vision: Some(false),
                    reasoning: Some(false),
                }),
                context_window: Tri::Value(2048),
                reasoning_control: None,
                id: model.id.to_string(),
                model_id: model.id.to_string(),
                label: model.label.to_string(),
                description: Some(reason.clone().unwrap_or_else(|| {
                    "Experimental local checkpoint; conversational quality is unqualified."
                        .to_string()
                })),
                default_reasoning_level: None,
                supported_reasoning_levels: None,
                source: Some(ProviderModelSource::Config),
                canonical_id: None,
                family: None,
                version: None,
                is_fallback: None,
                discovery_kind: None,
                effort_source: None,
                effort_verified: None,
                raw: Tri::Value(json!({
                    "context_length": 2048,
                    "max_output_tokens": 128,
                    "supportsStreaming": true,
                    "supportsToolCalls": false,
                    "supportsSystemPrompt": true,
                    "supportsVision": false,
                    "unavailableReason": reason.map_or(Value::Null, Value::String),
                })),
            }
        })
        .collect();
    let ready = models
        .iter()
        .any(|model| model.available == Tri::Value(true));
    ProviderModelDiscoveryResult {
        complete: None,
        status: if ready {
            RouteReadiness::Ready
        } else {
            RouteReadiness::NotConfigured
        },
        provider_id: ProviderId::CodexaNative,
        backend_kind: ProviderBackendKind::CodexaNativePytorch,
        models,
        message: runtime_error,
        diagnostics: Some(Diagnostics::from([
            ("modelRoot".to_string(), text(&config.model_root)),
            ("registry".to_string(), text(&config.registry)),
            ("device".to_string(), text(config.device.id())),
            (
                "runtime".to_string(),
                text(if runtime_loaded {
                    "loaded"
                } else {
                    "not-loaded"
                }),
            ),
        ])),
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

/// The CuPy route's one model when its files are present. `runtime_loaded` says whether a
/// worker is loaded now.
pub fn discover_codexa_cupy_models(
    host: &Host,
    config: &CodexaCupyConfig,
    env: &Env,
    runtime_loaded: bool,
) -> ProviderModelDiscoveryResult {
    if !is_local_dev_channel(env) {
        return discovery_unavailable(
            "CuPy is only available on ubume-dev.",
            ProviderId::CodexaCupy,
        );
    }
    if let Some((message, missing)) = cupy::missing_report(host, config) {
        let mut result = discovery_unavailable(&message, ProviderId::CodexaCupy);
        result.diagnostics = Some(Diagnostics::from([
            ("modelRoot".to_string(), text(&config.model_root)),
            ("missingPaths".to_string(), text(&missing)),
        ]));
        return result;
    }
    let model = ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: None,
        id: CODEXA_CUPY_MODEL_ID.to_string(),
        model_id: CODEXA_CUPY_MODEL_ID.to_string(),
        label: "CuPy 250M".to_string(),
        description: Some("NumPy model with CuPy/CUDA inference.".to_string()),
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: Some(ProviderModelSource::Config),
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: Tri::Value(json!({
            "context_length": 128,
            "supportsStreaming": false,
            "supportsToolCalls": false,
            "supportsSystemPrompt": true,
            "supportsVision": false,
        })),
    };
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::Ready,
        provider_id: ProviderId::CodexaCupy,
        backend_kind: ProviderBackendKind::CodexaCupy,
        models: vec![model],
        message: None,
        diagnostics: Some(Diagnostics::from([
            ("modelRoot".to_string(), text(&config.model_root)),
            ("checkpoint".to_string(), text(&config.checkpoint)),
            ("tokenizer".to_string(), text(&config.tokenizer)),
            ("device".to_string(), text(&config.device)),
            (
                "runtime".to_string(),
                text(if runtime_loaded {
                    "loaded"
                } else {
                    "not-loaded"
                }),
            ),
        ])),
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

// ─── Codexa Native ───────────────────────────────────────────────────────────────────────

/// The PyTorch route. It loads one worker at a time, for the checkpoint the last run asked
/// for, and keeps it loaded between runs.
pub struct CodexaNativeRuntime {
    shared: Arc<NativeShared>,
}

impl CodexaNativeRuntime {
    /// A runtime for `host`, stamping diagnostics with `clock`. No worker starts until a run.
    pub fn new(host: Host, clock: Arc<dyn Clock>) -> CodexaNativeRuntime {
        CodexaNativeRuntime {
            shared: Arc::new(NativeShared::new(host, clock)),
        }
    }

    /// Replaces the settings discovery uses; loading and unloading stay with the runs.
    pub fn set_codexa_native_config(&self, options: Option<Object>) {
        self.shared.set_configured_options(options);
    }

    /// Stops the loaded worker, failing its pending request with `message`, and returns the
    /// latch that is set once it has closed (at once when none is loaded and none is
    /// stopping). `None` uses [`DEFAULT_UNLOAD_MESSAGE`].
    pub fn unload(&self, message: Option<&str>) -> Latch {
        self.shared
            .unload(message.unwrap_or(DEFAULT_UNLOAD_MESSAGE), None)
    }

    /// Whether a worker is loaded.
    pub fn loaded(&self) -> bool {
        self.shared.loaded()
    }

    /// Asks the loaded worker to end without waiting, as the reference does when the app
    /// exits. Dropping the runtime does the same.
    pub fn terminate(&self) {
        self.shared.terminate();
    }

    /// The checkpoints the saved settings offer, as listed in pickers.
    pub fn discover(&self) -> ProviderModelDiscoveryResult {
        let host = &self.shared.host;
        let options = self.shared.configured_options().map(Value::Object);
        let config = resolve_codexa_native_config_value(host, &host.env, options.as_ref());
        discover_codexa_native_models(host, &config, &host.env, self.shared.loaded())
    }
}

impl Drop for CodexaNativeRuntime {
    fn drop(&mut self) {
        self.shared.terminate();
    }
}

impl ProviderRuntime for CodexaNativeRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::CodexaNative
    }

    fn label(&self) -> String {
        "Codexa Native".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("Codexa Native".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::CodexaNativePytorch
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Local experimental Codexa 934M checkpoints; conversation only, no tools.".to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some("Configure the local Codexa model registry.".to_string())
    }

    fn launch_available(&self) -> bool {
        false
    }

    fn is_route_configured(&self) -> Option<bool> {
        Some(
            is_local_dev_channel(&self.shared.host.env)
                && self.discover().status == RouteReadiness::Ready,
        )
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        let host = &self.shared.host;
        let options = request
            .provider_config
            .as_ref()
            .and_then(|config| config.codexa_native.clone())
            .map(Value::Object);
        let config = resolve_codexa_native_config_value(host, &host.env, options.as_ref());
        let discovery = discover_codexa_native_models(host, &config, &host.env, self.loaded());
        let selected = discovery
            .models
            .iter()
            .find(|model| model.model_id == request.route.model_id);
        let available = selected.is_some_and(|model| model.available == Tri::Value(true));
        Some(Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: if available {
                RouteReadiness::Ready
            } else {
                RouteReadiness::NotConfigured
            },
            provider_id: ProviderId::CodexaNative,
            backend_kind: ProviderBackendKind::CodexaNativePytorch,
            message: (!available).then(|| {
                selected
                    .and_then(|model| model.description.clone())
                    .filter(|description| !description.is_empty())
                    .unwrap_or_else(|| "Select a Codexa 934M variant explicitly.".to_string())
            }),
            diagnostics: None,
        }))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.discover()
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        self.set_codexa_native_config(
            options
                .provider_config
                .as_ref()
                .and_then(|config| config.codexa_native.clone()),
        );
        Some(Ok(self.discover()))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        Some(native::run(&self.shared, request, handlers))
    }
}

// ─── CuPy ────────────────────────────────────────────────────────────────────────────────

/// The CuPy route. Its paths come from the environment only.
pub struct CodexaCupyRuntime {
    shared: Arc<CupyShared>,
}

impl CodexaCupyRuntime {
    /// A runtime for `host`, naming requests with `clock`'s time. No worker starts until a
    /// run.
    pub fn new(host: Host, clock: Arc<dyn Clock>) -> CodexaCupyRuntime {
        CodexaCupyRuntime::with_timeouts(
            host,
            clock,
            CUPY_READY_TIMEOUT_MS,
            CUPY_GENERATION_TIMEOUT_MS,
        )
    }

    /// [`CodexaCupyRuntime::new`] with another limit on loading, for tests.
    pub fn with_ready_timeout(
        host: Host,
        clock: Arc<dyn Clock>,
        ready_timeout_ms: f64,
    ) -> CodexaCupyRuntime {
        CodexaCupyRuntime::with_timeouts(host, clock, ready_timeout_ms, CUPY_GENERATION_TIMEOUT_MS)
    }

    /// [`CodexaCupyRuntime::new`] with other limits on loading and on each answer, for tests.
    pub fn with_timeouts(
        host: Host,
        clock: Arc<dyn Clock>,
        ready_timeout_ms: f64,
        generation_timeout_ms: f64,
    ) -> CodexaCupyRuntime {
        CodexaCupyRuntime {
            shared: Arc::new(CupyShared::new(
                host,
                clock,
                ready_timeout_ms,
                generation_timeout_ms,
            )),
        }
    }

    /// Stops the loaded worker, failing its pending requests with `message`.
    pub fn stop(&self, message: &str) {
        self.shared.stop_bridge(message);
    }

    /// Whether a worker is loaded.
    pub fn loaded(&self) -> bool {
        self.shared.loaded()
    }

    /// The CuPy model, if its files are present.
    pub fn discover(&self) -> ProviderModelDiscoveryResult {
        let host = &self.shared.host;
        let config = resolve_codexa_cupy_config(host, &host.env);
        discover_codexa_cupy_models(host, &config, &host.env, self.shared.loaded())
    }
}

impl Drop for CodexaCupyRuntime {
    fn drop(&mut self) {
        self.shared.stop_bridge("CuPy process stopped.");
    }
}

impl ProviderRuntime for CodexaCupyRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::CodexaCupy
    }

    fn label(&self) -> String {
        "CuPy".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("CuPy".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::CodexaCupy
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Runs the NumPy checkpoint through CuPy/CUDA.".to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some("CuPy model files are unavailable.".to_string())
    }

    fn launch_available(&self) -> bool {
        false
    }

    fn is_route_configured(&self) -> Option<bool> {
        Some(
            is_local_dev_channel(&self.shared.host.env)
                && self.discover().status == RouteReadiness::Ready,
        )
    }

    fn validate_route(
        &self,
        _request: &ProviderRouteValidationRequest,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        let discovery = self.discover();
        Some(Ok(ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: discovery.status,
            provider_id: ProviderId::CodexaCupy,
            backend_kind: discovery.backend_kind,
            message: discovery.message,
            diagnostics: discovery.diagnostics,
        }))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.discover()
    }

    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some(Ok(self.discover()))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        Some(cupy::run(&self.shared, &request, handlers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
        ConversationMessage {
            generation_metadata: None,
            role,
            content: content.to_string(),
            activity_summary: None,
            submitted_content: None,
            turn_id: None,
            created_at: None,
        }
    }

    #[test]
    fn failed_unanswered_turns_do_not_poison_the_next_native_prompt() {
        use ConversationMessageRole::{Assistant, User};
        let result = native_complete_history(&[
            message(User, "unanswered"),
            message(User, "question"),
            message(Assistant, "raw answer  "),
            message(User, "empty response"),
            message(Assistant, ""),
        ]);
        assert_eq!(result.omitted, 3);
        assert_eq!(
            result.messages,
            [
                NativeChatMessage {
                    role: "user".into(),
                    content: "question".into()
                },
                NativeChatMessage {
                    role: "assistant".into(),
                    content: "raw answer  ".into()
                },
            ]
        );
    }
}
