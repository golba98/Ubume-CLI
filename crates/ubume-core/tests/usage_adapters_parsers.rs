//! Replays the goldens of the usage readers' pure parts, dumped from the reference by
//! `parity/core/usage_adapters_parsers.ts`, and ports the pure cases of
//! `antigravityUsage.test.ts`, `claudeCodeUsage.test.ts` and `codexUsage.test.ts`.

use serde::Deserialize;
use ubume_core::Millis;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::time::{Zone, parse_iso};
use ubume_core::usage::antigravity_usage::{
    AgyCredits, AgyUsageFailure, build_antigravity_usage_snapshot, parse_agy_command_output,
    parse_agy_credits_data, parse_agy_usage_data,
};
use ubume_core::usage::claude_code_usage::{
    CLAUDE_USAGE_ARGS, ClaudeAuthIdentity, ClaudeUsageFailure, ClaudeUsageOutcome,
    ParsedClaudeUsage, build_claude_usage_snapshot, claude_usage_link, parse_claude_auth_identity,
    parse_claude_get_usage,
};
use ubume_core::usage::codex_usage::{
    CodexAccount, ParsedCodexRateLimits, build_codex_usage_snapshot, codex_usage_link,
    parse_codex_account, parse_codex_rate_limits,
};
use ubume_core::usage::registry::{UnsupportedUsageAdapter, build_unsupported_usage_snapshot};
use ubume_core::usage::types::{
    UsageAdapter, UsageBillingMode, UsageFact, UsageFactTone, UsageLimitState, UsageLink,
    UsageRequestContext, UsageStatus,
};
use ubume_core::{CancelToken, ManualClock};
use ubume_json::{Number, Object, Value, json, to_value};
use ubume_testkit::{Report, load_golden};

/// `value` with every number as a double, so integers and doubles compare by value.
fn canon(value: Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.into_iter().map(canon).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, canon(value)))
                .collect(),
        ),
        other => other,
    }
}

fn value_of<T: serde::Serialize>(value: &T) -> Value {
    canon(to_value(value).expect("serializable"))
}

/// An `unknown` input as the parity script wrote it: `{}` for undefined, `{ v }` otherwise.
fn unknown(wrapper: &Value) -> Value {
    wrapper.get("v").cloned().unwrap_or(Value::Null)
}

fn zone(offset_minutes: i32) -> Zone {
    Zone::fixed_minutes(offset_minutes)
}

fn context(
    provider_id: ProviderId,
    backend_kind: ProviderBackendKind,
    scope_key: &str,
) -> UsageRequestContext {
    UsageRequestContext {
        route: ProviderRoute {
            provider_id,
            model_id: "m".into(),
            backend_kind,
            reasoning: None,
            local_backend: None,
        },
        provider_config: None,
        workspace_root: "/tmp".into(),
        scope_key: scope_key.into(),
        local_facts: None,
        google_migration_required: None,
    }
}

fn google(scope_key: &str) -> UsageRequestContext {
    context(
        ProviderId::Google,
        ProviderBackendKind::AntigravityCliAuth,
        scope_key,
    )
}

fn anthropic(scope_key: &str) -> UsageRequestContext {
    context(
        ProviderId::Anthropic,
        ProviderBackendKind::ClaudeCodeAuth,
        scope_key,
    )
}

fn openai(scope_key: &str) -> UsageRequestContext {
    context(
        ProviderId::Openai,
        ProviderBackendKind::CodexCliAuth,
        scope_key,
    )
}

// ── Antigravity ──────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyGolden {
    offset_minutes: i32,
    command_cases: Vec<Value>,
    usage_cases: Vec<Value>,
    credit_cases: Vec<Value>,
    snapshot_cases: Vec<Value>,
}

fn credits_value(credits: &AgyCredits) -> Value {
    let mut out = Object::new();
    if let Some(fact) = &credits.fact {
        out.insert("fact".into(), value_of(fact));
    }
    if let Some(link) = &credits.link {
        out.insert("link".into(), value_of(link));
    }
    Value::Object(out)
}

fn status_of(text: &str) -> UsageStatus {
    ubume_json::from_str(&format!("\"{text}\"")).expect("a usage status")
}

#[test]
fn antigravity_parsers_match_the_reference() {
    let golden: AgyGolden = load_golden("core", "usage_adapters_antigravity.json");
    let zone = zone(golden.offset_minutes);
    let mut report = Report::default();

    for case in &golden.command_cases {
        let stdout = case["stdout"].as_str().unwrap();
        let expected = case["expectedName"].as_str().unwrap();
        let got = match parse_agy_command_output(stdout, expected) {
            Ok(body) => json!({ "ok": true, "body": { "name": body.name, "data": body.data } }),
            Err(error) => json!({ "ok": false, "error": error }),
        };
        report.check(
            || format!("command {stdout:?} for /{expected}"),
            canon(got),
            canon(case["result"].clone()),
        );
    }

    for case in &golden.usage_cases {
        let data = case["data"].as_object().unwrap();
        let now = case["now"].as_f64().unwrap();
        report.check(
            || format!("usage data {data:?} at {now}"),
            value_of(&parse_agy_usage_data(data, now, zone)),
            canon(case["limits"].clone()),
        );
    }

    for case in &golden.credit_cases {
        let data = case["data"].as_object().unwrap();
        report.check(
            || format!("credits {data:?}"),
            credits_value(&parse_agy_credits_data(data)),
            canon(case["result"].clone()),
        );
    }

    for case in &golden.snapshot_cases {
        let now = case["now"].as_f64().unwrap();
        let context = google(case["scopeKey"].as_str().unwrap());
        let usage = &case["usage"];
        let failure = (usage["ok"] == json!(false)).then(|| AgyUsageFailure {
            error: usage["error"].as_str().unwrap().to_string(),
            status: status_of(usage["status"].as_str().unwrap()),
        });
        let usage_input = match &failure {
            Some(failure) => Err(failure),
            None => Ok(usage["data"].as_object().unwrap()),
        };
        let credits = &case["credits"];
        let credits_input = if credits.is_null() {
            None
        } else if credits["ok"] == json!(true) {
            Some(Ok(credits["data"].as_object().unwrap()))
        } else {
            Some(Err(credits["error"].as_str().unwrap()))
        };
        let snapshot =
            build_antigravity_usage_snapshot(&context, usage_input, credits_input, now, zone);
        report.check(
            || format!("snapshot from {usage} and {credits}"),
            value_of(&snapshot),
            canon(case["snapshot"].clone()),
        );
    }
    report.finish("antigravity usage parsers");
}

// ── Claude Code ──────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeGolden {
    offset_minutes: i32,
    constants: Value,
    identity_cases: Vec<Value>,
    usage_cases: Vec<Value>,
    snapshot_cases: Vec<Value>,
}

fn identity_value(identity: &ClaudeAuthIdentity) -> Value {
    let mut out = Object::new();
    out.insert("loggedIn".into(), json!(identity.logged_in));
    for (key, value) in [
        ("authMethod", &identity.auth_method),
        ("email", &identity.email),
        ("subscriptionType", &identity.subscription_type),
    ] {
        if let Some(value) = value {
            out.insert(key.into(), json!(value));
        }
    }
    Value::Object(out)
}

fn identity_from(value: &Value) -> Option<ClaudeAuthIdentity> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_string);
    Some(ClaudeAuthIdentity {
        logged_in: record["loggedIn"].as_bool().unwrap(),
        auth_method: text("authMethod"),
        email: text("email"),
        subscription_type: text("subscriptionType"),
    })
}

fn parsed_claude_value(parsed: &ParsedClaudeUsage) -> Value {
    let mut out = Object::new();
    if let Some(subscription) = &parsed.subscription_type {
        out.insert("subscriptionType".into(), json!(subscription));
    }
    out.insert(
        "rateLimitsAvailable".into(),
        json!(parsed.rate_limits_available),
    );
    out.insert("limits".into(), value_of(&parsed.limits));
    out.insert("facts".into(), value_of(&parsed.facts));
    out.insert("shapeDrift".into(), json!(parsed.shape_drift));
    Value::Object(out)
}

fn claude_outcome(usage: &Value) -> ClaudeUsageOutcome {
    if usage["ok"] == json!(true) {
        Ok(usage.get("response").cloned().unwrap_or(Value::Null))
    } else {
        Err(ClaudeUsageFailure {
            error: usage["error"].as_str().unwrap().to_string(),
            unsupported: usage.get("unsupported") == Some(&json!(true)),
        })
    }
}

#[test]
fn claude_code_parsers_match_the_reference() {
    let golden: ClaudeGolden = load_golden("core", "usage_adapters_claude.json");
    let zone = zone(golden.offset_minutes);
    let mut report = Report::default();

    report.check(
        || "CLAUDE_USAGE_ARGS".into(),
        json!(CLAUDE_USAGE_ARGS),
        golden.constants["claudeUsageArgs"].clone(),
    );
    report.check(
        || "CLAUDE_USAGE_LINK".into(),
        value_of(&claude_usage_link()),
        golden.constants["claudeUsageLink"].clone(),
    );

    for case in &golden.identity_cases {
        let stdout = case["stdout"].as_str().unwrap();
        let got = parse_claude_auth_identity(stdout)
            .map_or(Value::Null, |identity| identity_value(&identity));
        report.check(
            || format!("identity {stdout:?}"),
            got,
            case["identity"].clone(),
        );
    }

    for case in &golden.usage_cases {
        let response = unknown(&case["response"]);
        let now = case["now"].as_f64().unwrap();
        let got = parse_claude_get_usage(&response, now, zone)
            .map_or(Value::Null, |parsed| parsed_claude_value(&parsed));
        report.check(
            || format!("get_usage {response} at {now}"),
            got,
            canon(case["parsed"].clone()),
        );
    }

    for case in &golden.snapshot_cases {
        let now = case["now"].as_f64().unwrap();
        let context = anthropic(case["scopeKey"].as_str().unwrap());
        let identity = identity_from(&case["identity"]);
        let usage = claude_outcome(&case["usage"]);
        let snapshot = build_claude_usage_snapshot(&context, identity.as_ref(), &usage, now, zone);
        report.check(
            || format!("snapshot from {} and {}", case["identity"], case["usage"]),
            value_of(&snapshot),
            canon(case["snapshot"].clone()),
        );
    }
    report.finish("claude code usage parsers");
}

// ── Codex ────────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexGolden {
    offset_minutes: i32,
    constants: Value,
    account_cases: Vec<Value>,
    rate_limit_cases: Vec<Value>,
    snapshot_cases: Vec<Value>,
    unsupported_cases: Vec<Value>,
}

fn account_value(account: &CodexAccount) -> Value {
    let mut out = Object::new();
    match account {
        CodexAccount::Chatgpt { email, plan } => {
            out.insert("kind".into(), json!("chatgpt"));
            if let Some(email) = email {
                out.insert("email".into(), json!(email));
            }
            if let Some(plan) = plan {
                out.insert("plan".into(), json!(plan));
            }
        }
        CodexAccount::ApiKey => {
            out.insert("kind".into(), json!("apiKey"));
        }
        CodexAccount::Other { kind } => {
            out.insert("kind".into(), json!("other"));
            out.insert("type".into(), json!(kind));
        }
        CodexAccount::None { requires_auth } => {
            out.insert("kind".into(), json!("none"));
            out.insert("requiresAuth".into(), json!(requires_auth));
        }
    }
    Value::Object(out)
}

fn parsed_codex_value(parsed: &ParsedCodexRateLimits) -> Value {
    let mut out = Object::new();
    out.insert("limits".into(), value_of(&parsed.limits));
    out.insert("facts".into(), value_of(&parsed.facts));
    if let Some(plan) = &parsed.plan {
        out.insert("plan".into(), json!(plan));
    }
    out.insert("notes".into(), json!(parsed.notes));
    Value::Object(out)
}

#[test]
fn codex_parsers_match_the_reference() {
    let golden: CodexGolden = load_golden("core", "usage_adapters_codex.json");
    let zone = zone(golden.offset_minutes);
    let mut report = Report::default();

    report.check(
        || "CODEX_USAGE_LINK".into(),
        value_of(&codex_usage_link()),
        golden.constants["codexUsageLink"].clone(),
    );

    for case in &golden.account_cases {
        let result = unknown(&case["result"]);
        report.check(
            || format!("account {result}"),
            account_value(&parse_codex_account(&result)),
            case["account"].clone(),
        );
    }

    for case in &golden.rate_limit_cases {
        let result = unknown(&case["result"]);
        let now = case["now"].as_f64().unwrap();
        let got = parse_codex_rate_limits(&result, now, zone)
            .map_or(Value::Null, |parsed| parsed_codex_value(&parsed));
        report.check(
            || format!("rate limits {result} at {now}"),
            got,
            canon(case["parsed"].clone()),
        );
    }

    for case in &golden.snapshot_cases {
        let now = case["now"].as_f64().unwrap();
        let context = openai(case["scopeKey"].as_str().unwrap());
        let account = unknown(&case["account"]);
        let rate_limits = &case["rateLimits"];
        let result = rate_limits.get("result").cloned().unwrap_or(Value::Null);
        let input = if rate_limits["ok"] == json!(true) {
            Ok(&result)
        } else {
            Err(rate_limits["error"].as_str().unwrap())
        };
        let snapshot = build_codex_usage_snapshot(&context, &account, input, now, zone);
        report.check(
            || format!("snapshot from {account} and {rate_limits}"),
            value_of(&snapshot),
            canon(case["snapshot"].clone()),
        );
    }

    let constants = &golden.constants["unsupportedAdapter"];
    report.check(
        || "unsupported adapter".into(),
        json!({ "id": UnsupportedUsageAdapter.id(), "passive": UnsupportedUsageAdapter.passive() }),
        constants.clone(),
    );
    for case in &golden.unsupported_cases {
        let provider_id: ProviderId =
            ubume_json::from_str(&case["providerId"].to_string()).unwrap();
        let now = case["now"].as_f64().unwrap();
        let mut context = openai(case["scopeKey"].as_str().unwrap());
        context.route.provider_id = provider_id;
        let fetched = UnsupportedUsageAdapter
            .fetch(&context, &CancelToken::new(), &ManualClock::new(now))
            .unwrap();
        report.check(
            || format!("unsupported snapshot for {provider_id:?}"),
            value_of(&fetched),
            canon(case["snapshot"].clone()),
        );
        report.check(
            || format!("unsupported snapshot for {provider_id:?}, built directly"),
            value_of(&build_unsupported_usage_snapshot(&context, now)),
            canon(case["snapshot"].clone()),
        );
    }
    report.finish("codex usage parsers");
}

// ── The reference's own tests ───────────────────────────────────────────────────────────────

fn utc(text: &str) -> Millis {
    parse_iso(text, Zone::UTC).unwrap()
}

fn now() -> Millis {
    utc("2026-10-09T12:00:00Z")
}

mod antigravity_reference {
    use super::*;

    #[test]
    fn print_mode_replies_must_be_the_requested_local_command_and_must_not_run_a_turn() {
        let reply = |value: Value| ubume_json::stringify(&value);
        assert!(
            parse_agy_command_output(
                &reply(json!({ "status": "SUCCESS", "num_turns": 0, "command": { "name": "usage", "data": {} } })),
                "usage"
            )
            .is_ok()
        );
        assert_eq!(
            parse_agy_command_output(
                &reply(json!({ "status": "SUCCESS", "num_turns": 1, "response": "Sure!" })),
                "usage"
            ),
            Err("Antigravity CLI treated the usage command as a prompt.".to_string())
        );
        assert!(parse_agy_command_output("nope", "usage").is_err());
        assert!(
            parse_agy_command_output(
                &reply(json!({ "status": "SUCCESS", "num_turns": 0, "command": { "name": "help", "data": {} } })),
                "usage"
            )
            .is_err()
        );
    }

    #[test]
    fn model_groups_stay_separate_and_fractions_become_remaining_percentages() {
        let data = json!({
            "groups": [
                {
                    "name": "Gemini Models",
                    "buckets": [
                        { "id": "g-w", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.891562, "reset_time": "2026-10-16T08:03:19Z" },
                        { "id": "g-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 0, "reset_time": "2026-10-09T13:00:00Z" },
                    ],
                },
                {
                    "name": "Claude and GPT models",
                    "buckets": [{ "id": "p-w", "name": "Weekly Limit Remaining", "window": "weekly", "reset_time": "bad" }],
                },
            ],
        });
        let limits = parse_agy_usage_data(data.as_object().unwrap(), now(), Zone::UTC);
        let summary: Vec<_> = limits
            .iter()
            .map(|limit| {
                (
                    limit.group.clone().unwrap(),
                    limit.label.clone(),
                    limit.window_minutes,
                    limit.state,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "Gemini Models".into(),
                    "Weekly Limit".into(),
                    Some(10080.0),
                    Some(UsageLimitState::Ok)
                ),
                (
                    "Gemini Models".into(),
                    "Five Hour Limit".into(),
                    Some(300.0),
                    Some(UsageLimitState::Exhausted)
                ),
                (
                    "Claude and GPT models".into(),
                    "Weekly Limit".into(),
                    Some(10080.0),
                    None
                ),
            ]
        );
        assert!((limits[0].remaining_percent.unwrap() - 89.1562).abs() < 1e-9);
        assert_eq!(limits[1].used_percent, Some(100.0));
        assert_eq!(limits[2].remaining_percent, None);
        assert_eq!(limits[2].used_percent, None);
        assert_eq!(limits[2].resets_at, None);
        assert_eq!(limits[2].note.as_deref(), Some("Quota unavailable."));
    }

    #[test]
    fn credits_keep_zero_as_a_real_value_and_reject_non_https_upgrade_links() {
        let data = json!({ "remaining_credits": 0, "upgrade_uri": "https://antigravity.google/g1-upgrade" });
        assert_eq!(
            parse_agy_credits_data(data.as_object().unwrap()),
            AgyCredits {
                fact: Some(UsageFact {
                    id: "agy.credits".into(),
                    label: "G1 credits remaining".into(),
                    value: "0".into(),
                    tone: None,
                }),
                link: Some(UsageLink {
                    label: "G1 credits".into(),
                    url: "https://antigravity.google/g1-upgrade".into(),
                }),
            }
        );
        let data = json!({ "remaining_credits": "lots", "upgrade_uri": "javascript:alert(1)" });
        assert_eq!(
            parse_agy_credits_data(data.as_object().unwrap()),
            AgyCredits::default()
        );
        let ten_credits = AgyCredits {
            fact: Some(UsageFact {
                id: "agy.credits".into(),
                label: "G1 credits remaining".into(),
                value: "10".into(),
                tone: None,
            }),
            link: None,
        };
        for upgrade_uri in [
            format!("https://antigravity.google/{}", "a".repeat(2100)),
            "https://user:pass@antigravity.google/upgrade".to_string(),
        ] {
            let data = json!({ "remaining_credits": 10, "upgrade_uri": upgrade_uri });
            assert_eq!(
                parse_agy_credits_data(data.as_object().unwrap()),
                ten_credits
            );
        }
        let bad_status = parse_agy_command_output(
            &json!({ "status": "FAIL\u{1b}[31m_BAD" }).to_string(),
            "usage",
        );
        let error = bad_status.expect_err("a failed status is refused");
        assert!(!error.contains('\u{1b}'), "{error:?}");
    }
}

mod claude_reference {
    use super::*;

    /// The shape of a live `get_usage` reply from Claude Code 2.1.295; the values are made up.
    fn usage_reply(rate_limits: Value, extra: Value) -> Value {
        let mut reply = json!({
            "session": { "total_cost_usd": 0, "total_api_duration_ms": 0, "model_usage": {} },
            "subscription_type": "max",
            "rate_limits_available": !rate_limits.is_null(),
            "rate_limits": rate_limits,
            "behaviors": null,
        });
        for (key, value) in extra.as_object().unwrap() {
            reply[key] = value.clone();
        }
        reply
    }

    fn windows() -> Value {
        json!({
            "five_hour": { "utilization": 62, "resets_at": "2026-10-09T14:15:00+00:00" },
            "seven_day": { "utilization": 35, "resets_at": "2026-10-11T14:00:00+00:00" },
            "seven_day_opus": null,
            "seven_day_sonnet": { "utilization": 100, "resets_at": "2026-10-11T14:00:00+00:00" },
            "model_scoped": [{ "display_name": "Fable", "utilization": 18, "resets_at": "2026-10-12T09:00:00Z" }],
            "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 120, "utilization": 2.4 },
            "iguana_necktie": { "utilization": 0, "limit_dollars": 100 },
        })
    }

    #[test]
    fn cli_args_run_a_hook_free_tool_free_host_that_never_persists_a_session() {
        assert!(CLAUDE_USAGE_ARGS.contains(&"--no-session-persistence"));
        assert!(CLAUDE_USAGE_ARGS.contains(&"--strict-mcp-config"));
        let tools = CLAUDE_USAGE_ARGS
            .iter()
            .position(|arg| *arg == "--tools")
            .unwrap();
        assert_eq!(CLAUDE_USAGE_ARGS[tools + 1], "");
        let settings = CLAUDE_USAGE_ARGS
            .iter()
            .position(|arg| *arg == "--settings")
            .unwrap();
        assert_eq!(
            ubume_json::parse(CLAUDE_USAGE_ARGS[settings + 1]).unwrap(),
            json!({ "disableAllHooks": true })
        );
    }

    #[test]
    fn parses_documented_windows_model_specific_buckets_and_extra_usage() {
        let parsed =
            parse_claude_get_usage(&usage_reply(windows(), json!({})), now(), Zone::UTC).unwrap();
        let summary: Vec<_> = parsed
            .limits
            .iter()
            .map(|limit| {
                (
                    limit.label.as_str(),
                    limit.group.as_deref(),
                    limit.used_percent,
                    limit.state,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "Session limit (5-hour)",
                    None,
                    Some(62.0),
                    Some(UsageLimitState::Ok)
                ),
                (
                    "Weekly limit (all models)",
                    None,
                    Some(35.0),
                    Some(UsageLimitState::Ok)
                ),
                (
                    "Weekly limit (Sonnet)",
                    None,
                    Some(100.0),
                    Some(UsageLimitState::Exhausted)
                ),
                (
                    "Weekly limit (Fable)",
                    Some("Model-specific limits"),
                    Some(18.0),
                    Some(UsageLimitState::Ok)
                ),
            ]
        );
        assert_eq!(
            parsed.limits[0].resets_at,
            Some(utc("2026-10-09T14:15:00Z"))
        );
        // Currency amounts are never shown because their unit is not documented.
        assert_eq!(
            parsed.facts,
            [UsageFact {
                id: "claude.extra_usage".into(),
                label: "Extra usage".into(),
                value: "On · 2% of monthly limit used".into(),
                tone: None,
            }]
        );
        assert!(!format!("{parsed:?}").contains("iguana"));
    }

    #[test]
    fn unknown_utilisation_stays_unknown_and_invalid_resets_are_dropped() {
        let reply = usage_reply(
            json!({ "five_hour": { "utilization": null, "resets_at": "soon" } }),
            json!({}),
        );
        let parsed = parse_claude_get_usage(&reply, now(), Zone::UTC).unwrap();
        assert_eq!(parsed.limits[0].used_percent, None);
        assert_eq!(parsed.limits[0].resets_at, None);
        assert_eq!(
            parsed.limits[0].note.as_deref(),
            Some("Utilisation unavailable.")
        );
    }

    #[test]
    fn subscription_usage_is_available_and_reports_the_plan() {
        let snapshot = build_claude_usage_snapshot(
            &anthropic("anthropic|claude-code-auth||"),
            Some(&ClaudeAuthIdentity {
                logged_in: true,
                auth_method: Some("claude.ai".into()),
                email: Some("dev@example.com".into()),
                subscription_type: Some("max".into()),
            }),
            &Ok(usage_reply(windows(), json!({}))),
            now(),
            Zone::UTC,
        );
        assert_eq!(snapshot.status, UsageStatus::Available);
        assert_eq!(snapshot.billing_mode, UsageBillingMode::Subscription);
        let account = snapshot.account.unwrap();
        assert_eq!(account.label.as_deref(), Some("dev@example.com"));
        assert_eq!(account.plan.as_deref(), Some("Max"));
        assert_eq!(account.auth_method.as_deref(), Some("claude.ai"));
    }

    #[test]
    fn api_key_logins_report_plan_limits_as_not_applicable_to_that_billing_mode() {
        let snapshot = build_claude_usage_snapshot(
            &anthropic("anthropic|claude-code-auth||"),
            Some(&ClaudeAuthIdentity {
                logged_in: true,
                auth_method: Some("apiKey".into()),
                ..ClaudeAuthIdentity::default()
            }),
            &Ok(usage_reply(
                Value::Null,
                json!({ "subscription_type": null }),
            )),
            now(),
            Zone::UTC,
        );
        assert_eq!(snapshot.status, UsageStatus::Unsupported);
        assert_eq!(snapshot.billing_mode, UsageBillingMode::Api);
        assert!(snapshot.limits.is_empty());
    }

    #[test]
    fn schema_drift_degrades_instead_of_guessing() {
        let signed_in = ClaudeAuthIdentity {
            logged_in: true,
            ..ClaudeAuthIdentity::default()
        };
        let drift = build_claude_usage_snapshot(
            &anthropic(""),
            Some(&signed_in),
            &Ok(usage_reply(
                json!({ "renamed_window": { "pct": 40 } }),
                json!({}),
            )),
            now(),
            Zone::UTC,
        );
        assert_eq!(drift.status, UsageStatus::TemporarilyUnavailable);
        assert!(drift.message.unwrap().contains("experimental"));
        let unknown_shape = build_claude_usage_snapshot(
            &anthropic(""),
            Some(&signed_in),
            &Ok(json!({ "something": "else" })),
            now(),
            Zone::UTC,
        );
        assert_eq!(unknown_shape.status, UsageStatus::TemporarilyUnavailable);
    }

    #[test]
    fn signed_out_claude_code_asks_for_authentication() {
        let snapshot = build_claude_usage_snapshot(
            &anthropic(""),
            Some(&ClaudeAuthIdentity::default()),
            &Err(ClaudeUsageFailure {
                error: "x".into(),
                unsupported: false,
            }),
            now(),
            Zone::UTC,
        );
        assert_eq!(snapshot.status, UsageStatus::AuthenticationRequired);
    }

    #[test]
    fn auth_identity_parsing_tolerates_extra_fields_and_rejects_non_json() {
        let stdout = ubume_json::stringify(
            &json!({ "loggedIn": true, "authMethod": "claude.ai", "email": "a@b.c", "orgId": "x" }),
        );
        assert_eq!(
            parse_claude_auth_identity(&stdout),
            Some(ClaudeAuthIdentity {
                logged_in: true,
                auth_method: Some("claude.ai".into()),
                email: Some("a@b.c".into()),
                subscription_type: None,
            })
        );
        assert_eq!(parse_claude_auth_identity("Not logged in"), None);
    }
}

mod codex_reference {
    use super::*;

    fn in_2h() -> f64 {
        now() / 1000.0 + 2.0 * 3600.0
    }

    fn in_5d() -> f64 {
        now() / 1000.0 + 5.0 * 86400.0
    }

    /// The shape of a live `account/rateLimits/read` reply from codex-cli 0.162.0; the values
    /// are made up.
    fn rate_limit_snapshot(overrides: Value) -> Value {
        let mut snapshot = json!({
            "limitId": "codex",
            "limitName": null,
            "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": in_2h() },
            "secondary": { "usedPercent": 48, "windowDurationMins": 10080, "resetsAt": in_5d() },
            "credits": { "hasCredits": false, "unlimited": false, "balance": "0" },
            "planType": "plus",
            "rateLimitReachedType": null,
            "spendControlReached": false,
        });
        for (key, value) in overrides.as_object().unwrap() {
            snapshot[key] = value.clone();
        }
        snapshot
    }

    fn chatgpt_account() -> Value {
        json!({
            "account": { "type": "chatgpt", "email": "dev@example.com", "planType": "plus" },
            "requiresOpenaiAuth": true,
            "workspaceRouting": { "chatgptAccountId": "acct-should-not-surface" },
        })
    }

    #[test]
    fn parses_primary_and_secondary_windows_with_reset_timestamps() {
        let parsed = parse_codex_rate_limits(
            &json!({ "ordinaryUsageAllowed": true, "rateLimits": rate_limit_snapshot(json!({})), "rateLimitsByLimitId": null }),
            now(),
            Zone::UTC,
        )
        .unwrap();
        let summary: Vec<_> = parsed
            .limits
            .iter()
            .map(|limit| {
                (
                    limit.label.as_str(),
                    limit.used_percent,
                    limit.remaining_percent,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("5-hour limit", Some(12.0), Some(88.0)),
                ("Weekly limit", Some(48.0), Some(52.0)),
            ]
        );
        assert_eq!(parsed.limits[0].resets_at, Some(in_2h() * 1000.0));
        assert_eq!(parsed.plan.as_deref(), Some("Plus"));
        assert_eq!(
            parsed.facts,
            [UsageFact {
                id: "codex.credits".into(),
                label: "Credits balance".into(),
                value: "0".into(),
                tone: None,
            }]
        );
    }

    #[test]
    fn keeps_multiple_metered_buckets_separate_and_grouped() {
        let parsed = parse_codex_rate_limits(
            &json!({
                "rateLimits": rate_limit_snapshot(json!({})),
                "rateLimitsByLimitId": {
                    "codex": rate_limit_snapshot(json!({})),
                    "codex_other": rate_limit_snapshot(json!({
                        "limitId": "codex_other",
                        "limitName": "GPT-5 Pro",
                        "primary": { "usedPercent": 100, "windowDurationMins": 300, "resetsAt": in_2h() },
                        "secondary": null,
                    })),
                },
            }),
            now(),
            Zone::UTC,
        )
        .unwrap();
        let summary: Vec<_> = parsed
            .limits
            .iter()
            .map(|limit| (limit.group.as_deref(), limit.label.as_str(), limit.state))
            .collect();
        assert_eq!(
            summary,
            [
                (Some("codex"), "5-hour limit", Some(UsageLimitState::Ok)),
                (Some("codex"), "Weekly limit", Some(UsageLimitState::Ok)),
                (
                    Some("GPT-5 Pro"),
                    "5-hour limit",
                    Some(UsageLimitState::Exhausted)
                ),
            ]
        );
    }

    #[test]
    fn missing_usage_invalid_resets_and_reached_limits_are_reported_not_guessed() {
        let parsed = parse_codex_rate_limits(
            &json!({
                "ordinaryUsageAllowed": false,
                "rateLimits": rate_limit_snapshot(json!({
                    "primary": { "usedPercent": null, "windowDurationMins": 300, "resetsAt": "garbage" },
                    "secondary": null,
                    "rateLimitReachedType": "rate_limit_reached",
                    "credits": null,
                })),
            }),
            now(),
            Zone::UTC,
        )
        .unwrap();
        assert_eq!(parsed.limits.len(), 1);
        assert_eq!(parsed.limits[0].used_percent, None);
        assert_eq!(parsed.limits[0].remaining_percent, None);
        assert_eq!(parsed.limits[0].resets_at, None);
        assert!(parsed.notes.join(" ").contains("blocked"));
        assert!(parsed.notes.join(" ").contains("limit has been reached"));
        assert!(parsed.facts.is_empty());
    }

    #[test]
    fn unrecognised_rate_limit_payloads_are_rejected() {
        assert_eq!(
            parse_codex_rate_limits(&Value::Null, now(), Zone::UTC),
            None
        );
        assert_eq!(
            parse_codex_rate_limits(&json!({ "unexpected": true }), now(), Zone::UTC),
            None
        );
    }

    #[test]
    fn subscription_accounts_show_plan_and_email_but_never_workspace_routing_ids() {
        let result = json!({ "rateLimits": rate_limit_snapshot(json!({})) });
        let snapshot = build_codex_usage_snapshot(
            &openai("openai|codex-cli-auth|"),
            &chatgpt_account(),
            Ok(&result),
            now(),
            Zone::UTC,
        );
        assert_eq!(snapshot.status, UsageStatus::Available);
        assert_eq!(snapshot.billing_mode, UsageBillingMode::Subscription);
        let account = snapshot.account.clone().unwrap();
        assert_eq!(account.label.as_deref(), Some("dev@example.com"));
        assert_eq!(account.plan.as_deref(), Some("Plus"));
        assert_eq!(account.auth_method.as_deref(), Some("ChatGPT"));
        assert!(
            !ubume_json::stringify(&to_value(&snapshot).unwrap())
                .contains("acct-should-not-surface")
        );
    }

    #[test]
    fn api_key_and_signed_out_accounts_are_distinguished_from_subscription_usage() {
        let api_key = build_codex_usage_snapshot(
            &openai(""),
            &json!({ "account": { "type": "apiKey" }, "requiresOpenaiAuth": true }),
            Err("not available"),
            now(),
            Zone::UTC,
        );
        assert_eq!(api_key.status, UsageStatus::Unsupported);
        assert_eq!(api_key.billing_mode, UsageBillingMode::Api);
        assert!(api_key.limits.is_empty());
        let signed_out = build_codex_usage_snapshot(
            &openai(""),
            &json!({ "account": null, "requiresOpenaiAuth": true }),
            Err("unauthorized"),
            now(),
            Zone::UTC,
        );
        assert_eq!(signed_out.status, UsageStatus::AuthenticationRequired);
    }

    #[test]
    fn a_failed_rate_limit_read_keeps_the_account_but_reports_the_failure() {
        let snapshot = build_codex_usage_snapshot(
            &openai(""),
            &chatgpt_account(),
            Err("Codex app-server request failed: 429 Too Many Requests"),
            now(),
            Zone::UTC,
        );
        assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
        assert_eq!(snapshot.account.unwrap().plan.as_deref(), Some("Plus"));
        assert!(snapshot.message.unwrap().contains("429"));
    }
}

#[test]
fn a_failed_credits_read_is_a_muted_fact() {
    let data = json!({ "groups": [] });
    let snapshot = build_antigravity_usage_snapshot(
        &google(""),
        Ok(data.as_object().unwrap()),
        Some(Err("credits service unavailable")),
        now(),
        Zone::UTC,
    );
    assert_eq!(snapshot.facts[0].tone, Some(UsageFactTone::Muted));
    assert_eq!(snapshot.status, UsageStatus::Partial);
}

/// The reference looks reached-limit kinds and window names up in plain objects, so a value
/// named after a member of `Object.prototype` finds that member: a Codex note reads
/// `function Object() { [native code] }` and an Antigravity window length becomes a function.
/// Here such a value is simply unknown, like any other unrecognised kind or window.
#[test]
fn values_named_after_javascript_object_members_are_unknown() {
    for name in [
        "constructor",
        "toString",
        "__proto__",
        "hasOwnProperty",
        "valueOf",
    ] {
        let parsed = parse_codex_rate_limits(
            &json!({ "rateLimits": { "primary": { "usedPercent": 5 }, "rateLimitReachedType": name } }),
            now(),
            Zone::UTC,
        )
        .unwrap();
        assert!(parsed.notes.is_empty(), "{name}");
        let data = json!({ "groups": [{ "name": "G", "buckets": [{ "id": "b", "window": name, "remaining_fraction": 0.5 }] }] });
        let limits = parse_agy_usage_data(data.as_object().unwrap(), now(), Zone::UTC);
        assert_eq!(limits[0].window_minutes, None, "{name}");
    }
}
