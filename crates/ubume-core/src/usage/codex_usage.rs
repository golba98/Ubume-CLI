//! Usage for OpenAI through Codex: `account/read` and `account/rateLimits/read` over a short
//! Codex app-server session. Windows, metered buckets, credits, and API-key and signed-out
//! accounts are told apart; an API key's billing is never read as a plan allowance.

use ubume_json::{Object, Value, json};

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::codex::codex_app_server_client::{CodexAppServerSessionOptions, with_codex_app_server};
use crate::executables::codex_executable::resolve_codex_executable;
use crate::executables::executable_resolver::CachedExecutableOptions;
use crate::host::Host;
use crate::process::process_validation::RealFiles;
use crate::provider_runtime::claude_permissions::js_string;
use crate::time::Zone;
use crate::usage::normalize::{
    clean_provider_str, clean_provider_text, complete_percent_pair, derive_limit_state,
    format_plan_name, normalize_percent, parse_reset_time, window_label,
};
use crate::usage::types::{
    ProviderUsageSnapshot, UsageAccount, UsageAdapter, UsageBillingMode, UsageFact, UsageFreshness,
    UsageLimit, UsageLink, UsageRequestContext, UsageStatus, UsageUnit,
};

/// How long the whole app-server session may take.
const CODEX_USAGE_TIMEOUT_MS: f64 = 15_000.0;
/// The source named in every Codex snapshot.
const CODEX_USAGE_SOURCE: &str = "codex app-server (account/read, account/rateLimits/read)";
/// The label of the ChatGPT usage page.
pub const CODEX_USAGE_LINK_LABEL: &str = "Usage";
/// The ChatGPT usage page.
pub const CODEX_USAGE_LINK_URL: &str = "https://chatgpt.com/settings/usage";

/// The link every Codex snapshot offers, to the ChatGPT usage page.
pub fn codex_usage_link() -> UsageLink {
    UsageLink {
        label: CODEX_USAGE_LINK_LABEL.to_string(),
        url: CODEX_USAGE_LINK_URL.to_string(),
    }
}

/// The account Codex is signed in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexAccount {
    /// A ChatGPT subscription.
    Chatgpt {
        /// The account's email address, cleaned for display.
        email: Option<String>,
        /// The plan, title-cased, such as "Plus".
        plan: Option<String>,
    },
    /// An OpenAI API key.
    ApiKey,
    /// A sign-in method this version does not know, by the name Codex gives it.
    Other { kind: String },
    /// Nobody is signed in; `requires_auth` is whether Codex says it needs a sign-in.
    None { requires_auth: bool },
}

/// Reads an `account/read` result as a subscription, an API key, another sign-in method or no
/// account.
pub fn parse_codex_account(result: &Value) -> CodexAccount {
    let Some(result) = result.as_object() else {
        return CodexAccount::None {
            requires_auth: false,
        };
    };
    let Some(account) = result.get("account").and_then(Value::as_object) else {
        return CodexAccount::None {
            requires_auth: result.get("requiresOpenaiAuth") == Some(&Value::Bool(true)),
        };
    };
    match account.get("type").and_then(Value::as_str) {
        Some("chatgpt") => CodexAccount::Chatgpt {
            email: clean_provider_text(account.get("email"), 120),
            plan: format_plan_name(account.get("planType")),
        },
        Some("apiKey") => CodexAccount::ApiKey,
        _ => CodexAccount::Other {
            kind: clean_provider_text(account.get("type"), 40)
                .unwrap_or_else(|| "unknown".to_string()),
        },
    }
}

/// Which of a bucket's two windows a limit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Primary,
    Secondary,
}

impl Slot {
    fn key(self) -> &'static str {
        match self {
            Slot::Primary => "primary",
            Slot::Secondary => "secondary",
        }
    }
}

/// One window of a rate-limit bucket; `None` when `raw` is not an object.
fn parse_window(
    raw: Option<&Value>,
    slot: Slot,
    id: &str,
    group: Option<&str>,
    now: Millis,
    zone: Zone,
) -> Option<UsageLimit> {
    let raw = raw?.as_object()?;
    let window_minutes = raw
        .get("windowDurationMins")
        .and_then(Value::as_f64)
        .filter(|minutes| *minutes > 0.0);
    let used_percent = normalize_percent(raw.get("usedPercent"));
    let pair = complete_percent_pair(used_percent, None);
    let resets_at_value = raw.get("resetsAt");
    let mut limit = UsageLimit {
        id: format!("codex.{id}.{}", slot.key()),
        label: window_label(window_minutes).unwrap_or_else(|| {
            match slot {
                Slot::Primary => "Primary limit",
                Slot::Secondary => "Secondary limit",
            }
            .to_string()
        }),
        group: group.map(str::to_string),
        window_minutes,
        unit: UsageUnit::Percent,
        used: None,
        remaining: None,
        total: None,
        used_percent: pair.used_percent,
        remaining_percent: pair.remaining_percent,
        resets_at: parse_reset_time(resets_at_value, now, zone),
        state: None,
        note: None,
    };
    if resets_at_value.is_some_and(|value| !value.is_null()) && limit.resets_at.is_none() {
        limit.note = Some("Reset time unavailable (invalid value from Codex).".to_string());
    }
    if used_percent.is_none() {
        limit.note = Some("Usage percentage unavailable.".to_string());
    }
    limit.state = derive_limit_state(&limit);
    Some(limit)
}

/// What Codex says a reached limit means.
fn reached_type_message(kind: &str) -> Option<&'static str> {
    match kind {
        "rate_limit_reached" => Some("Codex reports this usage limit has been reached."),
        "workspace_owner_credits_depleted" | "workspace_member_credits_depleted" => {
            Some("Workspace credits are depleted.")
        }
        "workspace_owner_usage_limit_reached" | "workspace_member_usage_limit_reached" => {
            Some("The workspace usage limit has been reached.")
        }
        _ => None,
    }
}

/// What an `account/rateLimits/read` result says.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCodexRateLimits {
    /// Each bucket's primary and secondary windows, bucket by bucket.
    pub limits: Vec<UsageLimit>,
    /// The credit balance, from the first bucket that reports credits.
    pub facts: Vec<UsageFact>,
    /// The plan the first bucket names, title-cased.
    pub plan: Option<String>,
    /// Status notes, in the order they are shown.
    pub notes: Vec<String>,
}

/// Reads the rate-limit buckets, credit balance and notes of an `account/rateLimits/read`
/// result; `None` when it holds no bucket. Several buckets are kept apart, each as its own
/// group. Reset texts without an offset are read in `zone`.
pub fn parse_codex_rate_limits(
    result: &Value,
    now: Millis,
    zone: Zone,
) -> Option<ParsedCodexRateLimits> {
    let result = result.as_object()?;
    let snapshots: Vec<(String, &Object)> =
        match result.get("rateLimitsByLimitId").and_then(Value::as_object) {
            Some(by_id) => by_id
                .iter()
                .filter_map(|(id, snapshot)| Some((id.clone(), snapshot.as_object()?)))
                .collect(),
            None => match result.get("rateLimits").and_then(Value::as_object) {
                Some(snapshot) => {
                    let id = match snapshot.get("limitId") {
                        Some(id) if !id.is_null() => js_string(id),
                        _ => "codex".to_string(),
                    };
                    vec![(id, snapshot)]
                }
                None => Vec::new(),
            },
        };
    if snapshots.is_empty() {
        return None;
    }

    let multiple = snapshots.len() > 1;
    let mut parsed = ParsedCodexRateLimits {
        limits: Vec::new(),
        facts: Vec::new(),
        plan: None,
        notes: Vec::new(),
    };
    for (limit_id, snapshot) in snapshots {
        let id = clean_provider_str(&limit_id, 60).unwrap_or_else(|| "codex".to_string());
        let group = multiple.then(|| {
            clean_provider_text(snapshot.get("limitName"), 60)
                .or_else(|| clean_provider_text(snapshot.get("limitId"), 60))
                .unwrap_or_else(|| id.clone())
        });
        for slot in [Slot::Primary, Slot::Secondary] {
            let limit = parse_window(
                snapshot.get(slot.key()),
                slot,
                &id,
                group.as_deref(),
                now,
                zone,
            );
            parsed.limits.extend(limit);
        }
        if parsed.plan.is_none() {
            parsed.plan = format_plan_name(snapshot.get("planType"));
        }
        let reached = snapshot
            .get("rateLimitReachedType")
            .and_then(Value::as_str)
            .and_then(reached_type_message);
        if let Some(reached) = reached
            && !parsed.notes.iter().any(|note| note == reached)
        {
            parsed.notes.push(reached.to_string());
        }
        if snapshot.get("spendControlReached") == Some(&Value::Bool(true)) {
            parsed
                .notes
                .push("Spend control limit reached.".to_string());
        }

        if let Some(credits) = snapshot.get("credits").and_then(Value::as_object)
            && !parsed.facts.iter().any(|fact| fact.id == "codex.credits")
        {
            let balance = clean_provider_text(credits.get("balance"), 30);
            let value = if credits.get("unlimited") == Some(&Value::Bool(true)) {
                "Unlimited (reported by Codex)".to_string()
            } else if let Some(balance) = balance {
                balance
            } else if credits.get("hasCredits") == Some(&Value::Bool(false)) {
                "None".to_string()
            } else {
                "Unavailable".to_string()
            };
            parsed.facts.push(UsageFact {
                id: "codex.credits".to_string(),
                label: "Credits balance".to_string(),
                value,
                tone: None,
            });
        }
    }

    if result.get("ordinaryUsageAllowed") == Some(&Value::Bool(false)) {
        parsed.notes.insert(
            0,
            "Codex reports included usage is currently blocked for this account.".to_string(),
        );
    }
    Some(parsed)
}

/// The fields every Codex snapshot starts from: temporarily unavailable, no data.
fn base_snapshot(context: &UsageRequestContext) -> ProviderUsageSnapshot {
    ProviderUsageSnapshot {
        provider_id: "openai".to_string(),
        provider_label: "OpenAI / Codex".to_string(),
        scope_key: context.scope_key.clone(),
        account: None,
        billing_mode: UsageBillingMode::Unknown,
        status: UsageStatus::TemporarilyUnavailable,
        retrieved_at: None,
        freshness: UsageFreshness::Live,
        source: CODEX_USAGE_SOURCE.to_string(),
        limits: Vec::new(),
        facts: Vec::new(),
        message: None,
        description: None,
        links: Some(vec![codex_usage_link()]),
    }
}

/// The snapshot from an `account/read` result and the outcome of `account/rateLimits/read`
/// (its error message when it failed). API-key billing is never read as a plan allowance.
/// Reset texts without an offset are read in `zone`.
pub fn build_codex_usage_snapshot(
    context: &UsageRequestContext,
    account_result: &Value,
    rate_limits: Result<&Value, &str>,
    now: Millis,
    zone: Zone,
) -> ProviderUsageSnapshot {
    let mut snapshot = ProviderUsageSnapshot {
        retrieved_at: Some(now),
        ..base_snapshot(context)
    };
    match parse_codex_account(account_result) {
        CodexAccount::None { .. } => {
            snapshot.status = UsageStatus::AuthenticationRequired;
            snapshot.message =
                Some("Codex is not signed in. Run `codex login`, then refresh.".to_string());
            return snapshot;
        }
        CodexAccount::ApiKey => {
            snapshot.billing_mode = UsageBillingMode::Api;
            snapshot.account = Some(UsageAccount {
                auth_method: Some("API key".to_string()),
                ..UsageAccount::default()
            });
            snapshot.status = UsageStatus::Unsupported;
            snapshot.message = Some(
                "Codex is using an API key. ChatGPT plan usage windows do not apply, and Codex does not expose API billing usage."
                    .to_string(),
            );
            return snapshot;
        }
        CodexAccount::Other { kind } => {
            snapshot.account = Some(UsageAccount {
                auth_method: Some(kind),
                ..UsageAccount::default()
            });
        }
        CodexAccount::Chatgpt { email, plan } => {
            snapshot.billing_mode = UsageBillingMode::Subscription;
            snapshot.account = Some(UsageAccount {
                label: email,
                plan,
                auth_method: Some("ChatGPT".to_string()),
            });
        }
    }

    let result = match rate_limits {
        Ok(result) => result,
        Err(error) => {
            snapshot.status = UsageStatus::TemporarilyUnavailable;
            snapshot.message = Some(error.to_string());
            return snapshot;
        }
    };
    let Some(parsed) = parse_codex_rate_limits(result, now, zone) else {
        snapshot.status = UsageStatus::TemporarilyUnavailable;
        snapshot.message =
            Some("Codex returned rate-limit data in an unrecognised shape.".to_string());
        return snapshot;
    };
    if let Some(account) = snapshot.account.as_mut()
        && account.plan.as_deref().is_none_or(str::is_empty)
        && parsed.plan.is_some()
    {
        account.plan = parsed.plan.clone();
    }
    let complete = parsed
        .limits
        .iter()
        .any(|limit| limit.used_percent.is_some());
    snapshot.status = if complete {
        UsageStatus::Available
    } else {
        UsageStatus::Partial
    };
    let notes = parsed.notes.join(" ");
    snapshot.message = if !notes.is_empty() {
        Some(notes)
    } else if parsed.limits.is_empty() {
        Some("Codex reported no usage windows for this account.".to_string())
    } else {
        None
    };
    snapshot.limits = parsed.limits;
    snapshot.facts = parsed.facts;
    snapshot
}

/// Reads OpenAI usage through a short Codex app-server session that starts no thread.
#[derive(Debug, Clone)]
pub struct CodexUsageAdapter {
    /// The machine Codex runs on.
    pub host: Host,
    /// The zone reset texts without an offset are read in; [`Zone::Local`] outside tests.
    pub zone: Zone,
}

impl CodexUsageAdapter {
    /// An adapter for `host`, reading reset texts in local time.
    pub fn new(host: Host) -> CodexUsageAdapter {
        CodexUsageAdapter {
            host,
            zone: Zone::Local,
        }
    }
}

/// A one-entry object, as request parameters.
fn params(key: &str, value: bool) -> Option<Object> {
    let mut params = Object::new();
    params.insert(key.to_string(), json!(value));
    Some(params)
}

impl UsageAdapter for CodexUsageAdapter {
    fn id(&self) -> &str {
        "codex"
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        let failed = |message: String| ProviderUsageSnapshot {
            message: Some(message),
            ..base_snapshot(context)
        };
        let configured_path = context
            .provider_config
            .as_ref()
            .and_then(|config| config.codex_command_path.as_deref());
        let executable = match resolve_codex_executable(
            CachedExecutableOptions {
                configured_path,
                ..CachedExecutableOptions::default()
            },
            &self.host,
            &RealFiles,
        ) {
            Ok(executable) => executable,
            Err(error) => return Ok(failed(format!("Codex CLI not found: {error}"))),
        };
        let options = CodexAppServerSessionOptions {
            timeout_ms: CODEX_USAGE_TIMEOUT_MS,
            cwd: None,
            signal: Some(cancel.clone()),
            operation: "Codex usage check".to_string(),
        };
        let outcome = with_codex_app_server(&executable, &options, &self.host, |client| {
            let account = client.request("account/read", params("refreshToken", false))?;
            let rate_limits = client.request(
                "account/rateLimits/read",
                params("excludeResetCreditDetails", true),
            );
            Ok(build_codex_usage_snapshot(
                context,
                &account,
                rate_limits.as_ref().map_err(String::as_str),
                clock.now_ms(),
                self.zone,
            ))
        });
        Ok(outcome.unwrap_or_else(failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reached_limits_are_described_and_unknown_kinds_are_not() {
        assert_eq!(
            reached_type_message("workspace_member_credits_depleted"),
            Some("Workspace credits are depleted.")
        );
        assert_eq!(reached_type_message("constructor"), None);
        assert_eq!(reached_type_message(""), None);
    }

    #[test]
    fn request_parameters_are_one_entry_objects() {
        assert_eq!(
            ubume_json::stringify(&Value::Object(
                params("refreshToken", false).unwrap_or_default()
            )),
            r#"{"refreshToken":false}"#
        );
    }
}
