//! Readiness checks: asks the configured LM Studio or Unsloth Studio server which models it
//! serves, chooses the loaded model to use, and stores the discovery for later lookups.

use std::sync::Arc;

use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use super::models::{
    merge_model_ids, merge_provider_models, model_from_id, parse_models, raw_value,
    select_fallback_local_model, select_loaded_lm_studio_model, set_or_remove,
};
use super::{
    DiagnosticsInput, DiscoveryCache, EndpointCheck, LocalCheckOptions, LocalProviderConfig,
    Shared, hash_local_evidence, preferred_model, timer_delay, validation_from,
};
use crate::cancel::CancelToken;
use crate::http::{HttpClient, Request};
use crate::provider_launcher::types::{LocalBackendId, ProviderId, ProviderWorkspaceOverride};
use crate::provider_runtime::local_backends::{
    LmStudioModelInfo, RequestLimits, UnslothConnection, UnslothConnectionOptions, bearer_value,
    derive_lm_studio_api_root, fetch_lm_studio_models, js_ordered, resolve_unsloth_connection,
    spread, unsloth_model_id,
};
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderModel, ProviderModelDiscoveryResult, ProviderModelSource,
    ProviderRouteValidationResult, RouteReadiness,
};
use crate::time::to_iso_string;

/// What a check is about, fixed when it starts: the server, its resolved settings, the
/// connection identity and this check's generation for that connection.
pub(super) struct PreparedCheck {
    backend: LocalBackendId,
    initial: LocalProviderConfig,
    request_key: String,
}

/// The outcome of a check: its result, and the discovery it stored (or would have stored
/// had it still been current).
pub(super) type CheckOutcome = (ProviderRouteValidationResult, Arc<DiscoveryCache>);

/// Resolves what `options` asks about and starts a new generation for that connection, so
/// that only the newest check of a connection stores its discovery.
pub(super) fn prepare(shared: &Shared, options: &LocalCheckOptions) -> (PreparedCheck, u64) {
    let configured = shared.configured();
    let backend = options
        .local_backend
        .or_else(|| {
            options
                .override_config
                .as_ref()
                .and_then(|config| config.local_backend)
        })
        .or_else(|| configured.as_ref().and_then(|config| config.local_backend))
        .unwrap_or(LocalBackendId::LmStudio);
    let effective: Option<&ProviderWorkspaceOverride> =
        options.override_config.as_ref().or(configured.as_ref());
    let initial = shared.resolve(effective, Some(backend));
    let request_key = shared.key(&initial);
    let generation = {
        let mut state = shared.state();
        let next = state.generations.get(&request_key).copied().unwrap_or(0) + 1;
        state.generations.insert(request_key.clone(), next);
        next
    };
    (
        PreparedCheck {
            backend,
            initial,
            request_key,
        },
        generation,
    )
}

/// Checks the server `options` names now. `signal` cancels the requests; a cancelled
/// check stores nothing.
pub(super) fn check_local_provider(
    shared: &Shared,
    options: &LocalCheckOptions,
    signal: Option<&CancelToken>,
) -> CheckOutcome {
    let (prepared, generation) = prepare(shared, options);
    run_check(shared, options, &prepared, generation, signal)
}

/// Runs a prepared check.
pub(super) fn run_check(
    shared: &Shared,
    options: &LocalCheckOptions,
    prepared: &PreparedCheck,
    generation: u64,
    signal: Option<&CancelToken>,
) -> CheckOutcome {
    let check = Check {
        shared,
        options,
        prepared,
        generation,
        signal,
    };
    if prepared.backend == LocalBackendId::Unsloth {
        check.unsloth()
    } else {
        check.lm_studio()
    }
}

/// One check in progress.
struct Check<'a> {
    shared: &'a Shared,
    options: &'a LocalCheckOptions,
    prepared: &'a PreparedCheck,
    generation: u64,
    signal: Option<&'a CancelToken>,
}

impl Check<'_> {
    /// Stores the discovery and returns it as a validation result.
    fn finish(
        &self,
        result: ProviderModelDiscoveryResult,
        selected_model: Option<String>,
        config_key: String,
        requested_config_key: Option<String>,
    ) -> CheckOutcome {
        let cache = Arc::new(DiscoveryCache {
            config_key,
            requested_config_key,
            result,
            selected_model,
            checked_at: self.shared.now(),
        });
        self.shared.publish(&cache, self.signal, self.generation);
        (validation_from(&cache.result), cache)
    }

    fn http(&self) -> Arc<dyn HttpClient> {
        self.options
            .fetch
            .clone()
            .unwrap_or_else(|| Arc::clone(&self.shared.http))
    }

    /// The message of a failed request: a timed-out check says so, unless its caller gave
    /// up first.
    fn failure(&self, limits: &RequestLimits<'_>, error: String) -> String {
        if limits.expired() && !self.signal.is_some_and(CancelToken::is_cancelled) {
            "Local backend check timed out.".to_string()
        } else {
            error
        }
    }

    fn timeout_ms(&self) -> f64 {
        self.options
            .timeout_ms
            .unwrap_or(self.shared.local_timeout_ms)
    }

    // ─── LM Studio ──────────────────────────────────────────────────────────────────────

    fn lm_studio(&self) -> CheckOutcome {
        let config = &self.prepared.initial;
        let key = self.prepared.request_key.clone();
        let previous_selected = {
            let state = self.shared.state();
            state
                .discovery
                .get(&key)
                .filter(|cache| cache.config_key == key)
                .and_then(|cache| cache.selected_model.clone())
        };
        if !config.enabled {
            let result = self.shared.not_configured_result(
                config,
                "Local provider is disabled in provider config.",
                EndpointCheck::Unavailable,
                None,
            );
            return self.finish(result, preferred_model(config), key, None);
        }
        let http = self.http();
        let idle = CancelToken::new();
        let limits = RequestLimits::with_timeout(
            self.signal.unwrap_or(&idle),
            timer_delay(self.timeout_ms()),
        );
        match self.lm_studio_body(&*http, &key, previous_selected.as_deref(), limits) {
            Ok((result, selected)) => self.finish(result, selected, key, None),
            Err(error) => {
                let failure = self.failure(&limits, error);
                let message = [
                    if failure.contains("timed out") {
                        "Local backend check timed out."
                    } else {
                        "Local provider unavailable"
                    },
                    &format!("Could not reach {}", config.base_url),
                    &failure,
                    "Start LM Studio, load a model, and enable the local server.",
                ]
                .join("\n");
                let result = self.shared.not_configured_result(
                    config,
                    &message,
                    EndpointCheck::Unavailable,
                    Some(&failure),
                );
                self.finish(result, preferred_model(config), key, None)
            }
        }
    }

    /// The part of an LM Studio check whose failures are reported as unreachable.
    fn lm_studio_body(
        &self,
        http: &dyn HttpClient,
        key: &str,
        previous_selected: Option<&str>,
        limits: RequestLimits<'_>,
    ) -> Result<(ProviderModelDiscoveryResult, Option<String>), String> {
        let shared = self.shared;
        let config = &self.prepared.initial;
        let request = Request::get(&format!("{}/models", config.base_url))
            .header("Authorization", &bearer_value(&config.api_key))
            .manual_redirect();
        let response = limits.send(http, request).map_err(|error| error.message)?;
        let status = response.status;
        let ok = response.ok();
        let text = response.text().map_err(|error| error.message)?;
        if !ok {
            let detail = if js::trim(&text).is_empty() {
                String::new()
            } else {
                format!(": {}", js::slice(&sanitize_terminal_output(&text), 0, 300))
            };
            let message = format!(
                "Local provider unavailable\nCould not reach {}\nHTTP {status}{detail}",
                config.base_url
            );
            let result = shared.not_configured_result(
                config,
                &message,
                EndpointCheck::Unavailable,
                Some(&format!("HTTP {status}")),
            );
            return Ok((result, preferred_model(config)));
        }
        let parsed = if js::trim(&text).is_empty() {
            Value::Object(Object::new())
        } else {
            match ubume_json::parse(&text) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let result = shared.not_configured_result(
                        config,
                        "Local provider unavailable\n/v1/models returned invalid JSON.",
                        EndpointCheck::Unavailable,
                        Some("invalid JSON"),
                    );
                    return Ok((result, preferred_model(config)));
                }
            }
        };

        let raw_models = parse_models(&shared.capabilities, &parsed, key);
        let v1_ids: Vec<String> = raw_models
            .iter()
            .map(|model| model.model_id.clone())
            .collect();
        let api_root = derive_lm_studio_api_root(&config.base_url);
        let endpoint = api_root.as_ref().map(|root| format!("{root}/models"));
        let lm_models = match &api_root {
            Some(root) => fetch_lm_studio_models(http, root, Some(&config.api_key), true, limits)?,
            None => None,
        };
        let loaded: Vec<&LmStudioModelInfo> = lm_models
            .iter()
            .flat_map(|list| list.data.iter())
            .filter(|model| model.state() == Some("loaded"))
            .collect();
        let loaded_ids: Vec<String> = loaded.iter().map(|model| model.id().to_string()).collect();
        let discovered_ids = merge_model_ids(&[&loaded_ids, &v1_ids]);
        let base_input = DiagnosticsInput {
            models: &discovered_ids,
            lm_studio_endpoint: endpoint.as_deref(),
            loaded_models: Some(&loaded_ids),
            previous_model: previous_selected,
            ..DiagnosticsInput::new(config, EndpointCheck::Available)
        };

        let (selected, selection_reason) = match &lm_models {
            Some(list) if loaded.is_empty() => {
                let message = "LM Studio is running, but no model is loaded.";
                let models = merge_provider_models(&shared.capabilities, &raw_models, list, key);
                let diagnostics = shared.diagnostics_for(DiagnosticsInput {
                    status: EndpointCheck::NoModels,
                    selection_reason: Some("none-loaded"),
                    error: Some(message),
                    ..base_input
                });
                let result = ProviderModelDiscoveryResult {
                    complete: None,
                    status: RouteReadiness::NotConfigured,
                    provider_id: ProviderId::Local,
                    backend_kind: ProviderBackendKind::Unavailable,
                    models,
                    message: Some(message.to_string()),
                    diagnostics: Some(diagnostics),
                    local_backend: Some(config.local_backend),
                    freshness: None,
                    refresh_state: None,
                    verified_at: None,
                };
                return Ok((result, None));
            }
            Some(_) => select_loaded_lm_studio_model(config, &loaded, previous_selected),
            None => {
                let selected = select_fallback_local_model(config, &v1_ids);
                let reason = if selected == config.pinned_model {
                    "pinned-available"
                } else {
                    "fallback"
                };
                (selected, reason)
            }
        };

        if discovered_ids.is_empty() {
            let result = shared.not_configured_result(
                config,
                "Local endpoint is reachable, but no models were returned. Load a model in the configured local server.",
                EndpointCheck::NoModels,
                None,
            );
            return Ok((result, selected));
        }

        let listed = match &lm_models {
            Some(list) => merge_provider_models(&shared.capabilities, &raw_models, list, key),
            None => raw_models,
        };
        let evidence = shared.state().tool_evidence.clone();
        let models: Vec<ProviderModel> = listed
            .into_iter()
            .map(|model| {
                let mut decorated = model_from_id(
                    &shared.capabilities,
                    &model.model_id,
                    model.source,
                    raw_value(&model.raw),
                    key,
                );
                let verified_at = evidence
                    .get(&hash_local_evidence(&config.base_url, &model.model_id))
                    .copied()
                    .filter(|at| *at != 0.0 && !at.is_nan());
                if let Some(at) = verified_at {
                    decorated.description = Some(format!(
                        "Tools executed successfully in this Ubume process at {}.",
                        to_iso_string(at).unwrap_or_default()
                    ));
                }
                decorated
            })
            .collect();
        let context_field = models
            .iter()
            .find(|model| Some(&model.model_id) == selected.as_ref())
            .and_then(|model| model.raw.value())
            .and_then(Value::as_object)
            .and_then(|raw| raw.get("loaded_context_length"))
            .filter(|value| value.is_number())
            .map(|_| "loaded_context_length");
        let message = format!(
            "Local provider found\nLM Studio endpoint reachable\nModel: {}",
            selected.as_deref().unwrap_or("null")
        );
        let diagnostics = shared.diagnostics_for(DiagnosticsInput {
            selected_model: selected.as_deref(),
            selection_reason: Some(selection_reason),
            context_field,
            ..base_input
        });
        let result = ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Local,
            backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
            models,
            message: Some(message),
            diagnostics: Some(diagnostics),
            local_backend: Some(config.local_backend),
            freshness: None,
            refresh_state: None,
            verified_at: None,
        };
        Ok((result, selected))
    }

    // ─── Unsloth Studio ─────────────────────────────────────────────────────────────────

    fn unsloth(&self) -> CheckOutcome {
        let initial = &self.prepared.initial;
        let initial_key = self.prepared.request_key.clone();
        if !initial.enabled {
            let result = self.shared.not_configured_result(
                initial,
                "Unsloth is disabled in provider config.",
                EndpointCheck::Unavailable,
                None,
            );
            return self.finish(result, None, initial_key, None);
        }
        let http = self.http();
        let idle = CancelToken::new();
        let limits = RequestLimits::with_timeout(
            self.signal.unwrap_or(&idle),
            timer_delay(self.timeout_ms()),
        );
        let options = UnslothConnectionOptions {
            base_url: Some(initial.base_url.clone()),
            api_key: Some(initial.api_key.clone()),
            ..UnslothConnectionOptions::new(self.shared.host.env.clone(), self.shared.host.platform)
        };
        match resolve_unsloth_connection(&*http, &options, limits) {
            Ok(connection) => self.unsloth_connected(connection, initial_key),
            Err(error) => {
                let failure = self.failure(&limits, error);
                let message = [
                    "Unsloth provider unavailable",
                    &format!("Endpoint: {}", initial.base_url),
                    "Start Unsloth Studio and load a model.",
                    &failure,
                ]
                .join("\n");
                let result = self.shared.not_configured_result(
                    initial,
                    &message,
                    EndpointCheck::Unavailable,
                    Some(&failure),
                );
                self.finish(result, None, initial_key, None)
            }
        }
    }

    fn unsloth_connected(
        &self,
        connection: UnslothConnection,
        initial_key: String,
    ) -> CheckOutcome {
        let shared = self.shared;
        let config = LocalProviderConfig {
            base_url: connection.base_url.clone(),
            api_key: connection.api_key.clone(),
            ..self.prepared.initial.clone()
        };
        let key = shared.key(&config);
        let previous_selected = shared
            .state()
            .discovery
            .get(&initial_key)
            .and_then(|cache| cache.selected_model.clone());
        let loaded_models: Vec<&Object> = connection
            .models
            .iter()
            .filter(|model| model.get("loaded") == Some(&Value::Bool(true)))
            .collect();
        let status = connection.status.clone().unwrap_or_default();
        let active = status.get("active_model").and_then(Value::as_str);
        let loaded_ids: Vec<String> = loaded_models
            .iter()
            .map(|model| unsloth_model_id(model).to_string())
            .collect();
        // A pin is an explicit choice. Otherwise Studio's active model wins: saved
        // preferences describe an earlier session and must not pull the route back after
        // another model was loaded in Studio.
        let candidates = [
            config.pinned_model.as_deref(),
            active,
            config.current_model.as_deref(),
            config.default_model.as_deref(),
            previous_selected.as_deref(),
            loaded_ids.first().map(String::as_str),
        ];
        let selected = candidates
            .into_iter()
            .flatten()
            .find(|candidate| !candidate.is_empty() && loaded_ids.iter().any(|id| id == candidate))
            .map(str::to_string);
        let models: Vec<ProviderModel> = loaded_models
            .iter()
            .map(|model| {
                let id = unsloth_model_id(model);
                let is_active = Some(id) == active;
                let from_status = |field: &str| if is_active { status.get(field) } else { None };
                let mut raw = (*model).clone();
                if let Some(Value::Object(inner)) = model.get("raw") {
                    spread(&mut raw, inner);
                }
                if is_active {
                    spread(&mut raw, &status);
                }
                raw.insert("state".into(), Value::String("loaded".into()));
                set_or_remove(
                    &mut raw,
                    "supports_tool_calls",
                    from_status("supports_tools"),
                );
                raw.insert("supports_streaming".into(), Value::Bool(true));
                set_or_remove(&mut raw, "context_length", from_status("context_length"));
                set_or_remove(
                    &mut raw,
                    "max_context_length",
                    from_status("max_context_length"),
                );
                model_from_id(
                    &shared.capabilities,
                    id,
                    Some(ProviderModelSource::Discovered),
                    Value::Object(js_ordered(raw)),
                    &key,
                )
            })
            .collect();

        let Some(selected) = selected else {
            let loading: Vec<&str> = status
                .get("loading")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let message = if loading.is_empty() {
                "Unsloth Studio is running, but no model is loaded.".to_string()
            } else {
                format!(
                    "Unsloth Studio is loading {}. No model is ready yet.",
                    loading.join(", ")
                )
            };
            let all_ids: Vec<String> = connection
                .models
                .iter()
                .map(|model| unsloth_model_id(model).to_string())
                .collect();
            let diagnostics = shared.diagnostics_for(DiagnosticsInput {
                models: &all_ids,
                loaded_models: Some(&loaded_ids),
                error: Some(&message),
                ..DiagnosticsInput::new(
                    &config,
                    if loading.is_empty() {
                        EndpointCheck::NoModels
                    } else {
                        EndpointCheck::Loading
                    },
                )
            });
            let result = ProviderModelDiscoveryResult {
                complete: None,
                status: RouteReadiness::NotConfigured,
                provider_id: ProviderId::Local,
                backend_kind: ProviderBackendKind::Unavailable,
                models,
                message: Some(message),
                diagnostics: Some(diagnostics),
                local_backend: Some(LocalBackendId::Unsloth),
                freshness: None,
                refresh_state: None,
                verified_at: None,
            };
            return self.finish(result, None, key, Some(initial_key));
        };

        let selection_reason = if Some(selected.as_str()) == active {
            "active-loaded"
        } else if loaded_ids.len() == 1 {
            "single-loaded"
        } else {
            "preferred-loaded"
        };
        let context_field = status
            .get("context_length")
            .filter(|value| value.is_number())
            .map(|_| "context_length");
        let diagnostics = shared.diagnostics_for(DiagnosticsInput {
            models: &loaded_ids,
            selected_model: Some(&selected),
            loaded_models: Some(&loaded_ids),
            previous_model: previous_selected.as_deref(),
            selection_reason: Some(selection_reason),
            context_field,
            ..DiagnosticsInput::new(&config, EndpointCheck::Available)
        });
        let result = ProviderModelDiscoveryResult {
            complete: None,
            status: RouteReadiness::Ready,
            provider_id: ProviderId::Local,
            backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
            models,
            message: Some(format!(
                "Local provider found\nUnsloth Studio endpoint reachable\nModel: {selected}"
            )),
            diagnostics: Some(diagnostics),
            local_backend: Some(LocalBackendId::Unsloth),
            freshness: None,
            refresh_state: None,
            verified_at: None,
        };
        self.finish(result, Some(selected), key, Some(initial_key))
    }
}
