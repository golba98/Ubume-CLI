//! Runs on the Local provider: resolving the exact loaded model, its context window and
//! capabilities before the harness starts, then handing the run to the local harness while
//! recording which models executed tools successfully.

use std::sync::Arc;
use std::time::Duration;

use ubume_json::{Tri, Value};
use ubume_text::js;

use super::models::{raw_value, set_or_remove};
use super::validation::run_detached;
use super::{FRESH_MS, Shared, hash_local_evidence};
use crate::cancel::CancelToken;
use crate::computer_use::browser::tools::is_truthy;
use crate::http::HttpClient;
use crate::latch::Latch;
use crate::provider_launcher::local_connection::local_backend_settings;
use crate::provider_launcher::types::{LocalBackendId, ProviderId, ProviderInteractionMode};
use crate::provider_runtime::capability_profile::ResolveModelCapabilityProfileOptions;
use crate::provider_runtime::context_metadata::ResolveModelContextLengthOptions;
use crate::provider_runtime::local_backends::{
    RequestLimits, UnslothConnectionOptions, derive_lm_studio_api_root, fetch_lm_studio_models,
    js_ordered, resolve_unsloth_connection, spread, unsloth_model_id,
};
use crate::provider_runtime::local_harness::config::resolve_default_max_output_tokens;
use crate::provider_runtime::local_interaction::local_interaction_mode;
use crate::provider_runtime::types::{
    ProviderChatRequest, ResolvedLocalAgentConfig, RouteReadiness,
};
use crate::providers::run_control::RunControl;
use crate::providers::types::{
    BackendProgressUpdate, ProviderEvent, ProviderEventKind, RunHandlers, SharedRunHandlers,
    ToolApprovalRequest, ToolApprovalResult,
};
use crate::session::types::{RunProgressSource, ToolStatus};

/// The largest delay a timeout signal accepts, in milliseconds.
const MAX_SIGNAL_TIMEOUT_MS: f64 = 9_007_199_254_740_991.0;

/// The delay of a timeout signal of `ms` milliseconds, or the error such a signal refuses
/// it with.
fn signal_timeout(ms: f64) -> Result<Duration, String> {
    let whole = ms.trunc();
    if whole.is_nan() || whole < 0.0 || whole > MAX_SIGNAL_TIMEOUT_MS {
        return Err(format!(
            "Value {} is outside the range [0, 9007199254740991]",
            js::number_to_string(ms)
        ));
    }
    Ok(Duration::from_secs_f64(ms.max(0.0) / 1000.0))
}

/// `a ?? b` for optional JSON values.
fn nullish_or<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        Some(value) if !value.is_null() => Some(value),
        _ => b,
    }
}

/// The server a request runs on: its route's, else its settings', else LM Studio.
fn request_backend(request: &ProviderChatRequest) -> LocalBackendId {
    request
        .route
        .local_backend
        .or_else(|| {
            request
                .local_config
                .value()
                .and_then(|config| config.local_backend)
        })
        .unwrap_or(LocalBackendId::LmStudio)
}

/// See [`super::LocalRuntime::resolve_local_agent_config`].
pub(super) fn resolve_local_agent_config(
    shared: &Shared,
    request: &ProviderChatRequest,
    cancel: &CancelToken,
    fetch: Option<&dyn HttpClient>,
) -> Result<ResolvedLocalAgentConfig, String> {
    let limits = RequestLimits::with_timeout(cancel, signal_timeout(shared.local_timeout_ms)?);
    let http: &dyn HttpClient = fetch.unwrap_or(&*shared.http);
    let backend = request_backend(request);
    let model_id = request.route.model_id.as_str();
    let configured = shared.configured();
    let effective = match &request.local_config {
        Tri::Absent => configured.as_ref(),
        Tri::Null => None,
        Tri::Value(config) => Some(config),
    };
    let mut config = shared.resolve(effective, Some(backend));
    let mut raw_metadata: Option<Value> = None;

    if backend == LocalBackendId::Unsloth {
        let options = UnslothConnectionOptions {
            base_url: Some(config.base_url.clone()),
            api_key: Some(config.api_key.clone()),
            ..UnslothConnectionOptions::new(shared.host.env.clone(), shared.host.platform)
        };
        let connection = resolve_unsloth_connection(http, &options, limits)?;
        config.base_url = connection.base_url.clone();
        config.api_key = connection.api_key.clone();
        let served = connection
            .models
            .iter()
            .find(|model| {
                unsloth_model_id(model) == model_id
                    && model.get("loaded") == Some(&Value::Bool(true))
            })
            .ok_or_else(|| {
                format!(
                    "Selected Unsloth model \"{model_id}\" is not loaded or served at {}. Load that exact model yourself before retrying.",
                    config.base_url
                )
            })?;
        let status = match &connection.status {
            Some(status)
                if status.get("active_model").and_then(Value::as_str) == Some(model_id) =>
            {
                status
            }
            _ => served,
        };
        let mut raw = served.clone();
        spread(&mut raw, status);
        raw.insert("supports_streaming".into(), Value::Bool(true));
        set_or_remove(
            &mut raw,
            "supports_tool_calls",
            nullish_or(
                status.get("supports_tools"),
                served.get("supports_tool_calls"),
            ),
        );
        raw.insert("supports_system_prompt".into(), Value::Bool(true));
        set_or_remove(
            &mut raw,
            "supports_vision",
            nullish_or(status.get("is_vision"), served.get("supports_vision")),
        );
        raw_metadata = Some(Value::Object(js_ordered(raw)));
    } else {
        let key = shared.key(&config);
        let now = shared.now();
        let fresh = shared
            .state()
            .discovery
            .get(&key)
            .filter(|cache| cache.config_key == key && now - cache.checked_at < FRESH_MS)
            .cloned();
        let api_root = derive_lm_studio_api_root(&config.base_url);
        let inventory = match (&fresh, &api_root) {
            (None, Some(root)) => {
                fetch_lm_studio_models(http, root, Some(&config.api_key), true, limits)?
            }
            _ => None,
        };
        let discovered = match &inventory {
            Some(list) => list
                .data
                .iter()
                .find(|model| model.id() == model_id)
                .map(|model| Value::Object(model.record().clone())),
            None => fresh.as_ref().and_then(|cache| {
                cache
                    .result
                    .models
                    .iter()
                    .find(|model| model.model_id == model_id)
                    .map(|model| raw_value(&model.raw))
            }),
        };
        let fresh_ready = fresh
            .as_ref()
            .is_some_and(|cache| cache.result.status == RouteReadiness::Ready);
        if (inventory.is_some() || fresh_ready) && !is_truthy(discovered.as_ref()) {
            return Err(format!(
                "Selected Local model \"{model_id}\" is not available on this connection. Load that exact model yourself before retrying; Ubume will not load or substitute a model."
            ));
        }
        if let Some(Value::Object(record)) = &discovered {
            if record.get("state").and_then(Value::as_str) == Some("not-loaded") {
                return Err(format!(
                    "Selected Local model \"{model_id}\" is not loaded. Load that exact model explicitly; no different model was selected."
                ));
            }
            raw_metadata = discovered.clone();
        }
    }

    let settings = local_backend_settings(request.local_config.value(), backend);
    let connection_key = shared.key(&config);
    let context = shared
        .contexts
        .resolve_cached(&ResolveModelContextLengthOptions {
            provider_id: ProviderId::Local,
            model_id,
            provider_config: Some(&settings),
            raw_metadata: raw_metadata.as_ref(),
            connection_key: Some(&connection_key),
        });
    let capabilities = shared
        .capabilities
        .resolve(&ResolveModelCapabilityProfileOptions {
            provider_id: ProviderId::Local,
            model_id,
            provider_config: Some(&settings),
            raw_metadata: raw_metadata.as_ref(),
            connection_key: Some(&connection_key),
        });
    let configured_model = settings
        .models
        .as_ref()
        .and_then(|models| models.get(model_id));
    let configured_context = configured_model.and_then(|model| model.context_length);
    let known_context = context.context_length.or(configured_context);
    let max_tokens = capabilities
        .max_output_tokens
        .or_else(|| configured_model.and_then(|model| model.max_output_tokens))
        .unwrap_or_else(|| resolve_default_max_output_tokens(known_context.map(|n| n as f64)));
    let vision_advertised = raw_metadata
        .as_ref()
        .and_then(|raw| raw.get("supports_vision"))
        == Some(&Value::Bool(true));
    Ok(ResolvedLocalAgentConfig {
        local_backend: backend,
        base_url: config.base_url,
        api_key: config.api_key,
        model_id: model_id.to_string(),
        context_window: known_context.unwrap_or(32_768),
        max_tokens,
        supports_streaming: capabilities.supports_streaming,
        supports_tool_calls: capabilities.supports_tool_calls,
        supports_system_prompt: capabilities.supports_system_prompt,
        supports_vision: capabilities.supports_vision.unwrap_or(vision_advertised),
    })
}

/// Handlers that record when a model completes a tool before passing the report on.
struct EvidenceHandlers {
    inner: SharedRunHandlers,
    shared: Arc<Shared>,
    key: String,
}

impl RunHandlers for EvidenceHandlers {
    fn event(&self, event: ProviderEvent) {
        if let ProviderEvent::ToolActivity(activity) = &event
            && activity.status == ToolStatus::Completed
        {
            let now = self.shared.now();
            self.shared
                .state()
                .tool_evidence
                .insert(self.key.clone(), now);
        }
        self.inner.event(event);
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        kind == ProviderEventKind::ToolActivity || self.inner.handles(kind)
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.inner.tool_approval(request, withdrawn)
    }
}

fn progress(handlers: &dyn RunHandlers, id: &str, source: RunProgressSource, text: &str) {
    handlers.event(ProviderEvent::Progress(BackendProgressUpdate {
        id: id.to_string(),
        source,
        text: text.to_string(),
    }));
}

/// Resolves the connection and hands the run to the harness. `Ok(None)` when the run was
/// cancelled before the harness started.
fn execute(
    shared: &Arc<Shared>,
    request: ProviderChatRequest,
    handlers: &SharedRunHandlers,
    abort: &CancelToken,
) -> Result<Option<String>, String> {
    let resolved = resolve_local_agent_config(shared, &request, abort, None)?;
    if abort.is_cancelled() {
        return Ok(None);
    }
    let interaction = request
        .local_config
        .value()
        .and_then(|config| config.interaction_mode);
    let chat_only = local_interaction_mode(interaction, resolved.supports_tool_calls)
        == ProviderInteractionMode::Chat;
    progress(
        handlers.as_ref(),
        "local-connection",
        RunProgressSource::Activity,
        &format!(
            "Local {} · {} · loaded context {} tokens · {}.",
            resolved.local_backend.id(),
            resolved.model_id,
            js::to_locale_string_en_us(resolved.context_window as f64),
            if resolved.supports_streaming == Some(false) {
                "JSON responses"
            } else {
                "streaming"
            }
        ),
    );
    if chat_only {
        progress(
            handlers.as_ref(),
            "local-chat-mode",
            RunProgressSource::Activity,
            "Chat-only model: replies are available; file, command and browser tools are unavailable.",
        );
    }
    if !chat_only && resolved.context_window <= 32_768 {
        progress(
            handlers.as_ref(),
            "local-tool-budget",
            RunProgressSource::Activity,
            "Small-context tool budget: coding, command jobs, planning and available browser tools. Advanced Harness orchestration schemas are omitted to retain task context.",
        );
    }
    let wrapped: SharedRunHandlers = Arc::new(EvidenceHandlers {
        inner: Arc::clone(handlers),
        shared: Arc::clone(shared),
        key: hash_local_evidence(&resolved.base_url, &resolved.model_id),
    });
    let request = ProviderChatRequest {
        resolved_local_agent_config: Some(resolved),
        ..request
    };
    shared
        .harness
        .run_local_harness(request, wrapped, abort)
        .map(Some)
        .map_err(|error| error.message)
}

/// Starts a run: reports the run control and the first progress at once, then resolves the
/// connection and runs the harness on a thread of its own. The returned token cancels the
/// run; a cancelled run reports nothing more and stops once the harness has let go.
pub(super) fn run(
    shared: &Arc<Shared>,
    request: ProviderChatRequest,
    handlers: SharedRunHandlers,
) -> CancelToken {
    let control = RunControl::new(handlers.as_ref());
    let chat_requested = request
        .local_config
        .value()
        .and_then(|config| config.interaction_mode)
        == Some(ProviderInteractionMode::Chat);
    progress(
        handlers.as_ref(),
        "local-route",
        RunProgressSource::Stdout,
        if chat_requested {
            "Local chat-only mode: file, command and browser tools are disabled."
        } else {
            "Connecting to Local model"
        },
    );
    let abort = CancelToken::new();
    let work = control.track(Latch::new());
    {
        let shared = Arc::clone(shared);
        let abort = abort.clone();
        let control = control.clone();
        run_detached("local-run", move || {
            let backend = request_backend(&request);
            let model_id = request.route.model_id.clone();
            let outcome = execute(&shared, request, &handlers, &abort);
            if !abort.is_cancelled() {
                match outcome {
                    Ok(Some(text)) => handlers.event(ProviderEvent::Response(text)),
                    Ok(None) => {}
                    Err(detail) => {
                        let message = if detail.starts_with("Local agent request failed")
                            || detail.starts_with("Local Harness")
                        {
                            detail
                        } else {
                            format!(
                                "Local agent request failed: {detail}\nBackend: {}\nModel: {model_id}",
                                backend.id()
                            )
                        };
                        handlers.event(ProviderEvent::error(message));
                    }
                }
            }
            work.set();
            control.finish();
        });
    }
    let token = CancelToken::new();
    token.on_cancel(move || {
        abort.cancel();
        control.finish();
    });
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_signals_refuse_negative_and_unbounded_delays() {
        assert_eq!(signal_timeout(1500.0), Ok(Duration::from_millis(1500)));
        assert_eq!(signal_timeout(-0.5), Ok(Duration::ZERO));
        assert_eq!(
            signal_timeout(-5.0).unwrap_err(),
            "Value -5 is outside the range [0, 9007199254740991]"
        );
        assert_eq!(
            signal_timeout(f64::INFINITY).unwrap_err(),
            "Value Infinity is outside the range [0, 9007199254740991]"
        );
        assert_eq!(
            signal_timeout(1e21).unwrap_err(),
            "Value 1e+21 is outside the range [0, 9007199254740991]"
        );
    }

    #[test]
    fn nullish_values_fall_through() {
        let null = Value::Null;
        let yes = Value::Bool(true);
        assert_eq!(nullish_or(Some(&null), Some(&yes)), Some(&yes));
        assert_eq!(nullish_or(Some(&yes), None), Some(&yes));
        assert_eq!(nullish_or(None, Some(&null)), Some(&null));
    }
}
