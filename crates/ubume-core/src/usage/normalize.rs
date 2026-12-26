//! Turning the values providers report into usage numbers, reset times, labels and scope
//! identities. Nothing here has side effects. A value that is missing or out of range stays
//! unknown: it never becomes zero or an unlimited allowance.

use ubume_json::Value;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::clock::Millis;
use crate::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use crate::provider_runtime::types::ProviderRoute;
use crate::time::{Zone, parse_iso};
use crate::usage::types::{UsageLimit, UsageLimitState};

/// A reset time further than this from now is treated as malformed and not shown.
const MAX_RESET_DISTANCE_MS: f64 = 400.0 * 24.0 * 60.0 * 60.0 * 1000.0;
/// Epoch values below this are seconds; values above it are already milliseconds.
const EPOCH_MS_THRESHOLD: f64 = 100_000_000_000.0;
/// How long provider text may be when a caller gives no limit, in UTF-16 units.
pub const DEFAULT_PROVIDER_TEXT_LENGTH: usize = 240;

/// The finite number a JSON value holds, when it holds one.
fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// A percentage from 0 to 100, or `None` when the value is missing, not a number or out of
/// range. Out-of-range values are not clamped.
pub fn normalize_percent(value: Option<&Value>) -> Option<f64> {
    number(value).filter(|percent| (0.0..=100.0).contains(percent))
}

/// A fraction from 0 to 1 as a percentage; `None` when it is missing or out of range.
pub fn percent_from_fraction(value: Option<&Value>) -> Option<f64> {
    number(value)
        .filter(|fraction| (0.0..=1.0).contains(fraction))
        .map(|fraction| fraction * 100.0)
}

/// `part` as a percentage of `total`. Needs a positive total and a part between zero and the
/// total; anything else is unknown.
pub fn percent_of_total(part: Option<f64>, total: Option<f64>) -> Option<f64> {
    let (part, total) = (part?, total?);
    // A NaN total fails `total > 0`; a NaN part passes both range tests in the reference and
    // gives NaN, which is kept.
    if total.is_nan() || total <= 0.0 || part < 0.0 || part > total {
        return None;
    }
    Some(part / total * 100.0)
}

/// Reads a reset time a provider reported (epoch seconds, epoch milliseconds or ISO 8601
/// text) as epoch milliseconds. ISO text without an offset is read in `zone`, which is
/// [`Zone::Local`] outside tests. Values that cannot be read, or that lie more than 400 days
/// from `now`, give `None`.
pub fn parse_reset_time(value: Option<&Value>, now: Millis, zone: Zone) -> Option<Millis> {
    match value? {
        Value::Number(number) => parse_reset_epoch(number.as_f64()?, now),
        Value::String(text) => parse_reset_text(text, now, zone),
        _ => None,
    }
}

/// [`parse_reset_time`] for a number: epoch seconds below 10¹¹, epoch milliseconds above.
pub fn parse_reset_epoch(value: f64, now: Millis) -> Option<Millis> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let ms = if value < EPOCH_MS_THRESHOLD {
        value * 1000.0
    } else {
        value
    };
    within_reach(ms, now)
}

/// [`parse_reset_time`] for text: a plain decimal number is an epoch value, anything else is
/// read as an ISO 8601 date.
pub fn parse_reset_text(text: &str, now: Millis, zone: Zone) -> Option<Millis> {
    let trimmed = js::trim(text);
    if trimmed.is_empty() {
        return None;
    }
    if is_decimal(trimmed) {
        // Digits only, so the parse fails for nothing but overflow, which is infinity.
        return parse_reset_epoch(trimmed.parse::<f64>().unwrap_or(f64::INFINITY), now);
    }
    within_reach(parse_iso(trimmed, zone)?, now)
}

/// Whether `text` is ASCII digits with at most one decimal point between digits.
pub(crate) fn is_decimal(text: &str) -> bool {
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    digits(whole) && fraction.is_none_or(digits)
}

fn within_reach(ms: Millis, now: Millis) -> Option<Millis> {
    if (ms - now).abs() > MAX_RESET_DISTANCE_MS {
        None
    } else {
        Some(ms)
    }
}

/// Names a usage window by its length in minutes: "Weekly limit", "5-hour limit" and so on.
/// A missing, zero, negative or non-finite length has no label.
pub fn window_label(minutes: Option<f64>) -> Option<String> {
    let minutes = minutes.filter(|minutes| minutes.is_finite() && *minutes > 0.0)?;
    Some(if minutes == 10080.0 {
        "Weekly limit".to_string()
    } else if minutes % 1440.0 == 0.0 {
        format!("{}-day limit", js::number_to_string(minutes / 1440.0))
    } else if minutes % 60.0 == 0.0 {
        format!("{}-hour limit", js::number_to_string(minutes / 60.0))
    } else {
        format!("{}-minute limit", js::number_to_string(minutes))
    })
}

/// A used and remaining percentage that add up to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PercentPair {
    /// The share of the allowance used, from 0 to 100.
    pub used_percent: Option<f64>,
    /// The share of the allowance left, from 0 to 100.
    pub remaining_percent: Option<f64>,
}

/// Fills in the other half of a used/remaining pair from the one the source reported. The
/// used side wins when both are given; with neither, both stay unknown.
pub fn complete_percent_pair(
    used_percent: Option<f64>,
    remaining_percent: Option<f64>,
) -> PercentPair {
    match (used_percent, remaining_percent) {
        (Some(used), _) => PercentPair {
            used_percent: Some(used),
            remaining_percent: Some(100.0 - used),
        },
        (None, Some(remaining)) => PercentPair {
            used_percent: Some(100.0 - remaining),
            remaining_percent: Some(remaining),
        },
        (None, None) => PercentPair::default(),
    }
}

/// The limit's own state when it has one; otherwise `Exhausted` when nothing is left, `Ok`
/// when a percentage is known, and unknown when neither can be told.
pub fn derive_limit_state(limit: &UsageLimit) -> Option<UsageLimitState> {
    if limit.state.is_some() {
        return limit.state;
    }
    if limit
        .remaining_percent
        .is_some_and(|percent| percent <= 0.0)
    {
        return Some(UsageLimitState::Exhausted);
    }
    if limit.remaining.is_some_and(|remaining| remaining <= 0.0) && limit.total.is_some() {
        return Some(UsageLimitState::Exhausted);
    }
    (limit.used_percent.is_some() || limit.remaining_percent.is_some())
        .then_some(UsageLimitState::Ok)
}

/// Provider text made safe to show: escape sequences removed, whitespace runs collapsed to
/// one space, and cut to `max_length` UTF-16 units with an ellipsis. `None` for a value that
/// is not text or text that is left empty.
pub fn clean_provider_text(value: Option<&Value>, max_length: usize) -> Option<String> {
    clean_provider_str(value?.as_str()?, max_length)
}

/// [`clean_provider_text`] for text already in hand.
pub fn clean_provider_str(value: &str, max_length: usize) -> Option<String> {
    let sanitized = sanitize_terminal_output(value);
    let mut collapsed = String::with_capacity(sanitized.len());
    let mut in_space = false;
    for scalar in sanitized.chars() {
        if js::is_whitespace(scalar) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(scalar);
            in_space = false;
        }
    }
    let text = js::trim(&collapsed);
    if text.is_empty() {
        return None;
    }
    Some(if js::utf16_len(text) > max_length {
        format!("{}…", js::slice(text, 0, max_length as i64 - 1))
    } else {
        text.to_string()
    })
}

/// A short plan name made safe and title-cased ("max_20x" becomes "Max 20x"). `None` for a
/// value that is not text or is blank.
pub fn format_plan_name(value: Option<&Value>) -> Option<String> {
    format_plan_str(value?.as_str()?)
}

/// [`format_plan_name`] for text already in hand.
pub fn format_plan_str(value: &str) -> Option<String> {
    let text = clean_provider_str(value, 40)?;
    Some(
        split_plan_words(&text)
            .into_iter()
            .map(capitalize_first_unit)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Splits on runs of whitespace, underscores and hyphens, keeping the empty pieces a leading
/// or trailing run leaves, as `split(/[\s_-]+/)` does.
fn split_plan_words(text: &str) -> Vec<&str> {
    let is_separator = |scalar: char| js::is_whitespace(scalar) || scalar == '_' || scalar == '-';
    let mut words = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, scalar)) = chars.next() {
        if !is_separator(scalar) {
            continue;
        }
        words.push(&text[start..index]);
        let mut end = index + scalar.len_utf8();
        while let Some(&(next_index, next)) = chars.peek() {
            if !is_separator(next) {
                break;
            }
            end = next_index + next.len_utf8();
            chars.next();
        }
        start = end;
    }
    words.push(&text[start..]);
    words
}

/// Upper-cases the first UTF-16 unit of `word`. A character outside the Basic Multilingual
/// Plane starts with half a surrogate pair, which has no upper case, so it is left alone.
fn capitalize_first_unit(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) if first.len_utf16() == 1 => {
            let mut out: String = first.to_uppercase().collect();
            out.push_str(chars.as_str());
            out
        }
        _ => word.to_string(),
    }
}

/// Identifies whose usage a snapshot describes: the provider, how it is billed and the
/// executable or endpoint in use, joined with `|`. Never includes a credential.
pub fn build_usage_scope_key(
    route: &ProviderRoute,
    provider_config: Option<&ProviderWorkspaceOverride>,
) -> String {
    let field = |read: fn(&ProviderWorkspaceOverride) -> Option<&str>| {
        provider_config.and_then(read).unwrap_or("").to_string()
    };
    let mut parts = vec![
        route.provider_id.id().to_string(),
        route.backend_kind.id().to_string(),
    ];
    match route.provider_id {
        ProviderId::Openai => parts.push(field(|config| config.codex_command_path.as_deref())),
        ProviderId::Anthropic => {
            parts.push(field(|config| config.claude_command_path.as_deref()));
            parts.push(field(|config| config.base_url.as_deref()));
        }
        ProviderId::Google => {
            parts.push(field(|config| config.antigravity_command_path.as_deref()));
        }
        ProviderId::Local => {
            let backend = route
                .local_backend
                .or_else(|| provider_config.and_then(|config| config.local_backend));
            parts.push(backend.map_or_else(String::new, |backend| backend.id().to_string()));
            parts.push(field(|config| config.base_url.as_deref()));
        }
        ProviderId::Mistral | ProviderId::CodexaNative | ProviderId::CodexaCupy => {}
    }
    parts.join("|")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_launcher::types::LocalBackendId;
    use crate::provider_runtime::types::ProviderBackendKind;
    use crate::usage::types::UsageUnit;
    use ubume_json::json;

    fn now() -> Millis {
        parse_iso("2026-10-09T12:00:00Z", Zone::UTC).unwrap()
    }

    fn reset(value: Value) -> Option<Millis> {
        parse_reset_time(Some(&value), now(), Zone::UTC)
    }

    fn limit(unit: UsageUnit) -> UsageLimit {
        UsageLimit {
            id: "a".into(),
            label: "a".into(),
            group: None,
            window_minutes: None,
            unit,
            used: None,
            remaining: None,
            total: None,
            used_percent: None,
            remaining_percent: None,
            resets_at: None,
            state: None,
            note: None,
        }
    }

    fn route(
        provider_id: ProviderId,
        backend_kind: ProviderBackendKind,
        local_backend: Option<LocalBackendId>,
    ) -> ProviderRoute {
        ProviderRoute {
            provider_id,
            model_id: "m".into(),
            backend_kind,
            reasoning: None,
            local_backend,
        }
    }

    #[test]
    fn percentages_outside_0_to_100_or_non_numeric_are_unknown_not_clamped() {
        let percent = |value: Value| normalize_percent(Some(&value));
        assert_eq!(percent(json!(0)), Some(0.0));
        assert_eq!(percent(json!(100)), Some(100.0));
        assert_eq!(percent(json!(42.5)), Some(42.5));
        assert_eq!(percent(json!(-1)), None);
        assert_eq!(percent(json!(101)), None);
        assert_eq!(percent(json!("50")), None);
        assert_eq!(percent(Value::Null), None);
    }

    #[test]
    fn fractions_convert_to_percentages_and_reject_out_of_range_values() {
        let fraction = |value: Value| percent_from_fraction(Some(&value));
        assert_eq!(fraction(json!(1)), Some(100.0));
        assert_eq!(fraction(json!(0)), Some(0.0));
        assert_eq!(fraction(json!(0.25)), Some(25.0));
        assert_eq!(fraction(json!(1.2)), None);
        assert_eq!(percent_from_fraction(None), None);
    }

    #[test]
    fn a_percentage_of_a_total_needs_a_verified_positive_denominator() {
        assert_eq!(percent_of_total(Some(25.0), Some(100.0)), Some(25.0));
        assert_eq!(percent_of_total(Some(0.0), Some(50.0)), Some(0.0));
        assert_eq!(percent_of_total(Some(10.0), Some(0.0)), None);
        assert_eq!(percent_of_total(Some(10.0), None), None);
        assert_eq!(percent_of_total(None, Some(100.0)), None);
        assert_eq!(percent_of_total(Some(120.0), Some(100.0)), None);
    }

    #[test]
    fn reset_times_accept_epoch_seconds_epoch_milliseconds_and_iso_8601() {
        let target = parse_iso("2026-10-09T17:00:00Z", Zone::UTC).unwrap();
        assert_eq!(reset(json!(target / 1000.0)), Some(target));
        assert_eq!(reset(json!(target)), Some(target));
        assert_eq!(reset(json!("2026-10-09T17:00:00Z")), Some(target));
        assert_eq!(
            reset(json!("2026-10-09T17:00:00.000000+00:00")),
            Some(target)
        );
        assert_eq!(
            reset(json!(js::number_to_string(target / 1000.0))),
            Some(target)
        );
    }

    #[test]
    fn invalid_or_implausible_reset_times_are_dropped() {
        assert_eq!(reset(json!("not a date")), None);
        assert_eq!(reset(json!("")), None);
        assert_eq!(reset(Value::Null), None);
        assert_eq!(reset(json!(-5)), None);
        assert_eq!(parse_reset_epoch(f64::INFINITY, now()), None);
        assert_eq!(reset(json!("2199-01-01T00:00:00Z")), None);
        assert_eq!(reset(json!(1)), None);
    }

    #[test]
    fn window_labels_name_known_durations_and_fall_back_for_unknown_ones() {
        assert_eq!(window_label(Some(300.0)).as_deref(), Some("5-hour limit"));
        assert_eq!(window_label(Some(10080.0)).as_deref(), Some("Weekly limit"));
        assert_eq!(window_label(Some(1440.0)).as_deref(), Some("1-day limit"));
        assert_eq!(window_label(Some(45.0)).as_deref(), Some("45-minute limit"));
        assert_eq!(window_label(Some(0.0)), None);
        assert_eq!(window_label(None), None);
    }

    #[test]
    fn percent_pairs_are_derived_only_from_a_reported_percentage() {
        assert_eq!(
            complete_percent_pair(Some(30.0), None),
            PercentPair {
                used_percent: Some(30.0),
                remaining_percent: Some(70.0)
            }
        );
        assert_eq!(
            complete_percent_pair(None, Some(0.0)),
            PercentPair {
                used_percent: Some(100.0),
                remaining_percent: Some(0.0)
            }
        );
        assert_eq!(complete_percent_pair(None, None), PercentPair::default());
    }

    #[test]
    fn limit_state_marks_exhausted_quotas_and_leaves_unknown_ones_unknown() {
        let mut exhausted = limit(UsageUnit::Percent);
        exhausted.remaining_percent = Some(0.0);
        assert_eq!(
            derive_limit_state(&exhausted),
            Some(UsageLimitState::Exhausted)
        );
        let mut ok = limit(UsageUnit::Percent);
        ok.used_percent = Some(10.0);
        ok.remaining_percent = Some(90.0);
        assert_eq!(derive_limit_state(&ok), Some(UsageLimitState::Ok));
        assert_eq!(derive_limit_state(&limit(UsageUnit::Percent)), None);
        let mut requests = limit(UsageUnit::Requests);
        requests.remaining = Some(0.0);
        requests.total = Some(50.0);
        assert_eq!(
            derive_limit_state(&requests),
            Some(UsageLimitState::Exhausted)
        );
    }

    #[test]
    fn provider_text_is_sanitised_collapsed_and_bounded() {
        let text = |value: Value, max: usize| clean_provider_text(Some(&value), max);
        assert_eq!(
            text(
                json!("  Gemini\n\u{1b}[31mModels\u{1b}[0m  "),
                DEFAULT_PROVIDER_TEXT_LENGTH
            )
            .as_deref(),
            Some("Gemini Models")
        );
        assert_eq!(text(json!(42), DEFAULT_PROVIDER_TEXT_LENGTH), None);
        assert_eq!(text(json!("   "), DEFAULT_PROVIDER_TEXT_LENGTH), None);
        assert_eq!(text(json!("abcdef"), 4).as_deref(), Some("abc…"));
        assert_eq!(format_plan_str("plus").as_deref(), Some("Plus"));
        assert_eq!(format_plan_str("max_20x").as_deref(), Some("Max 20x"));
    }

    #[test]
    fn plan_words_split_like_a_javascript_regex_split() {
        assert_eq!(split_plan_words("a__b"), ["a", "b"]);
        assert_eq!(split_plan_words("_a"), ["", "a"]);
        assert_eq!(split_plan_words("a_"), ["a", ""]);
        assert_eq!(split_plan_words("_"), ["", ""]);
        assert_eq!(split_plan_words("a - b"), ["a", "b"]);
        assert_eq!(format_plan_str("𐐨abc").as_deref(), Some("𐐨abc"));
        assert_eq!(format_plan_str("ßx").as_deref(), Some("SSx"));
    }

    #[test]
    fn scope_keys_separate_providers_billing_routes_and_endpoints_without_secrets() {
        let claude_cli = build_usage_scope_key(
            &route(
                ProviderId::Anthropic,
                ProviderBackendKind::ClaudeCodeAuth,
                None,
            ),
            None,
        );
        let api_config = ProviderWorkspaceOverride {
            api_key: Some("sk-ant-secret".into()),
            ..Default::default()
        };
        let claude_api = build_usage_scope_key(
            &route(
                ProviderId::Anthropic,
                ProviderBackendKind::AnthropicApiKey,
                None,
            ),
            Some(&api_config),
        );
        let codex = build_usage_scope_key(
            &route(ProviderId::Openai, ProviderBackendKind::CodexCliAuth, None),
            None,
        );
        assert_ne!(claude_cli, claude_api);
        assert_ne!(claude_cli, codex);
        assert!(!claude_api.contains("secret"));
        let local_config = ProviderWorkspaceOverride {
            base_url: Some("http://127.0.0.1:1234/v1".into()),
            ..Default::default()
        };
        let lm_studio = build_usage_scope_key(
            &route(
                ProviderId::Local,
                ProviderBackendKind::LocalOpenaiCompatible,
                Some(LocalBackendId::LmStudio),
            ),
            Some(&local_config),
        );
        let unsloth = build_usage_scope_key(
            &route(
                ProviderId::Local,
                ProviderBackendKind::LocalOpenaiCompatible,
                Some(LocalBackendId::Unsloth),
            ),
            Some(&local_config),
        );
        assert_ne!(lm_studio, unsloth);
    }
}
