//! Usage for Anthropic through Claude Code: `claude auth status`, then the experimental
//! `get_usage` control request sent to a Claude Code host that has no tools, no MCP servers
//! and no hooks, keeps no session, and is never sent a user message.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use ubume_json::{Value, json};
use ubume_text::js;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::executables::executable_resolver::{
    CachedExecutableOptions, build_claude_spawn_spec, resolve_claude_executable,
};
use crate::host::Host;
use crate::process::command_runner::{
    CommandSpec, CommandStatus, CommandStreamHandlers, StdinHandle, run_command,
};
use crate::process::output_capture::OutputCapture;
use crate::process::process_validation::RealFiles;
use crate::provider_runtime::failures::pattern::JsRegex;
use crate::time::Zone;
use crate::usage::normalize::{
    clean_provider_str, clean_provider_text, complete_percent_pair, derive_limit_state,
    format_plan_str, normalize_percent, parse_reset_time,
};
use crate::usage::types::{
    ProviderUsageSnapshot, UsageAccount, UsageAdapter, UsageBillingMode, UsageFact, UsageFactTone,
    UsageFreshness, UsageLimit, UsageLink, UsageRequestContext, UsageStatus, UsageUnit,
};

/// How long the usage host may take to answer.
const CLAUDE_USAGE_TIMEOUT_MS: f64 = 15_000.0;
/// How long `claude auth status` may take.
const CLAUDE_AUTH_TIMEOUT_MS: f64 = 10_000.0;
/// The source named in every Claude Code snapshot.
const CLAUDE_USAGE_SOURCE: &str = "Claude Code SDK control request get_usage (experimental)";
/// The label of the Claude usage page.
pub const CLAUDE_USAGE_LINK_LABEL: &str = "Usage";
/// The Claude usage page.
pub const CLAUDE_USAGE_LINK_URL: &str = "https://claude.ai/settings/usage";

/// The link every Claude Code snapshot offers, to the Claude usage page.
pub fn claude_usage_link() -> UsageLink {
    UsageLink {
        label: CLAUDE_USAGE_LINK_LABEL.to_string(),
        url: CLAUDE_USAGE_LINK_URL.to_string(),
    }
}

/// The arguments that start Claude Code as an SDK host that never receives a user message: no
/// tools, no MCP servers, no hooks and no saved session. Only control requests are sent.
pub const CLAUDE_USAGE_ARGS: [&str; 12] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
    "--strict-mcp-config",
    "--tools",
    "",
    "--settings",
    r#"{"disableAllHooks":true}"#,
];

/// The windows Claude Code reports, in the order they are shown: key, label and length in
/// minutes.
const CLAUDE_WINDOWS: [(&str, &str, f64); 5] = [
    ("five_hour", "Session limit (5-hour)", 300.0),
    ("seven_day", "Weekly limit (all models)", 10080.0),
    ("seven_day_opus", "Weekly limit (Opus)", 10080.0),
    ("seven_day_sonnet", "Weekly limit (Sonnet)", 10080.0),
    ("seven_day_oauth_apps", "Weekly limit (OAuth apps)", 10080.0),
];

/// An error from a usage request that means this Claude Code version cannot answer it.
static UNSUPPORTED_PATTERN: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new("not supported|unknown|unrecognized|invalid.*subtype", true));

/// Who `claude auth status` says is signed in. Raw credentials are never kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeAuthIdentity {
    /// Whether Claude Code reports a signed-in account.
    pub logged_in: bool,
    /// How the account signs in, such as `claude.ai`.
    pub auth_method: Option<String>,
    /// The account's email address, cleaned for display.
    pub email: Option<String>,
    /// The plan, such as `max`.
    pub subscription_type: Option<String>,
}

/// Reads the JSON `claude auth status` prints; `None` when it is not a JSON object.
pub fn parse_claude_auth_identity(stdout: &str) -> Option<ClaudeAuthIdentity> {
    let parsed = ubume_json::parse(js::trim(stdout)).ok()?;
    let parsed = parsed.as_object()?;
    Some(ClaudeAuthIdentity {
        logged_in: parsed.get("loggedIn") == Some(&Value::Bool(true)),
        auth_method: clean_provider_text(parsed.get("authMethod"), 40),
        email: clean_provider_text(parsed.get("email"), 120),
        subscription_type: clean_provider_text(parsed.get("subscriptionType"), 40),
    })
}

/// JavaScript truthiness of an optional JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// One window of a `get_usage` reply; `None` when `raw` is not an object.
fn parse_window(
    raw: Option<&Value>,
    id: &str,
    label: String,
    minutes: f64,
    now: Millis,
    zone: Zone,
    group: Option<&str>,
) -> Option<UsageLimit> {
    let raw = raw?.as_object()?;
    let used_percent = normalize_percent(raw.get("utilization"));
    let pair = complete_percent_pair(used_percent, None);
    let mut limit = UsageLimit {
        id: format!("claude.{id}"),
        label,
        group: group.map(str::to_string),
        window_minutes: Some(minutes),
        unit: UsageUnit::Percent,
        used: None,
        remaining: None,
        total: None,
        used_percent: pair.used_percent,
        remaining_percent: pair.remaining_percent,
        resets_at: parse_reset_time(raw.get("resets_at"), now, zone),
        state: None,
        note: None,
    };
    if used_percent.is_none() {
        limit.note = Some("Utilisation unavailable.".to_string());
    } else if truthy(raw.get("resets_at")) && limit.resets_at.is_none() {
        limit.note = Some("Reset time unavailable.".to_string());
    }
    limit.state = derive_limit_state(&limit);
    Some(limit)
}

/// What a `get_usage` reply says.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedClaudeUsage {
    /// The plan, as Claude Code names it.
    pub subscription_type: Option<String>,
    /// Whether plan limits apply to this login.
    pub rate_limits_available: bool,
    /// The recognised windows, then the model-specific ones.
    pub limits: Vec<UsageLimit>,
    /// Whether extra usage is on, when the reply says.
    pub facts: Vec<UsageFact>,
    /// True when `rate_limits` was there but held no window this version recognises.
    pub shape_drift: bool,
}

/// Reads the documented fields of a `get_usage` reply, ignoring unknown keys; `None` when the
/// reply does not have the documented shape. Reset texts without an offset are read in
/// `zone`.
pub fn parse_claude_get_usage(
    response: &Value,
    now: Millis,
    zone: Zone,
) -> Option<ParsedClaudeUsage> {
    let response = response.as_object()?;
    let rate_limits_available = response.get("rate_limits_available")?.as_bool()?;
    let mut parsed = ParsedClaudeUsage {
        subscription_type: clean_provider_text(response.get("subscription_type"), 40),
        rate_limits_available,
        limits: Vec::new(),
        facts: Vec::new(),
        shape_drift: false,
    };
    let Some(rate_limits) = response.get("rate_limits").and_then(Value::as_object) else {
        return Some(parsed);
    };

    for (key, label, minutes) in CLAUDE_WINDOWS {
        let limit = parse_window(
            rate_limits.get(key),
            key,
            label.to_string(),
            minutes,
            now,
            zone,
            None,
        );
        parsed.limits.extend(limit);
    }
    if let Some(entries) = rate_limits.get("model_scoped").and_then(Value::as_array) {
        for (index, entry) in entries.iter().enumerate() {
            if !entry.is_object() {
                continue;
            }
            let name = clean_provider_text(entry.get("display_name"), 40)
                .unwrap_or_else(|| format!("Model bucket {}", index + 1));
            let limit = parse_window(
                Some(entry),
                &format!("model_scoped.{index}"),
                format!("Weekly limit ({name})"),
                10080.0,
                now,
                zone,
                Some("Model-specific limits"),
            );
            parsed.limits.extend(limit);
        }
    }

    if let Some(extra) = rate_limits.get("extra_usage").and_then(Value::as_object)
        && let Some(enabled) = extra.get("is_enabled").and_then(Value::as_bool)
    {
        let utilization = normalize_percent(extra.get("utilization"));
        let value = match (enabled, utilization) {
            (true, Some(utilization)) => format!(
                "On · {}% of monthly limit used",
                js::number_to_string(js::round(utilization))
            ),
            (true, None) => "On".to_string(),
            (false, _) => "Off".to_string(),
        };
        parsed.facts.push(UsageFact {
            id: "claude.extra_usage".to_string(),
            label: "Extra usage".to_string(),
            value,
            tone: (!enabled).then_some(UsageFactTone::Muted),
        });
    }
    parsed.shape_drift = parsed.limits.is_empty();
    Some(parsed)
}

/// Why a usage request gave no reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeUsageFailure {
    /// The message to show.
    pub error: String,
    /// True when this Claude Code version cannot answer usage requests at all.
    pub unsupported: bool,
}

/// What a usage request gave: the `get_usage` reply (`null` when the success carried none),
/// or why there is none.
pub type ClaudeUsageOutcome = Result<Value, ClaudeUsageFailure>;

/// The snapshot from what `claude auth status` said (`None` when it could not be read) and
/// the usage request's outcome. Unsupported and temporary failures stay apart. Reset texts
/// without an offset are read in `zone`.
pub fn build_claude_usage_snapshot(
    context: &UsageRequestContext,
    identity: Option<&ClaudeAuthIdentity>,
    usage: &ClaudeUsageOutcome,
    now: Millis,
    zone: Zone,
) -> ProviderUsageSnapshot {
    let mut snapshot = ProviderUsageSnapshot {
        provider_id: "anthropic".to_string(),
        provider_label: "Claude Code".to_string(),
        scope_key: context.scope_key.clone(),
        account: None,
        billing_mode: UsageBillingMode::Unknown,
        status: UsageStatus::TemporarilyUnavailable,
        retrieved_at: Some(now),
        freshness: UsageFreshness::Live,
        source: CLAUDE_USAGE_SOURCE.to_string(),
        limits: Vec::new(),
        facts: Vec::new(),
        message: None,
        description: None,
        links: Some(vec![claude_usage_link()]),
    };
    if let Some(identity) = identity {
        if !identity.logged_in {
            snapshot.status = UsageStatus::AuthenticationRequired;
            snapshot.message = Some(
                "Claude Code is not signed in. Run `claude auth login`, then refresh.".to_string(),
            );
            return snapshot;
        }
        snapshot.account = Some(UsageAccount {
            label: identity.email.clone(),
            plan: identity
                .subscription_type
                .as_deref()
                .and_then(format_plan_str),
            auth_method: identity.auth_method.clone(),
        });
    }
    let response = match usage {
        Ok(response) => response,
        Err(failure) => {
            snapshot.status = if failure.unsupported {
                UsageStatus::Unsupported
            } else {
                UsageStatus::TemporarilyUnavailable
            };
            snapshot.message = Some(failure.error.clone());
            return snapshot;
        }
    };
    let Some(parsed) = parse_claude_get_usage(response, now, zone) else {
        snapshot.status = UsageStatus::TemporarilyUnavailable;
        snapshot.message = Some(
            "Claude Code returned usage data in an unrecognised shape (get_usage is experimental and may have changed)."
                .to_string(),
        );
        return snapshot;
    };
    if let Some(subscription_type) = &parsed.subscription_type {
        let account = snapshot.account.get_or_insert_with(UsageAccount::default);
        account.plan = format_plan_str(subscription_type);
    }
    if !parsed.rate_limits_available {
        snapshot.billing_mode = if parsed.subscription_type.is_some() {
            UsageBillingMode::Subscription
        } else {
            UsageBillingMode::Api
        };
        snapshot.status = UsageStatus::Unsupported;
        snapshot.facts = parsed.facts;
        snapshot.message = Some(
            "Plan usage limits do not apply to this Claude Code login (API key, Bedrock, Vertex or a token without the profile scope)."
                .to_string(),
        );
        snapshot.links = Some(vec![UsageLink {
            label: "Billing".to_string(),
            url: "https://platform.claude.com/settings/billing".to_string(),
        }]);
        return snapshot;
    }
    snapshot.billing_mode = UsageBillingMode::Subscription;
    if parsed.shape_drift {
        snapshot.status = if parsed.facts.is_empty() {
            UsageStatus::TemporarilyUnavailable
        } else {
            UsageStatus::Partial
        };
        snapshot.facts = parsed.facts;
        snapshot.message = Some(
            "Claude Code reported plan limits without any recognised usage window (get_usage is experimental and may have changed)."
                .to_string(),
        );
        return snapshot;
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
    snapshot.limits = parsed.limits;
    snapshot.facts = parsed.facts;
    snapshot
}

/// How a usage request runs.
#[derive(Debug, Clone, Default)]
pub struct ClaudeUsageRequestOptions {
    /// The folder Claude Code runs in.
    pub cwd: String,
    /// Ends the request early when cancelled.
    pub signal: Option<CancelToken>,
    /// How long Claude Code may take to answer; 15 seconds when absent.
    pub timeout_ms: Option<f64>,
}

/// One control request as a stream-json line.
fn control_line(request_id: &str, request: Value) -> String {
    let message =
        json!({ "type": "control_request", "request_id": request_id, "request": request });
    format!("{}\n", ubume_json::stringify(&message))
}

/// The exchange with the usage host, as its standard output arrives.
#[derive(Default)]
struct Exchange {
    buffer: String,
    outcome: Option<ClaudeUsageOutcome>,
    /// The host's standard input; output that arrives before it is known waits in `pending`.
    stdin: Option<StdinHandle>,
    pending: Vec<String>,
}

impl Exchange {
    fn on_stdout(&mut self, chunk: &str) {
        self.buffer.push_str(chunk);
        let Some(last_newline) = self.buffer.rfind('\n') else {
            return;
        };
        let complete = self.buffer[..last_newline].to_string();
        self.buffer.drain(..=last_newline);
        for raw in complete.split('\n') {
            self.on_line(raw);
        }
    }

    fn on_line(&mut self, raw: &str) {
        let Ok(Value::Object(message)) = ubume_json::parse(raw) else {
            return;
        };
        if message.get("type").and_then(Value::as_str) != Some("control_response") {
            return;
        }
        let Some(response) = message.get("response").and_then(Value::as_object) else {
            return;
        };
        let success = response.get("subtype").and_then(Value::as_str) == Some("success");
        let error = || {
            clean_provider_text(response.get("error"), 200)
                .unwrap_or_else(|| "unknown error".to_string())
        };
        match response.get("request_id").and_then(Value::as_str) {
            Some("ubume-init") => {
                if success {
                    let request = json!({ "subtype": "get_usage", "skip_behaviors": true });
                    if let Some(stdin) = &self.stdin {
                        stdin.write(&control_line("ubume-usage", request));
                    }
                } else {
                    self.outcome = Some(Err(ClaudeUsageFailure {
                        error: format!("Claude Code initialize failed: {}", error()),
                        unsupported: false,
                    }));
                    self.end_stdin();
                }
            }
            Some("ubume-usage") => {
                self.outcome = Some(if success {
                    Ok(response.get("response").cloned().unwrap_or(Value::Null))
                } else {
                    let error = error();
                    let unsupported = UNSUPPORTED_PATTERN.is_match(&error);
                    Err(ClaudeUsageFailure {
                        error: if unsupported {
                            format!(
                                "This Claude Code version does not support usage requests ({error})."
                            )
                        } else {
                            format!("Claude Code usage request failed: {error}")
                        },
                        unsupported,
                    })
                });
                self.end_stdin();
            }
            _ => {}
        }
    }

    fn end_stdin(&self) {
        if let Some(stdin) = &self.stdin {
            stdin.end();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends `initialize`, then `get_usage`, over Claude Code's stream-json control protocol and
/// returns the outcome. Fails only when Claude Code cannot be started at all (its path or
/// arguments are refused).
pub fn request_claude_get_usage(
    executable: &str,
    options: &ClaudeUsageRequestOptions,
    host: &Host,
) -> Result<ClaudeUsageOutcome, String> {
    let args: Vec<String> = CLAUDE_USAGE_ARGS
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    let spec = build_claude_spawn_spec(executable, &args, host)?;
    let exchange = Arc::new(Mutex::new(Exchange::default()));
    let output = Arc::clone(&exchange);
    let on_stdout = Box::new(move |chunk: &str| {
        let mut exchange = lock(&output);
        if exchange.stdin.is_none() {
            exchange.pending.push(chunk.to_string());
            return;
        }
        exchange.on_stdout(chunk);
    });
    let running = run_command(
        CommandSpec {
            executable: spec.executable,
            args: spec.args,
            cwd: options.cwd.clone(),
            timeout_ms: Some(options.timeout_ms.unwrap_or(CLAUDE_USAGE_TIMEOUT_MS)),
            signal: options.signal.clone(),
            stdin_data: Some(control_line(
                "ubume-init",
                json!({ "subtype": "initialize" }),
            )),
            keep_stdin_open: true,
            // The control protocol is read from the stream; only a short stderr is reported.
            capture: OutputCapture::Bounded {
                max_chars: 64.0 * 1024.0,
            },
            ..CommandSpec::default()
        },
        CommandStreamHandlers {
            on_stdout: Some(on_stdout),
            ..CommandStreamHandlers::default()
        },
        host,
    )?;
    {
        let mut exchange = lock(&exchange);
        exchange.stdin = Some(running.stdin());
        for chunk in std::mem::take(&mut exchange.pending) {
            exchange.on_stdout(&chunk);
        }
    }
    let result = running.wait();
    if let Some(outcome) = lock(&exchange).outcome.take() {
        return Ok(outcome);
    }
    let failure = |error: String| {
        Ok(Err(ClaudeUsageFailure {
            error,
            unsupported: false,
        }))
    };
    match result.status {
        CommandStatus::Canceled => failure("Usage check canceled.".to_string()),
        CommandStatus::Timeout => {
            failure("Claude Code did not answer the usage request in time.".to_string())
        }
        CommandStatus::SpawnError => failure(result.user_message),
        CommandStatus::Completed | CommandStatus::Failed => {
            failure(match clean_provider_str(&result.stderr, 200) {
                Some(stderr) => format!("Claude Code exited before reporting usage: {stderr}"),
                None => format!(
                    "Claude Code exited before reporting usage (exit {}).",
                    result
                        .exit_code
                        .map_or_else(|| "unknown".to_string(), |code| code.to_string())
                ),
            })
        }
    }
}

/// Runs `claude auth status`. `None` when it could not be read; a signed-out Claude Code exits
/// with 1 and still prints JSON, and exit 1 without JSON also means signed out.
fn read_claude_identity(
    executable: &str,
    cwd: &str,
    signal: &CancelToken,
    host: &Host,
) -> Result<Option<ClaudeAuthIdentity>, String> {
    let args = vec!["auth".to_string(), "status".to_string()];
    let spec = build_claude_spawn_spec(executable, &args, host)?;
    let result = run_command(
        CommandSpec {
            executable: spec.executable,
            args: spec.args,
            cwd: cwd.to_string(),
            timeout_ms: Some(CLAUDE_AUTH_TIMEOUT_MS),
            signal: Some(signal.clone()),
            ..CommandSpec::default()
        },
        CommandStreamHandlers::default(),
        host,
    )?
    .wait();
    if !matches!(
        result.status,
        CommandStatus::Completed | CommandStatus::Failed
    ) {
        return Ok(None);
    }
    Ok(parse_claude_auth_identity(&result.stdout).or_else(|| {
        (result.exit_code == Some(1)).then(|| ClaudeAuthIdentity {
            logged_in: false,
            ..ClaudeAuthIdentity::default()
        })
    }))
}

/// Reads Anthropic usage through Claude Code. A signed-out Claude Code is reported without
/// starting a usage host.
#[derive(Debug, Clone)]
pub struct ClaudeCodeUsageAdapter {
    /// The machine Claude Code runs on.
    pub host: Host,
    /// The zone reset texts without an offset are read in; [`Zone::Local`] outside tests.
    pub zone: Zone,
}

impl ClaudeCodeUsageAdapter {
    /// An adapter for `host`, reading reset texts in local time.
    pub fn new(host: Host) -> ClaudeCodeUsageAdapter {
        ClaudeCodeUsageAdapter {
            host,
            zone: Zone::Local,
        }
    }
}

impl UsageAdapter for ClaudeCodeUsageAdapter {
    fn id(&self) -> &str {
        "claude-code"
    }

    fn fetch(
        &self,
        context: &UsageRequestContext,
        cancel: &CancelToken,
        clock: &dyn Clock,
    ) -> Result<ProviderUsageSnapshot, String> {
        let build = |identity: Option<&ClaudeAuthIdentity>, usage: &ClaudeUsageOutcome| {
            build_claude_usage_snapshot(context, identity, usage, clock.now_ms(), self.zone)
        };
        let configured_path = context
            .provider_config
            .as_ref()
            .and_then(|config| config.claude_command_path.as_deref());
        let executable = match resolve_claude_executable(
            CachedExecutableOptions {
                cwd: Some(&context.workspace_root),
                configured_path,
                run_command: None,
            },
            &self.host,
            &RealFiles,
        ) {
            Ok(executable) => executable,
            Err(error) => {
                return Ok(build(
                    None,
                    &Err(ClaudeUsageFailure {
                        error: format!("Claude Code CLI not found: {error}"),
                        unsupported: false,
                    }),
                ));
            }
        };
        let identity =
            read_claude_identity(&executable, &context.workspace_root, cancel, &self.host)?;
        if let Some(identity) = identity.as_ref().filter(|identity| !identity.logged_in) {
            return Ok(build(
                Some(identity),
                &Err(ClaudeUsageFailure {
                    error: "Not signed in.".to_string(),
                    unsupported: false,
                }),
            ));
        }
        let usage = request_claude_get_usage(
            &executable,
            &ClaudeUsageRequestOptions {
                cwd: context.workspace_root.clone(),
                signal: Some(cancel.clone()),
                timeout_ms: None,
            },
            &self.host,
        )?;
        Ok(build(identity.as_ref(), &usage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_errors_are_recognised_as_the_reference_recognises_them() {
        for error in [
            "get_usage is not supported in this context",
            "Unknown control request",
            "unknown error",
            "UNRECOGNIZED subtype",
            "invalid request subtype",
            "Invalid control_request subtype: get_usage",
        ] {
            assert!(UNSUPPORTED_PATTERN.is_match(error), "{error}");
        }
        for error in [
            "usage endpoint returned 429",
            "un\u{212a}nown",
            "rate limited",
            "subtype invalid",
        ] {
            assert!(!UNSUPPORTED_PATTERN.is_match(error), "{error}");
        }
    }

    #[test]
    fn control_requests_are_written_as_the_reference_writes_them() {
        assert_eq!(
            control_line("ubume-init", json!({ "subtype": "initialize" })),
            "{\"type\":\"control_request\",\"request_id\":\"ubume-init\",\"request\":{\"subtype\":\"initialize\"}}\n"
        );
        assert_eq!(
            control_line(
                "ubume-usage",
                json!({ "subtype": "get_usage", "skip_behaviors": true })
            ),
            "{\"type\":\"control_request\",\"request_id\":\"ubume-usage\",\"request\":{\"subtype\":\"get_usage\",\"skip_behaviors\":true}}\n"
        );
    }

    #[test]
    fn javascript_truthiness_decides_whether_a_reset_was_given() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&json!(null))));
        assert!(!truthy(Some(&json!(""))));
        assert!(!truthy(Some(&json!(0))));
        assert!(!truthy(Some(&json!(false))));
        assert!(truthy(Some(&json!("soon"))));
        assert!(truthy(Some(&json!(1))));
        assert!(truthy(Some(&json!([]))));
        assert!(truthy(Some(&json!({}))));
    }
}
