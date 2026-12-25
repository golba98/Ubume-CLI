//! Model lists kept on disk between runs, so pickers open at once with the last models a
//! provider reported while a live refresh runs.
//!
//! Two files are read. Ubume's own cache (`~/.ubume-model-cache.json`, or the file from
//! before the rename, `~/.codexa-model-cache.json`) holds the last good discovery of each
//! provider. Codex's `models_cache.json` in the Codex home holds the models the Codex tool
//! itself last fetched. The TypeScript app shares both files, so the cache is written as it
//! writes it: the record is read whole, only one provider's entry is replaced, everything
//! else is kept in place, and the text is two-space JSON with a final newline, swapped into
//! place in one step. A missing or unreadable file reads as nothing.

use std::path::Path;

use serde::{Deserialize, Serialize};
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use crate::clock::Millis;
use crate::config::atomic_file::write_text_file_atomic;
use crate::config::settings::{format_reasoning_label, get_codex_home};
use crate::host::Host;
use crate::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapability, ModelCapabilitySource, ModelCapabilityStatus,
    ReasoningEffortCapability,
};
use crate::provider_runtime::failures::parse_http_date;
use crate::provider_runtime::types::{
    ProviderBackendKind, ProviderId, ProviderModel, ProviderModelSource, order_models_value,
};
use crate::time::Zone;

/// The cache record layout this version reads and writes.
const CACHE_VERSION: u64 = 1;

/// Ubume's cache file name in the home directory.
const UBUME_CACHE_NAME: &str = ".ubume-model-cache.json";

/// The cache file name from before the rename, still read when Ubume's own is missing.
const LEGACY_CACHE_NAME: &str = ".codexa-model-cache.json";

/// One provider's last good model list and when it was discovered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedProviderModels {
    /// When the models were discovered, in milliseconds since the epoch.
    pub discovered_at: Millis,
    /// Set on Google entries to mark them as Antigravity inventories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_kind: Option<ProviderBackendKind>,
    /// The models, in the order they were discovered.
    pub models: Vec<ProviderModel>,
}

impl CachedProviderModels {
    /// The entry as the reference saves what `provider_id`'s discovery found: each model with
    /// its keys in the order that discovery builds them.
    pub fn discovered(&self, provider_id: ProviderId) -> Value {
        let mut value = ubume_json::to_value(self).unwrap_or(Value::Null);
        if let Some(models) = value.get_mut("models") {
            order_models_value(provider_id.id(), models);
        }
        value
    }
}

/// Codex's own model list, as read from its cache file.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexSeed {
    /// When Codex fetched the list; 0 when the file does not say.
    pub fetched_at: Millis,
    /// The models Codex lists, without its hidden ones.
    pub models: Vec<ProviderModel>,
}

/// Where the startup seeds are read from. A file left `None` is the usual one for the host.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedOptions {
    /// Codex's model cache to read instead of the one in the Codex home.
    pub codex_cache_file: Option<String>,
    /// Ubume's model cache to read instead of the one in the home directory.
    pub provider_cache_file: Option<String>,
    /// The zone a fetch time without an offset is read in: the system zone in the app.
    pub zone: Zone,
}

impl Default for SeedOptions {
    fn default() -> SeedOptions {
        SeedOptions {
            codex_cache_file: None,
            provider_cache_file: None,
            zone: Zone::Local,
        }
    }
}

/// The path of Ubume's cache file in the home directory, whether or not it exists.
pub fn default_provider_model_cache_file(host: &Host) -> String {
    host.join(&[&host.home, UBUME_CACHE_NAME])
}

/// The cache file to read: Ubume's own when it exists, else the one from before the rename
/// when that exists, else Ubume's own.
pub fn provider_model_cache_file(host: &Host) -> String {
    let ubume = default_provider_model_cache_file(host);
    if Path::new(&ubume).exists() {
        return ubume;
    }
    let legacy = host.join(&[&host.home, LEGACY_CACHE_NAME]);
    if Path::new(&legacy).exists() {
        return legacy;
    }
    ubume
}

/// The cache record in `cache_file`, when it parses and has the current layout.
fn read_cache_file(cache_file: &str) -> Option<Object> {
    let bytes = std::fs::read(cache_file).ok()?;
    let Value::Object(cache) = ubume_json::parse_slice(&bytes).ok()? else {
        return None;
    };
    let version_matches = cache
        .get("version")
        .and_then(Value::as_f64)
        .is_some_and(|version| version == CACHE_VERSION as f64);
    // The reference asks `typeof providers === "object"`: arrays pass, `null` does not.
    let providers_ok = matches!(
        cache.get("providers"),
        Some(Value::Object(_) | Value::Array(_))
    );
    (version_matches && providers_ok).then_some(cache)
}

/// Whether an entry has a numeric discovery time and models that each carry string `id`,
/// `modelId` and `label`.
fn is_valid_entry(entry: &Value) -> bool {
    // An array is an object to the reference too, but it never has a `discoveredAt`.
    let Value::Object(record) = entry else {
        return false;
    };
    if !record.get("discoveredAt").is_some_and(Value::is_number) {
        return false;
    }
    let Some(Value::Array(models)) = record.get("models") else {
        return false;
    };
    models.iter().all(|model| {
        model.as_object().is_some_and(|model| {
            ["id", "modelId", "label"]
                .iter()
                .all(|key| model.get(*key).is_some_and(Value::is_string))
        })
    })
}

/// Whether a Google entry was written for the Antigravity tool: marked so, or every model
/// carries Antigravity's own provider record.
fn is_agy_cache_entry(entry: &Object) -> bool {
    if entry.get("backendKind").and_then(Value::as_str) == Some("antigravity-cli-auth") {
        return true;
    }
    let Some(Value::Array(models)) = entry.get("models") else {
        return false;
    };
    !models.is_empty()
        && models.iter().all(|model| {
            let raw = model
                .as_object()
                .and_then(|model| model.get("raw"))
                .and_then(Value::as_object);
            raw.is_some_and(|raw| {
                matches!(
                    raw.get("provider").and_then(Value::as_str),
                    Some("antigravity" | "google")
                ) && raw.get("selectors").is_some_and(Value::is_object)
            })
        })
}

/// A model with only its identity and label.
fn bare_model(id: String, model_id: String, label: String) -> ProviderModel {
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: Tri::Absent,
        capabilities: None,
        context_window: Tri::Absent,
        reasoning_control: None,
        id,
        model_id,
        label,
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: None,
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: Tri::Absent,
    }
}

fn string_field(record: &Object, key: &str) -> String {
    record
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A model record read leniently: a field whose value does not fit its type is left out,
/// where the reference would carry the stray value along. Records reach here only with
/// string `id`, `modelId` and `label`.
fn model_from_record(record: &Object) -> ProviderModel {
    if let Ok(model) = serde_json::from_value::<ProviderModel>(Value::Object(record.clone())) {
        return model;
    }
    const REQUIRED: [&str; 3] = ["id", "modelId", "label"];
    let mut base = Object::new();
    for key in REQUIRED {
        if let Some(value) = record.get(key) {
            base.insert(key.to_string(), value.clone());
        }
    }
    let mut kept = base.clone();
    for (key, value) in record {
        if REQUIRED.contains(&key.as_str()) {
            continue;
        }
        let mut probe = base.clone();
        probe.insert(key.clone(), value.clone());
        if serde_json::from_value::<ProviderModel>(Value::Object(probe)).is_ok() {
            kept.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(Value::Object(kept)).unwrap_or_else(|_| {
        bare_model(
            string_field(record, "id"),
            string_field(record, "modelId"),
            string_field(record, "label"),
        )
    })
}

/// A validated entry as typed data, with the given models.
fn entry_from_record(entry: &Object, models: &[Value]) -> CachedProviderModels {
    CachedProviderModels {
        discovered_at: entry
            .get("discoveredAt")
            .and_then(Value::as_f64)
            .unwrap_or_default(),
        backend_kind: entry
            .get("backendKind")
            .and_then(Value::as_str)
            .and_then(ProviderBackendKind::from_id),
        models: models
            .iter()
            .filter_map(Value::as_object)
            .map(model_from_record)
            .collect(),
    }
}

/// The last good models saved for `provider` (a provider id, or `antigravity` for the
/// entry older builds wrote for the Antigravity tool) in `cache_file`. Nothing for Local,
/// whose models must come from the live server; nothing for a Google entry not written for
/// the Antigravity tool. Mistral entries leave out models only a custom Vibe setup could run,
/// unless they came from the configuration.
pub fn load_cached_provider_models(
    provider: &str,
    cache_file: &str,
) -> Option<CachedProviderModels> {
    if provider == ProviderId::Local.id() {
        return None;
    }
    let cache = read_cache_file(cache_file)?;
    let entry = cache.get("providers")?.as_object()?.get(provider)?;
    if !is_valid_entry(entry) {
        return None;
    }
    let entry = entry.as_object()?;
    if provider == ProviderId::Google.id() && !is_agy_cache_entry(entry) {
        return None;
    }
    let models = match entry.get("models") {
        Some(Value::Array(models)) => models.as_slice(),
        _ => &[],
    };
    if provider == ProviderId::Mistral.id() {
        let kept: Vec<Value> = models
            .iter()
            .filter(|model| {
                let field = |key: &str| model.get(key).and_then(Value::as_str);
                field("source") == Some("config")
                    || field("mistralExecutionClass") != Some("custom-vibe")
            })
            .cloned()
            .collect();
        return Some(entry_from_record(entry, &kept));
    }
    Some(entry_from_record(entry, models))
}

/// [`load_cached_provider_models`] from the cache file the host uses.
pub fn load_cached_provider_models_for(
    host: &Host,
    provider: &str,
) -> Option<CachedProviderModels> {
    load_cached_provider_models(provider, &provider_model_cache_file(host))
}

/// Whether a key names a credential, matched without regard to ASCII case. Such keys are
/// never written to the cache, at any depth.
fn is_credential_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "authorization"
            | "apikey"
            | "api_key"
            | "accesstoken"
            | "access_token"
            | "refreshtoken"
            | "refresh_token"
            | "credentials"
            | "cookie"
            | "password"
            | "secret"
    )
}

/// `value` with every credential-named key removed, at any depth.
fn redact(value: Value) -> Value {
    match value {
        Value::Object(record) => Value::Object(
            record
                .into_iter()
                .filter(|(key, _)| !is_credential_key(key))
                .map(|(key, value)| (key, redact(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(redact).collect()),
        other => other,
    }
}

/// Saves `entry` as the last good models of `provider_id` in `cache_file` (Ubume's cache in
/// the home directory when `None`). Other providers' entries are kept as they are; when
/// Ubume's cache does not exist yet, the file from before the rename is the starting point.
/// Credential-named fields are left out. A Google entry is marked as an Antigravity
/// inventory, and a Google entry from before Antigravity is kept aside once as
/// `legacyGoogleCli`. Local models are never saved. Failing to write is silent: discovery
/// works without the cache.
///
/// `entry` is a [`CachedProviderModels`], or its value with the keys already in the order to
/// write ([`CachedProviderModels::discovered`]): the keys are written in the order given.
pub fn save_cached_provider_models(
    host: &Host,
    provider_id: ProviderId,
    entry: &impl Serialize,
    cache_file: Option<&str>,
) {
    if provider_id == ProviderId::Local {
        return;
    }
    let default_file = default_provider_model_cache_file(host);
    let cache_file = cache_file.unwrap_or(&default_file);
    let source = if !Path::new(cache_file).exists() && cache_file == default_file {
        provider_model_cache_file(host)
    } else {
        cache_file.to_string()
    };
    let mut cache = read_cache_file(&source).unwrap_or_else(|| {
        let mut fresh = Object::new();
        fresh.insert("version".into(), Value::from(CACHE_VERSION));
        fresh.insert("providers".into(), Value::Object(Object::new()));
        fresh
    });
    let Ok(Value::Object(mut written)) = ubume_json::to_value(entry) else {
        return;
    };
    if provider_id == ProviderId::Google {
        let previous = match cache.get("providers") {
            Some(Value::Object(providers)) => providers.get(ProviderId::Google.id()).cloned(),
            _ => None,
        };
        if let Some(previous) = previous
            && is_valid_entry(&previous)
            && previous
                .as_object()
                .is_some_and(|previous| !is_agy_cache_entry(previous))
            && cache.get("legacyGoogleCli").is_none_or(Value::is_null)
        {
            cache.insert("legacyGoogleCli".into(), previous);
        }
        // The reference spreads the entry and then sets the kind: an existing key keeps its
        // place, a missing one goes last.
        written.insert(
            "backendKind".into(),
            Value::String(ProviderBackendKind::AntigravityCliAuth.id().into()),
        );
    }
    let written = redact(Value::Object(written));
    // A property set on an array is not part of its JSON, so an array of providers is
    // written back unchanged.
    if let Some(Value::Object(providers)) = cache.get_mut("providers") {
        providers.insert(provider_id.id().to_string(), written);
    }
    let directory = match Path::new(cache_file).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    // The reference writes beside the file and never creates folders.
    if !directory.is_dir() {
        return;
    }
    let text = format!("{}\n", ubume_json::stringify_pretty(&Value::Object(cache)));
    let _ = write_text_file_atomic(Path::new(cache_file), &text);
}

/// Codex's model cache in the Codex home (`CODEX_HOME`, else `~/.codex`).
pub fn codex_models_cache_file(host: &Host) -> String {
    host.join(&[&get_codex_home(host), "models_cache.json"])
}

/// `value` trimmed, when it is a string that is not blank.
fn as_string(value: Option<&Value>) -> Option<String> {
    let trimmed = js::trim(value?.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn parse_reasoning_levels(raw: Option<&Value>) -> Option<Vec<ReasoningEffortCapability>> {
    let Some(Value::Array(entries)) = raw else {
        return None;
    };
    let levels: Vec<ReasoningEffortCapability> = entries
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|entry| {
            let id = as_string(entry.get("effort"))?;
            Some(ReasoningEffortCapability {
                label: format_reasoning_label(&id),
                description: as_string(entry.get("description")),
                id,
            })
        })
        .collect();
    (!levels.is_empty()).then_some(levels)
}

fn parse_seed_model(raw: &Value) -> Option<ProviderModel> {
    let raw = raw.as_object()?;
    // Hidden models are Codex's internal routes, such as automatic review.
    if as_string(raw.get("visibility")).as_deref() == Some("hide") {
        return None;
    }
    let model_id = as_string(raw.get("slug"))?;
    let label = as_string(raw.get("display_name")).unwrap_or_else(|| model_id.clone());
    let mut model = bare_model(model_id.clone(), model_id, label);
    model.description = as_string(raw.get("description"));
    model.default_reasoning_level = as_string(raw.get("default_reasoning_level"));
    model.supported_reasoning_levels =
        parse_reasoning_levels(raw.get("supported_reasoning_levels"));
    model.source = Some(ProviderModelSource::Discovered);
    Some(model)
}

/// The models in Codex's cache file, read without starting Codex. Hidden models are left
/// out; a missing or malformed file, or one with no usable model, gives nothing. A fetch time
/// without an offset is read in `zone`.
pub fn load_codex_seed_models(cache_file: &str, zone: Zone) -> Option<CodexSeed> {
    let bytes = std::fs::read(cache_file).ok()?;
    let Value::Object(parsed) = ubume_json::parse_slice(&bytes).ok()? else {
        return None;
    };
    let Some(Value::Array(entries)) = parsed.get("models") else {
        return None;
    };
    let models: Vec<ProviderModel> = entries.iter().filter_map(parse_seed_model).collect();
    if models.is_empty() {
        return None;
    }
    let fetched_at = as_string(parsed.get("fetched_at"))
        .and_then(|text| parse_http_date(&text, zone))
        .filter(|time| time.is_finite())
        .unwrap_or(0.0);
    Some(CodexSeed { fetched_at, models })
}

/// The freshest OpenAI models known on disk: Codex's own cache when it is at least as new
/// as Ubume's last discovery, else that discovery. This says nothing about whether the
/// models are available now.
pub fn load_seeded_open_ai_models(
    host: &Host,
    options: &SeedOptions,
) -> Option<CachedProviderModels> {
    let codex_file = options
        .codex_cache_file
        .clone()
        .unwrap_or_else(|| codex_models_cache_file(host));
    let seed = load_codex_seed_models(&codex_file, options.zone);
    let provider_file = options
        .provider_cache_file
        .clone()
        .unwrap_or_else(|| provider_model_cache_file(host));
    let persisted = load_cached_provider_models(ProviderId::Openai.id(), &provider_file);
    match seed {
        Some(seed)
            if persisted
                .as_ref()
                .is_none_or(|persisted| seed.fetched_at >= persisted.discovered_at) =>
        {
            Some(CachedProviderModels {
                discovered_at: seed.fetched_at,
                backend_kind: None,
                models: seed.models,
            })
        }
        _ => persisted,
    }
}

fn to_capability(model: &ProviderModel, index: usize) -> CodexModelCapability {
    CodexModelCapability {
        id: model.id.clone(),
        model: model.model_id.clone(),
        label: model.label.clone(),
        description: model.description.clone(),
        available: true,
        hidden: false,
        is_default: index == 0,
        default_reasoning_level: model.default_reasoning_level.clone(),
        supported_reasoning_levels: model.supported_reasoning_levels.clone(),
        reasoning_level_count: model
            .supported_reasoning_levels
            .as_ref()
            .map(|levels| levels.len() as u64),
        reasoning_control: None,
        reasoning_preference: None,
        source: ModelCapabilitySource::Runtime,
        raw: ubume_json::to_value(model).unwrap_or(Value::Null),
    }
}

/// The OpenAI picker's capabilities built only from the disk seeds, for startup; nothing on
/// a first launch. Live discovery must still confirm them.
pub fn load_seeded_codex_capabilities(
    host: &Host,
    options: &SeedOptions,
) -> Option<CodexModelCapabilities> {
    let seeded = load_seeded_open_ai_models(host, options)?;
    Some(CodexModelCapabilities {
        status: ModelCapabilityStatus::Ready,
        source: ModelCapabilitySource::Runtime,
        models: seeded
            .models
            .iter()
            .enumerate()
            .map(|(index, model)| to_capability(model, index))
            .collect(),
        discovered_at: seeded.discovered_at,
        executable: None,
        error: None,
    })
}
