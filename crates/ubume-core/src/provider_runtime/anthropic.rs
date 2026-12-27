//! Anthropic execution through authenticated Claude Code or the direct API. Owns the
//! adaptation of Claude Code's events and its bounded compatibility retries; the run control
//! tracks subprocess teardown separately from response delivery.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

pub use super::claude_code_discovery::parse_claude_auth_status;
pub use super::claude_stream::{ClaudeToolParser, StreamJsonDelta, try_parse_stream_json_delta};

use super::anthropic_discovery::{
    anthropic_adaptive_thinking, anthropic_api_base, anthropic_output_limit, fetch_anthropic_models,
};
use super::claude_code_discovery::{
    ClaudeCodeCapabilityDiscovery, ClaudeCodeModelSource, DiscoverClaudeCodeOptions,
    claude_code_models_to_provider_models, claude_settings_forced_effort,
    discover_claude_code_capabilities, find_claude_model, find_claude_model_index,
    has_whitespace_or_control,
};
use super::claude_permissions::{
    ClaudeApprovalBridge, ClaudeApprovalBridgeOptions, ClaudePermissionModeResolution, WriteLine,
    resolve_claude_permission_mode,
};
use super::claude_stream::{ClaudeApprovals, ClaudeStreamParser, ClaudeStreamParserOptions};
use super::execution::{ExecutionClock, ExecutionRunner, ProviderExecution};
use super::failures::pattern::JsRegex;
use super::failures::{
    ProviderFailure, ProviderFailureKind, ProviderRequestError, api_request_error,
    classify_provider_failure, failure_from_error, retry_after_delay,
};
use super::models::anthropic_fallback_models;
use super::native_continuation::{
    completed_native_session, is_missing_native_session, native_continuation,
};
use super::registry::reasoning_notice;
use super::types::{
    ApprovalSurface, DiagnosticValue, Diagnostics, InventoryFreshness, ModelRefreshState,
    ProviderBackendKind, ProviderChatRequest, ProviderId, ProviderModel,
    ProviderModelDiscoveryResult, ProviderRoute, ProviderRouteValidationRequest,
    ProviderRouteValidationResult, ProviderRuntime, ReasoningControl, RefreshModelsOptions,
    RouteReadiness, RunIntent,
};
use crate::cancel::CancelToken;
use crate::clock::{Clock, SystemClock};
use crate::config::settings::format_reasoning_label;
use crate::env::Platform;
use crate::executables::executable_resolver::{
    build_claude_spawn_spec, default_run_command, reset_claude_executable_cache_for_tests,
};
use crate::external_sessions::types::ExternalSessionSource;
use crate::host::Host;
use crate::http::{HttpClient, Request, SystemHttp};
use crate::latch::Latch;
use crate::models::model_catalog::{ModelCatalog, ModelStamp};
use crate::models::reasoning_control::{KnownReasoning, ReasoningTool, reconcile_reasoning};
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, RunningCommand, StdinHandle,
    run_command,
};
use crate::provider_launcher::types::{ProviderInteractionMode, ProviderWorkspaceOverride};
use crate::providers::run_control::RunControl;
use crate::providers::types::{BackendProgressUpdate, ProviderEvent, SharedRunHandlers};
use crate::session::conversation::format_conversation_history;
use crate::session::types::RunProgressSource;
use crate::time::Zone;
use crate::usage::normalize::build_usage_scope_key;
use crate::usage::observed_rate_limits::{
    ObservedRateLimitStore, parse_anthropic_rate_limit_headers,
};

const ANTHROPIC_VERSION: &str = "2023-06-01";
/// The most one chat answer may take, thinking included, and no more than the model can write.
/// A reply this long still arrives in one piece within the deadline.
const ANTHROPIC_MAX_TOKENS: u64 = 16_000;
/// The limit for a model whose own limit is not known; every current model can write this much.
const ANTHROPIC_UNKNOWN_MODEL_MAX_TOKENS: u64 = 8_192;
/// Default deadline for one direct Messages API request, covering connection, response
/// headers and the full body. Override with `providers.anthropic.apiTimeoutMs`. A request
/// that exceeds it fails as a network timeout and is never retried automatically, since a
/// retried POST could repeat a paid generation.
pub const ANTHROPIC_API_TIMEOUT_MS: f64 = 600_000.0;
const ANTHROPIC_ROUTE_VALIDATION_TIMEOUT_MS: f64 = 15_000.0;
/// The notice shown while only the fallback aliases are known.
pub const DISCOVERY_FAILURE_MESSAGE: &str =
    "Claude Code model version discovery failed; using fallback aliases with unknown versions.";
/// What to do when neither Claude Code nor an API key is set up.
pub const ANTHROPIC_ROUTE_SETUP_MESSAGE: &str = "Anthropic/Claude is not configured for in-Ubume routing.\nSign in with Claude Code or set ANTHROPIC_API_KEY.";

/// Runs one command to completion for discovery and validation.
pub type ClaudeCommandRunner =
    Arc<dyn Fn(CommandSpec) -> Result<CommandResult, String> + Send + Sync>;

/// One started Claude Code process, or a stand-in for one in tests.
pub trait ClaudeProcess: Send + Sync {
    /// Blocks until the result is reported. May be called more than once.
    fn wait(&self) -> CommandResult;
    /// Set once the process has been torn down.
    fn stopped(&self) -> Latch;
    /// Stops the process; its result becomes `canceled`.
    fn cancel(&self);
    /// The process's standard input; a closed handle when it has none.
    fn stdin(&self) -> StdinHandle {
        StdinHandle::default()
    }
}

impl ClaudeProcess for RunningCommand {
    fn wait(&self) -> CommandResult {
        RunningCommand::wait(self)
    }

    fn stopped(&self) -> Latch {
        RunningCommand::stopped(self)
    }

    fn cancel(&self) {
        RunningCommand::cancel(self);
    }

    fn stdin(&self) -> StdinHandle {
        RunningCommand::stdin(self)
    }
}

/// Starts one Claude Code process with the given output handlers.
pub type ClaudeLauncher = Arc<
    dyn Fn(CommandSpec, CommandStreamHandlers) -> Result<Box<dyn ClaudeProcess>, String>
        + Send
        + Sync,
>;

/// Runs the local agent harness for the API's agent mode: the request, its handlers and the
/// token that cancels it; the final answer or an error message.
pub type LocalHarnessRunner = Arc<
    dyn Fn(ProviderChatRequest, SharedRunHandlers, CancelToken) -> Result<String, String>
        + Send
        + Sync,
>;

/// The message an API agent-mode run fails with when no local harness was supplied.
pub const LOCAL_HARNESS_UNAVAILABLE_MESSAGE: &str = "The local harness runtime is unavailable.";

/// Files discovery reads instead of the machine's own, for hermetic tests.
#[derive(Debug, Clone, Default)]
pub struct ClaudeDiscoveryPaths {
    /// Files searched for model ids instead of the installed executable.
    pub metadata_paths: Option<Vec<String>>,
    /// The managed settings file to read instead of the system one.
    pub managed_settings_path: Option<String>,
}

/// What an [`AnthropicRuntime`] works with. Everything but the host has a real default.
pub struct AnthropicRuntimeOptions {
    pub host: Host,
    /// The model catalog a rejected effort is withdrawn from.
    pub catalog: Option<ModelCatalog>,
    /// Where observed API rate limits are kept for `/usage`.
    pub rate_limits: Option<ObservedRateLimitStore>,
    pub http: Option<Arc<dyn HttpClient>>,
    /// Stamps tool activity, discovery dates and rate-limit observations.
    pub clock: Option<Arc<dyn Clock>>,
    /// The zone `Retry-After` dates are read in.
    pub zone: Zone,
    /// The quiet-provider and deadline timers of Claude Code runs.
    pub execution_clock: Option<Arc<dyn ExecutionClock>>,
    /// Starts Claude Code for a run.
    pub launcher: Option<ClaudeLauncher>,
    /// Runs discovery and validation commands.
    pub command_runner: Option<ClaudeCommandRunner>,
    /// Runs the API's agent mode.
    pub local_harness: Option<LocalHarnessRunner>,
    pub discovery_paths: ClaudeDiscoveryPaths,
}

impl AnthropicRuntimeOptions {
    /// Real defaults for `host`.
    pub fn new(host: Host) -> AnthropicRuntimeOptions {
        AnthropicRuntimeOptions {
            host,
            catalog: None,
            rate_limits: None,
            http: None,
            clock: None,
            zone: Zone::Local,
            execution_clock: None,
            launcher: None,
            command_runner: None,
            local_harness: None,
            discovery_paths: ClaudeDiscoveryPaths::default(),
        }
    }
}

/// Hands out model identities, never reused, standing in for the reference's object identity:
/// a model in the active list keeps its identity until it is replaced or amended.
static NEXT_MODEL_IDENTITY: AtomicU64 = AtomicU64::new(1);

fn fresh_identities(count: usize) -> Vec<u64> {
    (0..count)
        .map(|_| NEXT_MODEL_IDENTITY.fetch_add(1, Ordering::Relaxed))
        .collect()
}

/// The fallback aliases are one fixed list, so their identities never change.
static FALLBACK_IDENTITIES: LazyLock<Vec<u64>> =
    LazyLock::new(|| fresh_identities(anthropic_fallback_models().len()));

/// What the runtime has learned about the route in this process.
struct RouteState {
    claude_code_validated: bool,
    anthropic_api_validated: bool,
    resolved_claude_executable: String,
    discovered: Option<Vec<ProviderModel>>,
    /// The identity of each model in `discovered`, so late evidence about a model that was
    /// replaced or amended since cannot change its successor.
    identities: Vec<u64>,
    capability_discovery: Option<ClaudeCodeCapabilityDiscovery>,
}

impl RouteState {
    fn new(models: Option<Vec<ProviderModel>>) -> RouteState {
        let identities = fresh_identities(models.as_ref().map_or(0, Vec::len));
        RouteState {
            claude_code_validated: false,
            anthropic_api_validated: false,
            resolved_claude_executable: "claude".to_string(),
            discovered: models,
            identities,
            capability_discovery: None,
        }
    }

    fn set_discovered(&mut self, models: Vec<ProviderModel>) {
        self.identities = fresh_identities(models.len());
        self.discovered = Some(models);
    }

    fn active_models(&self) -> Vec<ProviderModel> {
        self.discovered
            .clone()
            .unwrap_or_else(anthropic_fallback_models)
    }

    /// The identity of each model [`active_models`](Self::active_models) returns.
    fn active_identities(&self) -> Vec<u64> {
        match self.discovered {
            Some(_) => self.identities.clone(),
            None => FALLBACK_IDENTITIES.clone(),
        }
    }

    fn diagnostic(&self, key: &str) -> Option<&DiagnosticValue> {
        self.capability_discovery
            .as_ref()
            .and_then(|discovery| discovery.diagnostics.as_ref())
            .and_then(|diagnostics| diagnostics.get(key))
    }

    fn backend_kind(&self, host: &Host) -> ProviderBackendKind {
        if self.claude_code_validated {
            ProviderBackendKind::ClaudeCodeAuth
        } else if anthropic_api_key(host).is_some() {
            ProviderBackendKind::AnthropicApiKey
        } else {
            ProviderBackendKind::ClaudeCodeAuth
        }
    }
}

struct RuntimeInner {
    host: Host,
    catalog: Option<ModelCatalog>,
    rate_limits: ObservedRateLimitStore,
    http: Arc<dyn HttpClient>,
    clock: Arc<dyn Clock>,
    zone: Zone,
    execution_clock: Option<Arc<dyn ExecutionClock>>,
    launcher: ClaudeLauncher,
    command_runner: Option<ClaudeCommandRunner>,
    local_harness: Option<LocalHarnessRunner>,
    discovery_paths: ClaudeDiscoveryPaths,
    state: Mutex<RouteState>,
}

/// The Anthropic provider: Claude Code when it is signed in, else the Messages API with an
/// API key. Clones share one runtime and its route state.
#[derive(Clone)]
pub struct AnthropicRuntime {
    inner: Arc<RuntimeInner>,
}

fn anthropic_api_key(host: &Host) -> Option<String> {
    host.env
        .get_trimmed("ANTHROPIC_API_KEY")
        .map(str::to_string)
}

fn config_api_key(config: Option<&ProviderWorkspaceOverride>) -> Option<&str> {
    config
        .and_then(|config| config.api_key.as_deref())
        .filter(|key| !key.is_empty())
}

fn progress(id: &str, source: RunProgressSource, text: impl Into<String>) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate {
        id: id.to_string(),
        source,
        text: text.into(),
    })
}

fn error_event(
    message: String,
    raw_output: Option<String>,
    failure: Option<ProviderFailure>,
) -> ProviderEvent {
    ProviderEvent::Error {
        message,
        raw_output,
        failure: failure.map(Box::new),
    }
}

/// Preserves the native Claude model name passed to the tool: it accepts both short aliases
/// (`sonnet`, `opus`, `haiku`) and versioned ids.
pub fn map_model_id_to_claude_arg(model_id: &str) -> &str {
    model_id
}

/// A requested effort, trimmed; `None` when there is no preference.
pub fn map_reasoning_to_effort(reasoning: Option<&str>) -> Option<String> {
    reasoning
        .map(js::trim)
        .filter(|effort| !effort.is_empty())
        .map(str::to_string)
}

fn claude_prompt_text(request: &ProviderChatRequest) -> String {
    match &request.conversation_history {
        Some(history)
            if !history.is_empty()
                && native_continuation(request, ExternalSessionSource::Claude).is_none() =>
        {
            format!(
                "Previous conversation:\n{}\n\nCurrent request:\n{}",
                format_conversation_history(history),
                request.prompt
            )
        }
        _ => request.prompt.clone(),
    }
}

/// The stream-json input message carrying the user prompt when host approvals are active.
pub fn build_claude_stdin_prompt(request: &ProviderChatRequest) -> String {
    let mut message = Object::new();
    message.insert("role".into(), Value::String("user".into()));
    message.insert("content".into(), Value::String(claude_prompt_text(request)));
    let mut record = Object::new();
    record.insert("type".into(), Value::String("user".into()));
    record.insert("message".into(), Value::Object(message));
    format!("{}\n", ubume_json::stringify(&Value::Object(record)))
}

/// `args` with `--verbose` added after the print flag when print mode uses stream-json
/// output, which requires it.
pub fn ensure_claude_stream_json_verbose(args: Vec<String>) -> Vec<String> {
    let uses_stream_json = args
        .iter()
        .position(|arg| arg == "--output-format")
        .is_some_and(|index| {
            args.get(index + 1)
                .is_some_and(|value| value == "stream-json")
        });
    let print_index = args.iter().position(|arg| arg == "-p" || arg == "--print");
    match print_index {
        Some(index) if uses_stream_json && !args.iter().any(|arg| arg == "--verbose") => {
            let mut next = args;
            next.insert(index + 1, "--verbose".to_string());
            next
        }
        _ => args,
    }
}

/// The direct API's deadline: a configured `apiTimeoutMs` that is a whole number of
/// milliseconds a timer accepts, else [`ANTHROPIC_API_TIMEOUT_MS`].
pub fn anthropic_api_timeout_ms(provider_config: Option<&ProviderWorkspaceOverride>) -> f64 {
    match provider_config.and_then(|config| config.api_timeout_ms) {
        Some(configured)
            if configured.is_finite()
                && configured.fract() == 0.0
                && configured.abs() <= 9_007_199_254_740_991.0
                && configured > 0.0
                && configured <= 2_147_483_647.0 =>
        {
            configured
        }
        _ => ANTHROPIC_API_TIMEOUT_MS,
    }
}

static STREAM_JSON_REQUIRES_VERBOSE: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new("stream-json requires --verbose", true));
static INVALID_EFFORT: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"(?:invalid|unsupported|unknown) (?:value[^\n]*for[^\n]*)?(?:effort|[^\n]*--effort)|effort[^\n]{0,100}(?:not supported|unsupported|invalid|valid (?:values|efforts)|allowed (?:values|efforts))",
        true,
    )
});

fn is_stream_json_requires_verbose_error(result: &CommandResult) -> bool {
    result.status == CommandStatus::Failed && STREAM_JSON_REQUIRES_VERBOSE.is_match(&result.stderr)
}

/// Only explicit process validation errors are evidence about effort; model or tool text
/// never is.
fn is_invalid_effort_error(result: &CommandResult) -> bool {
    result.status == CommandStatus::Failed && INVALID_EFFORT.is_match(&result.stderr)
}

/// The command line for diagnostics, with the prompt argument replaced by its length.
pub fn format_claude_command_diagnostic(executable: &str, args: &[String], prompt: &str) -> String {
    let mut items = vec![Value::String(executable.to_string())];
    items.extend(args.iter().map(|arg| {
        Value::String(if !prompt.is_empty() && arg == prompt {
            format!("<prompt redacted: {} chars>", js::utf16_len(prompt))
        } else {
            arg.clone()
        })
    }));
    format!(
        "Claude Code command args: {}",
        ubume_json::stringify(&Value::Array(items))
    )
}

/// Whether [`disable_effort`] makes a new model from `model`: only the matching model, and only
/// when it lists its efforts.
fn disabled_effort_changes(model: &ProviderModel, matching_id: Option<&str>) -> bool {
    model.supported_reasoning_levels.is_some() && Some(model.model_id.as_str()) == matching_id
}

/// Withdraws `effort` from one model for the rest of the session.
fn disable_effort(model: &ProviderModel, matching_id: Option<&str>, effort: &str) -> ProviderModel {
    let Some(levels) = model
        .supported_reasoning_levels
        .as_ref()
        .filter(|_| disabled_effort_changes(model, matching_id))
    else {
        return model.clone();
    };
    let levels: Vec<_> = levels
        .iter()
        .filter(|level| level.id != effort)
        .cloned()
        .collect();
    // A model without a default keeps none.
    let preferred = model.default_reasoning_level.as_ref().and_then(|default| {
        levels
            .iter()
            .find(|level| level.id == *default)
            .or_else(|| levels.first())
            .map(|level| level.id.clone())
    });
    let reasoning_control = match &model.reasoning_control {
        Some(ReasoningControl::Levels { transport, .. }) => Some(ReasoningControl::Levels {
            levels: levels.clone(),
            r#default: preferred.clone().unwrap_or_default(),
            transport: *transport,
        }),
        other => other.clone(),
    };
    ProviderModel {
        description: Some(format!(
            "{} - {effort} disabled after Claude Code rejection this session",
            model.description.as_deref().unwrap_or(&model.label)
        )),
        supported_reasoning_levels: Some(levels),
        default_reasoning_level: preferred,
        reasoning_control,
        ..model.clone()
    }
}

/// The copies of the request's model descriptor a rejected effort may change, as they were when
/// the run started: the active list's model when it was the descriptor, and the catalog's copy
/// of the descriptor. A list or catalog replaced since then is left alone.
#[derive(Debug, Clone, Copy)]
struct EffortTargets {
    /// The identity of the active list's model, when it was the descriptor.
    active: Option<u64>,
    catalog: Option<ModelStamp>,
}

/// What [`AnthropicRuntime::validate_anthropic_route`] probes with.
#[derive(Clone, Default)]
pub struct ValidateAnthropicRouteOptions {
    pub cwd: String,
    /// Runs each probe; the runtime's runner when absent.
    pub command_runner: Option<ClaudeCommandRunner>,
    /// Limit per probe; 15 seconds when absent.
    pub timeout_ms: Option<f64>,
    pub configured_path: Option<String>,
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

fn text_or_null(value: Option<&str>) -> DiagnosticValue {
    value.map_or(DiagnosticValue::Null, text)
}

impl AnthropicRuntime {
    /// A runtime with nothing validated or discovered.
    pub fn new(options: AnthropicRuntimeOptions) -> AnthropicRuntime {
        let host = options.host;
        let launcher = options.launcher.unwrap_or_else(|| {
            let launch_host = host.clone();
            Arc::new(move |spec, handlers| {
                run_command(spec, handlers, &launch_host)
                    .map(|running| Box::new(running) as Box<dyn ClaudeProcess>)
            })
        });
        AnthropicRuntime {
            inner: Arc::new(RuntimeInner {
                catalog: options.catalog,
                rate_limits: options.rate_limits.unwrap_or_default(),
                http: options.http.unwrap_or_else(|| Arc::new(SystemHttp)),
                clock: options.clock.unwrap_or_else(|| Arc::new(SystemClock)),
                zone: options.zone,
                execution_clock: options.execution_clock,
                launcher,
                command_runner: options.command_runner,
                local_harness: options.local_harness,
                discovery_paths: options.discovery_paths,
                state: Mutex::new(RouteState::new(None)),
                host,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, RouteState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The observed API rate limits this runtime records.
    pub fn rate_limits(&self) -> &ObservedRateLimitStore {
        &self.inner.rate_limits
    }

    /// Forgets everything validated and discovered, optionally starting from `models`, and
    /// clears the cached Claude Code executable. For isolated tests. The new list replaces the
    /// old one, so a run that started before the reset cannot amend it.
    pub fn reset_for_tests(&self, models: Option<Vec<ProviderModel>>) {
        *self.state() = RouteState::new(models);
        reset_claude_executable_cache_for_tests();
    }

    /// Whether Claude Code is signed in, an API key is set, or the API was verified.
    pub fn is_anthropic_route_configured(&self) -> bool {
        let state = self.state();
        anthropic_api_key(&self.inner.host).is_some()
            || state.claude_code_validated
            || state.anthropic_api_validated
    }

    /// The models in use: the discovered list, else the fallback aliases.
    pub fn active_models(&self) -> Vec<ProviderModel> {
        self.state().active_models()
    }

    /// The last Claude Code capability discovery.
    pub fn capability_discovery(&self) -> Option<ClaudeCodeCapabilityDiscovery> {
        self.state().capability_discovery.clone()
    }

    /// The executable the last validation resolved.
    pub fn resolved_claude_executable(&self) -> String {
        self.state().resolved_claude_executable.clone()
    }

    /// True when this run can answer Claude's permission prompts in the app: a person can
    /// answer and the tool did not report lacking stream-json input or host prompts.
    pub fn claude_uses_host_approvals(&self, request: &ProviderChatRequest) -> bool {
        request.approval_surface == Some(ApprovalSurface::Interactive)
            && self.state().diagnostic("hostApprovalsSupported")
                != Some(&DiagnosticValue::Bool(false))
    }

    /// Claude's own permission mode for this run, honoring the tool's advertised choices.
    pub fn claude_permission_mode_for(
        &self,
        request: &ProviderChatRequest,
    ) -> ClaudePermissionModeResolution {
        let modes = match self.state().diagnostic("permissionModes") {
            Some(DiagnosticValue::Text(modes)) => {
                Some(modes.split(',').map(str::to_string).collect::<Vec<_>>())
            }
            _ => None,
        };
        resolve_claude_permission_mode(
            request.runtime.mode.id(),
            request.run_intent,
            modes.as_deref(),
        )
    }

    /// The level the run is started with: the chosen one, or the next lower one the model
    /// offers. `None` leaves it to Claude Code.
    fn claude_code_effort(&self, request: &ProviderChatRequest) -> Option<String> {
        let models = match &request.model_descriptor {
            Some(descriptor) => vec![descriptor.clone()],
            None => self.active_models(),
        };
        let picked = map_reasoning_to_effort(request.route.reasoning.as_deref())?;
        let model = find_claude_model(&request.route.model_id, &models);
        Some(KnownReasoning::from(model).settle(ReasoningTool::ClaudeCode, &picked))
            .filter(|level| !level.is_empty())
    }

    /// `value` when it can be one argument of the Claude command line and not an option.
    fn assert_safe_claude_cli_arg(value: &str, label: &str) -> Result<String, String> {
        if value.is_empty() || value.starts_with('-') || has_whitespace_or_control(value) {
            return Err(format!("Invalid Claude {label} argument."));
        }
        Ok(value.to_string())
    }

    fn build_claude_code_base_args(
        &self,
        request: &ProviderChatRequest,
        host_approvals: bool,
    ) -> Result<Vec<String>, String> {
        let model_id = request.route.model_id.as_str();
        let model_arg = if model_id.is_empty() {
            None
        } else {
            Some(Self::assert_safe_claude_cli_arg(
                map_model_id_to_claude_arg(model_id),
                "model",
            )?)
        };
        let effort_arg = self
            .claude_code_effort(request)
            .map(|effort| Self::assert_safe_claude_cli_arg(&effort, "effort"))
            .transpose()?;
        let mut args = Vec::new();
        if let Some(session) = native_continuation(request, ExternalSessionSource::Claude) {
            args.extend(["--resume".to_string(), session.session_id]);
        }
        if let Some(model) = model_arg {
            args.extend(["--model".to_string(), model]);
        }
        if let Some(effort) = effort_arg {
            // Only `--settings` is applied above the settings files.
            if claude_settings_forced_effort(&self.inner.host, &request.workspace_root).is_some() {
                let mut env = Object::new();
                env.insert(
                    "CLAUDE_CODE_EFFORT_LEVEL".into(),
                    Value::String(effort.clone()),
                );
                let mut settings = Object::new();
                settings.insert("env".into(), Value::Object(env));
                args.extend([
                    "--settings".to_string(),
                    ubume_json::stringify(&Value::Object(settings)),
                ]);
            }
            args.extend(["--effort".to_string(), effort]);
        }
        args.extend([
            "--permission-mode".to_string(),
            self.claude_permission_mode_for(request)
                .mode
                .id()
                .to_string(),
        ]);
        // Host approvals route prompts to the app over standard input; without anyone to
        // answer, say so explicitly so Claude denies (and tells the model) instead of waiting.
        if host_approvals {
            args.extend(["--permission-prompt-tool".to_string(), "stdio".to_string()]);
        } else if self.state().diagnostic("permissionPromptsSupported")
            == Some(&DiagnosticValue::Bool(true))
        {
            args.extend(["--permission-prompts".to_string(), "none".to_string()]);
        }
        if !host_approvals {
            // The prompt follows `--`, so text that begins with a dash is never an option.
            args.extend(["--".to_string(), claude_prompt_text(request)]);
        }
        Ok(args)
    }

    /// The streaming command line: prompt or history, model, effort and permissions. An
    /// effort the model does not offer is left out.
    pub fn build_claude_code_args(
        &self,
        request: &ProviderChatRequest,
    ) -> Result<Vec<String>, String> {
        let host_approvals = self.claude_uses_host_approvals(request);
        let mut args = vec!["-p".to_string()];
        if host_approvals {
            args.extend(["--input-format".to_string(), "stream-json".to_string()]);
        }
        args.extend([
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--include-partial-messages".to_string(),
        ]);
        args.extend(self.build_claude_code_base_args(request, host_approvals)?);
        Ok(ensure_claude_stream_json_verbose(args))
    }

    /// The plain-text compatibility command line, with the same model and policy as the
    /// streaming one.
    pub fn build_claude_code_plain_text_args(
        &self,
        request: &ProviderChatRequest,
    ) -> Result<Vec<String>, String> {
        let mut args = vec!["-p".to_string()];
        args.extend(self.build_claude_code_base_args(request, false)?);
        Ok(args)
    }

    /// The backend `run` will use for this route, in its branch order.
    pub fn resolve_anthropic_execution_backend(
        &self,
        backend_kind: ProviderBackendKind,
        provider_config: Option<&ProviderWorkspaceOverride>,
    ) -> ProviderBackendKind {
        if self.state().claude_code_validated
            && backend_kind != ProviderBackendKind::AnthropicApiKey
            && config_api_key(provider_config).is_none()
        {
            return ProviderBackendKind::ClaudeCodeAuth;
        }
        if config_api_key(provider_config).is_some()
            || anthropic_api_key(&self.inner.host).is_some()
        {
            return ProviderBackendKind::AnthropicApiKey;
        }
        ProviderBackendKind::ClaudeCodeAuth
    }

    fn effort_targets(&self, request: &ProviderChatRequest) -> EffortTargets {
        let Some(descriptor) = &request.model_descriptor else {
            return EffortTargets {
                active: None,
                catalog: None,
            };
        };
        let active = {
            let state = self.state();
            let models = state.active_models();
            find_claude_model_index(&request.route.model_id, &models)
                .filter(|index| models[*index] == *descriptor)
                .and_then(|index| state.active_identities().get(index).copied())
        };
        let catalog = self.inner.catalog.as_ref().and_then(|catalog| {
            let snapshot = catalog.get(ProviderId::Anthropic)?;
            let (model, stamp) = snapshot.find_model(&descriptor.model_id)?;
            (model == descriptor).then_some(stamp)
        });
        EffortTargets { active, catalog }
    }

    /// Withdraws a rejected effort from the request's model for the rest of the session: in the
    /// active list and in the catalog. With a descriptor only the copies that were the
    /// descriptor when the run started change; without one, the model the route names now.
    fn disable_effort_for_session(
        &self,
        request: &ProviderChatRequest,
        effort: &str,
        targets: EffortTargets,
    ) {
        let model_id = request.route.model_id.as_str();
        let expected = request.model_descriptor.as_ref();
        let matching = {
            let mut state = self.state();
            let models = state.active_models();
            let mut identities = state.active_identities();
            let target = find_claude_model_index(model_id, &models);
            let matching = expected
                .map(|expected| expected.model_id.clone())
                .or_else(|| target.map(|index| models[index].model_id.clone()));
            // A late rejection must not amend a replacement descriptor: with a descriptor, only
            // while the route's model is still the one that was the descriptor at the start.
            let unchanged = target.is_some_and(|index| {
                targets.active.is_some() && targets.active == identities.get(index).copied()
            });
            if expected.is_none() || unchanged {
                let amended = models
                    .iter()
                    .zip(identities.iter_mut())
                    .map(|(model, identity)| {
                        let disabled = disable_effort(model, matching.as_deref(), effort);
                        // Like the reference, only a model that changed becomes a new one.
                        if disabled_effort_changes(model, matching.as_deref()) {
                            *identity = fresh_identities(1)[0];
                        }
                        disabled
                    })
                    .collect();
                state.discovered = Some(amended);
                state.identities = identities;
            }
            matching
        };
        if let Some(catalog) = &self.inner.catalog
            && (expected.is_none() || targets.catalog.is_some())
        {
            let id = expected.map_or(model_id, |expected| expected.model_id.as_str());
            catalog.amend_model(
                ProviderId::Anthropic,
                id,
                |model| disable_effort(model, matching.as_deref(), effort),
                targets.catalog,
            );
        }
    }

    fn announce_permissions(
        &self,
        request: &ProviderChatRequest,
        host_approvals: bool,
        handlers: &SharedRunHandlers,
    ) {
        let ClaudePermissionModeResolution { mode, requested } =
            self.claude_permission_mode_for(request);
        let fallback = if mode == requested {
            String::new()
        } else {
            format!(" (this Claude Code CLI does not offer \"{requested}\")")
        };
        handlers.event(progress(
            "claude-permissions",
            if host_approvals {
                RunProgressSource::Stdout
            } else {
                RunProgressSource::Stderr
            },
            if host_approvals {
                format!(
                    "Claude Code permissions: {mode}{fallback}. Actions Claude asks about are approved in Ubume."
                )
            } else {
                format!(
                    "Claude Code permissions: {mode}{fallback}. No approval prompt is available in this run, so actions that need approval will be denied."
                )
            },
        ));
    }

    /// The arguments `executable` is started with on `platform`. Says so where the level
    /// that was picked cannot be handed to it above its settings files.
    pub fn claude_code_launch_args(
        &self,
        request: &ProviderChatRequest,
        plain_text: bool,
        executable: &str,
        platform: Platform,
        handlers: &SharedRunHandlers,
    ) -> Result<Vec<String>, String> {
        let args = if plain_text {
            self.build_claude_code_plain_text_args(request)?
        } else {
            self.build_claude_code_args(request)?
        };
        if !is_batch_file(executable, platform) {
            return Ok(args);
        }
        let forced = claude_settings_forced_effort(&self.inner.host, &request.workspace_root);
        if let Some(forced) = forced
            && let Some(picked) = self.claude_code_effort(request)
            && !forced.eq_ignore_ascii_case(&picked)
        {
            let name = executable.rsplit(['/', '\\']).next().unwrap_or(executable);
            handlers.event(reasoning_notice(format!(
                "Claude Code's settings fix the reasoning level at {forced}, and Ubume cannot \
                 change that for {name}. The {} you picked does not apply.",
                format_reasoning_label(&picked)
            )));
        }
        Ok(without_settings(args))
    }

    /// Starts Claude Code through `launcher` with bounded compatibility retries. The token
    /// cancels the active attempt; the run control covers every attempt's teardown. Without
    /// `executable`, the request's command path, then `CLAUDE_EXECUTABLE`, then the
    /// executable validation resolved.
    pub fn run_claude_code_with_runner(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
        launcher: Option<ClaudeLauncher>,
        executable: Option<String>,
    ) -> CancelToken {
        let executable = executable
            .or_else(|| request.claude_command_path.clone())
            .or_else(|| {
                self.inner
                    .host
                    .env
                    .get("CLAUDE_EXECUTABLE")
                    .map(|value| js::trim(value).to_string())
            })
            .unwrap_or_else(|| self.resolved_claude_executable());
        let control = RunControl::new(handlers.as_ref());
        let execution = match &self.inner.execution_clock {
            Some(clock) => ProviderExecution::with_clock(
                &request,
                Arc::clone(&handlers),
                &self.inner.host,
                Arc::clone(clock),
            ),
            None => ProviderExecution::new(&request, Arc::clone(&handlers), &self.inner.host),
        };
        let targets = self.effort_targets(&request);
        let run = Arc::new(ClaudeRun {
            runtime: self.clone(),
            launcher: launcher.unwrap_or_else(|| Arc::clone(&self.inner.launcher)),
            executable,
            request,
            handlers,
            control,
            execution,
            targets,
            state: Mutex::new(ClaudeRunState {
                canceled: false,
                finished: false,
                allow_resume: true,
                current_cancel: None,
            }),
        });
        if let Err(message) = ClaudeRun::run_attempt(&run, AttemptMode::StreamJson)
            && run.claim()
        {
            run.complete();
            run.handlers.event(error_event(message, None, None));
        }
        let token = CancelToken::new();
        let canceling = Arc::clone(&run);
        token.on_cancel(move || canceling.cancel());
        token
    }

    /// Probes Claude Code's authentication and capabilities and records what it learned; an
    /// API key can make the route ready when Claude Code is not signed in.
    pub fn validate_anthropic_route(
        &self,
        options: &ValidateAnthropicRouteOptions,
    ) -> ProviderRouteValidationResult {
        let runner = options
            .command_runner
            .clone()
            .or_else(|| self.inner.command_runner.clone());
        let discovery = self.discover(
            &options.cwd,
            runner.as_ref(),
            options.configured_path.clone(),
            Some(
                options
                    .timeout_ms
                    .unwrap_or(ANTHROPIC_ROUTE_VALIDATION_TIMEOUT_MS),
            ),
        );
        let discovery = match discovery {
            Ok(discovery) => discovery,
            Err(message) => {
                let mut diagnostics = Diagnostics::new();
                diagnostics.insert("resolvedCommand".into(), DiagnosticValue::Null);
                return ProviderRouteValidationResult {
                    discovery: None,
                    failure: None,
                    status: RouteReadiness::NotConfigured,
                    provider_id: ProviderId::Anthropic,
                    backend_kind: ProviderBackendKind::Unavailable,
                    message: Some(message),
                    diagnostics: Some(diagnostics),
                };
            }
        };
        {
            let mut state = self.state();
            state.resolved_claude_executable = discovery.resolved_command.clone();
            state.capability_discovery = Some(discovery.clone());
            state.set_discovered(claude_code_models_to_provider_models(&discovery.models));
        }
        let command = discovery.resolved_command.as_str();
        let settings = discovery.settings.as_ref();
        let mut diagnostics: Diagnostics = IndexMap::new();
        diagnostics.insert("resolvedCommand".into(), text(command));
        diagnostics.insert("executablePath".into(), text(command));
        diagnostics.insert(
            "authCommand".into(),
            text(&format!("{command} auth status")),
        );
        diagnostics.insert("modelSource".into(), text(discovery.model_source.id()));
        diagnostics.insert("discoveredAt".into(), text(&discovery.discovered_at));
        diagnostics.insert(
            "loggedIn".into(),
            DiagnosticValue::Bool(discovery.auth.logged_in),
        );
        diagnostics.insert(
            "authMethod".into(),
            text_or_null(discovery.auth.auth_method.as_deref()),
        );
        diagnostics.insert(
            "apiProvider".into(),
            text_or_null(discovery.auth.api_provider.as_deref()),
        );
        diagnostics.insert(
            "subscriptionType".into(),
            text_or_null(discovery.auth.subscription_type.as_deref()),
        );
        diagnostics.insert(
            "settingsPath".into(),
            text_or_null(settings.map(|settings| settings.path.as_str())),
        );
        diagnostics.insert(
            "settingsModel".into(),
            text_or_null(settings.and_then(|settings| settings.model.as_deref())),
        );
        diagnostics.insert(
            "settingsEffortLevel".into(),
            text_or_null(settings.and_then(|settings| settings.effort_level.as_deref())),
        );
        for (key, value) in discovery.diagnostics.iter().flatten() {
            diagnostics.insert(key.clone(), value.clone());
        }
        let ready = |backend_kind, message: String, diagnostics| ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Anthropic,
            backend_kind,
            message: Some(message),
            diagnostics: Some(diagnostics),
        };
        if discovery.auth.logged_in {
            self.state().claude_code_validated = true;
            let message = match &discovery.auth.auth_method {
                Some(method) => format!("Claude Code authenticated ({method})."),
                None => "Claude Code auth is configured.".to_string(),
            };
            return ready(ProviderBackendKind::ClaudeCodeAuth, message, diagnostics);
        }
        self.state().claude_code_validated = false;
        if anthropic_api_key(&self.inner.host).is_some() {
            return ready(
                ProviderBackendKind::AnthropicApiKey,
                "Anthropic API key is configured.".to_string(),
                diagnostics,
            );
        }
        let auth_status = match diagnostics.get("authStatus") {
            Some(DiagnosticValue::Text(status)) => status.clone(),
            _ => String::new(),
        };
        let message = if auth_status == "spawn_error" {
            format!(
                "`{command}` command not found. Install Claude Code from https://claude.ai/code or set CLAUDE_EXECUTABLE to the full path."
            )
        } else if auth_status == "timeout" {
            format!("Claude Code auth check timed out. Run: {command} auth status")
        } else if diagnostics.get("authExitCode") == Some(&DiagnosticValue::Number(1.0)) {
            format!("Claude Code is installed but not signed in. Run: {command} auth login")
        } else if diagnostics.get("authJsonParsed") != Some(&DiagnosticValue::Bool(true)) {
            format!("Claude Code auth status did not return valid JSON. Run: {command} auth status")
        } else {
            format!("Claude Code is not signed in. Run: {command} auth login")
        };
        ProviderRouteValidationResult {
            discovery: None,
            failure: None,
            status: RouteReadiness::NotConfigured,
            provider_id: ProviderId::Anthropic,
            backend_kind: ProviderBackendKind::Unavailable,
            message: Some(message),
            diagnostics: Some(diagnostics),
        }
    }

    fn discover(
        &self,
        cwd: &str,
        runner: Option<&ClaudeCommandRunner>,
        configured_path: Option<String>,
        timeout_ms: Option<f64>,
    ) -> Result<ClaudeCodeCapabilityDiscovery, String> {
        let run = runner.map(|runner| {
            let runner = Arc::clone(runner);
            move |spec: CommandSpec| runner(spec)
        });
        let options = DiscoverClaudeCodeOptions {
            cwd: cwd.to_string(),
            run_command: run
                .as_ref()
                .map(|run| run as &(dyn Fn(CommandSpec) -> Result<CommandResult, String> + Sync)),
            configured_path,
            settings_path: Tri::Absent,
            timeout_ms,
            metadata_paths: self.inner.discovery_paths.metadata_paths.clone(),
            managed_settings_path: self.inner.discovery_paths.managed_settings_path.clone(),
        };
        discover_claude_code_capabilities(&options, &self.inner.host, self.inner.clock.as_ref())
    }

    fn refresh(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> ProviderModelDiscoveryResult {
        let provider_config = options.provider_config.as_ref();
        let use_api = config_api_key(provider_config).is_some()
            || (anthropic_api_key(&self.inner.host).is_some()
                && provider_config
                    .and_then(|config| config.claude_command_path.as_deref())
                    .is_none_or(str::is_empty)
                && !self.state().claude_code_validated);
        if use_api {
            let result = fetch_anthropic_models(
                provider_config,
                Some(cancel),
                self.inner.http.as_ref(),
                &self.inner.host,
            );
            if !cancel.is_cancelled() {
                let mut state = self.state();
                state.anthropic_api_validated =
                    result.freshness == Some(InventoryFreshness::Verified);
                if state.anthropic_api_validated {
                    state.set_discovered(result.models.clone());
                }
            }
            return result;
        }
        let base = self.inner.command_runner.clone();
        let host = self.inner.host.clone();
        let signal = cancel.clone();
        let runner: ClaudeCommandRunner = Arc::new(move |spec: CommandSpec| {
            let spec = CommandSpec {
                signal: Some(signal.clone()),
                ..spec
            };
            match &base {
                Some(base) => base(spec),
                None => default_run_command(spec, &host),
            }
        });
        let discovery = self.discover(
            &options.cwd,
            Some(&runner),
            provider_config.and_then(|config| config.claude_command_path.clone()),
            None,
        );
        let discovery = match discovery {
            Ok(discovery) => discovery,
            Err(message) => {
                let state = self.state();
                let mut diagnostics = Diagnostics::new();
                diagnostics.insert(
                    "resolvedCommand".into(),
                    text(&state.resolved_claude_executable),
                );
                diagnostics.insert(
                    "modelSource".into(),
                    text(
                        state
                            .capability_discovery
                            .as_ref()
                            .map_or("fallback", |discovery| discovery.model_source.id()),
                    ),
                );
                diagnostics.insert("refreshFailed".into(), DiagnosticValue::Bool(true));
                return ProviderModelDiscoveryResult {
                    complete: None,
                    status: RouteReadiness::Ready,
                    provider_id: ProviderId::Anthropic,
                    backend_kind: state.backend_kind(&self.inner.host),
                    models: state.active_models(),
                    message: Some(format!(
                        "Refresh Claude capabilities failed; keeping previous Claude capability data. {message}"
                    )),
                    diagnostics: Some(diagnostics),
                    local_backend: None,
                    freshness: None,
                    refresh_state: None,
                    verified_at: None,
                };
            }
        };
        let mut state = self.state();
        if cancel.is_cancelled() {
            return ProviderModelDiscoveryResult {
                complete: None,
                status: RouteReadiness::NotConfigured,
                provider_id: ProviderId::Anthropic,
                backend_kind: state.backend_kind(&self.inner.host),
                models: Vec::new(),
                message: Some("Claude model discovery canceled.".to_string()),
                diagnostics: None,
                local_backend: None,
                freshness: Some(InventoryFreshness::Unverified),
                refresh_state: None,
                verified_at: None,
            };
        }
        let fallback = discovery.model_source == ClaudeCodeModelSource::Fallback;
        state.resolved_claude_executable = discovery.resolved_command.clone();
        state.claude_code_validated = discovery.auth.logged_in;
        state.set_discovered(claude_code_models_to_provider_models(&discovery.models));
        let mut diagnostics = Diagnostics::new();
        diagnostics.insert("resolvedCommand".into(), text(&discovery.resolved_command));
        diagnostics.insert("modelSource".into(), text(discovery.model_source.id()));
        diagnostics.insert("discoveredAt".into(), text(&discovery.discovered_at));
        diagnostics.insert(
            "loggedIn".into(),
            DiagnosticValue::Bool(discovery.auth.logged_in),
        );
        let message = if fallback {
            DISCOVERY_FAILURE_MESSAGE.to_string()
        } else {
            format!(
                "Refreshed Claude capabilities ({}).",
                discovery.model_source.id()
            )
        };
        state.capability_discovery = Some(discovery);
        ProviderModelDiscoveryResult {
            complete: Some(false),
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Anthropic,
            backend_kind: state.backend_kind(&self.inner.host),
            models: state.active_models(),
            message: Some(message),
            diagnostics: Some(diagnostics),
            local_backend: None,
            freshness: Some(if fallback {
                InventoryFreshness::Unverified
            } else {
                InventoryFreshness::Verified
            }),
            refresh_state: Some(if fallback {
                ModelRefreshState::Failed
            } else {
                ModelRefreshState::Refreshed
            }),
            verified_at: None,
        }
    }

    fn validate_api(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> ProviderRouteValidationResult {
        let discovery = fetch_anthropic_models(
            request.provider_config.as_ref(),
            Some(cancel),
            self.inner.http.as_ref(),
            &self.inner.host,
        );
        let validated = discovery.freshness == Some(InventoryFreshness::Verified);
        {
            let mut state = self.state();
            state.anthropic_api_validated = validated;
            if validated {
                state.set_discovered(discovery.models.clone());
            }
        }
        let model_id = request.route.model_id.as_str();
        let listed = discovery
            .models
            .iter()
            .any(|model| model.model_id == model_id);
        let model_unavailable = validated && !listed;
        let message = discovery.message.clone().unwrap_or_else(|| {
            if !validated {
                ANTHROPIC_ROUTE_SETUP_MESSAGE.to_string()
            } else if model_unavailable {
                format!("Model {model_id} is unavailable.")
            } else {
                "Claude API model inventory verified.".to_string()
            }
        });
        ProviderRouteValidationResult {
            discovery: None,
            failure: model_unavailable.then(|| ProviderFailure {
                kind: ProviderFailureKind::ModelUnavailable,
                message: format!("Model {model_id} is unavailable."),
                retryable: false,
                retry_after_ms: None,
                elapsed_ms: None,
                timeout_phase: None,
            }),
            status: if validated && listed {
                RouteReadiness::Ready
            } else {
                RouteReadiness::NotConfigured
            },
            provider_id: ProviderId::Anthropic,
            backend_kind: ProviderBackendKind::AnthropicApiKey,
            message: Some(message),
            diagnostics: None,
        }
    }

    fn run_api(&self, request: ProviderChatRequest, handlers: SharedRunHandlers) -> CancelToken {
        let control = RunControl::new(handlers.as_ref());
        let token = CancelToken::new();
        let work = control.track(Latch::new());
        let agent = request
            .provider_config
            .as_ref()
            .and_then(|config| config.interaction_mode)
            == Some(ProviderInteractionMode::Agent);
        let api_key = config_api_key(request.provider_config.as_ref())
            .map(str::to_string)
            .or_else(|| anthropic_api_key(&self.inner.host));
        // The synchronous start of the request: the notice for the mode it runs in.
        if api_key.is_some() {
            if agent {
                handlers.event(progress(
                    "anthropic-agent",
                    RunProgressSource::Transcript,
                    "Anthropic API agent mode uses the existing Harness tools and Ubume approvals.",
                ));
            } else {
                handlers.event(progress(
                    "anthropic-chat",
                    RunProgressSource::Transcript,
                    "Anthropic API chat mode has no file or command tools. Use Claude Code or interaction_mode: agent for coding tasks.",
                ));
            }
        }
        let runtime = self.clone();
        let worker_token = token.clone();
        let worker_control = control.clone();
        thread::spawn(move || {
            let outcome = match api_key {
                None => Err(ApiError::Message(ANTHROPIC_ROUTE_SETUP_MESSAGE.to_string())),
                Some(key) if agent => runtime.run_agent(&request, key, &handlers, &worker_token),
                Some(key) => runtime.request_message(&request, &key, &worker_token),
            };
            if !worker_token.is_cancelled() {
                match outcome {
                    Ok(text) => {
                        if !agent {
                            handlers.event(ProviderEvent::AssistantDelta(text.clone()));
                            handlers.event(ProviderEvent::FinalAnswerObserved(text.clone()));
                        }
                        handlers.event(ProviderEvent::Response(text));
                    }
                    Err(error) => {
                        let (message, failure) = match error {
                            ApiError::Request(error) => {
                                let message = error.failure.message.clone();
                                let failure = failure_from_error(Some(&error), &message);
                                (message, failure)
                            }
                            ApiError::Message(message) => {
                                let failure = failure_from_error(None, &message);
                                (message, failure)
                            }
                        };
                        handlers.event(error_event(message, None, Some(failure)));
                    }
                }
            }
            work.set();
            worker_control.finish();
        });
        token.on_cancel(move || control.finish());
        token
    }

    fn run_agent(
        &self,
        request: &ProviderChatRequest,
        api_key: String,
        handlers: &SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, ApiError> {
        let Some(harness) = &self.inner.local_harness else {
            return Err(ApiError::Message(
                LOCAL_HARNESS_UNAVAILABLE_MESSAGE.to_string(),
            ));
        };
        let base = anthropic_api_base(request.provider_config.as_ref(), &self.inner.host);
        let base = base
            .strip_suffix("/v1/")
            .or_else(|| base.strip_suffix("/v1"))
            .unwrap_or(&base)
            .to_string();
        let mut local_config = request.provider_config.clone().unwrap_or_default();
        local_config.api_key = Some(api_key);
        local_config.base_url = Some(base);
        let mut harness_request = request.clone();
        harness_request.route.backend_kind = ProviderBackendKind::AnthropicApiKey;
        harness_request.local_config = Tri::Value(local_config);
        harness(harness_request, Arc::clone(handlers), cancel.clone()).map_err(ApiError::Message)
    }

    fn request_message(
        &self,
        request: &ProviderChatRequest,
        api_key: &str,
        cancel: &CancelToken,
    ) -> Result<String, ApiError> {
        let timeout_ms = anthropic_api_timeout_ms(request.provider_config.as_ref());
        let timed_out = |error: &crate::http::HttpError| {
            if error.is_timeout() && !cancel.is_cancelled() {
                let seconds: f64 = js::to_fixed(timeout_ms / 1000.0, 3)
                    .parse()
                    .unwrap_or(f64::NAN);
                ApiError::Request(ProviderRequestError {
                    failure: classify_provider_failure(
                        &format!(
                            "Anthropic API request timed out after {}s.",
                            js::number_to_string(seconds)
                        ),
                        None,
                    ),
                })
            } else {
                ApiError::Message(error.message.clone())
            }
        };
        let url = format!(
            "{}/messages",
            anthropic_api_base(request.provider_config.as_ref(), &self.inner.host)
        );
        let http_request = Request::post(&url)
            .manual_redirect()
            .header("Content-Type", "application/json")
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .body(ubume_json::stringify(&messages_body(request)))
            .timeout(Duration::from_millis(timeout_ms as u64));
        let response = self
            .inner
            .http
            .send(http_request, cancel)
            .map_err(|error| timed_out(&error))?;
        // Rate-limit headers arrive on success and on 429s; keep them for /usage.
        let scope = build_usage_scope_key(
            &ProviderRoute {
                provider_id: ProviderId::Anthropic,
                model_id: String::new(),
                backend_kind: ProviderBackendKind::AnthropicApiKey,
                reasoning: None,
                local_backend: None,
            },
            request.provider_config.as_ref(),
        );
        self.inner.rate_limits.record(
            &scope,
            parse_anthropic_rate_limit_headers(
                |name| response.header(name),
                self.inner.clock.now_ms(),
            ),
        );
        let status = response.status;
        let ok = response.ok();
        let retry_after = response.header("retry-after");
        let body = response.text().map_err(|error| timed_out(&error))?;
        if !ok {
            return Err(ApiError::Request(api_request_error(
                status,
                &body,
                retry_after_delay(
                    retry_after.as_deref(),
                    self.inner.clock.now_ms(),
                    self.inner.zone,
                ),
            )));
        }
        let Ok(parsed) = ubume_json::parse(&body) else {
            return Err(ApiError::Message(format!(
                "Anthropic API returned an invalid response body (HTTP {status}, not JSON)."
            )));
        };
        let text = reply_text(&parsed).map_err(|message| ApiError::Message(message.to_string()))?;
        let text = js::trim(&text);
        if text.is_empty() {
            let cut_off = parsed.get("stop_reason").and_then(Value::as_str) == Some("max_tokens");
            return Err(ApiError::Message(
                if cut_off {
                    "Claude reached its output limit before it answered. Choose a lower reasoning level."
                } else {
                    "Anthropic API returned no assistant text."
                }
                .to_string(),
            ));
        }
        Ok(text.to_string())
    }
}

/// The Messages API request body.
fn messages_body(request: &ProviderChatRequest) -> Value {
    let mut body = Object::new();
    body.insert(
        "model".into(),
        Value::String(request.route.model_id.clone()),
    );
    let max_tokens = request
        .model_descriptor
        .as_ref()
        .and_then(anthropic_output_limit)
        .map_or(ANTHROPIC_UNKNOWN_MODEL_MAX_TOKENS, |limit| {
            limit.min(ANTHROPIC_MAX_TOKENS)
        });
    body.insert("max_tokens".into(), Value::from(max_tokens));
    let control = request
        .model_descriptor
        .as_ref()
        .and_then(|descriptor| descriptor.reasoning_control.as_ref());
    // None for a model nobody described: for a level it does not know, the API would refuse
    // the whole request.
    let effort = map_reasoning_to_effort(request.route.reasoning.as_deref())
        .map(|picked| reconcile_reasoning(control, &picked))
        .filter(|effort| !effort.is_empty());
    if let Some(effort) = effort {
        // On some models thinking is off without this field, and the level would do less
        // than it says.
        if request
            .model_descriptor
            .as_ref()
            .is_some_and(anthropic_adaptive_thinking)
        {
            let mut thinking = Object::new();
            thinking.insert("type".into(), "adaptive".into());
            body.insert("thinking".into(), Value::Object(thinking));
        }
        let mut output = Object::new();
        output.insert("effort".into(), Value::String(effort));
        body.insert("output_config".into(), Value::Object(output));
    }
    if let Tri::Value(instructions) = &request.project_instructions
        && !instructions.content.is_empty()
    {
        body.insert("system".into(), Value::String(instructions.content.clone()));
    }
    let message = |role: &str, content: &str| {
        let mut message = Object::new();
        message.insert("role".into(), Value::String(role.to_string()));
        message.insert("content".into(), Value::String(content.to_string()));
        Value::Object(message)
    };
    let mut messages: Vec<Value> = request
        .conversation_history
        .iter()
        .flatten()
        .map(|entry| message(entry.role.id(), &entry.content))
        .collect();
    messages.push(message("user", &request.prompt));
    body.insert("messages".into(), Value::Array(messages));
    Value::Object(body)
}

/// The text parts of a Messages API reply, joined. A reply the reference's reader cannot
/// walk fails with the message its JavaScript engine gives: a `null` reply, a `content` that
/// is present but not a list, or a `null` entry in the list.
fn reply_text(parsed: &Value) -> Result<String, &'static str> {
    let content = match parsed {
        Value::Null => return Err("null is not an object (evaluating 'parsed.content')"),
        Value::Object(record) => record.get("content"),
        _ => None,
    };
    let parts = match content {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::Array(parts)) => parts,
        Some(_) => {
            return Err(
                "parsed.content?.filter is not a function. (In 'parsed.content?.filter((part) => part.type === \"text\" && typeof part.text === \"string\")', 'parsed.content?.filter' is undefined)",
            );
        }
    };
    if parts.iter().any(Value::is_null) {
        return Err("null is not an object (evaluating 'part.type')");
    }
    Ok(parts
        .iter()
        .filter_map(Value::as_object)
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect())
}

/// Why a direct API request failed: with structured evidence, or only a message.
enum ApiError {
    Request(ProviderRequestError),
    Message(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptMode {
    StreamJson,
    PlainText,
}

type AttemptCancel = Arc<dyn Fn() + Send + Sync>;

struct ClaudeRunState {
    canceled: bool,
    finished: bool,
    allow_resume: bool,
    current_cancel: Option<AttemptCancel>,
}

/// One logical Claude Code run across its attempts.
struct ClaudeRun {
    runtime: AnthropicRuntime,
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
    launcher: ClaudeLauncher,
    executable: String,
    control: RunControl,
    execution: ProviderExecution,
    targets: EffortTargets,
    state: Mutex<ClaudeRunState>,
}

/// The stream parser of one attempt and the output that arrived before the attempt's
/// standard input was ready.
struct AttemptStream {
    parser: ClaudeStreamParser,
    received: bool,
    launched: bool,
    pending: Vec<String>,
}

struct AttemptRunner(Box<dyn ClaudeProcess>);

impl ExecutionRunner for AttemptRunner {
    fn wait_result(&self) -> bool {
        self.0.wait();
        true
    }

    fn wait_stopped(&self) {
        self.0.stopped().wait();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What one attempt needs once its process has ended.
struct AttemptEnd {
    mode: AttemptMode,
    runner: Arc<AttemptRunner>,
    stream: Arc<Mutex<AttemptStream>>,
    bridge: ClaudeApprovalBridge,
    executable: String,
    args: Vec<String>,
    prompt_arg: String,
    captured_plan: Arc<Mutex<Option<String>>>,
}

impl ClaudeRun {
    fn flags(&self) -> (bool, bool) {
        let state = lock(&self.state);
        (state.canceled, state.finished)
    }

    fn stopped_or_canceled(&self) -> bool {
        let (canceled, finished) = self.flags();
        canceled || finished
    }

    /// Takes the right to report the run's outcome; false when it ended or was canceled.
    fn claim(&self) -> bool {
        let mut state = lock(&self.state);
        if state.canceled || state.finished {
            return false;
        }
        state.finished = true;
        true
    }

    fn complete(&self) {
        self.execution.finish();
        self.control.finish();
    }

    fn cancel(&self) {
        let current = {
            let mut state = lock(&self.state);
            if state.finished || state.canceled {
                return;
            }
            state.canceled = true;
            state.finished = true;
            state.current_cancel.clone()
        };
        if let Some(current) = current {
            current();
        }
        self.complete();
    }

    fn cancel_current_attempt(&self) {
        let current = lock(&self.state).current_cancel.clone();
        if let Some(current) = current {
            current();
        }
    }

    fn on_stdout(run: &Arc<ClaudeRun>, stream: &mut AttemptStream, chunk: &str, mode: AttemptMode) {
        if run.stopped_or_canceled() || mode != AttemptMode::StreamJson {
            return;
        }
        stream.received = true;
        stream.parser.push(chunk);
        if stream.parser.error().is_some() {
            let run = Arc::clone(run);
            thread::spawn(move || run.cancel_current_attempt());
        }
    }

    fn run_attempt(run: &Arc<ClaudeRun>, mode: AttemptMode) -> Result<(), String> {
        let allow_resume = {
            let state = lock(&run.state);
            if state.canceled || state.finished {
                return Ok(());
            }
            state.allow_resume
        };
        let runtime = &run.runtime;
        let host = &runtime.inner.host;
        let mut attempt_request = run.request.clone();
        if !allow_resume {
            attempt_request.native_sessions = Some(Vec::new());
        }
        let args = runtime.claude_code_launch_args(
            &attempt_request,
            mode == AttemptMode::PlainText,
            &run.executable,
            host.platform,
            &run.handlers,
        )?;
        let spawn = build_claude_spawn_spec(&run.executable, &args, host)?;
        let host_approvals =
            mode == AttemptMode::StreamJson && runtime.claude_uses_host_approvals(&attempt_request);
        let prompt_arg = if host_approvals {
            String::new()
        } else {
            args.last().cloned().unwrap_or_default()
        };
        runtime.announce_permissions(&attempt_request, host_approvals, &run.handlers);

        let stdin: Arc<Mutex<Option<StdinHandle>>> = Arc::new(Mutex::new(None));
        let write_stdin = Arc::clone(&stdin);
        let write: WriteLine = Arc::new(move |line: &str| match lock(&write_stdin).as_ref() {
            Some(handle) if handle.is_open() => {
                handle.write(line);
                true
            }
            _ => false,
        });
        let captured_plan: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let plan_slot = Arc::clone(&captured_plan);
        let plan_handlers = Arc::clone(&run.handlers);
        let waiting = run.execution.clone();
        let bridge = ClaudeApprovalBridge::new(ClaudeApprovalBridgeOptions {
            workspace_root: run.request.workspace_root.clone(),
            host: host.clone(),
            handlers: Some(Arc::clone(&run.handlers)),
            write,
            on_awaiting_user: Some(Box::new(move |active| waiting.awaiting_user(active))),
            on_decision: None,
            run_intent: attempt_request.run_intent,
            on_plan_captured: Some(Box::new(move |plan: &str| {
                *lock(&plan_slot) = Some(js::trim(plan).to_string());
                plan_handlers.event(progress(
                    "claude-plan-captured",
                    RunProgressSource::Stdout,
                    "Claude finished its plan. Ubume kept Claude in plan mode and will show the plan for review.",
                ));
            })),
        });
        // Streaming input keeps Claude alive for more turns; closing standard input after the
        // terminal result lets it exit normally.
        let end_stdin = Arc::clone(&stdin);
        let control_bridge = bridge.clone();
        let parser = ClaudeStreamParser::new(
            run.execution.handlers(),
            Arc::clone(&runtime.inner.clock),
            ClaudeStreamParserOptions {
                approvals: Some(if host_approvals {
                    ClaudeApprovals::Interactive
                } else {
                    ClaudeApprovals::None
                }),
                on_control: host_approvals.then(|| {
                    Box::new(move |record: &Object| control_bridge.handle(record))
                        as super::claude_stream::OnControl
                }),
                on_result: host_approvals.then(|| {
                    Box::new(move || {
                        if let Some(handle) = lock(&end_stdin).as_ref()
                            && handle.is_open()
                        {
                            handle.end();
                        }
                    }) as Box<dyn FnMut() + Send>
                }),
                host_handled_tools: if attempt_request.run_intent == Some(RunIntent::Plan) {
                    vec!["ExitPlanMode".to_string()]
                } else {
                    Vec::new()
                },
            },
        );
        let stream = Arc::new(Mutex::new(AttemptStream {
            parser,
            received: false,
            launched: false,
            pending: Vec::new(),
        }));
        let mut env = None;
        if let Some(effort) = runtime.claude_code_effort(&attempt_request) {
            let mut vars = host.env.clone();
            vars.set("CLAUDE_CODE_EFFORT_LEVEL", &effort);
            env = Some(vars);
        }
        let spec = CommandSpec {
            executable: spawn.executable.clone(),
            args: spawn.args.clone(),
            cwd: run.request.workspace_root.clone(),
            env,
            stdin_data: host_approvals.then(|| build_claude_stdin_prompt(&attempt_request)),
            keep_stdin_open: host_approvals,
            ..CommandSpec::default()
        };
        let output_run = Arc::clone(run);
        let output_stream = Arc::clone(&stream);
        let on_stdout = Box::new(move |chunk: &str| {
            let mut guard = lock(&output_stream);
            if !guard.launched {
                guard.pending.push(chunk.to_string());
                return;
            }
            ClaudeRun::on_stdout(&output_run, &mut guard, chunk, mode);
        });
        let launcher = Arc::clone(&run.launcher);
        let runner = run.execution.run(
            spec,
            CommandStreamHandlers {
                on_stdout: Some(on_stdout),
                ..CommandStreamHandlers::default()
            },
            move |spec, handlers| launcher(spec, handlers).map(AttemptRunner),
        )?;
        *lock(&stdin) = Some(runner.0.stdin());
        let cancel_bridge = bridge.clone();
        let cancel_runner = Arc::clone(&runner);
        let cancel_attempt: AttemptCancel = Arc::new(move || {
            cancel_bridge.dispose();
            cancel_runner.0.cancel();
        });
        let canceled_meanwhile = {
            let mut state = lock(&run.state);
            state.current_cancel = Some(Arc::clone(&cancel_attempt));
            state.canceled
        };
        if canceled_meanwhile {
            cancel_attempt();
        }
        run.control.track(runner.0.stopped());
        {
            let mut guard = lock(&stream);
            guard.launched = true;
            for chunk in std::mem::take(&mut guard.pending) {
                ClaudeRun::on_stdout(run, &mut guard, &chunk, mode);
            }
        }
        let end = AttemptEnd {
            mode,
            runner,
            stream,
            bridge,
            executable: spawn.executable,
            args: spawn.args,
            prompt_arg,
            captured_plan,
        };
        let waiter = Arc::clone(run);
        thread::spawn(move || {
            let result = end.runner.0.wait();
            if let Err(message) = ClaudeRun::attempt_ended(&waiter, &end, &result)
                && waiter.claim()
            {
                waiter.complete();
                let failure = failure_from_error(None, &message);
                waiter
                    .handlers
                    .event(error_event(message, None, Some(failure)));
            }
        });
        Ok(())
    }

    fn report(&self, event: ProviderEvent) {
        if self.claim() {
            self.complete();
            self.handlers.event(event);
        }
    }

    fn attempt_ended(
        run: &Arc<ClaudeRun>,
        end: &AttemptEnd,
        result: &CommandResult,
    ) -> Result<(), String> {
        // The process is gone: withdraw any visible approval and never write to its input.
        end.bridge.dispose();
        if run.stopped_or_canceled() {
            return Ok(());
        }
        let (parser_error, records, productive, failure, session_id, final_text) = {
            let mut guard = lock(&end.stream);
            if end.mode == AttemptMode::StreamJson {
                if !guard.received {
                    guard.parser.push(&result.stdout);
                }
                guard.parser.flush();
            }
            let parser = &guard.parser;
            (
                parser.error(),
                parser.records(),
                parser.productive(),
                parser.failure(),
                parser.session_id().map(str::to_string),
                parser.final_text(),
            )
        };
        if let Some(error) = parser_error
            && result.status != CommandStatus::Timeout
        {
            run.report(error_event(
                error.to_string(),
                Some(result.stderr.clone()),
                Some(ProviderFailure {
                    kind: ProviderFailureKind::Protocol,
                    message: error.to_string(),
                    retryable: false,
                    retry_after_ms: None,
                    elapsed_ms: None,
                    timeout_phase: None,
                }),
            ));
            return Ok(());
        }
        if result.status == CommandStatus::Canceled {
            if run.claim() {
                run.complete();
            }
            return Ok(());
        }
        let request = &run.request;
        let allow_resume = lock(&run.state).allow_resume;
        if allow_resume
            && native_continuation(request, ExternalSessionSource::Claude).is_some()
            && !productive
            && is_missing_native_session(result.status, &result.stderr, failure.as_deref())
        {
            lock(&run.state).allow_resume = false;
            run.handlers.event(progress(
                "claude-session-recovery",
                RunProgressSource::Stderr,
                "Saved Claude session is unavailable; recovering this chat into a fresh session.",
            ));
            end.runner.0.stopped().wait();
            if !run.flags().0 {
                ClaudeRun::run_attempt(run, end.mode)?;
            }
            return Ok(());
        }
        let diagnostic =
            || format_claude_command_diagnostic(&end.executable, &end.args, &end.prompt_arg);
        if result.status != CommandStatus::Completed || result.exit_code != Some(0) {
            if end.mode == AttemptMode::StreamJson
                && records == 0
                && is_stream_json_requires_verbose_error(result)
            {
                run.handlers.event(progress(
                    "claude-output-retry",
                    RunProgressSource::Stderr,
                    format!(
                        "{}\nClaude Code rejected stream-json args; retrying once with plain text output.",
                        diagnostic()
                    ),
                ));
                end.runner.0.stopped().wait();
                if !run.flags().0 {
                    ClaudeRun::run_attempt(run, AttemptMode::PlainText)?;
                }
                return Ok(());
            }
            // The level on the command line, which can be lower than the one picked.
            let effort = end
                .args
                .iter()
                .position(|arg| arg == "--effort")
                .and_then(|at| end.args.get(at + 1))
                .cloned();
            let rejected = effort
                .as_ref()
                .filter(|_| is_invalid_effort_error(result))
                .cloned();
            if let Some(effort) = &rejected {
                run.runtime
                    .disable_effort_for_session(request, effort, run.targets);
            }
            let failure = run.execution.failure(result);
            let message = match &rejected {
                Some(effort) => format!(
                    "{}\nClaude Code rejected effort \"{effort}\". Refresh models and choose a supported effort; Ubume did not retry at a lower level.",
                    if result.user_message.is_empty() {
                        &result.stderr
                    } else {
                        &result.user_message
                    }
                ),
                None => failure.as_ref().map_or_else(
                    || result.user_message.clone(),
                    |failure| failure.message.clone(),
                ),
            };
            run.report(error_event(message, Some(diagnostic()), failure));
            return Ok(());
        }
        if let Some(message) = failure {
            let classified = classify_provider_failure(&message, None);
            run.report(error_event(
                message,
                Some(result.stderr.clone()),
                Some(classified),
            ));
            return Ok(());
        }
        let text = match end.mode {
            AttemptMode::StreamJson => final_text,
            AttemptMode::PlainText => {
                js::trim(&sanitize_terminal_output(&result.stdout)).to_string()
            }
        };
        if !run.claim() {
            return Ok(());
        }
        if end.mode == AttemptMode::PlainText {
            run.handlers
                .event(ProviderEvent::AssistantDelta(text.clone()));
        }
        // Claude's own plan (from ExitPlanMode) is the plan the app reviews.
        let captured = lock(&end.captured_plan)
            .clone()
            .filter(|plan| !plan.is_empty());
        let response = match captured {
            Some(plan) if request.run_intent == Some(RunIntent::Plan) => plan,
            _ => text,
        };
        // The continuation hash must cover the reply the app stores.
        if let Some(session_id) = session_id {
            run.handlers
                .event(ProviderEvent::NativeSession(completed_native_session(
                    request,
                    ExternalSessionSource::Claude,
                    &session_id,
                    &response,
                )));
        }
        run.complete();
        run.handlers
            .event(ProviderEvent::FinalAnswerObserved(response.clone()));
        run.handlers.event(ProviderEvent::Response(response));
        Ok(())
    }
}

impl ProviderRuntime for AnthropicRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    fn label(&self) -> String {
        "Anthropic/Claude".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("Claude".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::ClaudeCodeAuth
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Routes through Claude Code CLI when authenticated (`claude auth status` exit 0), or via ANTHROPIC_API_KEY.".to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some(ANTHROPIC_ROUTE_SETUP_MESSAGE.to_string())
    }

    fn launch_available(&self) -> bool {
        true
    }

    fn is_route_configured(&self) -> Option<bool> {
        Some(self.is_anthropic_route_configured())
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        if config_api_key(request.provider_config.as_ref()).is_some()
            || request.route.backend_kind == ProviderBackendKind::AnthropicApiKey
        {
            return Some(Ok(self.validate_api(request, cancel)));
        }
        Some(Ok(self.validate_anthropic_route(
            &ValidateAnthropicRouteOptions {
                cwd: request.workspace_root.clone(),
                command_runner: None,
                timeout_ms: None,
                configured_path: request.claude_command_path.clone().into_value(),
            },
        )))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        let state = self.state();
        let source = state
            .capability_discovery
            .as_ref()
            .map_or(ClaudeCodeModelSource::Fallback, |discovery| {
                discovery.model_source
            });
        let mut diagnostics = Diagnostics::new();
        match &state.capability_discovery {
            Some(discovery) => {
                diagnostics.insert("resolvedCommand".into(), text(&discovery.resolved_command));
                diagnostics.insert("modelSource".into(), text(discovery.model_source.id()));
                diagnostics.insert("discoveredAt".into(), text(&discovery.discovered_at));
                diagnostics.insert(
                    "loggedIn".into(),
                    DiagnosticValue::Bool(discovery.auth.logged_in),
                );
                diagnostics.insert(
                    "settingsPath".into(),
                    text_or_null(
                        discovery
                            .settings
                            .as_ref()
                            .map(|settings| settings.path.as_str()),
                    ),
                );
            }
            None => {
                diagnostics.insert("modelSource".into(), text("fallback"));
            }
        }
        ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Anthropic,
            backend_kind: state.backend_kind(&self.inner.host),
            models: state.active_models(),
            message: (source == ClaudeCodeModelSource::Fallback)
                .then(|| DISCOVERY_FAILURE_MESSAGE.to_string()),
            diagnostics: Some(diagnostics),
            local_backend: None,
            freshness: None,
            refresh_state: None,
            verified_at: None,
        }
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some(Ok(self.refresh(options, cancel)))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        handlers.event(progress(
            "anthropic-route",
            RunProgressSource::Stdout,
            "Starting Claude Code",
        ));
        let config_key = config_api_key(request.provider_config.as_ref()).is_some();
        if self.state().claude_code_validated
            && request.route.backend_kind != ProviderBackendKind::AnthropicApiKey
            && !config_key
        {
            return Some(self.run_claude_code_with_runner(request, handlers, None, None));
        }
        if config_key || anthropic_api_key(&self.inner.host).is_some() {
            return Some(self.run_api(request, handlers));
        }
        Some(self.run_claude_code_with_runner(request, handlers, None, None))
    }
}

/// Whether `executable` is a Windows batch file: `cmd.exe` cannot be handed the quotes of
/// the JSON of `--settings`, and the whole run would be refused.
fn is_batch_file(executable: &str, platform: Platform) -> bool {
    let lower = executable.to_lowercase();
    platform.is_windows() && (lower.ends_with(".cmd") || lower.ends_with(".bat"))
}

/// `args` without `--settings`.
fn without_settings(mut args: Vec<String>) -> Vec<String> {
    if let Some(at) = args.iter().position(|arg| arg == "--settings") {
        args.drain(at..(at + 2).min(args.len()));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbose_is_inserted_after_the_print_flag() {
        let args = |list: &[&str]| {
            list.iter()
                .map(|arg| (*arg).to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ensure_claude_stream_json_verbose(args(&["--print", "--output-format", "stream-json"])),
            args(&["--print", "--verbose", "--output-format", "stream-json"])
        );
        assert_eq!(
            ensure_claude_stream_json_verbose(args(&["-p", "--output-format", "text"])),
            args(&["-p", "--output-format", "text"])
        );
    }

    #[test]
    fn the_prompt_argument_is_redacted_by_length() {
        assert_eq!(
            format_claude_command_diagnostic(
                "claude",
                &["-p".into(), "héllo 👋".into()],
                "héllo 👋"
            ),
            r#"Claude Code command args: ["claude","-p","<prompt redacted: 8 chars>"]"#
        );
    }
}
