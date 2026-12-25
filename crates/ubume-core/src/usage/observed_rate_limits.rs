//! Rate-limit headers that providers attach to responses the app already receives. Nothing
//! here sends a request; each record is an observation, kept with the time it was seen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use ubume_text::js;

use crate::clock::Millis;

/// One rate-limit window as a response reported it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedRateLimitWindow {
    /// The allowance per window.
    pub limit: Option<f64>,
    /// What is left of it.
    pub remaining: Option<f64>,
    /// The reset value exactly as the header gave it; it is read when shown.
    pub reset: Option<String>,
}

/// The rate-limit windows one response reported, by kind, and when it arrived.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedRateLimits {
    /// When the response arrived.
    pub observed_at: Millis,
    /// The windows reported, by kind, in [`ANTHROPIC_RATE_LIMIT_KINDS`] order.
    pub windows: IndexMap<String, ObservedRateLimitWindow>,
}

/// The kinds of `anthropic-ratelimit-<kind>-*` headers the Anthropic API documents, in the
/// order they are shown.
pub const ANTHROPIC_RATE_LIMIT_KINDS: [&str; 4] =
    ["requests", "tokens", "input-tokens", "output-tokens"];

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A header value that is a whole number of ASCII digits, within the exact integer range.
fn read_count(value: Option<&str>) -> Option<f64> {
    let trimmed = js::trim(value?);
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed = trimmed.parse::<f64>().unwrap_or(f64::INFINITY);
    (parsed <= MAX_SAFE_INTEGER).then_some(parsed)
}

/// Reads the documented `anthropic-ratelimit-*` response headers. `header` returns a
/// header's value by its lower-case name, as `Headers.get` does. `None` when no window
/// reported a limit or a remaining count.
pub fn parse_anthropic_rate_limit_headers(
    header: impl Fn(&str) -> Option<String>,
    observed_at: Millis,
) -> Option<ObservedRateLimits> {
    let mut windows = IndexMap::new();
    for kind in ANTHROPIC_RATE_LIMIT_KINDS {
        let limit = read_count(header(&format!("anthropic-ratelimit-{kind}-limit")).as_deref());
        let remaining =
            read_count(header(&format!("anthropic-ratelimit-{kind}-remaining")).as_deref());
        let reset = header(&format!("anthropic-ratelimit-{kind}-reset"))
            .map(|value| js::trim(&value).to_string())
            .filter(|value| !value.is_empty());
        if limit.is_none() && remaining.is_none() {
            continue;
        }
        windows.insert(
            kind.to_string(),
            ObservedRateLimitWindow {
                limit,
                remaining,
                reset,
            },
        );
    }
    (!windows.is_empty()).then_some(ObservedRateLimits {
        observed_at,
        windows,
    })
}

/// The latest observation per usage scope. Clones share one store, so the code that sees
/// responses and the usage panel that reads them can each hold it.
#[derive(Debug, Clone, Default)]
pub struct ObservedRateLimitStore {
    observed: Arc<Mutex<HashMap<String, ObservedRateLimits>>>,
}

impl ObservedRateLimitStore {
    /// An empty store.
    pub fn new() -> ObservedRateLimitStore {
        ObservedRateLimitStore::default()
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, ObservedRateLimits>> {
        self.observed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keeps an observation for a scope, replacing the previous one. `None` (a response with
    /// no rate-limit headers) changes nothing.
    pub fn record(&self, scope_key: &str, value: Option<ObservedRateLimits>) {
        if let Some(value) = value {
            self.map().insert(scope_key.to_string(), value);
        }
    }

    /// The most recent observation for a scope, without contacting its provider.
    pub fn get(&self, scope_key: &str) -> Option<ObservedRateLimits> {
        self.map().get(scope_key).cloned()
    }

    /// Forgets every observation.
    pub fn reset(&self) {
        self.map().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn anthropic_rate_limit_headers_parse_only_well_formed_counts() {
        let now = 1_791_547_200_000.0;
        let parsed = parse_anthropic_rate_limit_headers(
            headers(&[
                ("anthropic-ratelimit-requests-limit", "50"),
                ("anthropic-ratelimit-requests-remaining", "49"),
                ("anthropic-ratelimit-requests-reset", "2026-10-09T12:01:00Z"),
                ("anthropic-ratelimit-tokens-limit", "abc"),
                ("anthropic-ratelimit-tokens-remaining", ""),
                ("x-api-key", "sk-ant-never-read"),
            ]),
            now,
        );
        let mut windows = IndexMap::new();
        windows.insert(
            "requests".to_string(),
            ObservedRateLimitWindow {
                limit: Some(50.0),
                remaining: Some(49.0),
                reset: Some("2026-10-09T12:01:00Z".into()),
            },
        );
        assert_eq!(
            parsed,
            Some(ObservedRateLimits {
                observed_at: now,
                windows
            })
        );
        assert_eq!(parse_anthropic_rate_limit_headers(headers(&[]), now), None);
    }

    #[test]
    fn observations_are_kept_per_scope_and_none_changes_nothing() {
        let store = ObservedRateLimitStore::new();
        let shared = store.clone();
        let value = ObservedRateLimits {
            observed_at: 5.0,
            windows: IndexMap::new(),
        };
        store.record("scope", Some(value.clone()));
        shared.record("scope", None);
        assert_eq!(shared.get("scope"), Some(value));
        assert_eq!(store.get("other-scope"), None);
        shared.reset();
        assert_eq!(store.get("scope"), None);
    }
}
