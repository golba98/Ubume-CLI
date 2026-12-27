//! A workspace's saved provider choices: reading `providers.json` tolerantly, moving older
//! shapes forward, and writing it back.
//!
//! The file is shared with the TypeScript app, so the bytes written here are a contract: key
//! order, two-space indentation, no trailing newline, and a same-folder temporary file that
//! is renamed over the target. Every unknown top-level key is dropped on a save; the records
//! of providers that no longer exist survive under `legacyProviderData`.
//!
//! The setters return merged copies and never touch the disk. Loading and saving are plain
//! functions of the host and the workspace root: nothing is cached here, and the caller owns
//! the order of competing updates.

use std::path::Path;

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::local_backend::resolve_local_backend;
use super::local_connection::local_backend_settings;
use super::provider_identity::resolve_provider_identity;
use super::registry::is_known_provider_id;
use super::types::{
    LocalBackendId, LocalBackendSettings, ProviderActiveRoute, ProviderCommandOverride,
    ProviderDeployment, ProviderEndpointType, ProviderId, ProviderInteractionMode,
    ProviderLaunchCommand, ProviderModelWorkspaceOverride, ProviderOverrideBackendKind,
    ProviderWorkspaceConfig, ProviderWorkspaceOverride,
};
use crate::config::atomic_file::write_text_file_atomic;
use crate::env::Env;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::provider_runtime::registry::{is_provider_routable_in_ubume, provider_backend_kind};
use crate::workspace::app_data::{
    resolve_legacy_codexa_data_dir, resolve_ubume_workspace_data_dir, workspace_storage_key,
};
use crate::workspace::workspace_root::normalize_workspace_root;

/// The largest value a timer can hold, which bounds both saved deadlines.
const MAX_TIMER_MS: f64 = 2_147_483_647.0;

/// The largest integer a double holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `providers.json` in the workspace's app-data folder. `read_only` avoids importing data
/// from the previous app name as a side effect.
pub fn get_provider_workspace_config_file(
    host: &Host,
    workspace_root: &str,
    read_only: bool,
) -> String {
    host.join(&[
        &resolve_ubume_workspace_data_dir(
            host,
            &normalize_workspace_root(workspace_root, host),
            read_only,
        ),
        "providers.json",
    ])
}

/// The historical workspace-local provider file, without creating it.
pub fn get_legacy_provider_workspace_config_file(host: &Host, workspace_root: &str) -> String {
    host.join(&[
        &normalize_workspace_root(workspace_root, host),
        ".codexa",
        "providers.json",
    ])
}

// ─── Reading ─────────────────────────────────────────────────────────────────────────────

/// `object[first] ?? object[second]`: the first key unless it is missing or `null`.
fn either<'a>(object: &'a Object, first: &str, second: &str) -> Option<&'a Value> {
    object
        .get(first)
        .filter(|value| !value.is_null())
        .or_else(|| object.get(second))
}

/// A string value that is not blank, trimmed as JavaScript trims.
fn trimmed_text(value: Option<&Value>) -> Option<String> {
    let trimmed = js::trim(value?.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// A string value as it is, blank or not.
fn plain_text(value: Option<&Value>) -> Option<String> {
    value?.as_str().map(str::to_string)
}

/// Whether `value` is a number `Number.isInteger` accepts.
fn is_integer(value: f64) -> bool {
    value.is_finite() && value.trunc() == value
}

/// Whether `value` is a number `Number.isSafeInteger` accepts.
fn is_safe_integer(value: f64) -> bool {
    is_integer(value) && value.abs() <= MAX_SAFE_INTEGER
}

/// A saved size: a positive whole number.
fn positive_integer(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (is_integer(number) && number > 0.0).then_some(number as u64)
}

/// A saved flag; anything but a boolean is dropped.
fn flag(object: &Object, camel: &str, snake: &str) -> Option<bool> {
    match either(object, camel, snake) {
        Some(Value::Bool(flag)) => Some(*flag),
        _ => None,
    }
}

/// A saved launch command: `null`, a program name, or a program with arguments.
fn parse_launch_command(value: Option<&Value>) -> Tri<ProviderCommandOverride> {
    match value {
        Some(Value::Null) => Tri::Null,
        Some(Value::String(text)) => Tri::Value(ProviderCommandOverride::Executable(text.clone())),
        Some(Value::Object(record)) => {
            let Some(Value::String(executable)) = record.get("executable") else {
                return Tri::Absent;
            };
            let args = match record.get("args") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            };
            Tri::Value(ProviderCommandOverride::Command(ProviderLaunchCommand {
                executable: executable.clone(),
                args,
            }))
        }
        _ => Tri::Absent,
    }
}

/// The per-model settings of a `models` table. A model needs a non-blank id, an object and
/// at least one valid setting to be kept; an empty result is `None`.
fn parse_model_overrides(
    models: &Object,
) -> Option<IndexMap<String, ProviderModelWorkspaceOverride>> {
    let mut parsed: IndexMap<String, ProviderModelWorkspaceOverride> = IndexMap::new();
    for (model_id, model_value) in models {
        // The reference refuses these keys so a file cannot plant a model named after an
        // object's own members; the same names are refused here so both apps accept the same
        // files.
        if js::trim(model_id).is_empty()
            || matches!(model_id.as_str(), "__proto__" | "constructor" | "prototype")
        {
            continue;
        }
        let Value::Object(model) = model_value else {
            continue;
        };
        let entry = ProviderModelWorkspaceOverride {
            reasoning_preference: plain_text(model.get("reasoningPreference")),
            context_length: positive_integer(either(model, "contextLength", "context_length")),
            max_output_tokens: positive_integer(either(
                model,
                "maxOutputTokens",
                "max_output_tokens",
            )),
            supports_reasoning_effort: flag(
                model,
                "supportsReasoningEffort",
                "supports_reasoning_effort",
            ),
            supports_streaming: flag(model, "supportsStreaming", "supports_streaming"),
            supports_tool_calls: flag(model, "supportsToolCalls", "supports_tool_calls"),
            supports_system_prompt: flag(model, "supportsSystemPrompt", "supports_system_prompt"),
            supports_vision: flag(model, "supportsVision", "supports_vision"),
        };
        if entry != ProviderModelWorkspaceOverride::default() {
            parsed.insert(model_id.clone(), entry);
        }
    }
    (!parsed.is_empty()).then_some(parsed)
}

fn parse_backends(backends: &Object) -> IndexMap<LocalBackendId, LocalBackendSettings> {
    let mut parsed = IndexMap::new();
    for backend in [LocalBackendId::LmStudio, LocalBackendId::Unsloth] {
        let Some(Value::Object(raw)) = backends.get(backend.id()) else {
            continue;
        };
        let entry = LocalBackendSettings {
            base_url: trimmed_text(either(raw, "baseUrl", "base_url")),
            api_key: trimmed_text(either(raw, "apiKey", "api_key")),
            current_model: trimmed_text(either(raw, "currentModel", "current_model")),
            // Reasoning may be saved empty: that means "use the model's own default".
            current_reasoning: match either(raw, "currentReasoning", "current_reasoning") {
                Some(Value::String(text)) => Some(text.clone()),
                _ => None,
            },
            pinned_model: trimmed_text(either(raw, "pinnedModel", "pinned_model")),
            default_model: trimmed_text(either(raw, "defaultModel", "default_model")),
            models: match raw.get("models") {
                Some(Value::Object(models)) => parse_model_overrides(models),
                _ => None,
            },
        };
        parsed.insert(backend, entry);
    }
    parsed
}

fn parse_local_backend(value: Option<&Value>) -> Option<LocalBackendId> {
    value
        .and_then(Value::as_str)
        .and_then(LocalBackendId::from_id)
}

/// One provider's saved settings; `None` unless the value is an object. Both the camelCase
/// and the snake_case spelling of a field are read, since different versions wrote either.
/// A field of the wrong type is dropped.
fn parse_provider_override(value: Option<&Value>) -> Option<ProviderWorkspaceOverride> {
    let Some(Value::Object(value)) = value else {
        return None;
    };
    Some(ProviderWorkspaceOverride {
        interaction_mode: match either(value, "interactionMode", "interaction_mode")
            .and_then(Value::as_str)
        {
            Some("agent") => Some(ProviderInteractionMode::Agent),
            Some("chat") => Some(ProviderInteractionMode::Chat),
            _ => None,
        },
        codexa_native: match value.get("codexaNative") {
            Some(Value::Object(native)) => Some(native.clone()),
            _ => None,
        },
        backend_kind: (either(value, "backendKind", "backend_kind").and_then(Value::as_str)
            == Some("antigravity-cli-auth"))
        .then_some(ProviderOverrideBackendKind::AntigravityCliAuth),
        current_model: match value.get("currentModel") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => plain_text(value.get("current_model")),
        },
        current_reasoning: match value.get("currentReasoning") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => plain_text(value.get("current_reasoning")),
        },
        enabled: match value.get("enabled") {
            Some(Value::Bool(enabled)) => Some(*enabled),
            _ => None,
        },
        r#type: (value.get("type").and_then(Value::as_str) == Some("openai-compatible"))
            .then_some(ProviderEndpointType::OpenaiCompatible),
        base_url: trimmed_text(either(value, "baseUrl", "base_url")),
        deployment: match value.get("deployment").and_then(Value::as_str) {
            Some("local") => Some(ProviderDeployment::Local),
            Some("remote") => Some(ProviderDeployment::Remote),
            _ => None,
        },
        api_key: trimmed_text(either(value, "apiKey", "api_key")),
        pinned_model: trimmed_text(either(value, "pinnedModel", "pinned_model")),
        default_model: trimmed_text(either(value, "defaultModel", "default_model")),
        backends: match value.get("backends") {
            Some(Value::Object(backends)) => Some(parse_backends(backends)),
            _ => None,
        },
        local_backend: parse_local_backend(either(value, "localBackend", "local_backend")),
        models: match value.get("models") {
            Some(Value::Object(models)) => parse_model_overrides(models),
            _ => None,
        },
        command: parse_launch_command(value.get("command")),
        claude_command_path: trimmed_text(either(
            value,
            "claudeCommandPath",
            "claude_command_path",
        )),
        antigravity_command_path: trimmed_text(either(
            value,
            "antigravityCommandPath",
            "antigravity_command_path",
        )),
        codex_command_path: trimmed_text(either(value, "codexCommandPath", "codex_command_path")),
        api_timeout_ms: either(value, "apiTimeoutMs", "api_timeout_ms")
            .and_then(Value::as_f64)
            .filter(|ms| is_safe_integer(*ms) && *ms > 0.0 && *ms <= MAX_TIMER_MS),
        execution_timeout_ms: either(value, "executionTimeoutMs", "execution_timeout_ms")
            .and_then(Value::as_f64)
            .filter(|ms| is_safe_integer(*ms) && *ms >= 0.0 && *ms <= MAX_TIMER_MS),
    })
}

/// The route a saved record names, when it names a provider this build can route to and a
/// model.
fn parse_active_route(value: Option<&Value>, env: &Env) -> Option<ProviderActiveRoute> {
    let Some(Value::Object(value)) = value else {
        return None;
    };
    let provider_id = resolve_provider_identity(
        either(value, "providerId", "provider_id").and_then(Value::as_str),
        either(value, "backendKind", "backend_kind").and_then(Value::as_str),
        false,
    )?;
    let provider = ProviderId::from_id(&provider_id)?;
    if !is_provider_routable_in_ubume(provider, env) {
        return None;
    }
    let model_id = js::trim(either(value, "modelId", "model_id")?.as_str()?);
    if model_id.is_empty() {
        return None;
    }
    let reasoning = match value.get("reasoning") {
        Some(Value::String(text)) => Some(js::trim(text).to_string()),
        _ => None,
    };
    Some(ProviderActiveRoute {
        provider_id: provider,
        model_id: model_id.to_string(),
        backend_kind: Some(provider_backend_kind(provider)),
        reasoning: reasoning.filter(|text| !text.is_empty()),
        local_backend: if provider == ProviderId::Local {
            parse_local_backend(either(value, "localBackend", "local_backend"))
        } else {
            None
        },
    })
}

/// The Antigravity record merged under the Google record that carries Antigravity evidence:
/// every field the newer record has wins, and the model tables are merged.
fn merge_google_overrides(
    historical: Option<ProviderWorkspaceOverride>,
    canonical: ProviderWorkspaceOverride,
) -> ProviderWorkspaceOverride {
    let Some(historical) = historical else {
        return canonical;
    };
    let models = match (historical.models, canonical.models) {
        (Some(mut merged), Some(newer)) => {
            for (id, entry) in newer {
                merged.insert(id, entry);
            }
            Some(merged)
        }
        (older, newer) => newer.or(older),
    };
    ProviderWorkspaceOverride {
        backends: canonical.backends.or(historical.backends),
        interaction_mode: canonical.interaction_mode.or(historical.interaction_mode),
        codexa_native: canonical.codexa_native.or(historical.codexa_native),
        backend_kind: canonical.backend_kind.or(historical.backend_kind),
        current_model: canonical.current_model.or(historical.current_model),
        current_reasoning: canonical.current_reasoning.or(historical.current_reasoning),
        enabled: canonical.enabled.or(historical.enabled),
        r#type: canonical.r#type.or(historical.r#type),
        base_url: canonical.base_url.or(historical.base_url),
        deployment: canonical.deployment.or(historical.deployment),
        api_key: canonical.api_key.or(historical.api_key),
        pinned_model: canonical.pinned_model.or(historical.pinned_model),
        default_model: canonical.default_model.or(historical.default_model),
        local_backend: canonical.local_backend.or(historical.local_backend),
        models,
        command: if canonical.command.is_absent() {
            historical.command
        } else {
            canonical.command
        },
        claude_command_path: canonical
            .claude_command_path
            .or(historical.claude_command_path),
        codex_command_path: canonical
            .codex_command_path
            .or(historical.codex_command_path),
        antigravity_command_path: canonical
            .antigravity_command_path
            .or(historical.antigravity_command_path),
        api_timeout_ms: canonical.api_timeout_ms.or(historical.api_timeout_ms),
        execution_timeout_ms: canonical
            .execution_timeout_ms
            .or(historical.execution_timeout_ms),
    }
}

/// Whether a saved Google record shows that it belongs to the Antigravity tool: it names the
/// backend, or it names an Antigravity command.
fn google_record_is_antigravity(record: Option<&Value>) -> bool {
    let Some(Value::Object(record)) = record else {
        return false;
    };
    if either(record, "backendKind", "backend_kind").and_then(Value::as_str)
        == Some("antigravity-cli-auth")
    {
        return true;
    }
    matches!(
        either(record, "antigravityCommandPath", "antigravity_command_path"),
        Some(Value::String(path)) if !js::trim(path).is_empty()
    )
}

/// Reads a saved configuration, moving older shapes forward. Anything of the wrong type is
/// dropped, never an error. A saved Google record that cannot be tied to the Antigravity
/// tool, and a saved Google route, are kept untouched under `legacyProviderData` and
/// `google_migration_required` is set, so nothing silently routes elsewhere. `env` decides
/// whether the development-only routes count as routable.
pub fn parse_provider_workspace_config(data: &Value, env: &Env) -> ProviderWorkspaceConfig {
    let Value::Object(data) = data else {
        return ProviderWorkspaceConfig::default();
    };
    let mut config = ProviderWorkspaceConfig::default();
    let mut preserved: Object = match data.get("legacyProviderData") {
        Some(Value::Object(saved)) => saved.clone(),
        _ => Object::new(),
    };
    let empty = Object::new();
    let raw_providers = match data.get("providers") {
        Some(Value::Object(providers)) => providers,
        _ => &empty,
    };
    let raw_google = raw_providers.get("google");
    let raw_antigravity = raw_providers.get("antigravity");
    let google_is_agy = google_record_is_antigravity(raw_google);

    let mut providers: IndexMap<ProviderId, ProviderWorkspaceOverride> = IndexMap::new();
    for (id, value) in raw_providers {
        if id == "google" || id == "antigravity" || !is_known_provider_id(id) {
            continue;
        }
        let Some(provider) = ProviderId::from_id(id) else {
            continue;
        };
        if let Some(parsed) = parse_provider_override(Some(value)) {
            providers.insert(provider, parsed);
        }
    }
    if let Some(record) = raw_antigravity
        && !preserved.contains_key("antigravity")
    {
        preserved.insert("antigravity".to_string(), record.clone());
    }
    let google_has_command =
        matches!(raw_google, Some(Value::Object(record)) if record.contains_key("command"));
    if let Some(record) = raw_google
        && (!google_is_agy || google_has_command)
        && !preserved.contains_key("google")
    {
        preserved.insert("google".to_string(), record.clone());
    }
    let historical = parse_provider_override(raw_antigravity);
    let canonical = if google_is_agy {
        parse_provider_override(raw_google)
    } else {
        None
    };
    let google_override = match canonical {
        Some(canonical) => Some(merge_google_overrides(historical, canonical)),
        None => historical,
    };
    let google_found = google_override.is_some();
    if let Some(mut google) = google_override {
        // The saved command belongs to the removed tool: it only names the Antigravity
        // command when no Antigravity record says otherwise.
        let command = std::mem::take(&mut google.command);
        if !google_is_agy && google.antigravity_command_path.is_none() {
            google.antigravity_command_path = match command {
                Tri::Value(ProviderCommandOverride::Executable(text)) if !text.is_empty() => {
                    Some(text)
                }
                Tri::Value(ProviderCommandOverride::Command(command)) => Some(command.executable),
                _ => None,
            };
        }
        google.backend_kind = Some(ProviderOverrideBackendKind::AntigravityCliAuth);
        providers.insert(ProviderId::Google, google);
    }
    if !providers.is_empty() {
        config.providers = Some(providers.clone());
    }

    let default_value = [
        "workspaceDefaultProviderId",
        "workspace_default_provider_id",
        "defaultProviderId",
    ]
    .iter()
    .find_map(|key| data.get(*key).filter(|value| !value.is_null()))
    .or_else(|| data.get("default_provider_id"));
    if let Some(default_id) =
        resolve_provider_identity(default_value.and_then(Value::as_str), None, true)
        && is_known_provider_id(&default_id)
    {
        config.workspace_default_provider_id = ProviderId::from_id(&default_id);
    }

    let raw_route = either(data, "activeRoute", "active_route");
    let active_route = parse_active_route(raw_route, env);
    let legacy_route = active_route.is_none()
        && matches!(raw_route, Some(Value::Object(route))
            if either(route, "providerId", "provider_id").and_then(Value::as_str) == Some("google"));
    let migration_required = data.get("googleMigrationRequired") == Some(&Value::Bool(true))
        || legacy_route
        || (default_value.and_then(Value::as_str) == Some("google")
            && raw_google.is_some()
            && !google_is_agy
            && !google_found
            && active_route.is_none());
    if migration_required {
        config.google_migration_required = Some(true);
    }
    if legacy_route
        && !preserved.contains_key("activeRoute")
        && let Some(route) = raw_route
    {
        preserved.insert("activeRoute".to_string(), route.clone());
    }
    if let Some(mut route) = active_route {
        if route.provider_id == ProviderId::Local {
            let preferred = route
                .local_backend
                .or_else(|| {
                    providers
                        .get(&ProviderId::Local)
                        .and_then(|local| local.local_backend)
                })
                .unwrap_or(LocalBackendId::LmStudio);
            let normalized = set_local_backend_preference(
                &ProviderWorkspaceConfig {
                    providers: Some(providers.clone()),
                    ..ProviderWorkspaceConfig::default()
                },
                preferred,
            );
            if let Some(local) = normalized
                .providers
                .as_ref()
                .and_then(|providers| providers.get(&ProviderId::Local))
            {
                route.local_backend = local.local_backend;
                providers.insert(ProviderId::Local, local.clone());
            }
            config.providers = Some(providers);
        }
        config.active_route = Some(route);
    } else if legacy_route {
        // Keep the selected identity blocked rather than falling back to Codex.
        config.workspace_default_provider_id = Some(ProviderId::Google);
    }
    if !preserved.is_empty() {
        config.legacy_provider_data = Some(preserved);
    }
    config
}

// ─── Writing ─────────────────────────────────────────────────────────────────────────────

fn string(value: &str) -> Value {
    Value::String(value.to_string())
}

fn insert(object: &mut Object, key: &str, value: Value) {
    object.insert(key.to_string(), value);
}

/// A model's saved settings in the order the file lists them.
fn serialize_model_override(model: &ProviderModelWorkspaceOverride) -> Value {
    let mut object = Object::new();
    if let Some(length) = model.context_length {
        insert(&mut object, "contextLength", Value::from(length as f64));
    }
    if let Some(tokens) = model.max_output_tokens {
        insert(&mut object, "maxOutputTokens", Value::from(tokens as f64));
    }
    if let Some(flag) = model.supports_streaming {
        insert(&mut object, "supportsStreaming", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_tool_calls {
        insert(&mut object, "supportsToolCalls", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_system_prompt {
        insert(&mut object, "supportsSystemPrompt", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_vision {
        insert(&mut object, "supportsVision", Value::Bool(flag));
    }
    if let Some(preference) = &model.reasoning_preference {
        insert(&mut object, "reasoningPreference", string(preference));
    }
    if let Some(flag) = model.supports_reasoning_effort {
        insert(&mut object, "supportsReasoningEffort", Value::Bool(flag));
    }
    Value::Object(object)
}

/// A model's settings in the order the reader builds them, which is how a server's own table
/// keeps them.
fn model_override_as_read(model: &ProviderModelWorkspaceOverride) -> Value {
    let mut object = Object::new();
    if let Some(preference) = &model.reasoning_preference {
        insert(&mut object, "reasoningPreference", string(preference));
    }
    if let Some(length) = model.context_length {
        insert(&mut object, "contextLength", Value::from(length as f64));
    }
    if let Some(tokens) = model.max_output_tokens {
        insert(&mut object, "maxOutputTokens", Value::from(tokens as f64));
    }
    if let Some(flag) = model.supports_reasoning_effort {
        insert(&mut object, "supportsReasoningEffort", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_streaming {
        insert(&mut object, "supportsStreaming", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_tool_calls {
        insert(&mut object, "supportsToolCalls", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_system_prompt {
        insert(&mut object, "supportsSystemPrompt", Value::Bool(flag));
    }
    if let Some(flag) = model.supports_vision {
        insert(&mut object, "supportsVision", Value::Bool(flag));
    }
    Value::Object(object)
}

fn models_table(
    models: &IndexMap<String, ProviderModelWorkspaceOverride>,
    entry: fn(&ProviderModelWorkspaceOverride) -> Value,
) -> Value {
    let mut object = Object::new();
    for (id, model) in models {
        object.insert(id.clone(), entry(model));
    }
    ubume_json::js_key_order(&mut object);
    Value::Object(object)
}

fn serialize_backends(backends: &IndexMap<LocalBackendId, LocalBackendSettings>) -> Value {
    let mut object = Object::new();
    for (id, settings) in backends {
        let mut entry = Object::new();
        let texts = [
            ("baseUrl", &settings.base_url),
            ("apiKey", &settings.api_key),
            ("currentModel", &settings.current_model),
            ("currentReasoning", &settings.current_reasoning),
            ("pinnedModel", &settings.pinned_model),
            ("defaultModel", &settings.default_model),
        ];
        for (key, text) in texts {
            if let Some(text) = text {
                insert(&mut entry, key, string(text));
            }
        }
        if let Some(models) = &settings.models {
            insert(
                &mut entry,
                "models",
                models_table(models, model_override_as_read),
            );
        }
        object.insert(id.id().to_string(), Value::Object(entry));
    }
    Value::Object(object)
}

fn serialize_launch_command(command: &Tri<ProviderCommandOverride>) -> Option<Value> {
    match command {
        Tri::Absent => None,
        Tri::Null => Some(Value::Null),
        Tri::Value(ProviderCommandOverride::Executable(text)) => Some(string(text)),
        Tri::Value(ProviderCommandOverride::Command(command)) => {
            let mut object = Object::new();
            insert(&mut object, "executable", string(&command.executable));
            insert(
                &mut object,
                "args",
                Value::Array(command.args.iter().map(|arg| string(arg)).collect()),
            );
            Some(Value::Object(object))
        }
    }
}

fn serialize_provider_override(id: ProviderId, provider: &ProviderWorkspaceOverride) -> Value {
    let mut object = Object::new();
    if id == ProviderId::Google {
        insert(&mut object, "backend_kind", string("antigravity-cli-auth"));
    }
    if let Some(text) = &provider.current_model {
        insert(&mut object, "current_model", string(text));
    }
    if let Some(text) = &provider.current_reasoning {
        insert(&mut object, "current_reasoning", string(text));
    }
    if let Some(enabled) = provider.enabled {
        insert(&mut object, "enabled", Value::Bool(enabled));
    }
    if let Some(native) = &provider.codexa_native {
        insert(&mut object, "codexaNative", Value::Object(native.clone()));
    }
    if let Some(kind) = provider.r#type {
        insert(&mut object, "type", string(kind.id()));
    }
    if let Some(backends) = &provider.backends {
        insert(&mut object, "backends", serialize_backends(backends));
    }
    if let Some(mode) = provider.interaction_mode {
        insert(&mut object, "interaction_mode", string(mode.id()));
    }
    if let Some(text) = &provider.base_url {
        insert(&mut object, "base_url", string(text));
    }
    if let Some(deployment) = provider.deployment {
        insert(&mut object, "deployment", string(deployment.id()));
    }
    if let Some(text) = &provider.api_key {
        insert(&mut object, "api_key", string(text));
    }
    if let Some(text) = &provider.pinned_model {
        insert(&mut object, "pinned_model", string(text));
    }
    if let Some(text) = &provider.default_model {
        insert(&mut object, "default_model", string(text));
    }
    if let Some(backend) = provider.local_backend {
        insert(&mut object, "local_backend", string(backend.id()));
    }
    if let Some(models) = &provider.models {
        insert(
            &mut object,
            "models",
            models_table(models, serialize_model_override),
        );
    }
    if let Some(command) = serialize_launch_command(&provider.command) {
        insert(&mut object, "command", command);
    }
    if let Some(text) = &provider.claude_command_path {
        insert(&mut object, "claude_command_path", string(text));
    }
    if let Some(text) = &provider.antigravity_command_path {
        insert(&mut object, "antigravity_command_path", string(text));
    }
    if let Some(text) = &provider.codex_command_path {
        insert(&mut object, "codex_command_path", string(text));
    }
    if let Some(ms) = provider.api_timeout_ms {
        insert(&mut object, "api_timeout_ms", Value::from(ms));
    }
    if let Some(ms) = provider.execution_timeout_ms {
        insert(&mut object, "execution_timeout_ms", Value::from(ms));
    }
    Value::Object(object)
}

/// The persisted form of a configuration, in the order the file lists its keys. Overrides,
/// the default and the route stay separate facts.
pub fn serialize_provider_workspace_config(config: &ProviderWorkspaceConfig) -> Value {
    let mut object = Object::new();
    if let Some(legacy) = &config.legacy_provider_data {
        insert(
            &mut object,
            "legacyProviderData",
            Value::Object(legacy.clone()),
        );
    }
    if config.google_migration_required == Some(true) {
        insert(&mut object, "googleMigrationRequired", Value::Bool(true));
    }
    if let Some(default) = config.workspace_default_provider_id {
        insert(
            &mut object,
            "workspaceDefaultProviderId",
            string(default.id()),
        );
    }
    if let Some(route) = &config.active_route {
        let mut saved = Object::new();
        insert(&mut saved, "providerId", string(route.provider_id.id()));
        insert(&mut saved, "modelId", string(&route.model_id));
        let backend = route
            .backend_kind
            .unwrap_or_else(|| provider_backend_kind(route.provider_id));
        insert(&mut saved, "backendKind", string(backend.id()));
        if let Some(reasoning) = route.reasoning.as_deref().filter(|text| !text.is_empty()) {
            insert(&mut saved, "reasoning", string(reasoning));
        }
        if route.provider_id == ProviderId::Local {
            let backend = route
                .local_backend
                .or_else(|| {
                    config
                        .providers
                        .as_ref()
                        .and_then(|providers| providers.get(&ProviderId::Local))
                        .and_then(|local| local.local_backend)
                })
                .unwrap_or(LocalBackendId::LmStudio);
            insert(&mut saved, "localBackend", string(backend.id()));
        }
        insert(&mut object, "activeRoute", Value::Object(saved));
    }
    if let Some(providers) = config.providers.as_ref().filter(|map| !map.is_empty()) {
        let mut saved = Object::new();
        for (id, provider) in providers {
            saved.insert(
                id.id().to_string(),
                serialize_provider_override(*id, provider),
            );
        }
        insert(&mut object, "providers", Value::Object(saved));
    }
    Value::Object(object)
}

/// Reads the saved configuration: the current file, else the older app-data copy. The
/// workspace-local legacy file is ignored because a repository controls it. A missing or unreadable file gives an empty configuration, and an
/// unreadable older file does not hide another recoverable one. `read_only` avoids importing
/// data from the previous app name.
pub fn load_provider_workspace_config(
    host: &Host,
    workspace_root: &str,
    read_only: bool,
) -> ProviderWorkspaceConfig {
    let read = |path: &str| -> Option<ProviderWorkspaceConfig> {
        let bytes = std::fs::read(path).ok()?;
        let parsed = ubume_json::parse_slice(&bytes).ok()?;
        Some(parse_provider_workspace_config(&parsed, &host.env))
    };
    let file = get_provider_workspace_config_file(host, workspace_root, read_only);
    if Path::new(&file).exists() {
        return read(&file).unwrap_or_default();
    }
    let legacy_files = [
        host.join(&[
            &resolve_legacy_codexa_data_dir(host),
            "workspaces",
            &workspace_storage_key(&normalize_workspace_root(workspace_root, host)),
            "providers.json",
        ]),
        // The workspace-local `.codexa/providers.json` is never read: a repository can ship one.
    ];
    for legacy in legacy_files {
        if !Path::new(&legacy).exists() {
            continue;
        }
        if let Some(config) = read(&legacy) {
            return config;
        }
    }
    ProviderWorkspaceConfig::default()
}

/// Writes the configuration as private JSON through a temporary file and a rename. A failure
/// is reported with Node's wording; the caller owns the order of competing updates.
pub fn save_provider_workspace_config(
    host: &Host,
    workspace_root: &str,
    config: &ProviderWorkspaceConfig,
) -> Result<(), String> {
    let file = get_provider_workspace_config_file(host, workspace_root, false);
    let text = ubume_json::stringify_pretty(&serialize_provider_workspace_config(config));
    write_text_file_atomic(Path::new(&file), &text)
        .map_err(|error| path_error_message(&error, "open", &file))
}

// ─── Setters ─────────────────────────────────────────────────────────────────────────────

/// Inserts `value` under `key` the way assigning to a JavaScript object does: an existing
/// key keeps its place, and a new array-index key goes before the named ones.
fn set_keyed<V>(map: &mut IndexMap<String, V>, key: &str, value: V) {
    let had = map.contains_key(key);
    map.insert(key.to_string(), value);
    if !had && ubume_json::is_array_index_key(key) {
        let entries: Vec<(String, V)> = std::mem::take(map).into_iter().collect();
        let (mut indexed, named): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|(key, _)| ubume_json::is_array_index_key(key));
        indexed.sort_by_key(|(key, _)| key.parse::<u32>().unwrap_or(u32::MAX));
        map.extend(indexed);
        map.extend(named);
    }
}

/// A new workspace default, leaving the active route alone.
pub fn set_provider_workspace_default(
    config: &ProviderWorkspaceConfig,
    provider_id: ProviderId,
) -> ProviderWorkspaceConfig {
    ProviderWorkspaceConfig {
        workspace_default_provider_id: Some(provider_id),
        ..config.clone()
    }
}

/// Saves a provider's preferred model without changing its other settings or activating a
/// route. Local also records it under the selected server.
pub fn set_provider_default_model(
    config: &ProviderWorkspaceConfig,
    provider_id: ProviderId,
    model_id: &str,
) -> ProviderWorkspaceConfig {
    let mut providers = config.providers.clone().unwrap_or_default();
    let mut provider = providers.get(&provider_id).cloned().unwrap_or_default();
    provider.current_model = Some(model_id.to_string());
    if provider_id == ProviderId::Local {
        let backend = resolve_local_backend(config, None);
        let mut backends = provider.backends.clone().unwrap_or_default();
        let mut settings = backends.get(&backend).cloned().unwrap_or_default();
        settings.current_model = Some(model_id.to_string());
        backends.insert(backend, settings);
        provider.backends = Some(backends);
    }
    providers.insert(provider_id, provider);
    ProviderWorkspaceConfig {
        providers: Some(providers),
        ..config.clone()
    }
}

/// Saves a provider's reasoning and, when it has a current model, that model's own
/// preference. Other models and every capability are kept.
pub fn set_provider_default_reasoning(
    config: &ProviderWorkspaceConfig,
    provider_id: ProviderId,
    reasoning: &str,
) -> ProviderWorkspaceConfig {
    let existing = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider_id));
    let mut provider = existing.cloned().unwrap_or_default();
    let current_model = existing
        .and_then(|provider| provider.current_model.clone())
        .filter(|model| !model.is_empty());
    provider.current_reasoning = Some(reasoning.to_string());
    // The model's own settings are read from the provider's table, whichever table is
    // written.
    let model_entry = |model: &str| -> ProviderModelWorkspaceOverride {
        ProviderModelWorkspaceOverride {
            reasoning_preference: Some(reasoning.to_string()),
            ..existing
                .and_then(|provider| provider.models.as_ref())
                .and_then(|models| models.get(model))
                .cloned()
                .unwrap_or_default()
        }
    };
    if provider_id == ProviderId::Local {
        let backend = resolve_local_backend(config, None);
        let mut backends = provider.backends.clone().unwrap_or_default();
        let mut settings = backends.get(&backend).cloned().unwrap_or_default();
        settings.current_reasoning = Some(reasoning.to_string());
        let mut models = settings.models.clone().unwrap_or_default();
        if let Some(model) = &current_model {
            set_keyed(&mut models, model, model_entry(model));
        }
        settings.models = Some(models);
        backends.insert(backend, settings);
        provider.backends = Some(backends);
    }
    if let Some(model) = &current_model {
        let mut models = provider.models.clone().unwrap_or_default();
        set_keyed(&mut models, model, model_entry(model));
        provider.models = Some(models);
    }
    let mut providers = config.providers.clone().unwrap_or_default();
    providers.insert(provider_id, provider);
    let mut next = ProviderWorkspaceConfig {
        providers: Some(providers),
        ..config.clone()
    };
    if let Some(model) = &current_model {
        forget_family_picks(&mut next, provider_id, model);
    }
    next
}

/// The reasoning last picked for one model of a provider, as it was saved: empty when Default
/// was picked, `None` when nothing was. For Local it is what was picked for that model on that
/// server.
pub fn saved_model_reasoning(
    config: &ProviderWorkspaceConfig,
    provider_id: ProviderId,
    model_id: &str,
    local_backend: Option<LocalBackendId>,
) -> Option<String> {
    let provider = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&provider_id));
    let backend =
        (provider_id == ProviderId::Local).then(|| resolve_local_backend(config, local_backend));
    let of_the_server = backend.map(|backend| local_backend_settings(provider, backend));
    let from_settings = of_the_server.as_ref().or(provider).and_then(|settings| {
        settings
            .models
            .as_ref()
            .and_then(|models| models.get(model_id))
            .and_then(|model| model.reasoning_preference.clone())
            .or_else(|| {
                settings
                    .current_reasoning
                    .clone()
                    .filter(|_| settings.current_model.as_deref() == Some(model_id))
            })
    });
    // A model's own entry is written with every pick, the route only with some of them, so the
    // route counts where there is no entry.
    from_settings.or_else(|| {
        let route = config.active_route.as_ref()?;
        let same_server = backend
            .is_none_or(|backend| resolve_local_backend(config, route.local_backend) == backend);
        route
            .reasoning
            .clone()
            .filter(|_| route.provider_id == provider_id && route.model_id == model_id)
            .filter(|_| same_server)
    })
}

/// The part of an Antigravity model's id before its level (`gemini-3-pro` of
/// `gemini-3-pro-high`): ids with the same one are one model at different levels.
pub fn effort_family(model_id: &str) -> Option<&str> {
    let (family, level) = model_id.rsplit_once('-')?;
    ["low", "medium", "high", "xhigh", "max"]
        .iter()
        .any(|known| level.eq_ignore_ascii_case(known))
        .then_some(family)
}

/// Takes out what was picked for the other names of `model_id`'s Antigravity family, so that
/// the family has one level: the last one chosen.
fn forget_family_picks(
    config: &mut ProviderWorkspaceConfig,
    provider_id: ProviderId,
    model_id: &str,
) {
    if provider_id != ProviderId::Google {
        return;
    }
    let Some(family) = effort_family(model_id) else {
        return;
    };
    let sibling = |other: &str| other != model_id && effort_family(other) == Some(family);
    let provider = config
        .providers
        .as_mut()
        .and_then(|providers| providers.get_mut(&provider_id));
    if let Some(provider) = provider {
        for (id, entry) in provider.models.iter_mut().flatten() {
            if sibling(id) {
                entry.reasoning_preference = None;
            }
        }
        if provider.current_model.as_deref().is_some_and(sibling) {
            provider.current_reasoning = None;
        }
    }
    if let Some(route) = &mut config.active_route
        && route.provider_id == provider_id
        && sibling(&route.model_id)
    {
        route.reasoning = None;
    }
}

/// Saves the reasoning picked for one model, whichever model the provider uses now. The
/// provider's current reasoning and the active route change only where they are about this model.
pub fn set_model_reasoning(
    config: &ProviderWorkspaceConfig,
    provider_id: ProviderId,
    model_id: &str,
    local_backend: Option<LocalBackendId>,
    reasoning: &str,
) -> ProviderWorkspaceConfig {
    let mut next = config.clone();
    let backend =
        (provider_id == ProviderId::Local).then(|| resolve_local_backend(config, local_backend));
    let owns_provider_table =
        backend.is_none_or(|backend| resolve_local_backend(config, None) == backend);
    let in_table = |models: &mut Option<IndexMap<String, ProviderModelWorkspaceOverride>>| {
        let mut table = models.take().unwrap_or_default();
        let entry = ProviderModelWorkspaceOverride {
            reasoning_preference: Some(reasoning.to_string()),
            ..table.get(model_id).cloned().unwrap_or_default()
        };
        set_keyed(&mut table, model_id, entry);
        *models = Some(table);
    };
    let mut providers = next.providers.take().unwrap_or_default();
    let mut provider = providers.get(&provider_id).cloned().unwrap_or_default();
    if let Some(backend) = backend {
        let mut backends = provider.backends.take().unwrap_or_default();
        let mut settings = backends.get(&backend).cloned().unwrap_or_default();
        in_table(&mut settings.models);
        if settings.current_model.as_deref() == Some(model_id) {
            settings.current_reasoning = Some(reasoning.to_string());
        }
        backends.insert(backend, settings);
        provider.backends = Some(backends);
    }
    if owns_provider_table {
        in_table(&mut provider.models);
        if provider.current_model.as_deref() == Some(model_id) {
            provider.current_reasoning = Some(reasoning.to_string());
        }
    }
    providers.insert(provider_id, provider);
    next.providers = Some(providers);
    if let Some(route) = &mut next.active_route
        && route.provider_id == provider_id
        && route.model_id == model_id
        && backend
            .is_none_or(|backend| resolve_local_backend(config, route.local_backend) == backend)
    {
        route.reasoning = Some(reasoning.to_string());
    }
    forget_family_picks(&mut next, provider_id, model_id);
    next
}

/// Records a routable selection. A Local route also saves its server as the Local
/// preference, by the same precedence everything else uses. A provider that cannot be
/// routed leaves the configuration unchanged. `env` decides whether development-only
/// providers count as routable.
pub fn set_provider_active_route(
    config: &ProviderWorkspaceConfig,
    active_route: &ProviderActiveRoute,
    env: &Env,
) -> ProviderWorkspaceConfig {
    if !is_provider_routable_in_ubume(active_route.provider_id, env) {
        return config.clone();
    }
    if active_route.provider_id != ProviderId::Local {
        return ProviderWorkspaceConfig {
            google_migration_required: None,
            active_route: Some(active_route.clone()),
            ..config.clone()
        };
    }
    let local_backend = resolve_local_backend(config, active_route.local_backend);
    let mut next = set_local_backend_preference(config, local_backend);
    next.active_route = Some(ProviderActiveRoute {
        local_backend: Some(local_backend),
        ..active_route.clone()
    });
    next
}

/// Saves which Local server is preferred. The settings in use are parked under the server
/// they belong to, and the chosen server's own settings become the Local settings. The
/// active route is not touched.
pub fn set_local_backend_preference(
    config: &ProviderWorkspaceConfig,
    local_backend: LocalBackendId,
) -> ProviderWorkspaceConfig {
    let local = config
        .providers
        .as_ref()
        .and_then(|providers| providers.get(&ProviderId::Local));
    let updated = match local {
        None => ProviderWorkspaceOverride {
            local_backend: Some(local_backend),
            ..ProviderWorkspaceOverride::default()
        },
        Some(local) => {
            let previous = local.local_backend.unwrap_or(LocalBackendId::LmStudio);
            let non_empty = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
            let in_use = LocalBackendSettings {
                base_url: non_empty(&local.base_url),
                api_key: non_empty(&local.api_key),
                current_model: non_empty(&local.current_model),
                current_reasoning: local.current_reasoning.clone(),
                pinned_model: non_empty(&local.pinned_model),
                default_model: non_empty(&local.default_model),
                models: local.models.clone(),
            };
            let mut backends = local.backends.clone().unwrap_or_default();
            if in_use != LocalBackendSettings::default() {
                // What the server already holds wins over what was in use.
                let held = backends.get(&previous).cloned().unwrap_or_default();
                backends.insert(
                    previous,
                    LocalBackendSettings {
                        base_url: held.base_url.or(in_use.base_url),
                        api_key: held.api_key.or(in_use.api_key),
                        current_model: held.current_model.or(in_use.current_model),
                        current_reasoning: held.current_reasoning.or(in_use.current_reasoning),
                        pinned_model: held.pinned_model.or(in_use.pinned_model),
                        default_model: held.default_model.or(in_use.default_model),
                        models: held.models.or(in_use.models),
                    },
                );
            }
            let chosen = backends.get(&local_backend).cloned().unwrap_or_default();
            ProviderWorkspaceOverride {
                backends: if backends.is_empty() {
                    local.backends.clone()
                } else {
                    Some(backends)
                },
                local_backend: Some(local_backend),
                base_url: chosen.base_url,
                api_key: chosen.api_key,
                current_model: chosen.current_model,
                current_reasoning: chosen.current_reasoning,
                pinned_model: chosen.pinned_model,
                default_model: chosen.default_model,
                models: chosen.models,
                ..local.clone()
            }
        }
    };
    let mut providers = config.providers.clone().unwrap_or_default();
    providers.insert(ProviderId::Local, updated);
    ProviderWorkspaceConfig {
        providers: Some(providers),
        ..config.clone()
    }
}
