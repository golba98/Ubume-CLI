//! Usage for Google through the Antigravity tool: `agy -p /usage` and `agy -p /credits` in
//! print mode, read as JSON, with one quota bucket per model group and window. A reply that
//! ran a model turn instead of answering the command is refused, so a prompt can never be
//! taken for usage data.

use std::sync::LazyLock;

use ubume_json::{Object, Value};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::executables::executable_resolver::{
    AgyResolveOptions, build_spawn_spec, resolve_agy_executable,
};
use crate::host::Host;
use crate::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers, RunningCommand, run_command,
};
use crate::process::process_validation::RealFiles;
use crate::provider_launcher::provider_identity::LEGACY_GOOGLE_MESSAGE;
use crate::provider_runtime::failures::pattern::JsRegex;
use crate::time::Zone;
use crate::usage::normalize::{
    clean_provider_str, clean_provider_text, complete_percent_pair, derive_limit_state,
    parse_reset_time, percent_from_fraction,
};
use crate::usage::types::{
    ProviderUsageSnapshot, UsageAccount, UsageAdapter, UsageBillingMode, UsageFact, UsageFactTone,
    UsageFreshness, UsageLimit, UsageLink, UsageRequestContext, UsageStatus, UsageUnit,
};

/// How long each print-mode command may run.
const AGY_USAGE_TIMEOUT_MS: f64 = 20_000.0;
/// The source named in every Antigravity snapshot.
const AGY_USAGE_SOURCE: &str = "Antigravity CLI print-mode /usage and /credits";

/// Text that means the tool is not signed in.
static AUTH_PATTERN: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"auth|sign[ -]?in|log[ -]?in|unauthori[sz]ed|401|credential",
        true,
    )
});
/// What the tool says for an account that has no quota summary.
static NO_QUOTA_PATTERN: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new("no quota summary is available", true));

/// The length of a named quota window, in minutes.
fn window_minutes(window: &str) -> Option<f64> {
    match window {
        "5h" => Some(300.0),
        "weekly" => Some(10080.0),
        "daily" => Some(1440.0),
        _ => None,
    }
}

/// The body of a print-mode reply to a slash command the tool answered itself.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyCommandBody {
    /// The command's name, such as `usage`.
    pub name: String,
    /// What the command reported.
    pub data: Object,
}

/// Reads the JSON reply `agy -p /<expected_name> --output-format json` printed. A reply that
/// ran a model turn, failed, or answered another command is refused with the message to show.
pub fn parse_agy_command_output(
    stdout: &str,
    expected_name: &str,
) -> Result<AgyCommandBody, String> {
    let Ok(parsed) = ubume_json::parse(js::trim(stdout)) else {
        return Err("Antigravity CLI returned non-JSON output.".to_string());
    };
    let Value::Object(parsed) = parsed else {
        return Err("Antigravity CLI returned an invalid reply.".to_string());
    };
    if parsed
        .get("num_turns")
        .and_then(Value::as_f64)
        .is_some_and(|turns| turns > 0.0)
    {
        return Err("Antigravity CLI treated the usage command as a prompt.".to_string());
    }
    let status = parsed.get("status");
    if status.and_then(Value::as_str) != Some("SUCCESS") {
        let detail = match parsed.get("response") {
            Some(response) if !response.is_null() => Some(response),
            _ => parsed.get("error"),
        };
        let status_label = clean_provider_text(status, 80).unwrap_or_else(|| "error".to_string());
        return Err(clean_provider_text(detail, 200)
            .unwrap_or_else(|| format!("Antigravity CLI reported {status_label}.")));
    }
    let command = parsed.get("command").and_then(Value::as_object);
    let data = command
        .filter(|command| command.get("name").and_then(Value::as_str) == Some(expected_name))
        .and_then(|command| command.get("data"))
        .and_then(Value::as_object);
    match data {
        Some(data) => Ok(AgyCommandBody {
            name: expected_name.to_string(),
            data: data.clone(),
        }),
        None => Err(format!(
            "Antigravity CLI did not return /{expected_name} data."
        )),
    }
}

/// `name` without a trailing "remaining" that follows whitespace, in any ASCII case: the tool
/// calls a bucket "Weekly Limit Remaining", and the panel says what is used and left itself.
fn strip_remaining(name: &str) -> String {
    const WORD: &str = "remaining";
    if let Some(start) = name.len().checked_sub(WORD.len())
        && name.is_char_boundary(start)
    {
        let (head, tail) = name.split_at(start);
        if tail.eq_ignore_ascii_case(WORD) {
            let kept = head.trim_end_matches(js::is_whitespace);
            if kept.len() < head.len() {
                return kept.to_string();
            }
        }
    }
    name.to_string()
}

/// One usage limit per bucket of each model group in a `/usage` reply. Values the tool did not
/// report stay unknown; nothing is totalled or guessed. Reset texts without an offset are read
/// in `zone`.
pub fn parse_agy_usage_data(data: &Object, now: Millis, zone: Zone) -> Vec<UsageLimit> {
    let mut limits = Vec::new();
    let groups = data.get("groups").and_then(Value::as_array);
    for (group_index, group) in groups.into_iter().flatten().enumerate() {
        let Some(group) = group.as_object() else {
            continue;
        };
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let group_name = clean_provider_text(group.get("name"), 60)
            .unwrap_or_else(|| format!("Group {}", group_index + 1));
        for (bucket_index, bucket) in buckets.iter().enumerate() {
            let Some(bucket) = bucket.as_object() else {
                continue;
            };
            let bucket_id = clean_provider_text(bucket.get("id"), 60)
                .unwrap_or_else(|| format!("{group_index}.{bucket_index}"));
            let window = bucket.get("window").and_then(Value::as_str);
            let remaining_percent = percent_from_fraction(bucket.get("remaining_fraction"));
            let name =
                clean_provider_text(bucket.get("name"), 60).unwrap_or_else(|| "Quota".to_string());
            let pair = complete_percent_pair(None, remaining_percent);
            let mut limit = UsageLimit {
                id: format!("agy.{bucket_id}"),
                label: strip_remaining(&name),
                group: Some(group_name.clone()),
                window_minutes: window.and_then(window_minutes),
                unit: UsageUnit::Percent,
                used: None,
                remaining: None,
                total: None,
                used_percent: pair.used_percent,
                remaining_percent: pair.remaining_percent,
                resets_at: parse_reset_time(bucket.get("reset_time"), now, zone),
                state: None,
                note: None,
            };
            if remaining_percent.is_none() {
                limit.note = Some(
                    clean_provider_text(bucket.get("description"), 160)
                        .unwrap_or_else(|| "Quota unavailable.".to_string()),
                );
            }
            limit.state = derive_limit_state(&limit);
            limits.push(limit);
        }
    }
    limits
}

/// What a `/credits` reply gives the snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgyCredits {
    /// The credits left; absent when the tool reported no usable number. Zero is a real value.
    pub fact: Option<UsageFact>,
    /// Where to buy more, when the tool gave an `https` address.
    pub link: Option<UsageLink>,
}

/// The longest upgrade address accepted, in UTF-16 units.
const MAX_UPGRADE_URI_LENGTH: usize = 2048;

/// The normalized upgrade address when `raw` is a visible-ASCII `https` address without
/// credentials and within the length limit.
fn safe_upgrade_uri(raw: &str) -> Option<String> {
    if raw.is_empty() || js::utf16_len(raw) > MAX_UPGRADE_URI_LENGTH {
        return None;
    }
    if !raw.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url.to_string())
}

/// Reads a `/credits` reply: the credits left as a fact, without mistaking zero for missing
/// data, and the upgrade page when it is an `https` link.
pub fn parse_agy_credits_data(data: &Object) -> AgyCredits {
    let link = data
        .get("upgrade_uri")
        .and_then(Value::as_str)
        .and_then(safe_upgrade_uri)
        .map(|url| UsageLink {
            label: "G1 credits".to_string(),
            url,
        });
    let credits = data
        .get("remaining_credits")
        .and_then(Value::as_f64)
        .filter(|credits| credits.is_finite() && *credits >= 0.0);
    AgyCredits {
        fact: credits.map(|credits| UsageFact {
            id: "agy.credits".to_string(),
            label: "G1 credits remaining".to_string(),
            value: js::to_locale_string_en_us(credits),
            tone: None,
        }),
        link,
    }
}

/// Why the `/usage` command gave no data, and how the snapshot reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyUsageFailure {
    /// The message to show.
    pub error: String,
    /// The snapshot's status.
    pub status: UsageStatus,
}

/// The snapshot from the `/usage` outcome and, when it was asked for, the `/credits` outcome
/// (its error message when it failed). A failed credits read keeps the quota data and makes
/// the snapshot partial; a failed usage read reports its own status. Reset texts without an
/// offset are read in `zone`.
pub fn build_antigravity_usage_snapshot(
    context: &UsageRequestContext,
    usage: Result<&Object, &AgyUsageFailure>,
    credits: Option<Result<&Object, &str>>,
    now: Millis,
    zone: Zone,
) -> ProviderUsageSnapshot {
    let mut snapshot = ProviderUsageSnapshot {
        provider_id: "google".to_string(),
        provider_label: "Google (Antigravity)".to_string(),
        scope_key: context.scope_key.clone(),
        account: Some(UsageAccount {
            auth_method: Some("Antigravity CLI sign-in".to_string()),
            ..UsageAccount::default()
        }),
        billing_mode: UsageBillingMode::Subscription,
        status: UsageStatus::TemporarilyUnavailable,
        retrieved_at: Some(now),
        freshness: UsageFreshness::Live,
        source: AGY_USAGE_SOURCE.to_string(),
        limits: Vec::new(),
        facts: Vec::new(),
        message: None,
        description: None,
        links: None,
    };
    match credits {
        Some(Ok(data)) => {
            let AgyCredits { fact, link } = parse_agy_credits_data(data);
            snapshot.facts.extend(fact);
            if let Some(link) = link {
                snapshot.links = Some(vec![link]);
            }
        }
        Some(Err(_)) => snapshot.facts.push(UsageFact {
            id: "agy.credits".to_string(),
            label: "G1 credits".to_string(),
            value: "Unavailable".to_string(),
            tone: Some(UsageFactTone::Muted),
        }),
        None => {}
    }
    let data = match usage {
        Ok(data) => data,
        Err(failure) => {
            snapshot.billing_mode = UsageBillingMode::Unknown;
            snapshot.status = failure.status;
            snapshot.message = Some(if failure.status == UsageStatus::AuthenticationRequired {
                format!(
                    "Antigravity CLI is not signed in. Run `agy` to sign in, then refresh. ({})",
                    failure.error
                )
            } else {
                failure.error.clone()
            });
            return snapshot;
        }
    };
    snapshot.limits = parse_agy_usage_data(data, now, zone);
    snapshot.description = clean_provider_text(data.get("description"), 400);
    if snapshot.limits.is_empty() {
        snapshot.status = UsageStatus::Partial;
        snapshot.message = Some("Antigravity reported no quota buckets.".to_string());
        return snapshot;
    }
    let all_known = snapshot
        .limits
        .iter()
        .all(|limit| limit.remaining_percent.is_some());
    let credits_read = credits.is_none_or(|credits| credits.is_ok());
    snapshot.status = if all_known && credits_read {
        UsageStatus::Available
    } else {
        UsageStatus::Partial
    };
    snapshot
}

/// How a failed `/usage` command is reported: a missing quota summary is unsupported, a
/// sign-in problem asks for authentication, and anything else is temporary.
fn classify_failure(result: &CommandResult, parse_error: Option<&str>) -> UsageStatus {
    let text = format!("{}\n{}", result.stderr, parse_error.unwrap_or(""));
    if NO_QUOTA_PATTERN.is_match(&text) {
        UsageStatus::Unsupported
    } else if AUTH_PATTERN.is_match(&text) {
        UsageStatus::AuthenticationRequired
    } else {
        UsageStatus::TemporarilyUnavailable
    }
}

/// Starts `agy -p /<command> --output-format json` in the workspace.
fn start_agy_command(
    executable: &str,
    command: &str,
    context: &UsageRequestContext,
    cancel: &CancelToken,
    host: &Host,
) -> Result<RunningCommand, String> {
    let args = vec![
        "-p".to_string(),
        format!("/{command}"),
        "--output-format".to_string(),
        "json".to_string(),
    ];
    let spec = build_spawn_spec(executable, &args, host.platform, host)?;
    run_command(
        CommandSpec {
            executable: spec.executable,
            args: spec.args,
            cwd: context.workspace_root.clone(),
            timeout_ms: Some(AGY_USAGE_TIMEOUT_MS),
            signal: Some(cancel.clone()),
            ..CommandSpec::default()
        },
        CommandStreamHandlers::default(),
        host,
    )
}

/// Waits for a started command and reads its reply.
fn finish_agy_command(
    running: &RunningCommand,
    command: &str,
) -> (CommandResult, Result<AgyCommandBody, String>) {
    let result = running.wait();
    if result.status != CommandStatus::Completed {
        let error = result.user_message.clone();
        return (result, Err(error));
    }
    let parsed = parse_agy_command_output(&result.stdout, command);
    if let Err(error) = &parsed
        && result.exit_code != Some(0)
    {
        let error = clean_provider_str(&result.stderr, 200).unwrap_or_else(|| error.clone());
        return (result, Err(error));
    }
    (result, parsed)
}

/// Reads Google usage through the Antigravity tool. Both print-mode commands run at once.
#[derive(Debug, Clone)]
pub struct AntigravityUsageAdapter {
    /// The machine the tool runs on.
    pub host: Host,
    /// The zone reset texts without an offset are read in; [`Zone::Local`] outside tests.
    pub zone: Zone,
}

impl AntigravityUsageAdapter {
    /// An adapter for `host`, reading reset texts in local time.
    pub fn new(host: Host) -> AntigravityUsageAdapter {
        AntigravityUsageAdapter {
            host,
            zone: Zone::Local,
        }
    }
}

impl UsageAdapter for AntigravityUsageAdapter {
    fn id(&self) -> &str {
        "antigravity"
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        let failed = |error: String, status: UsageStatus| {
            build_antigravity_usage_snapshot(
                context,
                Err(&AgyUsageFailure { error, status }),
                None,
                clock.now_ms(),
                self.zone,
            )
        };
        if context.google_migration_required == Some(true) {
            return Ok(failed(
                LEGACY_GOOGLE_MESSAGE.to_string(),
                UsageStatus::Unsupported,
            ));
        }
        let configured_path = context
            .provider_config
            .as_ref()
            .and_then(|config| config.antigravity_command_path.as_deref());
        let executable = match resolve_agy_executable(
            AgyResolveOptions {
                cwd: Some(&context.workspace_root),
                configured_path,
                run_command: None,
            },
            &self.host,
            &RealFiles,
        ) {
            Ok(executable) => executable,
            Err(error) => {
                return Ok(failed(
                    format!("Antigravity CLI not found: {error}"),
                    UsageStatus::TemporarilyUnavailable,
                ));
            }
        };
        // Both are local print-mode commands; running them together halves the wait.
        let usage_run = start_agy_command(&executable, "usage", context, cancel, &self.host)?;
        let credits_run = start_agy_command(&executable, "credits", context, cancel, &self.host)?;
        let (usage_result, usage) = finish_agy_command(&usage_run, "usage");
        let (_, credits) = finish_agy_command(&credits_run, "credits");
        let usage = match usage {
            Ok(body) => body,
            Err(error) => {
                let status = classify_failure(&usage_result, Some(&error));
                return Ok(failed(error, status));
            }
        };
        let credits = credits
            .as_ref()
            .map(|body| &body.data)
            .map_err(String::as_str);
        Ok(build_antigravity_usage_snapshot(
            context,
            Ok(&usage.data),
            Some(credits),
            clock.now_ms(),
            self.zone,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_is_dropped_only_after_whitespace_and_in_any_ascii_case() {
        assert_eq!(strip_remaining("Weekly Limit Remaining"), "Weekly Limit");
        assert_eq!(strip_remaining("Quota REMAINING"), "Quota");
        assert_eq!(strip_remaining("Remaining"), "Remaining");
        assert_eq!(strip_remaining("Limit remainingx"), "Limit remainingx");
        assert_eq!(strip_remaining("Limit Remainıng"), "Limit Remainıng");
        assert_eq!(strip_remaining("👍 remaining"), "👍");
        assert_eq!(strip_remaining("é"), "é");
        assert_eq!(strip_remaining("x remaining remaining"), "x remaining");
    }

    #[test]
    fn upgrade_links_must_be_short_visible_ascii_https_without_credentials() {
        let long = format!("https://antigravity.google/{}", "a".repeat(2100));
        assert_eq!(
            safe_upgrade_uri("https://antigravity.google/g1-upgrade").as_deref(),
            Some("https://antigravity.google/g1-upgrade")
        );
        assert_eq!(safe_upgrade_uri("HTTPS://X").as_deref(), Some("https://x/"));
        assert_eq!(safe_upgrade_uri("https://x/👍"), None);
        for refused in [
            "",
            "https://",
            "https://a b",
            "https://a\u{a0}b",
            " https://x",
            "javascript:alert(1)",
            "http://x/",
            "https://user:pass@antigravity.google/upgrade",
            "https://user@antigravity.google/upgrade",
            "https://x/\u{202e}",
            "https://x/\u{1b}[31m",
            long.as_str(),
        ] {
            assert_eq!(safe_upgrade_uri(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn failures_are_classified_by_what_the_tool_said() {
        let result = |stderr: &str| CommandResult {
            stderr: stderr.to_string(),
            ..CommandResult::completed()
        };
        assert_eq!(
            classify_failure(
                &result("retrieving quota summary: no quota summary is available"),
                None
            ),
            UsageStatus::Unsupported
        );
        assert_eq!(
            classify_failure(&result("Error: please Sign-In"), None),
            UsageStatus::AuthenticationRequired
        );
        assert_eq!(
            classify_failure(&result(""), Some("HTTP 401")),
            UsageStatus::AuthenticationRequired
        );
        // The long s folds to "s" only under Unicode rules, which the reference's pattern
        // does not use.
        assert_eq!(
            classify_failure(&result("ſign in"), None),
            UsageStatus::TemporarilyUnavailable
        );
        assert_eq!(
            classify_failure(&result("credits service unavailable"), None),
            UsageStatus::TemporarilyUnavailable
        );
    }
}
