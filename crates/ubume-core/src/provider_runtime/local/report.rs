//! The Local readiness report: the endpoint, the models found and selected, the browser
//! tools, and the loaded models' context, without sending a prompt.

use ubume_json::Value;
use ubume_text::js;

use super::models::raw_value;
use super::{LocalCheckOptions, LocalDiagnosticsOptions, Shared, check};
use crate::computer_use::browser::tools::js_string;
use crate::provider_launcher::local_connection::local_backend_settings;
use crate::provider_launcher::types::{LocalBackendId, ProviderId};
use crate::provider_runtime::context_metadata::ResolveModelContextLengthOptions;
use crate::provider_runtime::local_harness::config::sanitized_endpoint;
use crate::provider_runtime::types::{DiagnosticValue, RouteReadiness};

/// `String(value)` of a diagnostics value.
fn text_of(value: &DiagnosticValue) -> String {
    match value {
        DiagnosticValue::Null => "null".to_string(),
        DiagnosticValue::Bool(flag) => flag.to_string(),
        DiagnosticValue::Number(number) => js::number_to_string(*number),
        DiagnosticValue::Text(text) => text.clone(),
    }
}

/// `${value ?? fallback}` of an optional diagnostics value.
fn or_text(value: Option<&DiagnosticValue>, fallback: &str) -> String {
    match value {
        None | Some(DiagnosticValue::Null) => fallback.to_string(),
        Some(value) => text_of(value),
    }
}

/// Whether a diagnostics value is truthy.
fn truthy(value: Option<&DiagnosticValue>) -> bool {
    match value {
        None | Some(DiagnosticValue::Null) => false,
        Some(DiagnosticValue::Bool(flag)) => *flag,
        Some(DiagnosticValue::Number(number)) => *number != 0.0 && !number.is_nan(),
        Some(DiagnosticValue::Text(text)) => !text.is_empty(),
    }
}

/// `list.join(", ")` of a JSON list.
fn join_list(items: &[Value]) -> String {
    items
        .iter()
        .map(|item| match item {
            Value::Null => String::new(),
            other => js_string(other),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A number field of a raw record, grouped in thousands.
fn grouped(record: &ubume_json::Object, key: &str) -> Option<String> {
    record
        .get(key)
        .filter(|value| value.is_number())
        .and_then(Value::as_f64)
        .map(js::to_locale_string_en_us)
}

/// See [`super::LocalRuntime::run_local_diagnostics`].
pub(super) fn run_local_diagnostics(shared: &Shared, options: &LocalDiagnosticsOptions) -> String {
    let configured = shared.configured();
    let backend = options
        .local_backend
        .or_else(|| {
            options
                .local_config
                .as_ref()
                .and_then(|config| config.local_backend)
        })
        .or_else(|| configured.as_ref().and_then(|config| config.local_backend))
        .unwrap_or(LocalBackendId::LmStudio);
    let effective = options.local_config.as_ref().or(configured.as_ref());
    let check_options = LocalCheckOptions {
        override_config: effective.cloned(),
        local_backend: Some(backend),
        fetch: options.fetch.clone(),
        timeout_ms: None,
    };
    let validation = check::check_local_provider(shared, &check_options, None).0;
    let diagnostics = validation.diagnostics.clone().unwrap_or_default();
    let get = |key: &str| diagnostics.get(key);
    let models = js::trim(&or_text(get("discoveredModels"), "")).to_string();
    let models = if models.is_empty() {
        "none".to_string()
    } else {
        models
    };
    let selected_id = or_text(get("selectedModel"), "");
    let previous_id = match get("previousModel") {
        Some(DiagnosticValue::Text(text)) => text.clone(),
        _ => String::new(),
    };
    let lm_studio_endpoint = or_text(get("lmStudioModelsEndpoint"), "");
    let cache = {
        let key = shared.key(&shared.resolve(effective, Some(backend)));
        shared.state().discovery.get(&key).cloned()
    };
    let selected_model = cache.as_ref().and_then(|cache| {
        cache
            .result
            .models
            .iter()
            .find(|model| model.model_id == selected_id)
    });
    let mut lines: Vec<String> = Vec::new();

    let loaded: Vec<_> = cache
        .iter()
        .flat_map(|cache| cache.result.models.iter())
        .filter(|model| super::models::raw_state(&model.raw) == Some("loaded"))
        .collect();
    if !loaded.is_empty() {
        lines.push("Loaded models:".to_string());
        for model in loaded {
            let empty = ubume_json::Object::new();
            let raw = model
                .raw
                .value()
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            lines.push(format!("- {}", model.model_id));
            if let Some(Value::String(state)) = raw.get("state") {
                lines.push(format!("  state: {state}"));
            }
            if let Some(length) = grouped(raw, "loaded_context_length") {
                lines.push(format!("  loaded context: {length}"));
            }
            if let Some(length) = grouped(raw, "max_context_length") {
                lines.push(format!("  max context: {length}"));
            }
            if let Some(Value::Array(capabilities)) = raw.get("capabilities")
                && !capabilities.is_empty()
            {
                lines.push(format!("  capabilities: {}", join_list(capabilities)));
            }
        }
    }
    if let Some(raw) = selected_model
        .and_then(|model| model.raw.value())
        .and_then(Value::as_object)
    {
        for (key, label) in [
            ("state", "State"),
            ("type", "Type"),
            ("arch", "Architecture"),
            ("quantization", "Quantization"),
        ] {
            if let Some(Value::String(value)) = raw.get(key) {
                lines.push(format!("{label}: {value}"));
            }
        }
        if let Some(length) = grouped(raw, "loaded_context_length") {
            lines.push(format!("Loaded context: {length}"));
        }
        if let Some(length) = grouped(raw, "max_context_length") {
            lines.push(format!("Max context: {length}"));
        }
        if let Some(Value::Array(capabilities)) = raw.get("capabilities")
            && !capabilities.is_empty()
        {
            lines.push(format!("Capabilities: {}", join_list(capabilities)));
        }
    }
    if !selected_id.is_empty() {
        let settings = local_backend_settings(effective, backend);
        let raw = selected_model.map(|model| raw_value(&model.raw));
        let context = shared
            .contexts
            .resolve_cached(&ResolveModelContextLengthOptions {
                provider_id: ProviderId::Local,
                model_id: &selected_id,
                provider_config: Some(&settings),
                raw_metadata: raw.as_ref(),
                connection_key: cache.as_ref().map(|cache| cache.config_key.as_str()),
            });
        if let Some(length) = context.context_length {
            let length = js::to_locale_string_en_us(length as f64);
            lines.push(format!("Active context: {length}"));
            lines.push(format!("Active context limit: {length}"));
            lines.push(format!("Source: {}", context.source.id()));
            if let Some(field) = context.raw_field.filter(|field| !field.is_empty()) {
                lines.push(format!(
                    "Field: {}",
                    field.strip_prefix("raw.").unwrap_or(&field)
                ));
            }
        }
    }
    if !previous_id.is_empty() && !selected_id.is_empty() && previous_id != selected_id {
        lines.push(format!("Previous/stale model cleared: {previous_id}"));
    }

    let base_url = match get("baseUrl") {
        None | Some(DiagnosticValue::Null) => {
            sanitized_endpoint(&shared.resolve(effective, None).base_url)
        }
        Some(value) => text_of(value),
    };
    let report = [
        Some("Local provider".to_string()),
        Some(format!(
            "Local: {}",
            if validation.status == RouteReadiness::Ready {
                "available"
            } else {
                "unavailable"
            }
        )),
        Some(format!("Base URL: {base_url}")),
        (!lm_studio_endpoint.is_empty())
            .then(|| format!("LM Studio models endpoint: {lm_studio_endpoint}")),
        Some(format!("Models: {models}")),
        Some(format!(
            "Active model: {}",
            or_text(get("selectedModel"), "none")
        )),
        Some(format!(
            "Selected: {}",
            or_text(get("selectedModel"), "none")
        )),
        Some(format!(
            "Endpoint check: {}",
            or_text(get("endpointCheckResult"), "unknown")
        )),
        Some(format!(
            "Browser computer use: {} ({})",
            or_text(get("browserComputerUse"), "unavailable"),
            or_text(get("browserMode"), "auto")
        )),
        truthy(get("browserReason"))
            .then(|| format!("Browser: {}", or_text(get("browserReason"), ""))),
        truthy(get("errorMessage")).then(|| format!("Error: {}", or_text(get("errorMessage"), ""))),
    ];
    report
        .into_iter()
        .flatten()
        .chain(lines)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
