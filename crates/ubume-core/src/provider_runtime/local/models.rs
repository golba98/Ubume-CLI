//! Model entries of the Local provider: building them from a server's records, merging the
//! OpenAI-compatible list with LM Studio's own inventory, and choosing the model to use.

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::LocalProviderConfig;
use crate::provider_launcher::types::ProviderId;
use crate::provider_runtime::capability_profile::{
    ModelCapabilityCache, ResolveModelCapabilityProfileOptions,
};
use crate::provider_runtime::local_backends::{
    LmStudioModelInfo, LmStudioModelList, js_ordered, spread,
};
use crate::provider_runtime::types::{
    ProviderModel, ProviderModelCapabilities, ProviderModelSource,
};

/// A model's raw record as an owned value: `null` when it has none.
pub(super) fn raw_value(raw: &Tri<Value>) -> Value {
    match raw {
        Tri::Value(value) => value.clone(),
        Tri::Absent | Tri::Null => Value::Null,
    }
}

/// A raw record as stored on a model: `null` stays `null`.
fn stored_raw(raw: Value) -> Tri<Value> {
    if raw.is_null() {
        Tri::Null
    } else {
        Tri::Value(raw)
    }
}

/// The `state` field of a model's raw record, when the record is an object with a string
/// state.
pub(super) fn raw_state(raw: &Tri<Value>) -> Option<&str> {
    raw.value()
        .and_then(Value::as_object)
        .and_then(|record| record.get("state"))
        .and_then(Value::as_str)
}

/// The model entry for `id`: its label and description say whether it is chat-only, whether
/// it advertises tools and whether it still has to be loaded, from the capability profile of
/// `raw` on the connection `connection_key`.
pub(super) fn model_from_id(
    capabilities: &ModelCapabilityCache,
    id: &str,
    source: Option<ProviderModelSource>,
    raw: Value,
    connection_key: &str,
) -> ProviderModel {
    let metadata = raw.as_object();
    let profile = capabilities.resolve(&ResolveModelCapabilityProfileOptions {
        provider_id: ProviderId::Local,
        model_id: id,
        provider_config: None,
        raw_metadata: metadata.is_some().then_some(&raw),
        connection_key: Some(connection_key),
    });
    let not_loaded = metadata
        .and_then(|record| record.get("state"))
        .and_then(Value::as_str)
        == Some("not-loaded");
    let description = if not_loaded {
        "Downloaded model; load this exact model in the server before running."
    } else {
        match profile.supports_tool_calls {
            Some(false) => "Chat-only model; agent tools are not supported.",
            Some(true) => "Native tools advertised; agent execution has not yet been verified.",
            None => "Local model; native tool capability is unverified.",
        }
    };
    ProviderModel {
        mistral_execution_class: None,
        execution_verified: None,
        provider_id: None,
        deployment: None,
        verified_at: None,
        available: if not_loaded {
            Tri::Value(false)
        } else {
            Tri::Absent
        },
        capabilities: Some(ProviderModelCapabilities {
            chat: Some(true),
            tools: profile.supports_tool_calls,
            vision: profile.supports_vision,
            reasoning: None,
        }),
        context_window: Tri::Absent,
        reasoning_control: None,
        id: id.to_string(),
        model_id: id.to_string(),
        label: if profile.supports_tool_calls == Some(false) {
            format!("{id} (chat only)")
        } else {
            id.to_string()
        },
        description: Some(description.to_string()),
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        source: Some(source.unwrap_or(ProviderModelSource::Discovered)),
        canonical_id: None,
        family: None,
        version: None,
        is_fallback: None,
        discovery_kind: None,
        effort_source: None,
        effort_verified: None,
        raw: stored_raw(raw),
    }
}

/// The models of an OpenAI-compatible `/models` answer: its `data` list, else its `models`
/// list; entries that are ids or records with a string id, without blank ids, each id once
/// ignoring case.
pub(super) fn parse_models(
    capabilities: &ModelCapabilityCache,
    body: &Value,
    connection_key: &str,
) -> Vec<ProviderModel> {
    let items = match body {
        Value::Object(record) => match (record.get("data"), record.get("models")) {
            (Some(Value::Array(items)), _) | (_, Some(Value::Array(items))) => items.as_slice(),
            _ => &[],
        },
        Value::Array(_) => &[],
        _ => &[],
    };
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter_map(|item| {
            let id = match item {
                Value::String(id) => id,
                Value::Object(record) => record.get("id").and_then(Value::as_str)?,
                _ => return None,
            };
            Some(model_from_id(
                capabilities,
                id,
                Some(ProviderModelSource::Discovered),
                item.clone(),
                connection_key,
            ))
        })
        .filter(|model| !js::trim(&model.model_id).is_empty())
        .filter(|model| seen.insert(model.model_id.to_lowercase()))
        .collect()
}

/// The ids of every group in order, trimmed, without blanks, each once ignoring case.
pub(super) fn merge_model_ids(groups: &[&[String]]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for id in groups.iter().flat_map(|group| group.iter()) {
        let trimmed = js::trim(id);
        if trimmed.is_empty() || !seen.insert(trimmed.to_lowercase()) {
            continue;
        }
        result.push(trimmed.to_string());
    }
    result
}

/// The OpenAI-compatible list joined with LM Studio's inventory, which is authoritative: a
/// listed model is not runnable until the inventory says it is loaded, and the inventory's
/// fields win over the listed record's.
pub(super) fn merge_provider_models(
    capabilities: &ModelCapabilityCache,
    v1_models: &[ProviderModel],
    lm_studio_models: &LmStudioModelList,
    connection_key: &str,
) -> Vec<ProviderModel> {
    let mut by_id: IndexMap<String, ProviderModel> = IndexMap::new();
    for model in v1_models {
        // `/v1/models` may list a downloaded key whose loaded instance has another id; an
        // unmatched key must not become a runnable route merely because it is listed.
        let mut raw = model
            .raw
            .value()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        raw.insert("state".into(), Value::String("not-loaded".into()));
        let mut entry = model.clone();
        entry.raw = Tri::Value(Value::Object(js_ordered(raw)));
        by_id.insert(model.model_id.to_lowercase(), entry);
    }
    for lm_model in &lm_studio_models.data {
        let key = lm_model.id().to_lowercase();
        let merged = match by_id.get(&key) {
            Some(existing) => {
                let mut raw = existing
                    .raw
                    .value()
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                spread(&mut raw, lm_model.record());
                let mut entry = existing.clone();
                entry.raw = Tri::Value(Value::Object(js_ordered(raw)));
                entry
            }
            None => model_from_id(
                capabilities,
                lm_model.id(),
                Some(ProviderModelSource::Discovered),
                Value::Object(lm_model.record().clone()),
                connection_key,
            ),
        };
        by_id.insert(key, merged);
    }
    by_id.into_values().collect()
}

/// The model to use when LM Studio's inventory is unavailable: the pinned, default or
/// current model when the server lists it, else the first of those that is set, else the
/// first listed model.
pub(super) fn select_fallback_local_model(
    config: &LocalProviderConfig,
    model_ids: &[String],
) -> Option<String> {
    let candidates = [
        &config.pinned_model,
        &config.default_model,
        &config.current_model,
    ];
    for candidate in candidates.iter().copied().flatten() {
        if model_ids.contains(candidate) {
            return Some(candidate.clone());
        }
    }
    candidates
        .iter()
        .copied()
        .flatten()
        .next()
        .cloned()
        .or_else(|| model_ids.first().cloned())
}

/// The loaded model to use and why: the pinned model when loaded, the only loaded model, the
/// previously selected model when still loaded, else the first loaded model.
pub(super) fn select_loaded_lm_studio_model(
    config: &LocalProviderConfig,
    loaded_models: &[&LmStudioModelInfo],
    previous_model: Option<&str>,
) -> (Option<String>, &'static str) {
    let loaded_ids: Vec<&str> = loaded_models.iter().map(|model| model.id()).collect();
    if let Some(pinned) = config.pinned_model.as_deref()
        && loaded_ids.contains(&pinned)
    {
        return (Some(pinned.to_string()), "pinned-loaded");
    }
    if loaded_ids.len() == 1 {
        return (Some(loaded_ids[0].to_string()), "single-loaded");
    }
    if let Some(previous) = previous_model.filter(|previous| !previous.is_empty())
        && loaded_ids.contains(&previous)
    {
        return (Some(previous.to_string()), "previous-loaded");
    }
    (
        loaded_ids.first().map(|id| id.to_string()),
        if loaded_ids.len() > 1 {
            "first-loaded"
        } else {
            "none-loaded"
        },
    )
}

/// Sets `key` to `value`, or removes it keeping the other keys in place when there is no
/// value (the reference's `key: undefined`).
pub(super) fn set_or_remove(record: &mut Object, key: &str, value: Option<&Value>) {
    match value {
        Some(value) => {
            record.insert(key.to_string(), value.clone());
        }
        None => {
            record.shift_remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_launcher::types::{LocalBackendId, ProviderEndpointType};

    fn config(
        pinned: Option<&str>,
        default: Option<&str>,
        current: Option<&str>,
    ) -> LocalProviderConfig {
        LocalProviderConfig {
            local_backend: LocalBackendId::LmStudio,
            enabled: true,
            r#type: ProviderEndpointType::OpenaiCompatible,
            base_url: "http://localhost:1234/v1".into(),
            api_key: "lm-studio".into(),
            pinned_model: pinned.map(str::to_string),
            current_model: current.map(str::to_string),
            default_model: default.map(str::to_string),
        }
    }

    #[test]
    fn ids_are_merged_once_ignoring_case_and_blanks() {
        let first = vec![" A ".to_string(), "b".to_string()];
        let second = vec!["a".to_string(), " ".to_string(), "C".to_string()];
        assert_eq!(merge_model_ids(&[&first, &second]), ["A", "b", "C"]);
    }

    #[test]
    fn the_fallback_model_prefers_listed_preferences() {
        let ids = vec!["listed".to_string(), "other".to_string()];
        let both = config(Some("missing"), Some("other"), None);
        assert_eq!(
            select_fallback_local_model(&both, &ids).as_deref(),
            Some("other")
        );
        let unlisted = config(None, Some("missing"), Some("gone"));
        assert_eq!(
            select_fallback_local_model(&unlisted, &ids).as_deref(),
            Some("missing")
        );
        let nothing = config(None, None, None);
        assert_eq!(
            select_fallback_local_model(&nothing, &ids).as_deref(),
            Some("listed")
        );
        assert_eq!(select_fallback_local_model(&nothing, &[]), None);
    }

    #[test]
    fn a_removed_key_keeps_the_others_in_order() {
        let mut record = ubume_json::parse(r#"{"a":1,"b":2,"c":3}"#)
            .unwrap()
            .as_object()
            .cloned()
            .unwrap();
        set_or_remove(&mut record, "a", None);
        set_or_remove(&mut record, "c", Some(&Value::Bool(true)));
        assert_eq!(
            ubume_json::stringify(&Value::Object(record)),
            r#"{"b":2,"c":true}"#
        );
    }
}
