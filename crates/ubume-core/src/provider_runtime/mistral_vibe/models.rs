//! Vibe's model configuration: the active model, the `[[models]]` entries of the user and
//! project configuration, the merge with the Mistral API's inventory, and the effective
//! configuration read through Vibe's own interpreter.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value, json};
use ubume_text::js;

use super::super::types::{
    DiagnosticValue, Diagnostics, InventoryFreshness, MistralExecutionClass, ProviderBackendKind,
    ProviderModel, ProviderModelDiscoveryResult, ProviderModelSource, ReasoningControl,
    ReasoningTransport, RouteReadiness,
};
use crate::config::layered_config::parse_toml_document;
use crate::host::Host;
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::models::model_catalog::{CatalogContext, catalog_context_key};
use crate::process::process_validation::{FileProbe, RealFiles};
use crate::provider_launcher::types::ProviderId;

/// The model id that follows whatever Vibe itself has selected.
pub const VIBE_DEFAULT_MODEL_LABEL: &str = "Vibe default";

crate::string_enum! {
    /// Where the active Vibe model was found.
    pub enum VibeModelSource {
        Environment = "environment",
        ProjectConfig = "project-config",
        UserConfig = "user-config",
        Default = "default",
    }
}

/// The model Vibe would use, as configured; native aliases are kept, never replaced by
/// labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VibeModelDetection {
    /// The model id or alias, as Vibe names it.
    pub model_id: String,
    /// Where it was found.
    pub source: VibeModelSource,
    /// The configuration file it came from.
    pub config_path: Option<String>,
}

/// A file read as UTF-8 text, invalid bytes replaced; `None` when it cannot be read.
pub(crate) fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// A configuration file parsed as TOML; `None` when it is missing, unreadable or invalid.
fn read_toml(path: &str) -> Option<Object> {
    if !RealFiles.exists(path) {
        return None;
    }
    parse_toml_document(&read_text(path)?).ok()
}

fn read_active_model(path: &str) -> Option<String> {
    let parsed = read_toml(path)?;
    let model = js::trim(parsed.get("active_model")?.as_str()?);
    (!model.is_empty()).then(|| model.to_string())
}

/// Vibe's home folder: `VIBE_HOME` when set and not blank, else `~/.vibe`.
pub(crate) fn vibe_home(host: &Host) -> String {
    match host.env.get_trimmed("VIBE_HOME") {
        Some(home) => home.to_string(),
        None => host.join(&[&host.home, ".vibe"]),
    }
}

/// The nearest `.vibe/config.toml` from `cwd` upward, stopping below the folder that holds
/// Vibe's home.
fn find_project_vibe_config(cwd: &str, vibe_home: &str, host: &Host) -> Option<String> {
    let flavor = host.flavor();
    let mut current = flavor.resolve(&host.cwd, &[cwd]);
    let stop = flavor
        .dirname(&flavor.resolve(&host.cwd, &[vibe_home]))
        .to_string();
    while current != stop {
        let candidate = flavor.join(&[&current, ".vibe", "config.toml"]);
        if RealFiles.exists(&candidate) {
            return Some(candidate);
        }
        let parent = flavor.dirname(&current).to_string();
        if parent == current {
            break;
        }
        current = parent;
    }
    None
}

/// Reads the configured Vibe model: `VIBE_ACTIVE_MODEL`, then the project configuration,
/// then the user configuration, else Vibe's own default.
pub fn detect_vibe_active_model(cwd: &str, host: &Host) -> VibeModelDetection {
    if let Some(model) = host.env.get_trimmed("VIBE_ACTIVE_MODEL") {
        return VibeModelDetection {
            model_id: model.to_string(),
            source: VibeModelSource::Environment,
            config_path: None,
        };
    }
    let home = vibe_home(host);
    if let Some(project) = find_project_vibe_config(cwd, &home, host)
        && let Some(model) = read_active_model(&project)
    {
        return VibeModelDetection {
            model_id: model,
            source: VibeModelSource::ProjectConfig,
            config_path: Some(project),
        };
    }
    let user = host.join(&[&home, "config.toml"]);
    if let Some(model) = read_active_model(&user) {
        return VibeModelDetection {
            model_id: model,
            source: VibeModelSource::UserConfig,
            config_path: Some(user),
        };
    }
    VibeModelDetection {
        model_id: VIBE_DEFAULT_MODEL_LABEL.to_string(),
        source: VibeModelSource::Default,
        config_path: None,
    }
}

/// One `[[models]]` entry of Vibe's configuration. Vibe matches `active_model` against the
/// alias, which defaults to the name, so the alias is the id to select and pass back.
#[derive(Debug, Clone, PartialEq)]
pub struct VibeConfigModelEntry {
    /// The entry exactly as written.
    pub configuration: Object,
    /// The model name sent to the provider.
    pub name: String,
    /// The id Vibe selects the entry by; the name when no alias is given.
    pub alias: String,
    /// The provider the entry routes to.
    pub provider: Option<String>,
    /// The label to show, when the entry gives one.
    pub display_name: Option<String>,
    /// The default thinking level.
    pub thinking: Option<String>,
    /// The thinking levels the model accepts.
    pub thinking_levels: Option<Vec<String>>,
    /// Whether the model reads images.
    pub supports_images: Option<bool>,
    /// A positive number, kept as written.
    pub max_context_length: Option<Value>,
}

impl VibeConfigModelEntry {
    /// The entry as the record a model carries in `raw`.
    pub fn to_value(&self) -> Value {
        let text = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);
        json!({
            "configuration": self.configuration,
            "name": self.name,
            "alias": self.alias,
            "provider": text(&self.provider),
            "displayName": text(&self.display_name),
            "thinking": text(&self.thinking),
            "thinkingLevels": self.thinking_levels.clone().map_or(Value::Null, |levels| json!(levels)),
            "supportsImages": self.supports_images.map_or(Value::Null, Value::Bool),
            "maxContextLength": self.max_context_length.clone().unwrap_or(Value::Null),
        })
    }
}

fn trimmed_text(record: &Object, key: &str) -> Option<String> {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(js::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// Reads a list of model entries; anything that is not a list gives none, and an entry
/// without a name is skipped.
pub fn parse_vibe_model_entries(raw_models: &Value) -> Vec<VibeConfigModelEntry> {
    let Value::Array(items) = raw_models else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in items {
        // Arrays pass the reference's object test but carry no fields.
        let record = match item {
            Value::Object(record) => record.clone(),
            Value::Array(_) => Object::new(),
            _ => continue,
        };
        let Some(name) = trimmed_text(&record, "name") else {
            continue;
        };
        let alias = trimmed_text(&record, "alias").unwrap_or_else(|| name.clone());
        let max_context_length = record
            .get("max_context_length")
            .filter(|value| value.as_f64().is_some_and(|length| length > 0.0))
            .cloned();
        entries.push(VibeConfigModelEntry {
            provider: trimmed_text(&record, "provider"),
            display_name: trimmed_text(&record, "display_name"),
            thinking: record
                .get("thinking")
                .and_then(Value::as_str)
                .map(str::to_string),
            thinking_levels: match record.get("thinking_levels") {
                Some(Value::Array(levels)) => Some(
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                ),
                _ => None,
            },
            supports_images: record.get("supports_images").and_then(Value::as_bool),
            max_context_length,
            name,
            alias,
            configuration: record,
        });
    }
    entries
}

fn read_vibe_model_entries(path: &str) -> Vec<VibeConfigModelEntry> {
    read_toml(path)
        .and_then(|parsed| parsed.get("models").cloned())
        .map(|models| parse_vibe_model_entries(&models))
        .unwrap_or_default()
}

/// A model entry with only its identity, label and description set.
pub(crate) fn plain_model(id: &str, label: &str, description: Option<String>) -> ProviderModel {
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
        id: id.to_string(),
        model_id: id.to_string(),
        label: label.to_string(),
        description,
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

/// The levels of an entry that lists none: the ones Vibe takes then, without `max`, which
/// Vibe before 2.7.6 refuses.
const VIBE_UNLISTED_LEVELS: [&str; 4] = ["off", "low", "medium", "high"];

fn vibe_entry_to_provider_model(entry: &VibeConfigModelEntry) -> ProviderModel {
    let class = match entry.provider.as_deref() {
        Some("llamacpp") => MistralExecutionClass::LocalVibe,
        Some("mistral") => MistralExecutionClass::NativeVibe,
        _ => MistralExecutionClass::CustomVibe,
    };
    let description = match &entry.provider {
        Some(provider) => format!("{} via {provider}", entry.name),
        None => entry.name.clone(),
    };
    let model = ProviderModel {
        available: Tri::Value(true),
        mistral_execution_class: Some(class),
        execution_verified: Some(false),
        source: Some(ProviderModelSource::Config),
        raw: Tri::Value(entry.to_value()),
        ..plain_model(
            &entry.alias,
            entry.display_name.as_deref().unwrap_or(&entry.alias),
            Some(description),
        )
    };
    let listed = entry.thinking_levels.clone().unwrap_or_else(|| {
        VIBE_UNLISTED_LEVELS
            .iter()
            .map(|id| id.to_string())
            .collect()
    });
    let levels: Vec<ReasoningEffortCapability> = listed
        .iter()
        .map(|id| ReasoningEffortCapability {
            id: id.clone(),
            label: id.clone(),
            description: None,
        })
        .collect();
    if levels.is_empty() {
        return model;
    }
    // Versions of Vibe differ in what else they start on, so nothing else is claimed.
    let default = match &entry.thinking {
        Some(thinking) => Some(thinking.clone()).filter(|level| listed.contains(level)),
        None => entry.thinking_levels.is_none().then(|| "off".to_string()),
    };
    ProviderModel {
        default_reasoning_level: default.clone(),
        reasoning_control: Some(ReasoningControl::Levels {
            r#default: default.unwrap_or_default(),
            levels: levels.clone(),
            transport: ReasoningTransport::Parameter,
        }),
        supported_reasoning_levels: Some(levels),
        ..model
    }
}

/// The models Vibe's configuration defines, and the first configuration file that defines
/// any.
#[derive(Debug, Clone, PartialEq)]
pub struct VibeConfiguredModels {
    /// The defined models, one per alias.
    pub models: Vec<ProviderModel>,
    /// The first configuration file that defines any model.
    pub config_path: Option<String>,
}

/// Reads the model definitions of `VIBE_MODELS`, the project configuration and the user
/// configuration, in that order; the first definition of an alias wins.
pub fn list_vibe_configured_models(cwd: &str, host: &Host) -> VibeConfiguredModels {
    let home = vibe_home(host);
    let project = find_project_vibe_config(cwd, &home, host);
    let user = host.join(&[&home, "config.toml"]);
    let mut seen = std::collections::HashSet::new();
    let mut models = Vec::new();
    let mut config_path = None;
    let environment = match host
        .env
        .get("VIBE_MODELS")
        .filter(|value| !value.is_empty())
    {
        Some(text) => ubume_json::parse(text)
            .map(|value| parse_vibe_model_entries(&value))
            .unwrap_or_default(),
        None => Vec::new(),
    };
    for entry in &environment {
        if seen.insert(entry.alias.clone()) {
            models.push(vibe_entry_to_provider_model(entry));
        }
    }
    for candidate in [project, Some(user)].into_iter().flatten() {
        let entries = read_vibe_model_entries(&candidate);
        if !entries.is_empty() && config_path.is_none() {
            config_path = Some(candidate.clone());
        }
        for entry in &entries {
            if seen.insert(entry.alias.clone()) {
                models.push(vibe_entry_to_provider_model(entry));
            }
        }
    }
    VibeConfiguredModels {
        models,
        config_path,
    }
}

fn raw_record(model: &ProviderModel) -> Object {
    match &model.raw {
        Tri::Value(Value::Object(raw)) => raw.clone(),
        _ => Object::new(),
    }
}

/// The model id followed by the aliases its record advertises: every non-empty text.
pub(crate) fn api_alias_members(model: &ProviderModel) -> Vec<String> {
    let mut members = vec![Value::String(model.model_id.clone())];
    if let Tri::Value(Value::Object(raw)) = &model.raw
        && let Some(Value::Array(aliases)) = raw.get("aliases")
    {
        members.extend(aliases.iter().cloned());
    }
    members
        .into_iter()
        .filter_map(|value| match value {
            Value::String(text) if !text.is_empty() => Some(text),
            _ => None,
        })
        .collect()
}

fn find_root(parent: &mut IndexMap<String, String>, id: &str) -> String {
    let current = parent.get(id).cloned().unwrap_or_default();
    if current.is_empty() {
        parent.insert(id.to_string(), id.to_string());
        return id.to_string();
    }
    if current == id {
        return current;
    }
    let root = find_root(parent, &current);
    parent.insert(id.to_string(), root.clone());
    root
}

/// Groups API models that name one another as aliases.
fn collapse_api_aliases(models: &[ProviderModel]) -> Vec<Vec<&ProviderModel>> {
    let mut parent: IndexMap<String, String> = IndexMap::new();
    let ids: std::collections::HashSet<&str> =
        models.iter().map(|model| model.model_id.as_str()).collect();
    for model in models {
        find_root(&mut parent, &model.model_id);
        for alias in api_alias_members(model).into_iter().skip(1) {
            if !ids.contains(alias.as_str()) {
                continue;
            }
            let left = find_root(&mut parent, &model.model_id);
            let right = find_root(&mut parent, &alias);
            if left != right {
                parent.insert(right, left);
            }
        }
    }
    let mut groups: IndexMap<String, Vec<&ProviderModel>> = IndexMap::new();
    for model in models {
        let root = find_root(&mut parent, &model.model_id);
        groups.entry(root).or_default().push(model);
    }
    groups.into_values().collect()
}

fn alias_score(id: &str) -> i32 {
    (if id.contains("-latest") { 100 } else { 0 }) + (if id.contains("vibe-cli") { 50 } else { 0 })
}

/// The group member chosen to stand for it: no `-latest` or `vibe-cli` id if possible, then
/// the shortest id, then the first in collation order.
fn select_api_representative<'a>(group: &[&'a ProviderModel]) -> &'a ProviderModel {
    let order = |left: &ProviderModel, right: &ProviderModel| {
        alias_score(&left.model_id)
            .cmp(&alias_score(&right.model_id))
            .then(js::utf16_len(&left.model_id).cmp(&js::utf16_len(&right.model_id)))
            .then_with(|| js::locale_compare(&left.model_id, &right.model_id))
    };
    let mut best = group[0];
    for candidate in &group[1..] {
        if order(candidate, best) == std::cmp::Ordering::Less {
            best = candidate;
        }
    }
    best
}

/// Keeps the first of each value, as a JavaScript `Set` does: text, numbers, flags and null
/// compare by value, while two objects or arrays are never the same.
fn unique_values(values: Vec<Value>) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::new();
    for value in values {
        let duplicate = match &value {
            Value::Object(_) | Value::Array(_) => false,
            Value::Number(number) => {
                let wanted = number.as_f64();
                kept.iter().any(|seen| match seen {
                    Value::Number(seen) => {
                        let seen = seen.as_f64();
                        seen == wanted
                            || seen
                                .zip(wanted)
                                .is_some_and(|(a, b)| a.is_nan() && b.is_nan())
                    }
                    _ => false,
                })
            }
            primitive => kept.contains(primitive),
        };
        if !duplicate {
            kept.push(value);
        }
    }
    kept
}

/// Merges configured Vibe models with the API's models. Only aliases the API itself declares
/// are collapsed; a configured Mistral model whose request name the API lists takes that
/// model's metadata under its configured alias.
pub fn merge_mistral_vibe_models(
    configured_models: &[ProviderModel],
    api_models: &[ProviderModel],
) -> Vec<ProviderModel> {
    let api_groups: Vec<ProviderModel> = collapse_api_aliases(api_models)
        .into_iter()
        .map(|group| {
            let representative = select_api_representative(&group);
            let aliases: Vec<String> = unique_values(
                group
                    .iter()
                    .flat_map(|model| api_alias_members(model))
                    .map(Value::String)
                    .collect(),
            )
            .into_iter()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
            let mut raw = raw_record(representative);
            raw.insert(
                "aliases".to_string(),
                json!(
                    aliases
                        .iter()
                        .filter(|id| **id != representative.model_id)
                        .collect::<Vec<_>>()
                ),
            );
            raw.insert("variantIds".to_string(), json!(aliases));
            raw.insert("mistralExecutionClass".to_string(), json!("custom-vibe"));
            ProviderModel {
                canonical_id: Some(representative.model_id.clone()),
                raw: Tri::Value(Value::Object(raw)),
                ..representative.clone()
            }
        })
        .collect();

    let mut claimed = vec![false; api_groups.len()];
    let configured: Vec<ProviderModel> = configured_models
        .iter()
        .map(|model| {
            let raw = raw_record(model);
            let Some(alias) = raw.get("alias").and_then(Value::as_str) else {
                return model.clone();
            };
            if raw.get("provider").and_then(Value::as_str) != Some("mistral") {
                return model.clone();
            }
            let name = raw.get("name").and_then(Value::as_str);
            let Some(index) = api_groups.iter().position(|candidate| {
                name.is_some_and(|name| api_alias_members(candidate).iter().any(|id| id == name))
            }) else {
                return model.clone();
            };
            claimed[index] = true;
            let matched = &api_groups[index];
            let mut variants: Vec<Value> = match raw.get("variantIds") {
                Some(Value::Array(ids)) => ids.clone(),
                _ => Vec::new(),
            };
            variants.extend(api_alias_members(matched).into_iter().map(Value::String));
            let variants = unique_values(variants);
            let mut merged_raw = raw_record(matched);
            merged_raw.insert(
                "aliases".to_string(),
                Value::Array(
                    variants
                        .iter()
                        .filter(|id| id.as_str() != Some(alias))
                        .cloned()
                        .collect(),
                ),
            );
            merged_raw.insert("variantIds".to_string(), Value::Array(variants));
            merged_raw.insert("vibeConfig".to_string(), Value::Object(raw.clone()));
            merged_raw.insert("mistralExecutionClass".to_string(), json!("native-vibe"));
            ProviderModel {
                id: alias.to_string(),
                model_id: alias.to_string(),
                label: raw
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map_or_else(|| matched.label.clone(), str::to_string),
                description: Some(format!("{} · configured in Mistral Vibe", matched.model_id)),
                canonical_id: Some(matched.model_id.clone()),
                mistral_execution_class: Some(MistralExecutionClass::NativeVibe),
                execution_verified: Some(false),
                source: Some(ProviderModelSource::Config),
                raw: Tri::Value(Value::Object(merged_raw)),
                // The levels Vibe was given for this entry beat the API's.
                default_reasoning_level: if model.reasoning_control.is_some() {
                    model.default_reasoning_level.clone()
                } else {
                    matched.default_reasoning_level.clone()
                },
                reasoning_control: model
                    .reasoning_control
                    .clone()
                    .or_else(|| matched.reasoning_control.clone()),
                supported_reasoning_levels: model
                    .supported_reasoning_levels
                    .clone()
                    .or_else(|| matched.supported_reasoning_levels.clone()),
                ..matched.clone()
            }
        })
        .collect();

    let mut seen = std::collections::HashSet::new();
    configured
        .into_iter()
        .chain(
            api_groups
                .into_iter()
                .zip(claimed)
                .filter(|(_, claimed)| !claimed)
                .map(|(model, _)| model),
        )
        .filter(|model| seen.insert(model.model_id.clone()))
        .collect()
}

/// The entry that follows Vibe's own saved selection.
pub(crate) fn vibe_current_default_model() -> ProviderModel {
    ProviderModel {
        available: Tri::Value(true),
        mistral_execution_class: Some(MistralExecutionClass::NativeVibe),
        execution_verified: Some(false),
        source: Some(ProviderModelSource::Config),
        raw: Tri::Value(json!({ "source": "default" })),
        ..plain_model(
            VIBE_DEFAULT_MODEL_LABEL,
            "Vibe current/default",
            Some(
                "Follows Vibe's saved active/default selection and inherited environment overrides."
                    .to_string(),
            ),
        )
    }
}

fn mistral_discovery_result(models: Vec<ProviderModel>) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::Ready,
        provider_id: ProviderId::Mistral,
        backend_kind: ProviderBackendKind::MistralVibeCliAuth,
        models,
        message: None,
        diagnostics: None,
        local_backend: None,
        freshness: None,
        refresh_state: None,
        verified_at: None,
    }
}

/// Turns the effective configuration the installed Vibe reported into model choices: its
/// default first unless an active model is set, which then leads. A malformed payload or
/// entry is an error rather than an invented model.
pub fn parse_vibe_effective_models(
    payload: &Value,
) -> Result<ProviderModelDiscoveryResult, String> {
    let Some(record) = payload.as_object() else {
        return Err("Invalid Vibe model configuration.".to_string());
    };
    let Some(raw_models @ Value::Array(items)) = record.get("models") else {
        return Err("Invalid Vibe model configuration.".to_string());
    };
    let entries = parse_vibe_model_entries(raw_models);
    if entries.len() != items.len() {
        return Err("Invalid Vibe model entries.".to_string());
    }
    let models: Vec<ProviderModel> = entries
        .iter()
        .map(|entry| {
            let model = vibe_entry_to_provider_model(entry);
            // The installed Vibe reported this entry: without levels, none are known.
            ProviderModel {
                reasoning_control: model.reasoning_control.or(Some(ReasoningControl::Unknown)),
                ..model
            }
        })
        .collect();
    let default_label = record
        .get("default_label")
        .and_then(Value::as_str)
        .unwrap_or("Vibe managed");
    let default_model = ProviderModel {
        label: format!("Default (currently {default_label})"),
        ..vibe_current_default_model()
    };
    let active = record
        .get("active_model")
        .and_then(Value::as_str)
        .filter(|active| !active.is_empty())
        .unwrap_or(VIBE_DEFAULT_MODEL_LABEL)
        .to_string();
    let mut all = vec![default_model];
    all.extend(models);
    if let Some(index) = all.iter().position(|model| model.model_id == active)
        && index > 0
    {
        let model = all.remove(index);
        all.insert(0, model);
    }
    let mut diagnostics = Diagnostics::new();
    diagnostics.insert(
        "modelSource".to_string(),
        DiagnosticValue::Text("vibe-effective-config".to_string()),
    );
    diagnostics.insert("selectedModel".to_string(), DiagnosticValue::Text(active));
    Ok(ProviderModelDiscoveryResult {
        freshness: Some(InventoryFreshness::Verified),
        diagnostics: Some(diagnostics),
        ..mistral_discovery_result(all)
    })
}

/// The effective model lists a live refresh read, by catalog context. Shared by clones; owned
/// by the runtime, never process-wide.
#[derive(Debug, Clone, Default)]
pub struct VibeEffectiveModels {
    lists: Arc<Mutex<HashMap<String, ProviderModelDiscoveryResult>>>,
}

impl VibeEffectiveModels {
    /// An empty store.
    pub fn new() -> VibeEffectiveModels {
        VibeEffectiveModels::default()
    }

    /// The list stored for a catalog context key.
    pub fn get(&self, key: &str) -> Option<ProviderModelDiscoveryResult> {
        self.lists
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    /// Stores the list read for a catalog context key.
    pub fn set(&self, key: String, result: ProviderModelDiscoveryResult) {
        self.lists
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, result);
    }
}

/// The catalog context key of Mistral for `cwd`.
pub(crate) fn mistral_context_key(cwd: &str, host: &Host) -> String {
    catalog_context_key(host, ProviderId::Mistral, &CatalogContext::new(cwd))
}

/// The models known without running anything: the effective list a refresh stored for this
/// context, else the configured models behind Vibe's own default, with the active model
/// first (callers read the first model as the route's default). An active model the
/// configuration does not define is listed as unavailable.
pub fn discover_mistral_vibe_models(
    cwd: &str,
    host: &Host,
    effective: Option<&VibeEffectiveModels>,
) -> ProviderModelDiscoveryResult {
    if let Some(stored) = effective.and_then(|store| store.get(&mistral_context_key(cwd, host))) {
        return stored;
    }
    let detected = detect_vibe_active_model(cwd, host);
    let listed = list_vibe_configured_models(cwd, host);
    let mut models = vec![vibe_current_default_model()];
    models.extend(merge_mistral_vibe_models(&listed.models, &[]));
    if !models
        .iter()
        .any(|model| model.model_id == detected.model_id)
    {
        models.insert(
            0,
            ProviderModel {
                available: Tri::Value(false),
                mistral_execution_class: Some(MistralExecutionClass::Unsupported),
                execution_verified: Some(false),
                source: Some(ProviderModelSource::Fallback),
                raw: Tri::Value(json!({
                    "source": detected.source.id(),
                    "configPath": detected.config_path,
                })),
                ..plain_model(
                    &detected.model_id,
                    &format!("{} (unsupported Vibe selection)", detected.model_id),
                    Some(
                        "Active model is absent from the installed Vibe model configuration."
                            .to_string(),
                    ),
                )
            },
        );
    }
    if let Some(index) = models.iter().position(|model| {
        model.model_id == detected.model_id || api_alias_members(model).contains(&detected.model_id)
    }) && index > 0
    {
        let model = models.remove(index);
        models.insert(0, model);
    }
    let text_or_null =
        |value: Option<String>| value.map_or(DiagnosticValue::Null, DiagnosticValue::Text);
    let mut diagnostics = Diagnostics::new();
    diagnostics.insert(
        "selectedModel".to_string(),
        DiagnosticValue::Text(detected.model_id.clone()),
    );
    diagnostics.insert(
        "modelSource".to_string(),
        DiagnosticValue::Text(detected.source.id().to_string()),
    );
    diagnostics.insert(
        "configPath".to_string(),
        text_or_null(detected.config_path.or(listed.config_path)),
    );
    diagnostics.insert(
        "modelCount".to_string(),
        DiagnosticValue::Number(models.len() as f64),
    );
    ProviderModelDiscoveryResult {
        diagnostics: Some(diagnostics),
        ..mistral_discovery_result(models)
    }
}
