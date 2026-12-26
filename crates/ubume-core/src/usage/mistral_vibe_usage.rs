//! Usage for Mistral Vibe. Vibe (checked against vibe 2.26.0) offers no usage, budget, quota
//! or rate-limit interface: its tool and app server only read plan details through a
//! session-scoped `/api/vibe/whoami` call, and `vibe -p` would forward a slash command to the
//! model. So the snapshot states the limitation instead of starting a Vibe session or a model
//! request.

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::usage::types::{
    ProviderUsageSnapshot, UsageBillingMode, UsageFact, UsageFreshness, UsageLink,
    UsageRequestContext, UsageStatus,
};
use crate::usage::usage_service::UsageAdapter;

/// The snapshot shown for Mistral Vibe at time `now`.
pub fn build_mistral_vibe_usage_snapshot(
    context: &UsageRequestContext,
    now: Millis,
) -> ProviderUsageSnapshot {
    let fact = |id: &str, label: &str| UsageFact {
        id: id.to_string(),
        label: label.to_string(),
        value: "Unavailable".to_string(),
        tone: None,
    };
    ProviderUsageSnapshot {
        provider_id: "mistral".to_string(),
        provider_label: "Mistral Vibe".to_string(),
        scope_key: context.scope_key.clone(),
        account: None,
        billing_mode: UsageBillingMode::Unknown,
        status: UsageStatus::Unsupported,
        retrieved_at: Some(now),
        freshness: UsageFreshness::Live,
        source: "Mistral Vibe CLI (no usage interface)".to_string(),
        limits: Vec::new(),
        facts: vec![
            fact("mistral.vibe_budget", "Vibe subscription budget"),
            fact("mistral.api_limits", "API rate limits"),
        ],
        message: Some(
            "Mistral Vibe does not expose subscription usage, monthly budgets or API rate limits to other programs. Limits still apply; check them in the Mistral console."
                .to_string(),
        ),
        description: None,
        links: Some(vec![UsageLink {
            label: "Console".to_string(),
            url: "https://console.mistral.ai".to_string(),
        }]),
    }
}

/// Reports that Mistral Vibe exposes no usage. Passive: it contacts nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct MistralVibeUsageAdapter;

impl UsageAdapter for MistralVibeUsageAdapter {
    fn id(&self) -> &str {
        "mistral-vibe"
    }

    fn passive(&self) -> bool {
        true
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        _cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        Ok(build_mistral_vibe_usage_snapshot(context, clock.now_ms()))
    }
}
