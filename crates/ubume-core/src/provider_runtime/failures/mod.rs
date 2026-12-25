//! How a provider failure is classified for routing and model recovery.
//!
//! Only an explicit model failure counts as evidence against a model. Network, sign-in and
//! ambiguous errors each keep their own way of recovering.

use serde::{Deserialize, Serialize};

use crate::clock::Millis;

crate::string_enum! {
    /// What went wrong with a provider request.
    pub enum ProviderFailureKind {
        Timeout = "timeout",
        Permission = "permission",
        Protocol = "protocol",
        ModelUnavailable = "model-unavailable",
        ModelConfiguration = "model-configuration",
        Authentication = "authentication",
        RateLimit = "rate-limit",
        Quota = "quota",
        Network = "network",
        Temporary = "temporary",
        Setup = "setup",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// Which deadline a timeout hit.
    pub enum TimeoutPhase {
        Task = "task",
    }
}

/// What is safely known about a failed request, as reported by an API adapter or read from a
/// native tool's error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFailure {
    pub kind: ProviderFailureKind,
    pub message: String,
    pub retryable: bool,
    /// How long the provider asked to wait before trying again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<Millis>,
    /// How long the request had run when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_phase: Option<TimeoutPhase>,
}

pub(crate) mod pattern;

use std::sync::LazyLock;

use ubume_json::Value;
use ubume_text::js;

use self::pattern::JsRegex;
use crate::time::{self, Zone};

static HTTP_STATUS: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new(r"HTTP (\d{3})\b", true));
static QUOTA: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"insufficient[_ -]quota|quota.{0,40}(exceed|exhaust)|billing|credit.{0,20}(exhaust|insufficient)",
        true,
    )
});
static RATE_LIMIT: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"rate[_ -]?limit|too many requests|resource_exhausted",
        true,
    )
});
static AUTHENTICATION: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"unauthenticated|unauthorized|authentication|invalid[_ -]api[_ -]key|api[_ -]key.{0,20}(?:required|missing)|credentials?.{0,20}(?:required|missing)|not logged in|signed out|expired.{0,20}(token|credential)|sign in|log in",
        true,
    )
});
static NETWORK: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"ECONN\w+|ENOTFOUND|EAI_AGAIN|ETIMEDOUT|fetch failed|network|socket|connection (reset|refused)|timed? out",
        true,
    )
});
static TEMPORARY: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"temporar|service unavailable|overload|outage", true));
static MODEL_UNAVAILABLE: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"model[_ -](not[_ -]found|not[_ -]available|retired|removed|access[_ -]denied)|\bmodel (?:is )?(?:not found|unavailable|retired|removed)\b|\bmodels?\/\S+.{0,60}(?:not found|not supported|not available)|(?:selected |Google )?model\s+\S+\s+(?:is |was |has been )?(?:not found|unavailable|retired|removed|does not exist|not available|not accessible)|(?:do not|does not|don't|doesn't) have access to.{0,40}model|model.{0,60}(?:not supported for|unsupported for|not available (?:for|to)|not accessible (?:for|to))",
        true,
    )
});
static MODEL_CONFIGURATION: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"unsupported[_ -]model|invalid[_ -]model|unsupported model (?:id|identifier)|invalid model (?:id|identifier)|no (?:verified|supported) selector for|model.{0,40}(?:invalid|unsupported).{0,20}(?:identifier|configuration)",
        true,
    )
});
static SETUP: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"not installed|not available on PATH|missing executable|could not be executed|routing is not configured",
        true,
    )
});
static FORBIDDEN: LazyLock<JsRegex> = LazyLock::new(|| JsRegex::new("forbidden", true));

/// Structured facts an API adapter or a native tool's error can add to a failure message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FailureEvidence {
    /// The provider's error code, such as `insufficient_quota`.
    pub code: Option<String>,
    /// The HTTP status of the response.
    pub status: Option<f64>,
    /// How long the provider asked to wait before trying again.
    pub retry_after_ms: Option<Millis>,
}

/// Whether a failure may be used as evidence that a model was rejected or misconfigured.
pub fn is_model_failure(failure: &ProviderFailure) -> bool {
    matches!(
        failure.kind,
        ProviderFailureKind::ModelUnavailable | ProviderFailureKind::ModelConfiguration
    )
}

/// Classifies a failure from its message and any structured evidence. Ambiguous failures stay
/// `unknown`, so they never become permanent evidence against a model.
pub fn classify_provider_failure(
    message: &str,
    evidence: Option<&FailureEvidence>,
) -> ProviderFailure {
    let code = evidence.and_then(|evidence| evidence.code.as_deref());
    let text = format!("{}\n{message}", code.unwrap_or(""));
    let status = evidence
        .and_then(|evidence| evidence.status)
        .unwrap_or_else(|| {
            HTTP_STATUS
                .first_group(message)
                .and_then(|digits| digits.parse::<f64>().ok())
                .unwrap_or(f64::NAN)
        });
    let kind = if QUOTA.is_match(&text) {
        ProviderFailureKind::Quota
    } else if status == 429.0 || RATE_LIMIT.is_match(&text) {
        ProviderFailureKind::RateLimit
    } else if status == 401.0 || AUTHENTICATION.is_match(&text) {
        ProviderFailureKind::Authentication
    } else if NETWORK.is_match(&text) {
        ProviderFailureKind::Network
    } else if status >= 500.0 || TEMPORARY.is_match(&text) {
        ProviderFailureKind::Temporary
    } else if MODEL_UNAVAILABLE.is_match(&text) {
        ProviderFailureKind::ModelUnavailable
    } else if MODEL_CONFIGURATION.is_match(&text) {
        ProviderFailureKind::ModelConfiguration
    } else if SETUP.is_match(&text) {
        ProviderFailureKind::Setup
    } else if status == 403.0 || FORBIDDEN.is_match(&text) {
        ProviderFailureKind::Authentication
    } else {
        ProviderFailureKind::Unknown
    };
    ProviderFailure {
        kind,
        message: message.to_string(),
        retryable: matches!(
            kind,
            ProviderFailureKind::Network
                | ProviderFailureKind::Temporary
                | ProviderFailureKind::RateLimit
        ),
        retry_after_ms: evidence.and_then(|evidence| evidence.retry_after_ms),
        elapsed_ms: None,
        timeout_phase: None,
    }
}

/// A failed API request carrying its status and code evidence, without the raw response body
/// or any credential. Its message is the failure's message.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderRequestError {
    pub failure: ProviderFailure,
}

impl std::fmt::Display for ProviderRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.failure.message)
    }
}

impl std::error::Error for ProviderRequestError {}

/// Builds the error for a failed API response from its status and body. Only a JSON body of
/// the form `{"error": {...}}` supplies a code and detail; anything else adds no evidence.
pub fn api_request_error(
    status: u16,
    body: &str,
    retry_after_ms: Option<Millis>,
) -> ProviderRequestError {
    let mut code = None;
    let mut detail = String::new();
    if let Ok(Value::Object(parsed)) = ubume_json::parse(body)
        && let Some(Value::Object(error)) = parsed.get("error")
    {
        code = match (error.get("code"), error.get("type")) {
            (Some(Value::String(code)), _) => Some(code.clone()),
            (_, Some(Value::String(kind))) => Some(kind.clone()),
            _ => None,
        };
        if let Some(Value::String(message)) = error.get("message") {
            detail = message.clone();
        }
    }
    let message = if detail.is_empty() {
        format!("Provider request failed (HTTP {status}).")
    } else {
        format!("Provider request failed (HTTP {status}). {detail}")
    };
    ProviderRequestError {
        failure: classify_provider_failure(
            &message,
            Some(&FailureEvidence {
                code,
                status: Some(f64::from(status)),
                retry_after_ms,
            }),
        ),
    }
}

/// The structured failure of a [`ProviderRequestError`], or `message` classified when the
/// error was something else.
pub fn failure_from_error(error: Option<&ProviderRequestError>, message: &str) -> ProviderFailure {
    match error {
        Some(error) => error.failure.clone(),
        None => classify_provider_failure(message, None),
    }
}

/// The guidance shown when the selected model is unavailable; it never picks a replacement.
pub fn model_recovery_message(model: &str) -> String {
    format!(
        "The selected model {model} is unavailable or unsupported for this account. Choose another model with /model, or change provider with /providers."
    )
}

/// The delay a `Retry-After` header asks for, in milliseconds: a number of seconds or an
/// HTTP date measured from `now`. `None` for a missing, invalid, zero or past value. Dates
/// without a zone are read in `zone`, as the reference reads them in the system zone.
pub fn retry_after_delay(value: Option<&str>, now: Millis, zone: Zone) -> Option<Millis> {
    let value = value.filter(|value| !value.is_empty())?;
    let seconds = js_string_to_number(value);
    let delay = if seconds.is_finite() {
        seconds * 1000.0
    } else {
        parse_http_date(value, zone).map_or(f64::NAN, |date| date - now)
    };
    (delay.is_finite() && delay > 0.0).then_some(delay)
}

/// Whether a command-line tool rejected `flag` as an unknown option, in the wording of Go's
/// flag package and cobra, commander, argparse or clap. Used only to retry once without an
/// optional flag on older tools. A flag too long to compile into a pattern is never reported
/// as unknown.
pub fn is_unknown_cli_option(stderr: &str, flag: &str) -> bool {
    let name = flag.trim_start_matches('-');
    let prefix = pattern::translate(
        r"(?:unknown (?:flag|option)|flag provided but not defined|unrecognized arguments?|unexpected argument)[^\n]*-",
        true,
    );
    let source = format!(
        "{prefix}{}{}",
        pattern::literal(name, true),
        pattern::translate(r"\b", true)
    );
    JsRegex::try_from_translated(&source, true).is_some_and(|regex| regex.is_match(stderr))
}

/// `Number(text)` for a string: JavaScript's `StringToNumber`.
pub fn js_string_to_number(text: &str) -> f64 {
    let trimmed = js::trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = trimmed.strip_prefix(prefix) {
            return radix_integer(digits, radix);
        }
    }
    let (sign, unsigned) = match trimmed.as_bytes()[0] {
        b'+' => (1.0, &trimmed[1..]),
        b'-' => (-1.0, &trimmed[1..]),
        _ => (1.0, trimmed),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    if !is_decimal_literal(unsigned) {
        return f64::NAN;
    }
    unsigned
        .parse::<f64>()
        .map_or(f64::NAN, |number| sign * number)
}

/// `StrUnsignedDecimalLiteral` without `Infinity`: digits with an optional fraction and
/// exponent, where at least one digit comes before the exponent.
fn is_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    let whole = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    index += whole;
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        fraction = bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        index += fraction;
    }
    if whole + fraction == 0 {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exponent = bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if exponent == 0 {
            return false;
        }
        index += exponent;
    }
    index == bytes.len()
}

/// The value of `digits` in `radix`, rounded to the nearest double; NaN for no digits or a
/// digit outside the radix.
fn radix_integer(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut exact: u128 = 0;
    let mut overflow = false;
    let mut approximate = 0.0f64;
    for scalar in digits.chars() {
        let Some(digit) = scalar.to_digit(radix) else {
            return f64::NAN;
        };
        approximate = approximate * f64::from(radix) + f64::from(digit);
        if !overflow {
            match exact
                .checked_mul(u128::from(radix))
                .and_then(|value| value.checked_add(u128::from(digit)))
            {
                Some(value) => exact = value,
                None => overflow = true,
            }
        }
    }
    if overflow { approximate } else { exact as f64 }
}

const MONTH_NAMES: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAY_NAMES: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// `Date.parse` for the spellings an HTTP `Retry-After` date takes: ISO 8601, the IMF
/// fixed date (`Wed, 21 Oct 2015 07:28:00 GMT`), the obsolete RFC 850 date
/// (`Wednesday, 21-Oct-15 07:28:00 GMT`) and the C `asctime` date
/// (`Wed Oct 21 07:28:00 2015`). Other free-form spellings the reference's engine accepts are
/// not read.
pub fn parse_http_date(text: &str, zone: Zone) -> Option<Millis> {
    if let Some(parsed) = time::parse_iso(text, zone) {
        return Some(parsed);
    }
    let tokens: Vec<&str> = text
        .split([' ', ',', '\t'])
        .filter(|token| !token.is_empty())
        .collect();
    let mut tokens = tokens.as_slice();
    if let Some(first) = tokens.first()
        && weekday_index(first).is_some()
    {
        tokens = &tokens[1..];
    }
    let (day, month, year, rest) = match tokens {
        // 21 Oct 2015 … or 21-Oct-15 …
        [date, rest @ ..] if date.contains('-') => {
            let parts: Vec<&str> = date.split('-').collect();
            let [day, month, year] = parts.as_slice() else {
                return None;
            };
            (number(day)?, month_index(month)?, full_year(year)?, rest)
        }
        [day, month, year, rest @ ..] if day.bytes().all(|byte| byte.is_ascii_digit()) => {
            (number(day)?, month_index(month)?, full_year(year)?, rest)
        }
        // 2015/10/21 …
        [date, rest @ ..] if date.contains('/') => {
            let parts: Vec<&str> = date.split('/').collect();
            let [year, month, day] = parts.as_slice() else {
                return None;
            };
            if year.len() != 4 {
                return None;
            }
            (number(day)?, number(month)?, full_year(year)?, rest)
        }
        // Oct 21 07:28:00 2015 (asctime)
        [month, day, clock, year] if clock.contains(':') => {
            let (hour, minute, second) = clock_parts(clock)?;
            return assemble(
                full_year(year)?,
                month_index(month)?,
                number(day)?,
                (hour, minute, second),
                None,
                zone,
            );
        }
        // October 21 2015 …
        [month, day, year, rest @ ..] if month_index(month).is_some() => {
            (number(day)?, month_index(month)?, full_year(year)?, rest)
        }
        _ => return None,
    };
    let (clock, zone_token) = match rest {
        [] => ((0, 0, 0), None),
        [clock] => (clock_parts(clock)?, None),
        [clock, zone_token] => (clock_parts(clock)?, Some(*zone_token)),
        _ => return None,
    };
    let offset = match zone_token {
        None => None,
        Some(token) => Some(zone_offset_minutes(token)?),
    };
    assemble(year, month, day, clock, offset, zone)
}

fn weekday_index(token: &str) -> Option<usize> {
    let lower = token.to_ascii_lowercase();
    WEEKDAY_NAMES
        .iter()
        .position(|name| lower.len() >= 3 && lower.starts_with(name))
}

fn month_index(token: &str) -> Option<u32> {
    let lower = token.to_ascii_lowercase();
    MONTH_NAMES
        .iter()
        .position(|name| lower.len() >= 3 && lower.starts_with(name))
        .map(|index| index as u32 + 1)
}

fn number(token: &str) -> Option<u32> {
    if token.is_empty() || token.len() > 4 || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

/// A year as written; two-digit years below 50 are in the 2000s, others in the 1900s.
fn full_year(token: &str) -> Option<i64> {
    let year = i64::from(number(token)?);
    Some(match token.len() {
        1 | 2 if year < 50 => year + 2000,
        1 | 2 => year + 1900,
        _ => year,
    })
}

fn clock_parts(token: &str) -> Option<(u32, u32, u32)> {
    let parts: Vec<&str> = token.split(':').collect();
    let (hour, minute, second) = match parts.as_slice() {
        [hour, minute] => (number(hour)?, number(minute)?, 0),
        [hour, minute, second] => (number(hour)?, number(minute)?, number(second)?),
        _ => return None,
    };
    (hour <= 23 && minute <= 59 && second <= 59).then_some((hour, minute, second))
}

fn zone_offset_minutes(token: &str) -> Option<i32> {
    let upper = token.to_ascii_uppercase();
    if matches!(upper.as_str(), "GMT" | "UTC" | "UT" | "Z") {
        return Some(0);
    }
    let digits = upper
        .strip_prefix("GMT")
        .or_else(|| upper.strip_prefix("UTC"))
        .unwrap_or(&upper);
    let sign = match digits.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &digits[1..];
    if digits.len() != 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

fn assemble(
    year: i64,
    month: u32,
    day: u32,
    (hour, minute, second): (u32, u32, u32),
    offset_minutes: Option<i32>,
    zone: Zone,
) -> Option<Millis> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..=9999).contains(&year) {
        return None;
    }
    let offset = match offset_minutes {
        None => String::new(),
        Some(offset) => format!(
            "{}{:02}:{:02}",
            if offset < 0 { '-' } else { '+' },
            offset.abs() / 60,
            offset.abs() % 60
        ),
    };
    time::parse_iso(
        &format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{offset}"),
        zone,
    )
}
