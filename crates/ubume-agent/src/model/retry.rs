//! When a failed request is sent again. Reference: `dsh-llm-retry` `localDelay`, with the policy
//! `profile.ts` configures.

use std::time::Duration;

use ubume_json::json;

/// Failure codes worth another try. A stalled server (`TIMEOUT`) is left out on purpose: sending
/// the same request again only adds another silent wait.
const RETRYABLE: [&str; 5] = [
    "EMPTY_RESPONSE",
    "RATE_LIMIT",
    "SERVER",
    "TRANSPORT",
    "INVALID_TOOL_CALL",
];

/// How often one step's request is sent again.
pub const MAX_RETRIES: u32 = 2;

const INITIAL_DELAY_MS: f64 = 500.0;
const MAX_DELAY_MS: f64 = 10_000.0;
/// By how much a delay may differ from the plain doubling, as a share of it.
const JITTER: f64 = 0.1;

/// The policy as the log names it with every retry.
pub fn policy_key() -> String {
    let mut codes = RETRYABLE;
    codes.sort_unstable();
    let policy = json!([
        "normal",
        MAX_RETRIES,
        codes,
        INITIAL_DELAY_MS,
        MAX_DELAY_MS,
        JITTER
    ]);
    ubume_json::stringify(&policy)
}

/// Whether a failed request is tried again, and after how long. `retry` counts from 1; `random`
/// is in 0..1.
pub fn retry_delay(code: &str, retry: u32, random: f64) -> Option<Duration> {
    if !(1..=MAX_RETRIES).contains(&retry) || !RETRYABLE.contains(&code) {
        return None;
    }
    let exponential = (INITIAL_DELAY_MS * f64::from(1u32 << (retry - 1))).min(MAX_DELAY_MS);
    let millis = (exponential * (1.0 - JITTER + 2.0 * JITTER * random)).min(MAX_DELAY_MS);
    Some(Duration::from_secs_f64(millis / 1000.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delay_follows_the_random_number_from_a_tenth_below_to_a_tenth_above() {
        let millis = |retry, random| {
            let delay = retry_delay("SERVER", retry, random).unwrap();
            (delay.as_secs_f64() * 1_000_000.0).round() / 1000.0
        };
        assert_eq!(millis(1, 0.0), 450.0);
        assert_eq!(millis(1, 0.5), 500.0);
        assert_eq!(millis(1, 1.0 - f64::EPSILON), 550.0);
        assert_eq!(millis(2, 0.0), 900.0);
        assert_eq!(millis(2, 1.0 - f64::EPSILON), 1100.0);
    }

    #[test]
    fn only_two_retries_of_the_listed_codes_are_made() {
        for code in RETRYABLE {
            assert!(retry_delay(code, 1, 0.5).is_some(), "{code}");
            assert!(retry_delay(code, 2, 0.5).is_some(), "{code}");
            assert!(retry_delay(code, 3, 0.5).is_none(), "{code}");
            assert!(retry_delay(code, 0, 0.5).is_none(), "{code}");
        }
        for code in [
            "TIMEOUT",
            "AUTH",
            "INVALID_REQUEST",
            "LOCAL_PROTOCOL",
            "QUOTA",
        ] {
            assert!(retry_delay(code, 1, 0.5).is_none(), "{code}");
        }
    }
}
