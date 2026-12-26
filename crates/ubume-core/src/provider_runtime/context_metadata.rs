//! The context window of a model: its size, where the number came from and how far it can be
//! trusted.

use serde::{Deserialize, Serialize};
use ubume_json::{Tri, Value};

use crate::clock::Millis;
use crate::provider_launcher::types::ProviderId;

crate::string_enum! {
    /// The state of a model's context-window facts once they are known.
    pub enum VerifiedModelSpecStatus {
        Verified = "verified",
    }
}

/// The context-window facts of the active model, as shown in the composer's token bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedModelSpec {
    pub status: VerifiedModelSpecStatus,
    /// The context window in tokens.
    pub context_window: u64,
    pub max_output_tokens: u64,
    /// Where the numbers come from.
    pub source_url: String,
    pub verified_at: Millis,
    /// Whether the window is a guess, not a number the provider reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_estimated: Option<bool>,
}

crate::string_enum! {
    /// The state of a model's context-window facts while they are not known.
    pub enum PendingModelSpecStatus {
        Loading = "loading",
        Unknown = "unknown",
    }
}

/// The placeholder shown while the active model's context window is being looked up, or when
/// it could not be found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingModelSpec {
    pub status: PendingModelSpecStatus,
    /// Always `null`: the window is not known.
    pub context_window: (),
    /// Always `null`: the output limit is not known.
    pub max_output_tokens: (),
    pub source_url: String,
    /// Always `null`: nothing has been confirmed.
    pub verified_at: (),
    pub error: Option<String>,
}

/// What is known about the active model's context window. The `status` field tells the two
/// apart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ModelSpec {
    Verified(VerifiedModelSpec),
    Pending(PendingModelSpec),
}

crate::string_enum! {
    /// Where a context length came from.
    pub enum ContextLengthSource {
        Api = "api",
        Cli = "cli",
        Config = "config",
        KnownRegistry = "known-registry",
        LmstudioApi = "lmstudio-api",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// How far a context length can be trusted.
    pub enum ContextConfidence {
        Verified = "verified",
        Configured = "configured",
        Known = "known",
        Estimated = "estimated",
        Unknown = "unknown",
    }
}

/// The context length resolved for one model of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelContextMetadata {
    pub provider_id: ProviderId,
    pub model_id: String,
    /// Identifies the server the number was read from, so one server's answer is never used
    /// for another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_key: Option<String>,
    /// The context window in tokens; `None` when it is not known.
    pub context_length: Option<u64>,
    pub source: ContextLengthSource,
    pub confidence: ContextConfidence,
    /// The provider's own record the number was read from, unchanged.
    #[serde(default, skip_serializing_if = "Tri::is_absent")]
    pub raw: Tri<Value>,
    /// The name of the field in `raw` that held the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

use std::collections::HashMap;
use std::sync::Mutex;

use ubume_json::Object;
use ubume_text::js;

use super::capability_profile::{cache_key, valid_positive_integer};
use crate::clock::Clock;
use crate::provider_launcher::types::ProviderWorkspaceOverride;

/// What a context-length lookup is asked about.
#[derive(Debug, Clone, Copy)]
pub struct ResolveModelContextLengthOptions<'a> {
    pub provider_id: ProviderId,
    pub model_id: &'a str,
    pub provider_config: Option<&'a ProviderWorkspaceOverride>,
    /// The model's record from discovery; `Some(Value::Null)` is a `null` record.
    pub raw_metadata: Option<&'a Value>,
    /// Identifies the server the record came from.
    pub connection_key: Option<&'a str>,
}

/// A context length documented for one exact `provider:model` id.
struct KnownContextRegistryEntry {
    key: &'static str,
    context_length: u64,
    source_url: &'static str,
    note: &'static str,
    estimated: bool,
}

const GEMINI_MODELS_URL: &str = "https://ai.google.dev/gemini-api/docs/models";
const ANTHROPIC_MODELS_URL: &str = "https://docs.anthropic.com/en/docs/about-claude/models";
const OPENAI_MODELS_URL: &str = "https://platform.openai.com/docs/models";
const GEMINI_NOTE: &str = "Gemini API documented input token limit for this exact model ID.";
const ANTHROPIC_NOTE: &str = "Anthropic documented context window for this exact model ID.";

const fn entry(
    key: &'static str,
    context_length: u64,
    source_url: &'static str,
    note: &'static str,
    estimated: bool,
) -> KnownContextRegistryEntry {
    KnownContextRegistryEntry {
        key,
        context_length,
        source_url,
        note,
        estimated,
    }
}

/// Exact documented model ids only. OpenAI ids are matched after lower-casing and joining
/// words with dashes, so a label such as `GPT-5 Codex` finds `gpt-5-codex`; their numbers
/// are estimates, because Codex's effective context may differ from the API's.
const KNOWN_CONTEXT_REGISTRY: &[KnownContextRegistryEntry] = &[
    entry(
        "google:gemini-2.5-pro",
        1_048_576,
        GEMINI_MODELS_URL,
        GEMINI_NOTE,
        false,
    ),
    entry(
        "google:gemini-2.5-flash",
        1_048_576,
        GEMINI_MODELS_URL,
        GEMINI_NOTE,
        false,
    ),
    entry(
        "google:gemini-2.5-flash-lite",
        1_048_576,
        GEMINI_MODELS_URL,
        GEMINI_NOTE,
        false,
    ),
    entry(
        "google:gemini-3-flash-preview",
        1_048_576,
        GEMINI_MODELS_URL,
        "Gemini 3 Flash Preview — 1M token input limit.",
        false,
    ),
    entry(
        "google:gemini-3.1-pro-preview",
        1_048_576,
        GEMINI_MODELS_URL,
        "Gemini 3.1 Pro Preview — 1M token input limit.",
        false,
    ),
    entry(
        "google:gemini-3.1-flash-lite-preview",
        1_048_576,
        GEMINI_MODELS_URL,
        "Gemini 3.1 Flash Lite Preview — 1M token input limit.",
        false,
    ),
    entry(
        "anthropic:claude-sonnet-4-6",
        200_000,
        ANTHROPIC_MODELS_URL,
        ANTHROPIC_NOTE,
        false,
    ),
    entry(
        "anthropic:claude-haiku-4-5",
        200_000,
        ANTHROPIC_MODELS_URL,
        ANTHROPIC_NOTE,
        false,
    ),
    entry(
        "openai:gpt-5.5",
        1_048_576,
        OPENAI_MODELS_URL,
        "Estimated — Codex CLI effective context unverified.",
        true,
    ),
    entry(
        "openai:gpt-5.5-mini",
        200_000,
        OPENAI_MODELS_URL,
        "Estimated.",
        true,
    ),
    entry(
        "openai:gpt-5.4",
        400_000,
        OPENAI_MODELS_URL,
        "Estimated.",
        true,
    ),
    entry(
        "openai:gpt-5.4-mini",
        200_000,
        OPENAI_MODELS_URL,
        "Estimated.",
        true,
    ),
    entry(
        "openai:gpt-5.3-codex",
        400_000,
        OPENAI_MODELS_URL,
        "Estimated — Codex variant.",
        true,
    ),
    entry(
        "openai:gpt-5.2",
        200_000,
        OPENAI_MODELS_URL,
        "Estimated.",
        true,
    ),
    entry(
        "openai:gpt-5.1-codex",
        400_000,
        OPENAI_MODELS_URL,
        "Estimated — Codex variant.",
        true,
    ),
    entry(
        "openai:gpt-5.1-codex-mini",
        200_000,
        OPENAI_MODELS_URL,
        "Estimated — Codex mini variant.",
        true,
    ),
    entry(
        "openai:gpt-5-codex",
        400_000,
        OPENAI_MODELS_URL,
        "Estimated — Codex variant.",
        true,
    ),
    entry(
        "openai:gpt-5-codex-mini",
        200_000,
        OPENAI_MODELS_URL,
        "Estimated — Codex mini variant.",
        true,
    ),
];

const CONTEXT_FIELD_CANDIDATES: &[&str] = &[
    "loaded_context_length",
    "context_length",
    "contextLength",
    "max_context_length",
    "maxContextLength",
    "n_ctx",
    "ctx_len",
    "max_tokens",
    "max_input_tokens",
];
const NESTED_METADATA_KEYS: &[&str] = &[
    "model_info",
    "modelInfo",
    "metadata",
    "details",
    "config",
    "raw",
];

/// An OpenAI or Codex model id lower-cased with each run of whitespace turned into a dash,
/// as the registry spells it.
fn normalize_openai_model_id(model_id: &str) -> String {
    let lower = model_id.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut in_space = false;
    for scalar in lower.chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                out.push('-');
            }
            in_space = true;
        } else {
            out.push(scalar);
            in_space = false;
        }
    }
    out
}

/// A token count with thousands separators; `Unknown` when it is not known.
pub fn format_context_length(value: Option<f64>) -> String {
    value.map_or_else(|| "Unknown".to_string(), js::to_locale_string_en_us)
}

/// A token count with a compact suffix for terminal metadata: `1.0M`, `400K`, `1.5k`, `512`.
pub fn format_context_compact(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{}M", js::to_fixed(n / 1_000_000.0, 1))
    } else if n >= 100_000.0 {
        format!("{}K", js::number_to_string(js::round(n / 1_000.0)))
    } else if n >= 1_000.0 {
        format!("{}k", js::to_fixed(n / 1_000.0, 1))
    } else {
        js::number_to_string(n)
    }
}

/// Used and limit token counts with a percentage capped at 100, such as
/// `32,000 / 64,000 · 50%`; `Unknown` without a limit. A missing used count is zero.
pub fn format_context_meter(used_tokens: Option<f64>, context_limit: Option<f64>) -> String {
    let Some(limit) = context_limit else {
        return "Unknown".to_string();
    };
    let used = used_tokens.unwrap_or(0.0);
    let percent = if limit > 0.0 {
        // `Math.min` keeps NaN, where `f64::min` would drop it.
        let floored = ((used / limit) * 100.0).floor();
        if floored.is_nan() {
            floored
        } else {
            floored.min(100.0)
        }
    } else {
        0.0
    };
    format!(
        "{} / {} · {}%",
        js::to_locale_string_en_us(used),
        js::to_locale_string_en_us(limit),
        js::number_to_string(percent)
    )
}

/// The composer's model spec for resolved context metadata, stamped with `clock`'s time and
/// marked as estimated when the number is a guess.
pub fn context_metadata_to_model_spec(
    metadata: &ModelContextMetadata,
    clock: &dyn Clock,
) -> ModelSpec {
    match metadata.context_length {
        None => ModelSpec::Pending(PendingModelSpec {
            status: PendingModelSpecStatus::Unknown,
            context_window: (),
            max_output_tokens: (),
            source_url: String::new(),
            verified_at: (),
            error: metadata.error.clone(),
        }),
        Some(context_length) => ModelSpec::Verified(VerifiedModelSpec {
            status: VerifiedModelSpecStatus::Verified,
            context_window: context_length,
            max_output_tokens: context_length,
            source_url: metadata.source.id().to_string(),
            verified_at: clock.now_ms(),
            is_estimated: Some(metadata.confidence == ContextConfidence::Estimated),
        }),
    }
}

const UNAVAILABLE_ERROR: &str = "Context length metadata is unavailable for this provider/model.";

fn unknown_metadata(provider_id: ProviderId, model_id: &str, error: &str) -> ModelContextMetadata {
    ModelContextMetadata {
        provider_id,
        model_id: model_id.to_string(),
        connection_key: None,
        context_length: None,
        source: ContextLengthSource::Unknown,
        confidence: ContextConfidence::Unknown,
        raw: Tri::Absent,
        raw_field: None,
        error: Some(error.to_string()),
    }
}

fn find_context_field(raw: Option<&Value>) -> Option<(u64, String)> {
    let Some(Value::Object(record)) = raw else {
        return None;
    };
    for field in CONTEXT_FIELD_CANDIDATES {
        if let Some(value) = valid_positive_integer(record.get(*field)) {
            return Some((value, (*field).to_string()));
        }
    }
    for nested_key in NESTED_METADATA_KEYS {
        let Some(Value::Object(nested)) = record.get(*nested_key) else {
            continue;
        };
        for field in CONTEXT_FIELD_CANDIDATES {
            if let Some(value) = valid_positive_integer(nested.get(*field)) {
                return Some((value, format!("{nested_key}.{field}")));
            }
        }
    }
    None
}

fn resolve_from_raw_metadata(
    provider_id: ProviderId,
    model_id: &str,
    raw: Option<&Value>,
) -> Option<ModelContextMetadata> {
    let (value, field) = find_context_field(raw)?;
    let source = if field == "loaded_context_length" || field.ends_with(".loaded_context_length") {
        ContextLengthSource::LmstudioApi
    } else if provider_id == ProviderId::Local {
        ContextLengthSource::Api
    } else {
        ContextLengthSource::Cli
    };
    Some(ModelContextMetadata {
        provider_id,
        model_id: model_id.to_string(),
        connection_key: None,
        context_length: Some(value),
        source,
        confidence: ContextConfidence::Verified,
        raw: raw.cloned().into(),
        raw_field: Some(field),
        error: None,
    })
}

fn resolve_from_config(
    provider_id: ProviderId,
    model_id: &str,
    provider_config: Option<&ProviderWorkspaceOverride>,
) -> Option<ModelContextMetadata> {
    let value = provider_config?
        .models
        .as_ref()?
        .get(model_id)?
        .context_length?;
    if value == 0 {
        return Some(ModelContextMetadata {
            error: Some(format!(
                "Invalid configured contextLength for {model_id}. Expected a positive integer."
            )),
            ..unknown_metadata(provider_id, model_id, "")
        });
    }
    Some(ModelContextMetadata {
        provider_id,
        model_id: model_id.to_string(),
        connection_key: None,
        context_length: Some(value),
        source: ContextLengthSource::Config,
        confidence: ContextConfidence::Configured,
        raw: Tri::Absent,
        raw_field: None,
        error: None,
    })
}

fn resolve_from_known_registry(
    provider_id: ProviderId,
    model_id: &str,
) -> Option<ModelContextMetadata> {
    let lookup_id = if provider_id == ProviderId::Openai {
        normalize_openai_model_id(model_id)
    } else {
        model_id.to_string()
    };
    let key = format!("{}:{lookup_id}", provider_id.id());
    let entry = KNOWN_CONTEXT_REGISTRY
        .iter()
        .find(|entry| entry.key == key)?;
    let mut raw = Object::new();
    raw.insert("sourceUrl".into(), Value::String(entry.source_url.into()));
    raw.insert("note".into(), Value::String(entry.note.into()));
    Some(ModelContextMetadata {
        provider_id,
        model_id: model_id.to_string(),
        connection_key: None,
        context_length: Some(entry.context_length),
        source: ContextLengthSource::KnownRegistry,
        confidence: if entry.estimated {
            ContextConfidence::Estimated
        } else {
            ContextConfidence::Known
        },
        raw: Tri::Value(Value::Object(raw)),
        raw_field: None,
        error: None,
    })
}

/// Context lengths resolved so far in this process, shared by everything that asks. Clear it
/// after configuration or discovery changes.
#[derive(Debug, Default)]
pub struct ContextMetadataCache {
    entries: Mutex<HashMap<String, ModelContextMetadata>>,
}

impl ContextMetadataCache {
    /// An empty cache.
    pub fn new() -> ContextMetadataCache {
        ContextMetadataCache::default()
    }

    /// Forgets every entry, so later lookups use refreshed discovery and configuration.
    pub fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ModelContextMetadata>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn key(options: &ResolveModelContextLengthOptions<'_>) -> String {
        cache_key(
            options.provider_id,
            options.model_id,
            options.provider_config,
            options.connection_key,
        )
    }

    fn cached(
        &self,
        options: &ResolveModelContextLengthOptions<'_>,
        key: &str,
    ) -> Option<ModelContextMetadata> {
        if options.raw_metadata.is_some() {
            return None;
        }
        self.lock().get(key).cloned()
    }

    /// Resolves a model's context length from the cache, the server's record, the
    /// configuration and the known registry, in that order, and caches the answer, an
    /// unknown one included. It never fetches anything itself.
    pub fn resolve(&self, options: &ResolveModelContextLengthOptions<'_>) -> ModelContextMetadata {
        let key = Self::key(options);
        if let Some(cached) = self.cached(options, &key) {
            return cached;
        }
        let raw_metadata = Some(options.raw_metadata.unwrap_or(&Value::Null));
        let mut resolved =
            resolve_from_raw_metadata(options.provider_id, options.model_id, raw_metadata)
                .or_else(|| {
                    resolve_from_config(
                        options.provider_id,
                        options.model_id,
                        options.provider_config,
                    )
                })
                .or_else(|| resolve_from_known_registry(options.provider_id, options.model_id))
                .unwrap_or_else(|| {
                    unknown_metadata(
                        options.provider_id,
                        options.model_id,
                        if options.provider_id == ProviderId::Local {
                            "/v1/models did not include context length metadata."
                        } else {
                            "Provider metadata did not include context length."
                        },
                    )
                });
        resolved.connection_key = options.connection_key.map(str::to_string);
        self.lock().insert(key, resolved.clone());
        resolved
    }

    /// The same lookup with the same precedence, for callers that cannot wait. An unknown
    /// answer is not cached and does not mean there is no limit.
    pub fn resolve_cached(
        &self,
        options: &ResolveModelContextLengthOptions<'_>,
    ) -> ModelContextMetadata {
        let key = Self::key(options);
        if let Some(cached) = self.cached(options, &key) {
            return cached;
        }
        let found =
            resolve_from_raw_metadata(options.provider_id, options.model_id, options.raw_metadata)
                .or_else(|| {
                    resolve_from_config(
                        options.provider_id,
                        options.model_id,
                        options.provider_config,
                    )
                })
                .or_else(|| resolve_from_known_registry(options.provider_id, options.model_id));
        match found {
            Some(mut metadata) => {
                metadata.connection_key = options.connection_key.map(str::to_string);
                self.lock().insert(key, metadata.clone());
                metadata
            }
            None => ModelContextMetadata {
                connection_key: options.connection_key.map(str::to_string),
                ..unknown_metadata(options.provider_id, options.model_id, UNAVAILABLE_ERROR)
            },
        }
    }
}
