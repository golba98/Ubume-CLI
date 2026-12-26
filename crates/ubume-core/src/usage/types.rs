//! Usage and quota snapshots, as the usage service gathers them and the usage panel shows them.
//!
//! A quota value the source did not report is absent, never zero. Whether data is fresh
//! describes its source, separately from whether the service answered from its cache.

use serde::{Deserialize, Serialize};

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::provider_launcher::types::{LocalBackendId, ProviderWorkspaceOverride};
use crate::provider_runtime::context_metadata::ContextConfidence;
use crate::provider_runtime::types::ProviderRoute;

crate::string_enum! {
    /// How one attempt to read usage ended. `Unsupported` means the provider offers no way
    /// for a program to read usage; it never means "unlimited".
    pub enum UsageStatus {
        Available = "available",
        Partial = "partial",
        Unsupported = "unsupported",
        AuthenticationRequired = "authentication_required",
        TemporarilyUnavailable = "temporarily_unavailable",
    }
}

crate::string_enum! {
    /// How the account pays for what it uses.
    pub enum UsageBillingMode {
        Subscription = "subscription",
        Api = "api",
        Local = "local",
        Unknown = "unknown",
    }
}

crate::string_enum! {
    /// What a limit's amounts are counted in.
    pub enum UsageUnit {
        Percent = "percent",
        Tokens = "tokens",
        Requests = "requests",
    }
}

crate::string_enum! {
    /// Whether an allowance can still be drawn on.
    pub enum UsageLimitState {
        Ok = "ok",
        Exhausted = "exhausted",
        Disabled = "disabled",
    }
}

/// One allowance window or quota bucket. Every number is optional: an absent one was not
/// reported by the source, and a percentage exists only when the source reported it or a
/// confirmed total.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimit {
    pub id: String,
    pub label: String,
    /// Groups buckets that share a scope, such as a model family or a metered limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The length of the allowance window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<f64>,
    pub unit: UsageUnit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    /// When the allowance is restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Millis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<UsageLimitState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

crate::string_enum! {
    /// How a fact is emphasized.
    pub enum UsageFactTone {
        Muted = "muted",
        Warning = "warning",
        Error = "error",
        Success = "success",
    }
}

/// A fact that is not a quota, such as a credit balance, an add-on's state or a context size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageFact {
    pub id: String,
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<UsageFactTone>,
}

/// A page where the user can read more about their usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLink {
    pub label: String,
    pub url: String,
}

/// The account a usage snapshot belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
}

crate::string_enum! {
    /// Whether usage data was asked for just now or seen in earlier traffic.
    pub enum UsageFreshness {
        Live = "live",
        Observed = "observed",
    }
}

/// What is known about one provider's usage at one moment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageSnapshot {
    pub provider_id: String,
    pub provider_label: String,
    /// Identifies the provider, backend and connection the snapshot belongs to.
    pub scope_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<UsageAccount>,
    pub billing_mode: UsageBillingMode,
    pub status: UsageStatus,
    /// When the data was asked for, or when it was seen if it was captured from earlier
    /// traffic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieved_at: Option<Millis>,
    /// `Observed` data was captured from earlier traffic and not asked for now.
    pub freshness: UsageFreshness,
    /// The interface that produced the data, in words, such as "codex app-server".
    pub source: String,
    pub limits: Vec<UsageLimit>,
    pub facts: Vec<UsageFact>,
    /// Status or action text, shown before the limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Background from the provider, shown after the limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<UsageLink>>,
}

/// What the app itself knows about the local route. Gathering it uses no network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalUsageFacts {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
    /// Whether the model runs on this machine.
    pub is_local_inference: bool,
    /// The context window in tokens; `None` when it is not known.
    pub context_window: Option<u64>,
    pub context_confidence: Option<ContextConfidence>,
}

/// What a usage reader is given: the route to report on and where it applies. The
/// cancellation signal and the clock are passed separately.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRequestContext {
    pub route: ProviderRoute,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_config: Option<ProviderWorkspaceOverride>,
    pub workspace_root: String,
    /// Identifies the provider, backend and connection; answers are remembered per key.
    pub scope_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_facts: Option<LocalUsageFacts>,
    /// True when the saved Google record still has to be moved to the Antigravity tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_migration_required: Option<bool>,
}

/// Reads one provider's usage. Implementations block until they have an answer; the caller
/// chooses the thread.
pub trait UsageAdapter: Send + Sync {
    /// A short stable name, used as the source of a failure and in diagnostics.
    fn id(&self) -> &str;

    /// True when the adapter only reads data the app already holds. Such adapters make no
    /// provider request, so the refresh cooldown does not apply to them.
    fn passive(&self) -> bool {
        false
    }

    /// Reads usage for `context`. `cancel` is set when the caller that started the request
    /// gives up; `clock` is the service's clock. An `Err` carries the message to show.
    fn fetch(
        &self,
        context: &UsageRequestContext,
        cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String>;
}
