//! The short usage label printed beside the start-up logo: how full the context window is
//! when the model's window is known, otherwise the first allowance of the provider's usage
//! snapshot for the active scope, otherwise "Usage unavailable".
//!
//! Read-only presentation of data the session and the usage service already hold.

use ubume_core::provider_runtime::context_metadata::ModelSpec;
use ubume_core::usage::types::UsageStatus;
use ubume_core::usage::usage_service::{UsageOrigin, UsageViewState};
use ubume_text::js;

use crate::chrome::composer::composer_model::get_token_bar_display;

/// The usage label for the start-up header.
///
/// `tokens_used` is the estimated size of the conversation; `spec` the active model's context
/// window; `usage` the usage service's view, used only when it describes `scope_key`, its
/// snapshot belongs to `provider_id` and it is not stale.
pub fn startup_header_usage(
    tokens_used: f64,
    spec: &ModelSpec,
    usage: &UsageViewState,
    scope_key: &str,
    provider_id: &str,
) -> String {
    let context = get_token_bar_display(tokens_used, spec);
    if let (Some(percentage), ModelSpec::Verified(verified)) = (context.percentage, spec)
        && verified.context_window > 0
        && tokens_used.is_finite()
        && tokens_used >= 0.0
    {
        return format!(
            "Context: ~{}% used (estimate)",
            js::number_to_string(percentage)
        );
    }
    let snapshot = usage.snapshot.as_ref().filter(|snapshot| {
        usage.scope_key == scope_key
            && snapshot.scope_key == scope_key
            && snapshot.provider_id == provider_id
    });
    if let Some(snapshot) = snapshot
        && usage.origin != Some(UsageOrigin::Stale)
        && matches!(
            snapshot.status,
            UsageStatus::Available | UsageStatus::Partial
        )
        && let Some(limit) = snapshot.limits.iter().find(|limit| {
            limit.used_percent.is_some_and(f64::is_finite)
                || limit.remaining_percent.is_some_and(f64::is_finite)
        })
    {
        // `usedPercent ?? 100 - remainingPercent`: a recorded used share wins even when it is
        // not a finite number, and then nothing is shown.
        let used = match (limit.used_percent, limit.remaining_percent) {
            (Some(used), _) => used,
            (None, Some(remaining)) => 100.0 - remaining,
            (None, None) => f64::NAN,
        };
        if (0.0..=100.0).contains(&used) {
            let cached = if usage.origin == Some(UsageOrigin::Cached) {
                " (cached)"
            } else {
                ""
            };
            return format!(
                "{}: {}% used{cached}",
                limit.label,
                js::number_to_string(js::round(used))
            );
        }
    }
    "Usage unavailable".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::provider_runtime::context_metadata::{
        PendingModelSpec, PendingModelSpecStatus, VerifiedModelSpec, VerifiedModelSpecStatus,
    };

    fn unknown() -> ModelSpec {
        ModelSpec::Pending(PendingModelSpec {
            status: PendingModelSpecStatus::Unknown,
            context_window: (),
            max_output_tokens: (),
            source_url: String::new(),
            verified_at: (),
            error: None,
        })
    }

    fn known() -> ModelSpec {
        ModelSpec::Verified(VerifiedModelSpec {
            status: VerifiedModelSpecStatus::Verified,
            context_window: 10_000,
            max_output_tokens: 1000,
            source_url: String::new(),
            verified_at: 0.0,
            is_estimated: None,
        })
    }

    fn empty() -> UsageViewState {
        UsageViewState {
            scope_key: "a".into(),
            snapshot: None,
            origin: Some(UsageOrigin::Cached),
            in_flight: false,
            last_error: None,
            next_refresh_at: 0.0,
        }
    }

    #[test]
    fn usage_labels_estimated_context_explicitly_updates_from_current_data_and_needs_no_adapter() {
        assert_eq!(
            startup_header_usage(2400.0, &known(), &empty(), "a", "google"),
            "Context: ~24% used (estimate)"
        );
        assert_eq!(
            startup_header_usage(5000.0, &known(), &empty(), "a", "google"),
            "Context: ~50% used (estimate)"
        );
        assert_eq!(
            startup_header_usage(2400.0, &unknown(), &empty(), "a", "google"),
            "Usage unavailable"
        );
    }

    #[test]
    fn cached_provider_allowance_is_scoped_truthful_and_never_substitutes_stale_data() {
        let snapshot = serde_json::from_value(serde_json::json!({
            "scopeKey": "a",
            "providerId": "google",
            "providerLabel": "Google",
            "billingMode": "subscription",
            "status": "available",
            "freshness": "observed",
            "source": "cached fixture",
            "limits": [{ "id": "window", "label": "5-hour allowance", "unit": "percent", "remainingPercent": 75 }],
            "facts": [],
        }))
        .expect("a valid snapshot");
        let view = UsageViewState {
            snapshot: Some(snapshot),
            ..empty()
        };
        assert_eq!(
            startup_header_usage(0.0, &unknown(), &view, "a", "google"),
            "5-hour allowance: 25% used (cached)"
        );
        assert_eq!(
            startup_header_usage(0.0, &unknown(), &view, "b", "google"),
            "Usage unavailable"
        );
        assert_eq!(
            startup_header_usage(0.0, &unknown(), &view, "a", "openai"),
            "Usage unavailable"
        );
        let stale = UsageViewState {
            origin: Some(UsageOrigin::Stale),
            ..view.clone()
        };
        assert_eq!(
            startup_header_usage(0.0, &unknown(), &stale, "a", "google"),
            "Usage unavailable"
        );
        assert_eq!(
            startup_header_usage(100.0, &known(), &view, "a", "google"),
            "Context: ~1% used (estimate)"
        );
    }
}
