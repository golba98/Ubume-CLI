//! What a provider's model can do: streaming, tool calls, system prompts, vision and output
//! size, and how each fact was learned.

use serde::{Deserialize, Serialize};
use ubume_json::{Tri, Value};

use crate::provider_launcher::types::ProviderId;

crate::string_enum! {
    /// Where a capability profile came from.
    pub enum CapabilitySource {
        Api = "api",
        Cli = "cli",
        Config = "config",
        DetectedFamily = "detected-family",
        KnownRegistry = "known-registry",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// How far a capability profile can be trusted.
    pub enum CapabilityConfidence {
        Verified = "verified",
        Configured = "configured",
        Detected = "detected",
        Known = "known",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// A family of local models recognized by name.
    pub enum LocalModelFamily {
        Deepseek = "deepseek",
    }
}

/// What one model of a provider can do; `None` where it is not known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilityProfile {
    pub provider_id: ProviderId,
    pub model_id: String,
    pub family: Option<LocalModelFamily>,
    pub max_output_tokens: Option<u64>,
    pub supports_streaming: Option<bool>,
    pub supports_tool_calls: Option<bool>,
    pub supports_system_prompt: Option<bool>,
    pub supports_vision: Option<bool>,
    pub source: CapabilitySource,
    pub confidence: CapabilityConfidence,
    /// The provider's own record the profile was read from, unchanged.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub raw: Tri<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use ubume_json::Object;

use super::failures::pattern::{self, JsRegex};
use crate::provider_launcher::types::ProviderWorkspaceOverride;

/// What [`ModelCapabilityCache::resolve`] is asked about.
#[derive(Debug, Clone, Copy)]
pub struct ResolveModelCapabilityProfileOptions<'a> {
    pub provider_id: ProviderId,
    pub model_id: &'a str,
    pub provider_config: Option<&'a ProviderWorkspaceOverride>,
    /// The model's record from discovery; `Some(Value::Null)` is a `null` record, which is
    /// still recorded as `raw`.
    pub raw_metadata: Option<&'a Value>,
    /// Identifies the server the record came from, so one server's answer is never used for
    /// another.
    pub connection_key: Option<&'a str>,
}

/// Capability fields an exact `provider:model` entry may fill. The registry is empty on
/// purpose: wildcard and family entries are not allowed.
#[derive(Debug, Clone, Copy, Default)]
struct KnownCapabilityRegistryEntry {
    max_output_tokens: Option<u64>,
    supports_streaming: Option<bool>,
    supports_tool_calls: Option<bool>,
    supports_system_prompt: Option<bool>,
    supports_vision: Option<bool>,
}

const KNOWN_CAPABILITY_REGISTRY: &[(&str, KnownCapabilityRegistryEntry)] = &[];

const SYSTEM_PROMPT_CANDIDATES: &[&str] = &[
    "supports_system_prompt",
    "supportsSystemPrompt",
    "system_prompt",
    "has_system_prompt",
];
const STREAMING_CANDIDATES: &[&str] = &[
    "supports_streaming",
    "supportsStreaming",
    "streaming",
    "stream_supported",
];
const TOOL_CALLS_CANDIDATES: &[&str] = &[
    "supports_tool_calls",
    "supportsToolCalls",
    "tool_calls",
    "supports_tools",
    "function_calling",
    "has_tools",
];
const MAX_OUTPUT_TOKENS_CANDIDATES: &[&str] = &[
    "max_output_tokens",
    "maxOutputTokens",
    "max_new_tokens",
    "max_tokens_output",
];
const VISION_CANDIDATES: &[&str] = &["supports_vision", "supportsVision"];
const NESTED_METADATA_KEYS: &[&str] = &["model_info", "modelInfo", "metadata", "details", "config"];
const MODEL_IDENTITY_FIELDS: &[&str] = &[
    "id",
    "name",
    "model",
    "model_id",
    "modelId",
    "display_name",
    "displayName",
    "repository",
    "repo",
    "path",
    "publisher",
];

/// `(^|[^a-z0-9])deep[\s_\-./:]*seek(?=$|[^a-z0-9])` with the `i` flag. The lookahead
/// becomes a consumed group, which gives the same answer to "is there a match".
static DEEPSEEK: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::from_translated(
        &pattern::translate(r"(^|[^a-z0-9])deep[\s_\-./:]*seek($|[^a-z0-9])", true),
        true,
    )
});

fn valid_boolean(value: Option<&Value>) -> Option<bool> {
    value.and_then(Value::as_bool)
}

/// A positive whole number, as JavaScript's `Number.isInteger(value) && value > 0` reads it.
/// Values beyond what a `u64` holds are treated as absent.
pub(crate) fn valid_positive_integer(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number.is_finite()
        && number.fract() == 0.0
        && number > 0.0
        && number < 18_446_744_073_709_551_616.0)
        .then_some(number as u64)
}

fn deepseek_identity(value: &str) -> bool {
    DEEPSEEK.is_match(value)
}

fn metadata_identity_values(raw: Option<&Value>) -> Vec<&str> {
    let Some(Value::Object(raw)) = raw else {
        return Vec::new();
    };
    let mut values = Vec::new();
    for field in MODEL_IDENTITY_FIELDS {
        if let Some(Value::String(text)) = raw.get(*field) {
            values.push(text.as_str());
        }
    }
    for nested_key in NESTED_METADATA_KEYS {
        let Some(Value::Object(nested)) = raw.get(*nested_key) else {
            continue;
        };
        for field in MODEL_IDENTITY_FIELDS {
            if let Some(Value::String(text)) = nested.get(*field) {
                values.push(text.as_str());
            }
        }
    }
    values
}

/// Recognizes a supported local model family from the model id and the server's record;
/// `None` for every other family.
pub fn detect_local_model_family(
    model_id: &str,
    raw_metadata: Option<&Value>,
) -> Option<LocalModelFamily> {
    (deepseek_identity(model_id)
        || metadata_identity_values(raw_metadata)
            .into_iter()
            .any(deepseek_identity))
    .then_some(LocalModelFamily::Deepseek)
}

fn unknown_profile(provider_id: ProviderId, model_id: &str) -> ModelCapabilityProfile {
    ModelCapabilityProfile {
        provider_id,
        model_id: model_id.to_string(),
        family: None,
        max_output_tokens: None,
        supports_streaming: None,
        supports_tool_calls: None,
        supports_system_prompt: None,
        supports_vision: None,
        source: CapabilitySource::Unknown,
        confidence: CapabilityConfidence::Unknown,
        raw: Tri::Absent,
        error: None,
    }
}

/// The first of `candidates` holding a boolean, at the top level and then in each nested
/// metadata record.
fn find_boolean_field(raw: &Object, candidates: &[&str]) -> Option<bool> {
    find_field(raw, candidates, valid_boolean)
}

fn find_integer_field(raw: &Object, candidates: &[&str]) -> Option<u64> {
    find_field(raw, candidates, valid_positive_integer)
}

fn find_field<T>(
    raw: &Object,
    candidates: &[&str],
    valid: impl Fn(Option<&Value>) -> Option<T>,
) -> Option<T> {
    if let Some(found) = candidates.iter().find_map(|field| valid(raw.get(*field))) {
        return Some(found);
    }
    NESTED_METADATA_KEYS.iter().find_map(|nested_key| {
        let Some(Value::Object(nested)) = raw.get(*nested_key) else {
            return None;
        };
        candidates
            .iter()
            .find_map(|field| valid(nested.get(*field)))
    })
}

fn resolve_from_raw_metadata(
    provider_id: ProviderId,
    model_id: &str,
    raw: Option<&Value>,
) -> Option<ModelCapabilityProfile> {
    if provider_id != ProviderId::Local {
        return None;
    }
    let Some(Value::Object(record)) = raw else {
        return None;
    };
    let supports_system_prompt = find_boolean_field(record, SYSTEM_PROMPT_CANDIDATES);
    let supports_streaming = find_boolean_field(record, STREAMING_CANDIDATES);
    let mut supports_tool_calls = find_boolean_field(record, TOOL_CALLS_CANDIDATES);
    let max_output_tokens = find_integer_field(record, MAX_OUTPUT_TOKENS_CANDIDATES);
    let supports_vision = find_boolean_field(record, VISION_CANDIDATES);
    if supports_tool_calls.is_none()
        && let Some(Value::Array(capabilities)) = record.get("capabilities")
        && capabilities
            .iter()
            .any(|capability| capability.as_str() == Some("tool_use"))
    {
        // An absent "tool_use" does not mean the model has no tools; it stays unknown.
        supports_tool_calls = Some(true);
    }
    if supports_system_prompt.is_none()
        && supports_streaming.is_none()
        && supports_tool_calls.is_none()
        && max_output_tokens.is_none()
        && supports_vision.is_none()
    {
        return None;
    }
    Some(ModelCapabilityProfile {
        provider_id,
        model_id: model_id.to_string(),
        family: None,
        max_output_tokens,
        supports_streaming,
        supports_tool_calls,
        supports_system_prompt,
        supports_vision,
        source: CapabilitySource::Api,
        confidence: CapabilityConfidence::Verified,
        raw: raw.cloned().into(),
        error: None,
    })
}

fn resolve_from_config(
    provider_id: ProviderId,
    model_id: &str,
    provider_config: Option<&ProviderWorkspaceOverride>,
) -> Option<ModelCapabilityProfile> {
    let model = provider_config?.models.as_ref()?.get(model_id)?;
    let max_output_tokens = model.max_output_tokens.filter(|tokens| *tokens > 0);
    if model.supports_system_prompt.is_none()
        && model.supports_streaming.is_none()
        && model.supports_tool_calls.is_none()
        && max_output_tokens.is_none()
    {
        return None;
    }
    Some(ModelCapabilityProfile {
        provider_id,
        model_id: model_id.to_string(),
        family: None,
        max_output_tokens,
        supports_streaming: model.supports_streaming,
        supports_tool_calls: model.supports_tool_calls,
        supports_system_prompt: model.supports_system_prompt,
        supports_vision: model.supports_vision,
        source: CapabilitySource::Config,
        confidence: CapabilityConfidence::Configured,
        raw: Tri::Absent,
        error: None,
    })
}

fn resolve_from_known_registry(
    provider_id: ProviderId,
    model_id: &str,
) -> Option<ModelCapabilityProfile> {
    let key = format!("{}:{model_id}", provider_id.id());
    let (_, entry) = KNOWN_CAPABILITY_REGISTRY
        .iter()
        .find(|(entry_key, _)| *entry_key == key)?;
    Some(ModelCapabilityProfile {
        provider_id,
        model_id: model_id.to_string(),
        family: None,
        max_output_tokens: entry.max_output_tokens,
        supports_streaming: entry.supports_streaming,
        supports_tool_calls: entry.supports_tool_calls,
        supports_system_prompt: entry.supports_system_prompt,
        supports_vision: entry.supports_vision,
        source: CapabilitySource::KnownRegistry,
        confidence: CapabilityConfidence::Known,
        raw: Tri::Absent,
        error: None,
    })
}

fn resolve_from_detected_family(
    provider_id: ProviderId,
    model_id: &str,
    raw_metadata: Option<&Value>,
) -> Option<ModelCapabilityProfile> {
    if provider_id != ProviderId::Local {
        return None;
    }
    let family = detect_local_model_family(model_id, raw_metadata)?;
    Some(ModelCapabilityProfile {
        family: Some(family),
        source: CapabilitySource::DetectedFamily,
        confidence: CapabilityConfidence::Detected,
        ..unknown_profile(provider_id, model_id)
    })
}

fn merge_profiles(
    provider_id: ProviderId,
    model_id: &str,
    raw_metadata: Option<&Value>,
    profiles: &[Option<ModelCapabilityProfile>],
) -> ModelCapabilityProfile {
    let profiles: Vec<&ModelCapabilityProfile> = profiles.iter().flatten().collect();
    let first = profiles.first();
    let family = detect_local_model_family(model_id, raw_metadata)
        .or_else(|| profiles.iter().find_map(|profile| profile.family));
    if first.is_none() && family.is_none() {
        return unknown_profile(provider_id, model_id);
    }
    fn value<T: Copy>(
        profiles: &[&ModelCapabilityProfile],
        field: impl Fn(&ModelCapabilityProfile) -> Option<T>,
    ) -> Option<T> {
        profiles.iter().find_map(|profile| field(profile))
    }
    ModelCapabilityProfile {
        provider_id,
        model_id: model_id.to_string(),
        family,
        max_output_tokens: value(&profiles, |profile| profile.max_output_tokens),
        supports_streaming: value(&profiles, |profile| profile.supports_streaming),
        supports_tool_calls: value(&profiles, |profile| profile.supports_tool_calls),
        supports_system_prompt: value(&profiles, |profile| profile.supports_system_prompt),
        supports_vision: value(&profiles, |profile| profile.supports_vision),
        source: first.map_or(CapabilitySource::Unknown, |profile| profile.source),
        confidence: first.map_or(CapabilityConfidence::Unknown, |profile| profile.confidence),
        raw: raw_metadata.cloned().into(),
        error: None,
    }
}

/// The key a lookup is cached under: provider, model, the provider's per-model settings and
/// the connection, as the reference spells it.
pub(crate) fn cache_key(
    provider_id: ProviderId,
    model_id: &str,
    provider_config: Option<&ProviderWorkspaceOverride>,
    connection_key: Option<&str>,
) -> String {
    let models = provider_config
        .and_then(|config| config.models.as_ref())
        .and_then(|models| ubume_json::to_value(models).ok())
        .unwrap_or(Value::Null);
    let mut key = Object::new();
    key.insert("providerId".into(), Value::String(provider_id.id().into()));
    key.insert("modelId".into(), Value::String(model_id.into()));
    key.insert("models".into(), models);
    key.insert(
        "connection".into(),
        connection_key.map_or(Value::Null, |connection| Value::String(connection.into())),
    );
    ubume_json::stringify(&Value::Object(key))
}

/// Model capability profiles resolved so far in this process, shared by everything that asks.
/// Clear it after configuration or discovery changes.
#[derive(Debug, Default)]
pub struct ModelCapabilityCache {
    profiles: Mutex<HashMap<String, ModelCapabilityProfile>>,
}

impl ModelCapabilityCache {
    /// An empty cache.
    pub fn new() -> ModelCapabilityCache {
        ModelCapabilityCache::default()
    }

    /// Forgets every profile, so later lookups use refreshed discovery and configuration.
    pub fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ModelCapabilityProfile>> {
        self.profiles
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Resolves what a model can do from the server's record, the configuration, a detected
    /// family and the known registry, in that order, keeping where each answer came from
    /// instead of assuming support. A lookup without a record is answered from the cache when
    /// it can be; every result is cached.
    pub fn resolve(
        &self,
        options: &ResolveModelCapabilityProfileOptions<'_>,
    ) -> ModelCapabilityProfile {
        let key = cache_key(
            options.provider_id,
            options.model_id,
            options.provider_config,
            options.connection_key,
        );
        if options.raw_metadata.is_none()
            && let Some(cached) = self.lock().get(&key)
        {
            return cached.clone();
        }
        let raw =
            resolve_from_raw_metadata(options.provider_id, options.model_id, options.raw_metadata);
        let config = resolve_from_config(
            options.provider_id,
            options.model_id,
            options.provider_config,
        );
        let detected = resolve_from_detected_family(
            options.provider_id,
            options.model_id,
            options.raw_metadata,
        );
        let registry = resolve_from_known_registry(options.provider_id, options.model_id);
        let result = merge_profiles(
            options.provider_id,
            options.model_id,
            options.raw_metadata,
            &[raw, config, detected, registry],
        );
        self.lock().insert(key, result.clone());
        result
    }
}
