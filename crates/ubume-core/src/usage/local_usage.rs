//! Usage for Local routes: the model, the context window (a percentage only when its size is
//! verified or configured), the token counts the harness reported, and whether an account
//! quota applies at all. Inference on this machine has no quota; a remote endpoint is never
//! treated as unlimited.

use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::Clock;
use crate::provider_launcher::types::{LocalBackendId, ProviderId};
use crate::provider_runtime::context_metadata::ContextConfidence;
use crate::usage::local_usage_tracker::{LocalUsageRecord, LocalUsageTracker};
use crate::usage::normalize::percent_of_total;
use crate::usage::types::{
    ProviderUsageSnapshot, UsageBillingMode, UsageFact, UsageFactTone, UsageFreshness, UsageLimit,
    UsageRequestContext, UsageStatus, UsageUnit,
};
use crate::usage::usage_service::UsageAdapter;

fn backend_label(backend: LocalBackendId) -> &'static str {
    match backend {
        LocalBackendId::LmStudio => "LM Studio",
        LocalBackendId::Unsloth => "Unsloth Studio",
    }
}

fn format_count(value: f64) -> String {
    js::to_locale_string_en_us(value)
}

fn fact(id: &str, label: &str, value: String, tone: Option<UsageFactTone>) -> UsageFact {
    UsageFact {
        id: id.to_string(),
        label: label.to_string(),
        value,
        tone,
    }
}

/// The snapshot for a Local route from the app's own observations: `record` is what the
/// conversation has used in this scope so far.
pub fn build_local_usage_snapshot(
    context: &UsageRequestContext,
    record: Option<&LocalUsageRecord>,
) -> ProviderUsageSnapshot {
    let facts = context.local_facts.as_ref();
    let provider_id = context.route.provider_id;
    let provider_label = if provider_id == ProviderId::Local {
        let backend = facts
            .and_then(|facts| facts.local_backend)
            .or(context.route.local_backend)
            .unwrap_or(LocalBackendId::LmStudio);
        format!("Local · {}", backend_label(backend))
    } else {
        format!("Local ({})", provider_id.id())
    };
    let is_local = facts.is_some_and(|facts| facts.is_local_inference);
    let model = facts.map_or_else(
        || context.route.model_id.clone(),
        |facts| facts.model_id.clone(),
    );
    let mut fact_rows = vec![
        fact("local.model", "Model", model, None),
        if is_local {
            fact(
                "local.quota",
                "Account quota",
                "N/A — local inference".to_string(),
                Some(UsageFactTone::Muted),
            )
        } else {
            fact(
                "local.quota",
                "Account quota",
                "Unavailable — remote endpoint; Ubume cannot read its billing".to_string(),
                Some(UsageFactTone::Warning),
            )
        },
    ];
    let mut limits = Vec::new();
    let window = facts
        .and_then(|facts| facts.context_window)
        .map(|window| window as f64);
    let trusted_window = window.filter(|window| {
        *window > 0.0
            && matches!(
                facts.and_then(|facts| facts.context_confidence),
                Some(ContextConfidence::Verified | ContextConfidence::Configured)
            )
    });
    // A window of zero counts as no window, as it is falsy in the reference.
    let known_window = window.filter(|window| *window != 0.0);
    let last = record.and_then(|record| record.last);

    if let (Some(record), Some(last)) = (record, last) {
        let used_percent = trusted_window.and_then(|window| {
            percent_of_total(Some(last.context_tokens.min(window)), Some(window))
        });
        limits.push(UsageLimit {
            id: "local.context".to_string(),
            label: "Context window (last request)".to_string(),
            group: None,
            window_minutes: None,
            unit: UsageUnit::Tokens,
            used: Some(last.context_tokens),
            remaining: None,
            total: trusted_window,
            used_percent,
            remaining_percent: used_percent.map(|percent| 100.0 - percent),
            resets_at: None,
            state: None,
            note: match (trusted_window, known_window) {
                (Some(_), _) => None,
                (None, Some(window)) => Some(format!(
                    "Context size {} is an estimate; no percentage shown.",
                    format_count(window)
                )),
                (None, None) => Some("Context size unknown.".to_string()),
            },
        });
        fact_rows.push(fact(
            "local.last",
            "Last request",
            format!(
                "{} in · {} out",
                format_count(last.input_tokens),
                format_count(last.output_tokens)
            ),
            None,
        ));
        fact_rows.push(fact(
            "local.totals",
            "This conversation",
            format!(
                "{} in · {} out · {} request{}",
                format_count(record.total_input_tokens),
                format_count(record.total_output_tokens),
                js::number_to_string(record.request_count),
                if record.request_count == 1.0 { "" } else { "s" }
            ),
            None,
        ));
    } else {
        fact_rows.push(fact(
            "local.context",
            "Context window",
            match known_window {
                Some(window) => format!(
                    "{} tokens{}",
                    format_count(window),
                    if trusted_window.is_some() {
                        ""
                    } else {
                        " (estimated)"
                    }
                ),
                None => "Unknown".to_string(),
            },
            None,
        ));
        fact_rows.push(fact(
            "local.totals",
            "Token usage",
            "No Local requests in this conversation yet".to_string(),
            Some(UsageFactTone::Muted),
        ));
    }

    ProviderUsageSnapshot {
        provider_id: provider_id.id().to_string(),
        provider_label,
        scope_key: context.scope_key.clone(),
        account: None,
        billing_mode: if is_local {
            UsageBillingMode::Local
        } else {
            UsageBillingMode::Unknown
        },
        status: if is_local {
            UsageStatus::Available
        } else {
            UsageStatus::Partial
        },
        retrieved_at: last.map(|last| last.at),
        freshness: UsageFreshness::Observed,
        source: "Ubume Local runtime (harness token counts)".to_string(),
        limits,
        facts: fact_rows,
        message: (!is_local).then(|| {
            "This Local route points at a non-loopback endpoint that may be metered; check its provider for usage."
                .to_string()
        }),
        description: None,
        links: None,
    }
}

/// Reads a Local route's usage from the conversation's token counts. Passive: it contacts
/// nothing.
#[derive(Debug, Clone)]
pub struct LocalUsageAdapter {
    /// Where the run loop records the harness token counts.
    pub tracker: LocalUsageTracker,
}

impl LocalUsageAdapter {
    /// An adapter reading `tracker`.
    pub fn new(tracker: LocalUsageTracker) -> LocalUsageAdapter {
        LocalUsageAdapter { tracker }
    }
}

impl UsageAdapter for LocalUsageAdapter {
    fn id(&self) -> &str {
        "local"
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
        let record = self.tracker.get(&context.scope_key);
        Ok(build_local_usage_snapshot(context, record.as_ref()))
    }
}
