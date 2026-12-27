//! Direct Anthropic API inventory discovery, distinct from Claude Code discovery. Fetches
//! paginated models with configured credentials and returns unverified diagnostics on
//! transport and authentication failures.

use std::collections::HashSet;
use std::time::Duration;

use indexmap::IndexMap;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use super::capability_profile::valid_positive_integer;
use super::types::{
    InventoryFreshness, ModelDeployment, ModelRefreshState, ProviderBackendKind, ProviderId,
    ProviderModel, ProviderModelCapabilities, ProviderModelDiscoveryResult, ProviderModelSource,
    ReasoningControl, ReasoningTransport, RouteReadiness,
};
use crate::cancel::CancelToken;
use crate::host::Host;
use crate::http::{HttpClient, Request};
use crate::models::codex_model_capabilities::ReasoningEffortCapability;
use crate::provider_launcher::local_connection::is_https_or_loopback_http_without_credentials;
use crate::provider_launcher::types::ProviderWorkspaceOverride;
use crate::provider_runtime::local_harness::config::{HarnessThinking, is_level_name};

/// The configured or environment API base, with `/v1` appended when missing. Only https, or
/// http on loopback, without embedded credentials is used; any other address (or text that
/// is not a URL) gives Anthropic's own endpoint.
pub fn anthropic_api_base(config: Option<&ProviderWorkspaceOverride>, host: &Host) -> String {
    let configured = config
        .and_then(|config| config.base_url.as_deref())
        .filter(|base| !base.is_empty());
    let environment = host
        .env
        .get("ANTHROPIC_BASE_URL")
        .filter(|base| !base.is_empty());
    let candidate = configured
        .or(environment)
        .unwrap_or("https://api.anthropic.com")
        .trim_end_matches('/');
    let base = match reqwest::Url::parse(candidate) {
        Ok(url) if is_https_or_loopback_http_without_credentials(&url) => candidate,
        _ => "https://api.anthropic.com",
    };
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

/// The level's name with its first UTF-16 unit upper-cased, and `xhigh` named "Extra High".
/// A first character outside the Basic Multilingual Plane is half a surrogate pair there,
/// which has no upper case, so it stays as it is; an empty name reads `undefined`.
fn effort_label(id: &str) -> String {
    if id == "xhigh" {
        return "Extra High".to_string();
    }
    let mut scalars = id.chars();
    match scalars.next() {
        Some(first) if first.len_utf16() == 1 => {
            format!("{}{}", first.to_uppercase(), scalars.as_str())
        }
        Some(_) => id.to_string(),
        None => "undefined".to_string(),
    }
}

/// The levels in the order they are offered; a level the API adds later comes after them.
const LEVEL_ORDER: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The most tokens the API says `model` can write in one answer.
pub fn anthropic_output_limit(model: &ProviderModel) -> Option<u64> {
    let raw = model.raw.value()?.as_object()?;
    valid_positive_integer(raw.get("max_tokens"))
}

/// What the API says about one form of thinking for `model`, where it says anything.
fn thinking_type(model: &ProviderModel, kind: &str) -> Option<bool> {
    model
        .raw
        .value()?
        .get("capabilities")?
        .get("thinking")?
        .get("types")?
        .get(kind)?
        .get("supported")?
        .as_bool()
}

/// Whether the API says outright that `model` takes adaptive thinking.
pub fn anthropic_adaptive_thinking(model: &ProviderModel) -> bool {
    thinking_type(model, "adaptive") == Some(true)
}

/// How the API says `model` is asked to think: adaptively unless it reports otherwise.
pub fn anthropic_thinking(model: &ProviderModel) -> HarnessThinking {
    let supported = |kind| thinking_type(model, kind);
    match (supported("adaptive"), supported("enabled")) {
        (Some(false), Some(true)) => HarnessThinking::Budget,
        (Some(false), _) => HarnessThinking::Unsupported,
        (Some(true), _) if supported("disabled") == Some(false) => HarnessThinking::AlwaysOn,
        _ => HarnessThinking::Adaptive,
    }
}

fn has_id(item: &Value) -> bool {
    item.as_object()
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .is_some_and(|id| !js::trim(id).is_empty())
}

/// A context window as a whole number of tokens. Token counts are whole numbers of at most 64
/// bits, so a fraction or a count beyond that reads as not reported, like zero or less.
fn context_window(value: Option<&Value>) -> Tri<u64> {
    valid_positive_integer(value).map_or(Tri::Null, Tri::Value)
}

/// Normalizes the API's non-retired models and their advertised capabilities; an inventory
/// of the wrong shape is an error.
pub fn parse_anthropic_models(body: &Value) -> Result<Vec<ProviderModel>, String> {
    let Some(data) = body
        .as_object()
        .and_then(|body| body.get("data"))
        .and_then(Value::as_array)
    else {
        return Err("Malformed Claude model inventory.".to_string());
    };
    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    for item in data {
        let Some(record) = item.as_object().filter(|_| has_id(item)) else {
            continue;
        };
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if record.get("lifecycle").and_then(Value::as_str) == Some("retired") {
            continue;
        }
        let empty = Object::new();
        let capabilities = record
            .get("capabilities")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let effort = capabilities.get("effort").and_then(Value::as_object);
        let effort_supported = effort.and_then(|effort| effort.get("supported"));
        let mut levels: Vec<ReasoningEffortCapability> = match effort {
            Some(effort) if effort_supported == Some(&Value::Bool(true)) => effort
                .iter()
                .filter(|(key, value)| {
                    *key != "supported"
                        && is_level_name(key)
                        && value
                            .as_object()
                            .is_some_and(|value| value.get("supported") == Some(&Value::Bool(true)))
                })
                .map(|(key, _)| ReasoningEffortCapability {
                    id: key.clone(),
                    label: effort_label(key),
                    description: None,
                })
                .collect(),
            _ => Vec::new(),
        };
        levels.sort_by_key(|level| {
            LEVEL_ORDER
                .iter()
                .position(|known| *known == level.id)
                .unwrap_or(LEVEL_ORDER.len())
        });
        let supported = |key: &str| {
            capabilities
                .get(key)
                .and_then(Value::as_object)
                .and_then(|capability| capability.get("supported"))
                .and_then(Value::as_bool)
        };
        let label = match record.get("display_name") {
            Some(Value::String(name)) if !js::trim(name).is_empty() => js::trim(name).to_string(),
            _ => id.clone(),
        };
        let reasoning_control = if levels.is_empty() {
            if effort_supported == Some(&Value::Bool(false)) {
                ReasoningControl::Unsupported
            } else {
                ReasoningControl::Unknown
            }
        } else {
            ReasoningControl::Levels {
                levels: levels.clone(),
                // The API names no default, so none is claimed.
                r#default: String::new(),
                transport: ReasoningTransport::Parameter,
            }
        };
        let model = ProviderModel {
            mistral_execution_class: None,
            execution_verified: None,
            provider_id: Some(ProviderId::Anthropic),
            deployment: Some(ModelDeployment::Remote),
            verified_at: None,
            available: Tri::Value(true),
            capabilities: Some(ProviderModelCapabilities {
                chat: None,
                tools: None,
                vision: supported("image_input"),
                reasoning: supported("thinking"),
            }),
            context_window: context_window(record.get("max_input_tokens")),
            reasoning_control: Some(reasoning_control),
            id: id.clone(),
            model_id: id.clone(),
            label,
            description: None,
            default_reasoning_level: None,
            supported_reasoning_levels: (!levels.is_empty()).then_some(levels),
            source: Some(ProviderModelSource::Discovered),
            canonical_id: None,
            family: record
                .get("line")
                .and_then(Value::as_str)
                .map(str::to_string),
            version: None,
            is_fallback: None,
            discovery_kind: None,
            effort_source: None,
            effort_verified: None,
            raw: Tri::Value(item.clone()),
        };
        // A later entry with the same id replaces the earlier one in the earlier one's place.
        models.insert(id, model);
    }
    if !data.is_empty() && !data.iter().any(has_id) {
        return Err("Malformed Claude model entries.".to_string());
    }
    Ok(models.into_values().collect())
}

fn unverified(refresh_state: ModelRefreshState, message: String) -> ProviderModelDiscoveryResult {
    ProviderModelDiscoveryResult {
        complete: None,
        status: RouteReadiness::NotConfigured,
        provider_id: ProviderId::Anthropic,
        backend_kind: ProviderBackendKind::AnthropicApiKey,
        models: Vec::new(),
        message: Some(message),
        diagnostics: None,
        local_backend: None,
        freshness: Some(InventoryFreshness::Unverified),
        refresh_state: Some(refresh_state),
        verified_at: None,
    }
}

/// `new URL(`${base}/models`)` followed by `url.searchParams.set` for each pair, which
/// rewrites the whole query in the form encoding.
pub fn anthropic_models_url(base: &str, after_id: Option<&str>) -> Result<String, String> {
    let mut url =
        reqwest::Url::parse(&format!("{base}/models")).map_err(|error| error.to_string())?;
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let mut set = |name: &str, value: &str| {
        if let Some(first) = pairs.iter().position(|(key, _)| key == name) {
            pairs[first].1 = value.to_string();
            let mut index = 0;
            pairs.retain(|(key, _)| {
                index += 1;
                key != name || index - 1 == first
            });
        } else {
            pairs.push((name.to_string(), value.to_string()));
        }
    };
    set("limit", "1000");
    if let Some(after_id) = after_id {
        set("after_id", after_id);
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
    Ok(url.to_string())
}

/// What one page of the inventory showed.
enum Page {
    Done,
    Next(String),
    Status(u16),
}

fn fetch_page(
    http: &dyn HttpClient,
    url: &str,
    key: &str,
    cancel: Option<&CancelToken>,
    models: &mut IndexMap<String, ProviderModel>,
    cursors: &HashSet<String>,
) -> Result<Page, String> {
    let mut request = Request::get(url)
        .manual_redirect()
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01");
    let own = CancelToken::new();
    let token = match cancel {
        Some(token) => token,
        None => {
            request = request.timeout(Duration::from_millis(15_000));
            &own
        }
    };
    let response = http.send(request, token).map_err(|error| error.message)?;
    if !response.ok() {
        return Ok(Page::Status(response.status));
    }
    let body = response.json().map_err(|error| error.message)?;
    for model in parse_anthropic_models(&body)? {
        models.insert(model.model_id.clone(), model);
    }
    let Some(record) = body.as_object() else {
        return Ok(Page::Done);
    };
    if record.get("has_more") != Some(&Value::Bool(true)) {
        return Ok(Page::Done);
    }
    match record.get("last_id") {
        Some(Value::String(last)) if !last.is_empty() && !cursors.contains(last) => {
            Ok(Page::Next(last.clone()))
        }
        _ => Err("Invalid Claude pagination.".to_string()),
    }
}

/// Fetches the API inventory, at most 100 pages. Without `cancel` each page has 15 seconds.
/// Missing credentials and every failure give an unverified result with no models.
pub fn fetch_anthropic_models(
    provider_config: Option<&ProviderWorkspaceOverride>,
    cancel: Option<&CancelToken>,
    http: &dyn HttpClient,
    host: &Host,
) -> ProviderModelDiscoveryResult {
    let configured_key = provider_config
        .and_then(|config| config.api_key.as_deref())
        .filter(|key| !key.is_empty());
    let Some(key) = configured_key
        .or_else(|| host.env.get("ANTHROPIC_API_KEY"))
        .filter(|key| !key.is_empty())
        .map(str::to_string)
    else {
        return unverified(
            ModelRefreshState::AuthRequired,
            "Claude API credentials are required.".to_string(),
        );
    };
    let failed = || {
        unverified(
            ModelRefreshState::Failed,
            "Claude model discovery failed; check API authentication and connectivity.".to_string(),
        )
    };
    let base = anthropic_api_base(provider_config, host);
    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    let mut cursors: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let Ok(url) = anthropic_models_url(&base, cursor.as_deref()) else {
            return failed();
        };
        match fetch_page(http, &url, &key, cancel, &mut models, &cursors) {
            Err(_) => return failed(),
            Ok(Page::Status(status)) => {
                return unverified(
                    if matches!(status, 401 | 403) {
                        ModelRefreshState::AuthRequired
                    } else {
                        ModelRefreshState::Failed
                    },
                    format!("Claude model discovery failed (HTTP {status})."),
                );
            }
            Ok(Page::Done) => {
                return ProviderModelDiscoveryResult {
                    complete: Some(true),
                    status: RouteReadiness::Ready,
                    provider_id: ProviderId::Anthropic,
                    backend_kind: ProviderBackendKind::AnthropicApiKey,
                    models: models.into_values().collect(),
                    message: None,
                    diagnostics: None,
                    local_backend: None,
                    freshness: Some(InventoryFreshness::Verified),
                    refresh_state: None,
                    verified_at: None,
                };
            }
            Ok(Page::Next(last)) => {
                cursors.insert(last.clone());
                cursor = Some(last);
            }
        }
    }
    failed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_replaces_the_first_pair_and_drops_the_rest() {
        assert_eq!(
            anthropic_models_url("https://h/v1", Some("m 1")).unwrap(),
            "https://h/v1/models?limit=1000&after_id=m+1"
        );
        assert_eq!(
            anthropic_models_url("https://h/x?limit=1&a=b&limit=2", None).unwrap(),
            "https://h/x?limit=1000&a=b"
        );
    }

    #[test]
    fn effort_labels_capitalize_the_first_letter() {
        assert_eq!(effort_label("xhigh"), "Extra High");
        assert_eq!(effort_label("max"), "Max");
        assert_eq!(effort_label(""), "undefined");
        assert_eq!(effort_label("ßig"), "SSig");
        assert_eq!(effort_label("\u{10428}x"), "\u{10428}x");
    }
}
