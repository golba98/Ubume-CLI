//! Usage for the direct Anthropic API route. API keys cannot query usage or spend, so the
//! snapshot is built only from rate-limit headers seen on earlier responses.

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::time::Zone;
use crate::usage::normalize::{derive_limit_state, parse_reset_text, percent_of_total};
use crate::usage::observed_rate_limits::{
    ANTHROPIC_RATE_LIMIT_KINDS, ObservedRateLimitStore, ObservedRateLimits,
};
use crate::usage::types::{
    ProviderUsageSnapshot, UsageAccount, UsageBillingMode, UsageFreshness, UsageLimit, UsageLink,
    UsageRequestContext, UsageStatus, UsageUnit,
};
use crate::usage::usage_service::UsageAdapter;

/// The label and unit shown for each rate-limit kind.
fn kind_label(kind: &str) -> (&'static str, UsageUnit) {
    match kind {
        "requests" => ("Requests per minute", UsageUnit::Requests),
        "tokens" => ("Tokens per minute", UsageUnit::Tokens),
        "input-tokens" => ("Input tokens per minute", UsageUnit::Tokens),
        _ => ("Output tokens per minute", UsageUnit::Tokens),
    }
}

/// The snapshot for the Anthropic API route from the latest observation for its scope.
/// Reset times without an offset are read in `zone`.
pub fn build_anthropic_api_usage_snapshot(
    context: &UsageRequestContext,
    observed: Option<&ObservedRateLimits>,
    zone: Zone,
) -> ProviderUsageSnapshot {
    let mut snapshot = ProviderUsageSnapshot {
        provider_id: "anthropic".to_string(),
        provider_label: "Anthropic API".to_string(),
        scope_key: context.scope_key.clone(),
        account: Some(UsageAccount {
            auth_method: Some("API key".to_string()),
            ..UsageAccount::default()
        }),
        billing_mode: UsageBillingMode::Api,
        status: UsageStatus::Unsupported,
        retrieved_at: None,
        freshness: UsageFreshness::Observed,
        source: "anthropic-ratelimit-* response headers".to_string(),
        limits: Vec::new(),
        facts: Vec::new(),
        message: None,
        description: None,
        links: Some(vec![UsageLink {
            label: "Billing".to_string(),
            url: "https://platform.claude.com/settings/billing".to_string(),
        }]),
    };
    let Some(observed) = observed else {
        snapshot.message = Some(
            "Anthropic API keys cannot query usage or billing. Rate limits appear after the next response from this route; spend is shown in the Claude Console."
                .to_string(),
        );
        return snapshot;
    };
    for kind in ANTHROPIC_RATE_LIMIT_KINDS {
        let Some(window) = observed.windows.get(kind) else {
            continue;
        };
        let (label, unit) = kind_label(kind);
        let remaining_percent = percent_of_total(window.remaining, window.limit);
        let used = match (window.limit, window.remaining) {
            (Some(limit), Some(remaining)) if remaining <= limit => Some(limit - remaining),
            _ => None,
        };
        let mut limit = UsageLimit {
            id: format!("anthropic-api.{kind}"),
            label: label.to_string(),
            group: None,
            window_minutes: None,
            unit,
            used,
            remaining: window.remaining,
            total: window.limit,
            used_percent: remaining_percent.map(|percent| 100.0 - percent),
            remaining_percent,
            resets_at: window
                .reset
                .as_deref()
                .and_then(|reset| parse_reset_text(reset, observed.observed_at, zone)),
            state: None,
            note: None,
        };
        limit.state = derive_limit_state(&limit);
        snapshot.limits.push(limit);
    }
    snapshot.status = UsageStatus::Partial;
    snapshot.retrieved_at = Some(observed.observed_at);
    snapshot.message = Some(
        "Observed from the last API response — not a live query. API keys cannot read spend; see the Claude Console."
            .to_string(),
    );
    snapshot
}

/// Reads the Anthropic API route's usage from a store of observed rate limits. Passive: it
/// never contacts Anthropic.
#[derive(Debug, Clone)]
pub struct AnthropicApiUsageAdapter {
    /// Where the API runtime records the headers it sees.
    pub observed: ObservedRateLimitStore,
    /// The zone reset times without an offset are read in; [`Zone::Local`] outside tests.
    pub zone: Zone,
}

impl AnthropicApiUsageAdapter {
    /// An adapter reading `observed`, with local time for reset times.
    pub fn new(observed: ObservedRateLimitStore) -> AnthropicApiUsageAdapter {
        AnthropicApiUsageAdapter {
            observed,
            zone: Zone::Local,
        }
    }
}

impl UsageAdapter for AnthropicApiUsageAdapter {
    fn id(&self) -> &str {
        "anthropic-api"
    }

    fn passive(&self) -> bool {
        true
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        _cancel: &CancelToken,
        _clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        let observed = self.observed.get(&context.scope_key);
        Ok(build_anthropic_api_usage_snapshot(
            context,
            observed.as_ref(),
            self.zone,
        ))
    }
}
