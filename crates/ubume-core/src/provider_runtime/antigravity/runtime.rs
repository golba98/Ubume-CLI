//! The Google provider runtime: validates that the configured executable is `agy` and that
//! it is signed in, keeps the model list `agy models` reported for the current connection,
//! probes reasoning support, and starts runs.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use ubume_json::Tri;
use ubume_text::js;

use super::models::{
    agy_effort_metadata, antigravity_model_label, get_agy_model_selector, normalize_cached_models,
    parse_agy_models_output,
};
use super::run::{AgyLauncher, AgyRunOptions, agy_process_launcher, run_antigravity_with_runner};
use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::env::Platform;
use crate::executables::antigravity_executable::{VerifyAgyOptions, verify_agy_executable};
use crate::executables::executable_resolver::{
    AgyResolveOptions, RunCommandFn, build_spawn_spec, default_run_command, resolve_agy_executable,
};
use crate::host::Host;
use crate::latch::Latch;
use crate::models::model_cache::load_cached_provider_models_for;
use crate::models::model_catalog::{CatalogContext, ModelCatalog, ModelStamp, catalog_context_key};
use crate::models::model_selection::resolve_catalog_model;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, run_command_to_completion,
};
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::types::ProviderWorkspaceOverride;
use crate::provider_runtime::execution::ExecutionClock;
use crate::provider_runtime::failures::pattern::JsRegex;
use crate::provider_runtime::failures::{
    ProviderFailure, ProviderFailureKind, classify_provider_failure,
};
use crate::provider_runtime::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, ModelRefreshState, ProviderBackendKind,
    ProviderChatRequest, ProviderId, ProviderModel, ProviderModelDiscoveryResult,
    ProviderRouteValidationRequest, ProviderRouteValidationResult, ProviderRuntime,
    ReasoningControl, RefreshModelsOptions, RouteReadiness,
};
use crate::providers::run_control::RunControl;
use crate::providers::types::{
    BackendProgressUpdate, ProviderEvent, ProviderEventKind, RunHandlers, SharedRunHandlers,
    ToolApprovalRequest, ToolApprovalResult,
};
use crate::session::types::RunProgressSource;

/// How long `agy models` and the `/effort` probe may take, in milliseconds.
pub const ANTIGRAVITY_VALIDATION_TIMEOUT_MS: f64 = 10_000.0;
/// What to do when `agy` cannot be found.
pub const ANTIGRAVITY_ROUTE_SETUP_MESSAGE: &str =
    "`agy` command not found. Install Antigravity CLI or set AGY_EXECUTABLE to the full path.";

/// Standard error of `agy models` that asks the user to sign in.
static SIGN_IN_REQUIRED: std::sync::LazyLock<JsRegex> =
    std::sync::LazyLock::new(|| JsRegex::new("auth|login|unauthorized|401", true));
/// A model label that advertises a thinking variant, whose effort control is probed.
static THINKING_LABEL: std::sync::LazyLock<JsRegex> =
    std::sync::LazyLock::new(|| JsRegex::new(r"\(Thinking\)", true));

/// What the runtime knows about the current connection.
#[derive(Debug)]
struct AgyState {
    route_validated: bool,
    resolved_executable: String,
    discovered: Option<Vec<ProviderModel>>,
    catalog_verified: bool,
    active_context: String,
    generation: u64,
}

impl Default for AgyState {
    fn default() -> Self {
        AgyState {
            route_validated: false,
            resolved_executable: "agy".to_string(),
            discovered: None,
            catalog_verified: false,
            active_context: String::new(),
            generation: 0,
        }
    }
}

impl AgyState {
    /// Forgets everything learned about another connection.
    fn switch_context(&mut self, key: String) {
        self.active_context = key;
        self.route_validated = false;
        self.discovered = None;
        self.catalog_verified = false;
        self.generation += 1;
    }
}

/// What [`AntigravityRuntime::discover_agy_models`] runs.
pub struct DiscoverAgyOptions<'a> {
    /// The resolved `agy` executable.
    pub executable: &'a str,
    /// The folder `agy models` runs in.
    pub cwd: &'a str,
    /// Runs `agy models` to its result; a real process when absent.
    pub run_command: Option<RunCommandFn<'a>>,
    /// The platform whose launch rules apply.
    pub platform: Platform,
    /// Cancels the command; a cancelled discovery publishes nothing.
    pub signal: Option<&'a CancelToken>,
}

/// What [`AntigravityRuntime::validate_antigravity_route`] checks.
#[derive(Default)]
pub struct ValidateAgyOptions<'a> {
    /// The workspace; the host's working folder when absent.
    pub cwd: Option<&'a str>,
    /// The `antigravityCommandPath` setting.
    pub configured_path: Option<&'a str>,
    /// Runs each check command to its result; real processes when absent.
    pub run_command: Option<RunCommandFn<'a>>,
    /// The platform whose launch rules apply; the host's when absent.
    pub platform: Option<Platform>,
    /// Cancels the checks.
    pub signal: Option<&'a CancelToken>,
    /// Checks again even when this connection was already validated.
    pub force_refresh: bool,
}

/// What [`resolve_agy_reasoning_capability`] probes with.
pub struct AgyProbeOptions<'a> {
    /// The resolved `agy` executable.
    pub executable: &'a str,
    /// The folder the probe runs in.
    pub cwd: &'a str,
    /// Cancels the probe; a cancelled probe changes nothing.
    pub signal: Option<&'a CancelToken>,
    /// Runs the probe to completion; a real process when absent.
    pub run_command: Option<RunCommandFn<'a>>,
}

fn text(value: &str) -> DiagnosticValue {
    DiagnosticValue::Text(value.to_string())
}

fn exit_code(result: &CommandResult) -> DiagnosticValue {
    result.exit_code.map_or(DiagnosticValue::Null, |code| {
        DiagnosticValue::Number(code as f64)
    })
}

fn diagnostics<const N: usize>(entries: [(&str, DiagnosticValue); N]) -> Option<Diagnostics> {
    Some(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn not_configured(
    message: String,
    diagnostics: Option<Diagnostics>,
) -> ProviderRouteValidationResult {
    ProviderRouteValidationResult {
        discovery: None,
        failure: None,
        status: RouteReadiness::NotConfigured,
        provider_id: ProviderId::Google,
        backend_kind: ProviderBackendKind::Unavailable,
        message: Some(message),
        diagnostics,
    }
}

fn failure(kind: ProviderFailureKind, message: &str, retryable: bool) -> ProviderFailure {
    ProviderFailure {
        kind,
        message: message.to_string(),
        retryable,
        retry_after_ms: None,
        elapsed_ms: None,
        timeout_phase: None,
    }
}

/// The reasoning control `agy` reports for `model` through its `/effort` command; `None`
/// when the model's control is already known, the probe fails or is cancelled, or its
/// output changes nothing. An error means the probe's command line could not be built.
fn probe_reasoning(
    model: &ProviderModel,
    options: &AgyProbeOptions<'_>,
    host: &Host,
) -> Result<Option<ProviderModel>, String> {
    if model
        .reasoning_control
        .as_ref()
        .is_some_and(|control| !matches!(control, ReasoningControl::Unknown))
    {
        return Ok(None);
    }
    let args = [
        "--model",
        &model.model_id,
        "-p",
        "/effort",
        "--output-format",
        "json",
    ]
    .map(str::to_string);
    let spawn = build_spawn_spec(options.executable, &args, host.platform, host)?;
    let spec = CommandSpec {
        executable: spawn.executable,
        args: spawn.args,
        cwd: options.cwd.to_string(),
        timeout_ms: Some(ANTIGRAVITY_VALIDATION_TIMEOUT_MS),
        signal: options.signal.cloned(),
        ..CommandSpec::default()
    };
    let response = match options.run_command {
        Some(run) => run(spec)?,
        None => run_command_to_completion(spec, host)?,
    };
    let cancelled = options.signal.is_some_and(CancelToken::is_cancelled);
    if !cancelled && response.status == CommandStatus::Completed && response.exit_code == Some(0) {
        Ok(agy_effort_metadata(model, &response.stdout))
    } else {
        Ok(None)
    }
}

/// Asks `agy --model <id> -p /effort --output-format json` which reasoning levels a model
/// offers, for a model whose control is not known yet, and returns the model with them.
/// The model is returned unchanged when its control is known or the probe fails. An error
/// means the probe's command line could not be built.
pub fn resolve_agy_reasoning_capability(
    model: &ProviderModel,
    options: &AgyProbeOptions<'_>,
    host: &Host,
) -> Result<ProviderModel, String> {
    Ok(probe_reasoning(model, options, host)?.unwrap_or_else(|| model.clone()))
}

/// The runtime's shared parts, used by its methods and by the threads its runs start.
struct AgyShared {
    host: Host,
    catalog: ModelCatalog,
    clock: Arc<dyn Clock>,
    launcher: AgyLauncher,
    timers: Option<Arc<dyn ExecutionClock>>,
    state: Mutex<AgyState>,
}

/// The Google provider, run through the Antigravity CLI (`agy`).
///
/// What it learns about the current connection (whether the route was validated, the
/// resolved executable, the discovered models) belongs to this value; a change of workspace
/// or executable forgets it, and work started for an older connection cannot publish.
pub struct AntigravityRuntime {
    shared: Arc<AgyShared>,
}

impl AntigravityRuntime {
    /// A runtime that starts real processes on `host`, amends models in `catalog` and
    /// stamps results with `clock`.
    pub fn new(host: Host, catalog: ModelCatalog, clock: Arc<dyn Clock>) -> AntigravityRuntime {
        let launcher = agy_process_launcher(host.clone());
        AntigravityRuntime::with_launcher(host, catalog, clock, launcher, None)
    }

    /// [`AntigravityRuntime::new`] with another way to start runs and, when given, another
    /// clock for run deadlines.
    pub fn with_launcher(
        host: Host,
        catalog: ModelCatalog,
        clock: Arc<dyn Clock>,
        launcher: AgyLauncher,
        timers: Option<Arc<dyn ExecutionClock>>,
    ) -> AntigravityRuntime {
        AntigravityRuntime {
            shared: Arc::new(AgyShared {
                host,
                catalog,
                clock,
                launcher,
                timers,
                state: Mutex::new(AgyState::default()),
            }),
        }
    }

    /// Reads `agy models` (time-limited) and keeps the list when it is the current
    /// connection's. Without a usable list the last successful discovery saved in the model
    /// cache is returned, unverified. An error means the command could not be started.
    pub fn discover_agy_models(
        &self,
        options: &DiscoverAgyOptions<'_>,
    ) -> Result<ProviderModelDiscoveryResult, String> {
        self.shared.discover_agy_models(options)
    }

    /// Checks that the configured executable is `agy`, then that `agy models` lists models,
    /// without sending a prompt. A connection already validated is not checked again unless
    /// asked to. An error means a command could not be started.
    pub fn validate_antigravity_route(
        &self,
        options: &ValidateAgyOptions<'_>,
    ) -> Result<ProviderRouteValidationResult, String> {
        self.shared.validate_antigravity_route(options)
    }

    /// Forgets the validated route and the discovered models, so work already started cannot
    /// publish.
    pub fn reset_route_validation_cache_for_tests(&self) {
        let mut state = self.shared.lock();
        let generation = state.generation;
        *state = AgyState {
            generation: generation + 1,
            ..AgyState::default()
        };
    }

    /// The models runs use: the current connection's discovery, else the saved list.
    pub fn active_models(&self) -> Vec<ProviderModel> {
        self.shared.active_models().0
    }

    /// The label shown for a Google model id. The execution id is never changed.
    pub fn model_label(&self, model_id: &str) -> String {
        antigravity_model_label(model_id, &self.shared.active_models().0)
    }

    /// The executable the last successful check resolved; `agy` before any.
    pub fn resolved_executable(&self) -> String {
        self.shared.lock().resolved_executable.clone()
    }
}

impl AgyShared {
    fn lock(&self) -> MutexGuard<'_, AgyState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last successful discovery saved in the model cache.
    fn cached_models(&self) -> Vec<ProviderModel> {
        let cached = load_cached_provider_models_for(&self.host, ProviderId::Google.id())
            .or_else(|| load_cached_provider_models_for(&self.host, "antigravity"));
        normalize_cached_models(cached.map(|entry| entry.models).unwrap_or_default())
    }

    /// The models runs use, and whether they are this connection's own discovery.
    fn active_models(&self) -> (Vec<ProviderModel>, bool) {
        if let Some(models) = &self.lock().discovered {
            return (models.clone(), true);
        }
        (self.cached_models(), false)
    }

    fn context_key(&self, cwd: &str, executable: &str) -> String {
        catalog_context_key(
            &self.host,
            ProviderId::Google,
            &CatalogContext {
                provider_config: Some(ProviderWorkspaceOverride {
                    antigravity_command_path: Some(executable.to_string()),
                    ..ProviderWorkspaceOverride::default()
                }),
                ..CatalogContext::new(cwd)
            },
        )
    }

    fn discover_agy_models(
        &self,
        options: &DiscoverAgyOptions<'_>,
    ) -> Result<ProviderModelDiscoveryResult, String> {
        let generation = {
            let mut state = self.lock();
            state.generation += 1;
            state.generation
        };
        let spawn = build_spawn_spec(
            options.executable,
            &["models".to_string()],
            options.platform,
            &self.host,
        )?;
        let spec = CommandSpec {
            executable: spawn.executable,
            args: spawn.args,
            cwd: options.cwd.to_string(),
            timeout_ms: Some(ANTIGRAVITY_VALIDATION_TIMEOUT_MS),
            signal: options.signal.cloned(),
            ..CommandSpec::default()
        };
        let result = match options.run_command {
            Some(run) => run(spec)?,
            None => default_run_command(spec, &self.host)?,
        };
        let listed = result.status == CommandStatus::Completed && result.exit_code == Some(0);
        let models = if listed {
            parse_agy_models_output(&result.stdout)
        } else {
            Vec::new()
        };
        let cancelled = options.signal.is_some_and(CancelToken::is_cancelled);
        if listed && (!models.is_empty() || js::trim(&result.stdout).is_empty()) {
            {
                let mut state = self.lock();
                if !cancelled && generation == state.generation {
                    state.discovered = Some(models.clone());
                    state.catalog_verified = true;
                }
            }
            return Ok(ProviderModelDiscoveryResult {
                complete: Some(true),
                status: RouteReadiness::Ready,
                provider_id: ProviderId::Google,
                backend_kind: ProviderBackendKind::AntigravityCliAuth,
                message: Some(format!("Loaded {} models from agy models.", models.len())),
                models,
                diagnostics: diagnostics([
                    ("modelSource", text("agy-models-command")),
                    ("modelsExitCode", exit_code(&result)),
                    ("modelsStatus", text(result.status.id())),
                ]),
                local_backend: None,
                freshness: Some(InventoryFreshness::Verified),
                refresh_state: None,
                verified_at: Some(self.clock.now_ms()),
            });
        }
        {
            let mut state = self.lock();
            if !cancelled && generation == state.generation {
                state.catalog_verified = false;
            }
        }
        let cached = self.cached_models();
        let found = !cached.is_empty();
        Ok(ProviderModelDiscoveryResult {
            complete: None,
            status: if found {
                RouteReadiness::Ready
            } else {
                RouteReadiness::NotConfigured
            },
            provider_id: ProviderId::Google,
            backend_kind: if found {
                ProviderBackendKind::AntigravityCliAuth
            } else {
                ProviderBackendKind::Unavailable
            },
            models: cached,
            message: Some(if found {
                "Live agy model metadata is unavailable; using the last successful discovery."
                    .to_string()
            } else {
                "Google model metadata is unavailable. Run Refresh models after checking `agy models`."
                    .to_string()
            }),
            diagnostics: diagnostics([
                (
                    "modelSource",
                    text(if found { "cache" } else { "unavailable" }),
                ),
                ("modelsExitCode", exit_code(&result)),
                ("modelsStatus", text(result.status.id())),
            ]),
            local_backend: None,
            freshness: Some(InventoryFreshness::Unverified),
            refresh_state: Some(if SIGN_IN_REQUIRED.is_match(&result.stderr) {
                ModelRefreshState::AuthRequired
            } else {
                ModelRefreshState::Failed
            }),
            verified_at: None,
        })
    }

    fn validate_antigravity_route(
        &self,
        options: &ValidateAgyOptions<'_>,
    ) -> Result<ProviderRouteValidationResult, String> {
        let resolved = match resolve_agy_executable(
            AgyResolveOptions {
                cwd: options.cwd,
                configured_path: options.configured_path,
                run_command: options.run_command,
            },
            &self.host,
            &RealFiles,
        ) {
            Ok(resolved) => resolved,
            Err(_) => {
                return Ok(not_configured(
                    ANTIGRAVITY_ROUTE_SETUP_MESSAGE.to_string(),
                    diagnostics([("resolvedCommand", DiagnosticValue::Null)]),
                ));
            }
        };
        let cwd = options.cwd.unwrap_or(&self.host.cwd);
        let key = self.context_key(cwd, &resolved);
        {
            let mut state = self.lock();
            if key != state.active_context {
                state.switch_context(key.clone());
            }
            if let Some(discovered) = &state.discovered
                && !options.force_refresh
                && state.route_validated
                && !discovered.is_empty()
            {
                return Ok(ProviderRouteValidationResult {
                    discovery: None,
                    failure: None,
                    status: RouteReadiness::Ready,
                    provider_id: ProviderId::Google,
                    backend_kind: ProviderBackendKind::AntigravityCliAuth,
                    message: Some(format!("Google Antigravity CLI found at: {resolved}")),
                    diagnostics: diagnostics([
                        ("resolvedCommand", text(&resolved)),
                        ("modelSource", text("session-cache")),
                        (
                            "modelCatalogVerified",
                            DiagnosticValue::Bool(state.catalog_verified),
                        ),
                        (
                            "discoveredModelCount",
                            DiagnosticValue::Number(discovered.len() as f64),
                        ),
                    ]),
                });
            }
        }

        if let Err(message) = verify_agy_executable(
            &resolved,
            &VerifyAgyOptions {
                cwd: cwd.to_string(),
                signal: options.signal.cloned(),
                platform: options.platform,
                run_command: options.run_command,
            },
            &self.host,
        ) {
            return Ok(not_configured(
                message,
                diagnostics([("resolvedCommand", text(&resolved))]),
            ));
        }

        self.lock().resolved_executable = resolved.clone();
        let discovery = self.discover_agy_models(&DiscoverAgyOptions {
            executable: &resolved,
            cwd,
            run_command: options.run_command,
            platform: options.platform.unwrap_or(self.host.platform),
            signal: options.signal,
        })?;
        let cancelled = options.signal.is_some_and(CancelToken::is_cancelled);
        let ready = {
            let mut state = self.lock();
            let current = state.active_context == key;
            let ready = discovery.status == RouteReadiness::Ready
                && discovery.refresh_state != Some(ModelRefreshState::AuthRequired)
                && !cancelled
                && current;
            if current {
                state.route_validated = ready;
            }
            ready
        };
        let message = if ready {
            Some(format!("Google Antigravity CLI found at: {resolved}"))
        } else {
            discovery.message.clone()
        };
        let failure = match &discovery.message {
            Some(message) if !ready && !message.is_empty() => Some(
                if discovery.refresh_state == Some(ModelRefreshState::AuthRequired) {
                    failure(ProviderFailureKind::Authentication, message, false)
                } else {
                    classify_provider_failure(message, None)
                },
            ),
            _ => None,
        };
        let source = discovery
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.get("modelSource"))
            .filter(|value| !matches!(value, DiagnosticValue::Null))
            .cloned()
            .unwrap_or_else(|| text("unavailable"));
        Ok(ProviderRouteValidationResult {
            discovery: None,
            failure,
            status: if ready {
                RouteReadiness::Ready
            } else {
                RouteReadiness::NotConfigured
            },
            provider_id: ProviderId::Google,
            backend_kind: ProviderBackendKind::AntigravityCliAuth,
            message,
            diagnostics: diagnostics([
                ("resolvedCommand", text(&resolved)),
                ("modelSource", source),
                (
                    "modelCatalogVerified",
                    DiagnosticValue::Bool(
                        discovery.freshness == Some(InventoryFreshness::Verified),
                    ),
                ),
                (
                    "discoveredModelCount",
                    DiagnosticValue::Number(discovery.models.len() as f64),
                ),
            ]),
        })
    }

    /// The catalog's copy of `model`, when the catalog holds this runtime's own copy of it:
    /// the model comes from this connection's discovery (`own`) and the catalog's entry with
    /// its model id is that same model. Only that copy may later be amended.
    fn catalog_copy(&self, model: &ProviderModel, own: bool) -> Option<ModelStamp> {
        if !own {
            return None;
        }
        let snapshot = self.catalog.get(ProviderId::Google)?;
        let (current, stamp) = snapshot.find_model(&model.model_id)?;
        (current == model).then_some(stamp)
    }

    /// Replaces the catalog's copy of a model by `hydrated`, unless the catalog has replaced
    /// that copy since it was read.
    fn amend_catalog(&self, model_id: &str, hydrated: &ProviderModel, copy: Option<ModelStamp>) {
        let Some(stamp) = copy else {
            return;
        };
        let hydrated = hydrated.clone();
        self.catalog
            .amend_model(ProviderId::Google, model_id, move |_| hydrated, Some(stamp));
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Result<ProviderRouteValidationResult, String> {
        let result = self.validate_antigravity_route(&ValidateAgyOptions {
            cwd: Some(&request.workspace_root),
            configured_path: request.antigravity_command_path.value().map(String::as_str),
            run_command: None,
            platform: None,
            signal: Some(cancel),
            force_refresh: request.force_refresh == Some(true),
        })?;
        if result.status != RouteReadiness::Ready {
            return Ok(result);
        }
        let route = &request.route;
        let reasoning = route
            .reasoning
            .as_deref()
            .filter(|reasoning| !reasoning.is_empty());
        let validated_context = self.lock().active_context.clone();
        let (models, own) = self.active_models();
        let Some(model) = resolve_catalog_model(&models, &route.model_id).cloned() else {
            let verified = result
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.get("modelCatalogVerified"))
                == Some(&DiagnosticValue::Bool(true));
            if !verified {
                let message = "Google model availability could not be verified. Refresh the catalog or select a cached model.";
                return Ok(ProviderRouteValidationResult {
                    status: RouteReadiness::NotConfigured,
                    message: Some(message.to_string()),
                    failure: Some(failure(ProviderFailureKind::Unknown, message, true)),
                    ..result
                });
            }
            return Ok(ProviderRouteValidationResult {
                status: RouteReadiness::NotConfigured,
                message: Some(format!(
                    "Google model {} is unavailable. Refresh models and select a model explicitly.",
                    route.model_id
                )),
                failure: Some(failure(
                    ProviderFailureKind::ModelUnavailable,
                    &format!("Google model {} is unavailable.", route.model_id),
                    false,
                )),
                ..result
            });
        };
        if reasoning.is_some()
            && model
                .reasoning_control
                .as_ref()
                .is_none_or(|control| matches!(control, ReasoningControl::Unknown))
        {
            let copy = self.catalog_copy(&model, own);
            let executable = match &request.antigravity_command_path {
                Tri::Value(path) => path.clone(),
                _ => self.lock().resolved_executable.clone(),
            };
            let hydrated = probe_reasoning(
                &model,
                &AgyProbeOptions {
                    executable: &executable,
                    cwd: &request.workspace_root,
                    signal: Some(cancel),
                    run_command: None,
                },
                &self.host,
            )?;
            if validated_context != self.lock().active_context || cancel.is_cancelled() {
                return Ok(ProviderRouteValidationResult {
                    status: RouteReadiness::NotConfigured,
                    message: Some(
                        "Google connection changed or validation was canceled. Try again."
                            .to_string(),
                    ),
                    ..result
                });
            }
            if let Some(hydrated) = hydrated {
                self.amend_catalog(&model.model_id, &hydrated, copy);
                let replaced: Vec<ProviderModel> = self
                    .active_models()
                    .0
                    .into_iter()
                    .map(|item| {
                        if item.model_id == model.model_id {
                            hydrated.clone()
                        } else {
                            item
                        }
                    })
                    .collect();
                self.lock().discovered = Some(replaced);
            }
        }
        // A level the model does not take falls away in the run, so only a model without any
        // selector is refused.
        let models = self.active_models().0;
        let selector = get_agy_model_selector(&route.model_id, reasoning, &models)
            .or_else(|| get_agy_model_selector(&route.model_id, None, &models));
        if selector.is_none_or(|selector| selector.is_empty()) {
            let suffix = reasoning.map_or_else(String::new, |reasoning| format!(" / {reasoning}"));
            return Ok(ProviderRouteValidationResult {
                status: RouteReadiness::NotConfigured,
                message: Some(format!(
                    "Google has no supported selector for {}{suffix}. Refresh models and select a supported model and reasoning setting.",
                    route.model_id
                )),
                failure: Some(failure(
                    ProviderFailureKind::ModelConfiguration,
                    "The model and reasoning selector are unsupported.",
                    false,
                )),
                ..result
            });
        }
        Ok(result)
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        let models = self.active_models().0;
        let found = !models.is_empty();
        ProviderModelDiscoveryResult {
            complete: None,
            status: if found {
                RouteReadiness::Ready
            } else {
                RouteReadiness::NotConfigured
            },
            provider_id: ProviderId::Google,
            backend_kind: if found {
                ProviderBackendKind::AntigravityCliAuth
            } else {
                ProviderBackendKind::Unavailable
            },
            models,
            message: (!found)
                .then(|| "Google model metadata is unavailable. Run Refresh models.".to_string()),
            diagnostics: None,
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
    ) -> Result<ProviderModelDiscoveryResult, String> {
        let configured = options
            .provider_config
            .as_ref()
            .and_then(|config| config.antigravity_command_path.as_deref());
        let checked = resolve_agy_executable(
            AgyResolveOptions {
                cwd: Some(&options.cwd),
                configured_path: configured,
                run_command: None,
            },
            &self.host,
            &RealFiles,
        )
        .and_then(|executable| {
            verify_agy_executable(
                &executable,
                &VerifyAgyOptions {
                    cwd: options.cwd.clone(),
                    signal: Some(cancel.clone()),
                    platform: None,
                    run_command: None,
                },
                &self.host,
            )?;
            Ok(executable)
        });
        let Ok(executable) = checked else {
            let cached = self.cached_models();
            let found = !cached.is_empty();
            return Ok(ProviderModelDiscoveryResult {
                complete: None,
                status: if found {
                    RouteReadiness::Ready
                } else {
                    RouteReadiness::NotConfigured
                },
                provider_id: ProviderId::Google,
                backend_kind: if found {
                    ProviderBackendKind::AntigravityCliAuth
                } else {
                    ProviderBackendKind::Unavailable
                },
                models: cached,
                message: Some(if found {
                    "Google Antigravity CLI is unavailable; using the last successful model discovery."
                        .to_string()
                } else {
                    ANTIGRAVITY_ROUTE_SETUP_MESSAGE.to_string()
                }),
                diagnostics: diagnostics([
                    (
                        "modelSource",
                        text(if found { "cache" } else { "unavailable" }),
                    ),
                    ("resolvedCommand", DiagnosticValue::Null),
                ]),
                local_backend: None,
                freshness: Some(InventoryFreshness::Unverified),
                refresh_state: Some(ModelRefreshState::Unavailable),
                verified_at: None,
            });
        };
        let key = self.context_key(&options.cwd, &executable);
        let (refresh_context, refresh_generation) = {
            let mut state = self.lock();
            if key != state.active_context {
                state.switch_context(key);
            }
            state.resolved_executable = executable.clone();
            (state.active_context.clone(), state.generation + 1)
        };
        let result = self.discover_agy_models(&DiscoverAgyOptions {
            executable: &executable,
            cwd: &options.cwd,
            run_command: None,
            platform: self.host.platform,
            signal: Some(cancel),
        })?;
        if result.status != RouteReadiness::Ready
            || result.freshness == Some(InventoryFreshness::Unverified)
            || cancel.is_cancelled()
        {
            return Ok(result);
        }
        let current_model = options
            .provider_config
            .as_ref()
            .and_then(|config| config.current_model.as_deref());
        let probes: Vec<Result<ProviderModel, String>> = thread::scope(|scope| {
            let handles: Vec<_> = result
                .models
                .iter()
                .map(|model| {
                    let wanted = !cancel.is_cancelled()
                        && (THINKING_LABEL.is_match(&model.label)
                            || Some(model.model_id.as_str()) == current_model);
                    let executable = executable.as_str();
                    let cwd = options.cwd.as_str();
                    scope.spawn(move || {
                        if !wanted {
                            return Ok(model.clone());
                        }
                        resolve_agy_reasoning_capability(
                            model,
                            &AgyProbeOptions {
                                executable,
                                cwd,
                                signal: Some(cancel),
                                run_command: None,
                            },
                            &self.host,
                        )
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or_else(|_| {
                        Err("The model probe stopped unexpectedly.".to_string())
                    })
                })
                .collect()
        });
        let models = probes.into_iter().collect::<Result<Vec<_>, String>>()?;
        {
            let mut state = self.lock();
            if !cancel.is_cancelled()
                && state.active_context == refresh_context
                && state.generation == refresh_generation
            {
                state.discovered = Some(models.clone());
            }
        }
        Ok(ProviderModelDiscoveryResult { models, ..result })
    }
}

/// The handlers a run started by the runtime reports to: the caller's, with the run's own
/// run control folded into the runtime's and its outcome finishing it.
struct ChildHandlers {
    outer: SharedRunHandlers,
    control: RunControl,
}

impl RunHandlers for ChildHandlers {
    fn event(&self, event: ProviderEvent) {
        match event {
            ProviderEvent::RunControl(child) => {
                self.control.track(child.stopped);
            }
            ProviderEvent::Response(_) | ProviderEvent::Error { .. } => {
                self.control.finish();
                self.outer.event(event);
            }
            other => self.outer.event(other),
        }
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        kind == ProviderEventKind::RunControl || self.outer.handles(kind)
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.outer.tool_approval(request, withdrawn)
    }
}

/// What the runtime's cancellation reaches.
#[derive(Default)]
struct RunSlot {
    cancelled: bool,
    child: Option<CancelToken>,
}

fn run(
    shared: &Arc<AgyShared>,
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
) -> CancelToken {
    handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
        id: "google-route".to_string(),
        source: RunProgressSource::Stdout,
        text: "Starting Google via Antigravity (agy)".to_string(),
    }));
    let control = RunControl::new(handlers.as_ref());
    let slot = Arc::new(Mutex::new(RunSlot::default()));
    let abort = CancelToken::new();
    let lookup = control.track(Latch::new());
    let token = CancelToken::new();
    {
        let slot = Arc::clone(&slot);
        let abort = abort.clone();
        let control = control.clone();
        token.on_cancel(move || {
            let child = {
                let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
                slot.cancelled = true;
                slot.child.clone()
            };
            abort.cancel();
            if let Some(child) = child {
                child.cancel();
            }
            control.finish();
        });
    }
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        let cancelled = || {
            slot.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .cancelled
        };
        let validation = shared.validate_route(
            &ProviderRouteValidationRequest {
                force_refresh: Some(true),
                provider_config: None,
                route: request.route.clone(),
                workspace_root: request.workspace_root.clone(),
                claude_command_path: Tri::Absent,
                antigravity_command_path: request
                    .antigravity_command_path
                    .clone()
                    .map_or(Tri::Absent, Tri::Value),
                local_config: Tri::Absent,
                local_backend: None,
            },
            &abort,
        );
        let started = validation.and_then(|validation| {
            let executable = match validation
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.get("resolvedCommand"))
            {
                Some(DiagnosticValue::Text(executable)) => Some(executable.clone()),
                _ => None,
            };
            if cancelled() {
                control.finish();
                return Ok(());
            }
            let Some(executable) =
                executable.filter(|_| validation.status == RouteReadiness::Ready)
            else {
                control.finish();
                handlers.event(ProviderEvent::Error {
                    message: validation
                        .message
                        .unwrap_or_else(|| ANTIGRAVITY_ROUTE_SETUP_MESSAGE.to_string()),
                    raw_output: None,
                    failure: validation.failure.map(Box::new),
                });
                return Ok(());
            };
            let child = run_antigravity_with_runner(
                ProviderChatRequest {
                    model_descriptor: None,
                    ..request
                },
                Arc::new(ChildHandlers {
                    outer: Arc::clone(&handlers),
                    control: control.clone(),
                }),
                AgyRunOptions {
                    launcher: Arc::clone(&shared.launcher),
                    executable,
                    platform: shared.host.platform,
                    models: shared.active_models().0,
                    host: shared.host.clone(),
                    clock: Arc::clone(&shared.clock),
                    timers: shared.timers.clone(),
                },
            )?;
            let stop = {
                let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
                slot.child = Some(child.clone());
                slot.cancelled
            };
            if stop {
                child.cancel();
            }
            Ok(())
        });
        if let Err(message) = started {
            control.finish();
            if !cancelled() {
                handlers.event(ProviderEvent::Error {
                    message,
                    raw_output: None,
                    failure: None,
                });
            }
        }
        lookup.set();
    });
    token
}

impl ProviderRuntime for AntigravityRuntime {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Google
    }

    fn label(&self) -> String {
        "Google".to_string()
    }

    fn model_picker_label(&self) -> Option<String> {
        Some("Google".to_string())
    }

    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::AntigravityCliAuth
    }

    fn route_available(&self) -> bool {
        true
    }

    fn route_status(&self) -> String {
        "Routes through the Google Antigravity CLI (`agy`) when installed.".to_string()
    }

    fn route_setup_message(&self) -> Option<String> {
        Some(ANTIGRAVITY_ROUTE_SETUP_MESSAGE.to_string())
    }

    fn launch_available(&self) -> bool {
        true
    }

    fn is_route_configured(&self) -> Option<bool> {
        Some(self.shared.lock().route_validated)
    }

    fn validate_route(
        &self,
        request: &ProviderRouteValidationRequest,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderRouteValidationResult, String>> {
        Some(self.shared.validate_route(request, cancel))
    }

    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        self.shared.discover_models()
    }

    fn refresh_models(
        &self,
        options: &RefreshModelsOptions,
        cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some(self.shared.refresh_models(options, cancel))
    }

    fn run(
        &self,
        request: ProviderChatRequest,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        Some(run(&self.shared, request, handlers))
    }
}
