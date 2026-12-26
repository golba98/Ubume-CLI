//! The models Codex offers, with their reasoning levels and defaults: reading the app
//! server's `model/list` pages, the built-in fallback list, the shared and time-limited
//! discovery cache, lookup, preference and the text listing shown to the user.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::codex::codex_app_server_client::{CodexAppServerSessionOptions, with_codex_app_server};
use crate::config::settings::{DEFAULT_MODEL, LEGACY_FALLBACK_MODELS, format_reasoning_label};
use crate::executables::codex_executable::resolve_codex_executable;
use crate::executables::executable_resolver::CachedExecutableOptions;
use crate::host::Host;
use crate::models::model_cache::{
    CachedProviderModels, SeedOptions, load_seeded_codex_capabilities, save_cached_provider_models,
};
use crate::models::model_catalog::{CatalogContext, catalog_context_key};
use crate::models::reasoning_control::reconcile_reasoning;
use crate::process::process_validation::RealFiles;
use crate::provider_runtime::types::{
    ProviderId, ProviderModel, ProviderModelSource, ReasoningControl,
};

crate::string_enum! {
    /// Whether a model list was reported by Codex or is the built-in one.
    pub enum ModelCapabilitySource {
        Runtime = "runtime",
        Fallback = "fallback",
    }
}

crate::string_enum! {
    /// Whether model discovery succeeded or fell back to the built-in list.
    pub enum ModelCapabilityStatus {
        Ready = "ready",
        Fallback = "fallback",
    }
}

/// One reasoning level a model accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningEffortCapability {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

/// One model Codex offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModelCapability {
    pub id: String,
    /// The name passed to Codex.
    pub model: String,
    pub label: String,
    pub description: Option<String>,
    pub available: bool,
    /// Whether Codex leaves the model out of its own picker.
    pub hidden: bool,
    pub is_default: bool,
    pub default_reasoning_level: Option<String>,
    /// The levels the model accepts; `None` when Codex did not list any.
    pub supported_reasoning_levels: Option<Vec<ReasoningEffortCapability>>,
    pub reasoning_level_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_control: Option<ReasoningControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_preference: Option<String>,
    pub source: ModelCapabilitySource,
    /// Codex's own record of the model, unchanged.
    pub raw: Value,
}

/// The outcome of asking Codex for its models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModelCapabilities {
    pub status: ModelCapabilityStatus,
    pub source: ModelCapabilitySource,
    pub models: Vec<CodexModelCapability>,
    pub discovered_at: Millis,
    /// The Codex executable that was asked; `None` when none was found.
    pub executable: Option<String>,
    /// Why discovery fell back, when it did.
    pub error: Option<String>,
}

/// How long live discovery may take, in milliseconds.
const DEFAULT_DISCOVERY_TIMEOUT_MS: f64 = 12_000.0;
/// How long a successful discovery is reused, in milliseconds.
const DEFAULT_CACHE_TTL_MS: f64 = 5.0 * 60.0 * 1000.0;
/// Models asked for per `model/list` page.
const MODEL_LIST_LIMIT: u64 = 100;

/// One page of the app server's `model/list` answer. `None` stands for a field the server
/// left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelListResponse {
    pub data: Option<Value>,
    pub next_cursor: Option<Value>,
}

/// `value` unless it is missing or `null`: JavaScript's `??` for one operand.
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// `first ?? second`.
fn either<'a>(first: Option<&'a Value>, second: Option<&'a Value>) -> Option<&'a Value> {
    present(first).or(second)
}

/// A string that is not blank, trimmed.
fn normalize_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => {
            let trimmed = js::trim(text);
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn normalize_boolean(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true)))
}

fn create_reasoning_effort_capability(raw: &Value) -> Option<ReasoningEffortCapability> {
    match raw {
        Value::String(text) => {
            let id = js::trim(text);
            (!id.is_empty()).then(|| ReasoningEffortCapability {
                id: id.to_string(),
                label: format_reasoning_label(id),
                description: None,
            })
        }
        Value::Object(record) => {
            let id = normalize_string(either(
                record.get("reasoningEffort"),
                either(record.get("reasoning_effort"), record.get("id")),
            ))?;
            Some(ReasoningEffortCapability {
                label: format_reasoning_label(&id),
                description: normalize_string(record.get("description")),
                id,
            })
        }
        _ => None,
    }
}

fn normalize_runtime_model(raw: &Value) -> Option<CodexModelCapability> {
    let record = raw.as_object()?;
    // Codex has named the model both `model` and `id` across versions.
    let model = normalize_string(either(record.get("model"), record.get("id")));
    let id = normalize_string(either(record.get("id"), record.get("model"))).or(model.clone());
    let (model, id) = (model?, id?);
    let raw_reasoning = match (
        record.get("supportedReasoningEfforts"),
        record.get("supported_reasoning_efforts"),
    ) {
        (Some(Value::Array(levels)), _) | (_, Some(Value::Array(levels))) => Some(levels),
        _ => None,
    };
    let supported_reasoning_levels: Option<Vec<ReasoningEffortCapability>> =
        raw_reasoning.map(|levels| {
            levels
                .iter()
                .filter_map(create_reasoning_effort_capability)
                .collect()
        });
    let default_reasoning_level = normalize_string(either(
        record.get("defaultReasoningEffort"),
        record.get("default_reasoning_effort"),
    ));
    Some(CodexModelCapability {
        label: normalize_string(either(
            record.get("displayName"),
            record.get("display_name"),
        ))
        .unwrap_or_else(|| model.clone()),
        description: normalize_string(record.get("description")),
        available: true,
        hidden: normalize_boolean(record.get("hidden")),
        is_default: normalize_boolean(either(record.get("isDefault"), record.get("is_default"))),
        default_reasoning_level,
        reasoning_level_count: supported_reasoning_levels
            .as_ref()
            .map(|levels| levels.len() as u64),
        supported_reasoning_levels,
        reasoning_control: None,
        reasoning_preference: None,
        source: ModelCapabilitySource::Runtime,
        raw: raw.clone(),
        id,
        model,
    })
}

/// Reads and deduplicates the app server's model pages (by model name, ignoring case; the
/// first one wins). Fails when no usable model is left.
pub fn normalize_codex_model_list_responses(
    responses: &[ModelListResponse],
    discovered_at: Millis,
    executable: Option<&str>,
) -> Result<CodexModelCapabilities, String> {
    let mut seen = std::collections::HashSet::new();
    let models: Vec<CodexModelCapability> = responses
        .iter()
        .flat_map(|response| match &response.data {
            Some(Value::Array(models)) => models.as_slice(),
            _ => &[],
        })
        .filter_map(normalize_runtime_model)
        .filter(|model| seen.insert(model.model.to_lowercase()))
        .collect();
    if models.is_empty() {
        return Err("Codex model discovery returned no usable models.".to_string());
    }
    Ok(CodexModelCapabilities {
        status: ModelCapabilityStatus::Ready,
        source: ModelCapabilitySource::Runtime,
        models,
        discovered_at,
        executable: executable.map(str::to_string),
        error: None,
    })
}

/// The built-in model list, marked unavailable and without reasoning levels so it never
/// passes for a successful discovery. `error` says why discovery fell back.
pub fn create_fallback_model_capabilities(
    error: Option<&str>,
    discovered_at: Millis,
    executable: Option<&str>,
) -> CodexModelCapabilities {
    CodexModelCapabilities {
        status: ModelCapabilityStatus::Fallback,
        source: ModelCapabilitySource::Fallback,
        models: LEGACY_FALLBACK_MODELS
            .iter()
            .map(|model| CodexModelCapability {
                id: (*model).to_string(),
                model: (*model).to_string(),
                label: (*model).to_string(),
                description: None,
                available: false,
                hidden: false,
                is_default: *model == DEFAULT_MODEL,
                default_reasoning_level: None,
                supported_reasoning_levels: None,
                reasoning_level_count: None,
                reasoning_control: None,
                reasoning_preference: None,
                source: ModelCapabilitySource::Fallback,
                raw: Value::Null,
            })
            .collect(),
        discovered_at,
        executable: executable.map(str::to_string),
        error: error.map(str::to_string),
    }
}

/// Reads one `model/list` result; the cursor may be spelled `nextCursor` or `next_cursor`.
pub fn model_list_response_from(value: &Value) -> Result<ModelListResponse, String> {
    let Value::Object(record) = value else {
        return Err("Codex model/list returned a non-object result.".to_string());
    };
    Ok(ModelListResponse {
        data: record.get("data").cloned(),
        next_cursor: either(record.get("nextCursor"), record.get("next_cursor")).cloned(),
    })
}

/// What [`discover_codex_model_capabilities`] asks.
#[derive(Debug, Clone, Default)]
pub struct DiscoverCodexModelCapabilitiesOptions {
    /// The workspace folder the server runs in.
    pub cwd: Option<String>,
    /// The Codex executable; resolved from the workspace when absent.
    pub executable: Option<String>,
    pub signal: Option<CancelToken>,
    /// Ask for the models Codex hides from its own picker too.
    pub include_hidden: Option<bool>,
    /// The session deadline in milliseconds; 12 seconds when absent.
    pub timeout_ms: Option<f64>,
    /// The discovery time to record; the clock's when absent.
    pub now: Option<Millis>,
}

fn resolve_default_executable(cwd: Option<&str>, host: &Host) -> Result<String, String> {
    resolve_codex_executable(
        CachedExecutableOptions {
            run_command: None,
            cwd,
            configured_path: None,
        },
        host,
        &RealFiles,
    )
}

/// Asks a short-lived Codex app server for every page of its model list.
pub fn discover_codex_model_capabilities(
    options: &DiscoverCodexModelCapabilitiesOptions,
    host: &Host,
    clock: &dyn Clock,
) -> Result<CodexModelCapabilities, String> {
    let executable = match &options.executable {
        Some(executable) => executable.clone(),
        None => resolve_default_executable(options.cwd.as_deref(), host)?,
    };
    let include_hidden = options.include_hidden.unwrap_or(false);
    let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_DISCOVERY_TIMEOUT_MS);
    let discovered_at = options.now.unwrap_or_else(|| clock.now_ms());
    let responses = with_codex_app_server(
        &executable,
        &CodexAppServerSessionOptions {
            timeout_ms,
            cwd: options.cwd.clone(),
            signal: options.signal.clone(),
            operation: "Codex model discovery".to_string(),
        },
        host,
        |client| {
            let mut responses = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let mut params = Object::new();
                params.insert("includeHidden".into(), Value::Bool(include_hidden));
                params.insert("limit".into(), Value::from(MODEL_LIST_LIMIT));
                params.insert(
                    "cursor".into(),
                    cursor.clone().map_or(Value::Null, Value::String),
                );
                let response =
                    model_list_response_from(&client.request("model/list", Some(params))?)?;
                cursor = normalize_string(response.next_cursor.as_ref());
                responses.push(response);
                if cursor.is_none() {
                    break;
                }
            }
            Ok(responses)
        },
    )?;
    normalize_codex_model_list_responses(&responses, discovered_at, Some(&executable))
}

/// Saves a successful live discovery so the next launch can fill the model picker without
/// starting the app server. Hidden models are left out; failing to write is silent.
pub fn persist_codex_model_capabilities(capabilities: &CodexModelCapabilities, host: &Host) {
    let models = capabilities
        .models
        .iter()
        .filter(|capability| !capability.hidden)
        .map(|capability| ProviderModel {
            mistral_execution_class: None,
            execution_verified: None,
            provider_id: None,
            deployment: None,
            verified_at: None,
            available: Tri::Absent,
            capabilities: None,
            context_window: Tri::Absent,
            reasoning_control: None,
            id: capability.id.clone(),
            model_id: capability.model.clone(),
            label: capability.label.clone(),
            description: capability.description.clone(),
            default_reasoning_level: capability.default_reasoning_level.clone(),
            supported_reasoning_levels: capability.supported_reasoning_levels.clone(),
            source: Some(ProviderModelSource::Discovered),
            canonical_id: None,
            family: None,
            version: None,
            is_fallback: None,
            discovery_kind: None,
            effort_source: None,
            effort_verified: None,
            raw: Tri::Absent,
        })
        .collect();
    save_cached_provider_models(
        host,
        ProviderId::Openai,
        &CachedProviderModels {
            discovered_at: capabilities.discovered_at,
            backend_kind: None,
            models,
        }
        .discovered(ProviderId::Openai),
        None,
    );
}

/// A capability list and whether it came from a live discovery in this process. A list
/// read from the disk seeds, or the built-in fallback, is never verified, even when it
/// looks like a runtime list.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexCapabilityLookup {
    pub capabilities: CodexModelCapabilities,
    pub verified: bool,
}

/// Resolves the Codex executable from the workspace folder.
pub type ResolveCodexFn<'a> = &'a (dyn Fn(Option<&str>) -> Result<String, String> + Sync);
/// Runs a live discovery.
pub type DiscoverFn<'a> = &'a (
        dyn Fn(&DiscoverCodexModelCapabilitiesOptions) -> Result<CodexModelCapabilities, String>
            + Sync
    );
/// Reads the disk seeds.
pub type SeedFn<'a> = &'a (dyn Fn() -> Option<CodexModelCapabilities> + Sync);
/// Saves a successful discovery.
pub type PersistFn<'a> = &'a (dyn Fn(&CodexModelCapabilities) + Sync);

/// What [`CodexModelCapabilityCache::get`] asks, and replacements for the parts that touch
/// the system.
#[derive(Clone, Default)]
pub struct GetCodexModelCapabilitiesOptions<'a> {
    pub cwd: Option<String>,
    pub executable: Option<String>,
    pub signal: Option<CancelToken>,
    pub include_hidden: Option<bool>,
    pub timeout_ms: Option<f64>,
    /// The time of this lookup; the clock's when absent.
    pub now: Option<Millis>,
    /// Discover again even when a fresh result is cached; a discovery in flight is still
    /// shared.
    pub force_refresh: Option<bool>,
    /// How long a success is reused; five minutes when absent.
    pub ttl_ms: Option<f64>,
    pub resolve_executable: Option<ResolveCodexFn<'a>>,
    pub discover: Option<DiscoverFn<'a>>,
    pub seed: Option<SeedFn<'a>>,
    pub persist: Option<PersistFn<'a>>,
}

#[derive(Default)]
struct SharedLookup {
    result: Mutex<Option<CodexCapabilityLookup>>,
    ready: Condvar,
}

impl SharedLookup {
    fn wait(&self) -> CodexCapabilityLookup {
        let mut result = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(found) = result.as_ref() {
                return found.clone();
            }
            result = self
                .ready
                .wait(result)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn settle(&self, found: CodexCapabilityLookup) {
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
        self.ready.notify_all();
    }
}

struct CacheEntry {
    expires_at: Millis,
    pending: bool,
    shared: Arc<SharedLookup>,
}

/// Live discoveries shared per executable, hidden-model choice and connection, reused for
/// their time to live. Callers asking while a discovery runs wait for it. A discovery that
/// failed (and was answered from the disk seeds or the built-in list) is not kept, so the
/// next call tries again. Clones share the cache.
#[derive(Clone, Default)]
pub struct CodexModelCapabilityCache {
    entries: Arc<Mutex<HashMap<String, CacheEntry>>>,
}

impl CodexModelCapabilityCache {
    /// An empty cache.
    pub fn new() -> CodexModelCapabilityCache {
        CodexModelCapabilityCache::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets every result. Disk seeds stay, and a discovery already running is not
    /// stopped.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// The models Codex offers: a fresh cached discovery, else a live one, else the disk
    /// seeds, else the built-in list. Never fails.
    pub fn get(
        &self,
        options: &GetCodexModelCapabilitiesOptions<'_>,
        host: &Host,
        clock: &dyn Clock,
    ) -> CodexCapabilityLookup {
        let now = options.now.unwrap_or_else(|| clock.now_ms());
        let ttl_ms = options.ttl_ms.unwrap_or(DEFAULT_CACHE_TTL_MS);
        let seed = || -> Option<CodexModelCapabilities> {
            match options.seed {
                Some(seed) => seed(),
                None => load_seeded_codex_capabilities(host, &SeedOptions::default()),
            }
        };

        let resolved = match &options.executable {
            Some(executable) => Ok(executable.clone()),
            None => match options.resolve_executable {
                Some(resolve) => resolve(options.cwd.as_deref()),
                None => resolve_default_executable(options.cwd.as_deref(), host),
            },
        };
        let executable = match resolved {
            Ok(executable) => executable,
            Err(error) => {
                let capabilities = seed()
                    .unwrap_or_else(|| create_fallback_model_capabilities(Some(&error), now, None));
                return CodexCapabilityLookup {
                    capabilities,
                    verified: false,
                };
            }
        };

        let cwd = options.cwd.clone().unwrap_or_else(|| host.cwd.clone());
        let key = format!(
            "{executable}|hidden:{}|{}",
            options.include_hidden.unwrap_or(false),
            catalog_context_key(host, ProviderId::Openai, &CatalogContext::new(&cwd))
        );
        let shared = {
            let mut entries = self.lock();
            if let Some(entry) = entries.get(&key)
                && (entry.pending
                    || (options.force_refresh != Some(true) && entry.expires_at > now))
            {
                let shared = Arc::clone(&entry.shared);
                drop(entries);
                return shared.wait();
            }
            let shared = Arc::new(SharedLookup::default());
            entries.insert(
                key.clone(),
                CacheEntry {
                    expires_at: now + ttl_ms,
                    pending: true,
                    shared: Arc::clone(&shared),
                },
            );
            shared
        };

        let discover_options = DiscoverCodexModelCapabilitiesOptions {
            cwd: options.cwd.clone(),
            executable: Some(executable.clone()),
            signal: options.signal.clone(),
            include_hidden: options.include_hidden,
            timeout_ms: options.timeout_ms,
            now: Some(now),
        };
        let discovered = match options.discover {
            Some(discover) => discover(&discover_options),
            None => discover_codex_model_capabilities(&discover_options, host, clock),
        };
        let live = discovered.is_ok();
        let found = match discovered {
            Ok(capabilities) => {
                // Saving must never fail a successful discovery.
                match options.persist {
                    Some(persist) => persist(&capabilities),
                    None => persist_codex_model_capabilities(&capabilities, host),
                }
                CodexCapabilityLookup {
                    capabilities,
                    verified: true,
                }
            }
            Err(error) => CodexCapabilityLookup {
                capabilities: seed().unwrap_or_else(|| {
                    create_fallback_model_capabilities(Some(&error), now, Some(&executable))
                }),
                verified: false,
            },
        };
        shared.settle(found.clone());

        let mut entries = self.lock();
        if let Some(entry) = entries.get_mut(&key)
            && Arc::ptr_eq(&entry.shared, &shared)
        {
            entry.pending = false;
        }
        if !live {
            entries.remove(&key);
        }
        found
    }
}

/// The models a picker may offer: every model Codex does not hide.
pub fn get_selectable_model_capabilities(
    capabilities: &CodexModelCapabilities,
) -> Vec<&CodexModelCapability> {
    capabilities
        .models
        .iter()
        .filter(|model| !model.hidden)
        .collect()
}

/// The model whose name or id is `model`, ignoring case.
pub fn find_model_capability<'a>(
    capabilities: Option<&'a CodexModelCapabilities>,
    model: &str,
) -> Option<&'a CodexModelCapability> {
    let normalized = model.to_lowercase();
    capabilities?.models.iter().find(|candidate| {
        candidate.model.to_lowercase() == normalized || candidate.id.to_lowercase() == normalized
    })
}

fn is_model_selectable(capabilities: &CodexModelCapabilities, model: &str) -> bool {
    find_model_capability(Some(capabilities), model).is_some_and(|found| !found.hidden)
}

/// Keeps `current_model` when it may be chosen; otherwise the default model Codex
/// advertises, else the first one shown, else `current_model` itself.
pub fn get_preferred_model_from_capabilities(
    capabilities: &CodexModelCapabilities,
    current_model: &str,
) -> String {
    if is_model_selectable(capabilities, current_model) {
        return current_model.to_string();
    }
    let selectable = get_selectable_model_capabilities(capabilities);
    selectable
        .iter()
        .find(|model| model.is_default)
        .or_else(|| selectable.first())
        .map_or_else(|| current_model.to_string(), |model| model.model.clone())
}

/// The reasoning level to use with `model`: the current one when the model supports it (or
/// when its levels are unknown), else the model's default, else its first level.
pub fn normalize_reasoning_for_model_capabilities(
    model: &str,
    current_reasoning: &str,
    capabilities: Option<&CodexModelCapabilities>,
) -> String {
    let capability = find_model_capability(capabilities, model);
    if let Some(control) = capability.and_then(|found| found.reasoning_control.as_ref()) {
        return reconcile_reasoning(Some(control), current_reasoning);
    }
    let Some(capability) = capability else {
        return current_reasoning.to_string();
    };
    let Some(supported) = capability
        .supported_reasoning_levels
        .as_ref()
        .filter(|levels| !levels.is_empty())
    else {
        return current_reasoning.to_string();
    };
    if supported.iter().any(|item| item.id == current_reasoning) {
        return current_reasoning.to_string();
    }
    if let Some(default) = capability
        .default_reasoning_level
        .as_ref()
        .filter(|level| !level.is_empty())
        && supported.iter().any(|item| item.id == *default)
    {
        return default.clone();
    }
    supported[0].id.clone()
}

/// The model list as text: where it came from, then each shown model with its reasoning
/// level count, the current one starred.
pub fn format_model_capabilities_list(
    capabilities: &CodexModelCapabilities,
    current_model: &str,
) -> String {
    let list = get_selectable_model_capabilities(capabilities)
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let active = if model.model == current_model || model.id == current_model {
                "  *"
            } else {
                ""
            };
            let reasoning = match model.reasoning_level_count {
                None => "reasoning metadata unknown".to_string(),
                Some(count) => format!(
                    "{count} reasoning {}",
                    if count == 1 { "level" } else { "levels" }
                ),
            };
            format!(
                "  {}. {} ({}) - {reasoning}{active}",
                index + 1,
                model.label,
                model.model
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = if capabilities.status == ModelCapabilityStatus::Ready {
        "Detected from Codex runtime.".to_string()
    } else {
        match capabilities
            .error
            .as_deref()
            .filter(|error| !error.is_empty())
        {
            Some(error) => format!("Fallback list; runtime discovery failed: {error}"),
            None => "Fallback list; runtime discovery failed.".to_string(),
        }
    };
    format!(
        "{source}\n{}",
        if list.is_empty() { "  - none" } else { &list }
    )
}
