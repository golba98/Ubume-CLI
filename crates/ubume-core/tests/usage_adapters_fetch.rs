//! The usage readers run end to end against fake provider tools, compared with the reference
//! running the same tools (`parity/core/usage_adapters_fetch.ts`), followed by the reference's
//! own tests that start a fake `codex`, `claude` or `agy`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::codex::codex_app_server_client::{
    CodexAppServerSessionOptions, with_codex_app_server,
};
use ubume_core::provider_launcher::provider_identity::LEGACY_GOOGLE_MESSAGE;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::time::{Zone, parse_iso};
use ubume_core::usage::antigravity_usage::AntigravityUsageAdapter;
use ubume_core::usage::claude_code_usage::{CLAUDE_USAGE_ARGS, ClaudeCodeUsageAdapter};
use ubume_core::usage::codex_usage::CodexUsageAdapter;
use ubume_core::usage::types::{
    ProviderUsageSnapshot, UsageAdapter, UsageFact, UsageFactTone, UsageRequestContext, UsageStatus,
};
use ubume_core::{CancelToken, Env, Host, ManualClock, Millis, Platform};
use ubume_json::{Number, Object, Value, json, to_value};
use ubume_testkit::{FAKE_STDIO_READER, FakeExecutable, IsolatedEnv, Report, load_golden};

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

/// `value` with every occurrence of each `(from, to)` pair replaced in its strings.
fn replace(value: Value, pairs: &[(&str, &str)]) -> Value {
    match value {
        Value::String(mut text) => {
            for (from, to) in pairs {
                text = text.replace(from, to);
            }
            Value::String(text)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|item| replace(item, pairs)).collect())
        }
        Value::Object(record) => Value::Object(
            record
                .into_iter()
                .map(|(key, item)| (key, replace(item, pairs)))
                .collect(),
        ),
        other => other,
    }
}

fn host(env: &IsolatedEnv) -> Host {
    let platform = Platform::current();
    let home = env.home().to_string_lossy().into_owned();
    let cwd = env.project().to_string_lossy().into_owned();
    Host::new(platform, Env::from_pairs(platform, env.vars()), &home, &cwd)
}

fn utc(text: &str) -> Millis {
    parse_iso(text, Zone::UTC).unwrap()
}

/// The reference tests' fixed time.
fn now() -> Millis {
    utc("2026-10-09T12:00:00Z")
}

/// The lines of a fake's log written so far; a line still being written is skipped.
fn read_log(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| ubume_json::parse(line).ok())
        .collect()
}

/// A tool for a usage reader: a [`FakeExecutable`], or a script written as it is (the
/// reference's `agy` fixture, which logs through `UBUME_TEST_AGY_LOG`).
struct Tool {
    _fake: Option<FakeExecutable>,
    _dir: Option<tempfile::TempDir>,
    path: PathBuf,
    root: String,
    log: PathBuf,
}

impl Tool {
    fn fake(name: &str, source: &str, scenario: &Value) -> Tool {
        let fake = FakeExecutable::new(name, source, scenario);
        let path = fake.path().to_path_buf();
        let root = path.parent().unwrap().to_path_buf();
        Tool {
            log: root.join("log.jsonl"),
            root: root.to_string_lossy().into_owned(),
            path,
            _fake: Some(fake),
            _dir: None,
        }
    }

    fn script(name: &str, source: &str) -> Tool {
        let dir = tempfile::Builder::new()
            .prefix(&format!("ubume-fake-{name}-"))
            .tempdir()
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join(name);
        std::fs::write(&path, source).unwrap();
        ubume_testkit::make_executable(&path);
        let log = root.join("log.jsonl");
        std::fs::write(&log, "").unwrap();
        Tool {
            log,
            root: root.to_string_lossy().into_owned(),
            path,
            _fake: None,
            _dir: Some(dir),
        }
    }

    fn path(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    fn read_log(&self) -> Vec<Value> {
        read_log(&self.log)
    }
}

fn route(
    provider_id: ProviderId,
    model_id: &str,
    backend_kind: ProviderBackendKind,
) -> ProviderRoute {
    ProviderRoute {
        provider_id,
        model_id: model_id.into(),
        backend_kind,
        reasoning: None,
        local_backend: None,
    }
}

/// The reference tests' context for `provider_id`, reading from `workspace_root`.
fn context(
    provider_id: ProviderId,
    config: ProviderWorkspaceOverride,
    workspace_root: &str,
) -> UsageRequestContext {
    let (route, scope_key) = match provider_id {
        ProviderId::Openai => (
            route(ProviderId::Openai, "gpt", ProviderBackendKind::CodexCliAuth),
            "openai|codex-cli-auth|",
        ),
        ProviderId::Anthropic => (
            route(
                ProviderId::Anthropic,
                "sonnet",
                ProviderBackendKind::ClaudeCodeAuth,
            ),
            "anthropic|claude-code-auth||",
        ),
        _ => (
            route(
                ProviderId::Google,
                "gemini-3.1-pro",
                ProviderBackendKind::AntigravityCliAuth,
            ),
            "google|antigravity-cli-auth|",
        ),
    };
    UsageRequestContext {
        route,
        provider_config: Some(config),
        workspace_root: workspace_root.to_string(),
        scope_key: scope_key.to_string(),
        local_facts: None,
        google_migration_required: None,
    }
}

/// Cancels `cancel` once `ready` holds for the log at `log`; stops looking when `done` is set.
fn cancel_when(
    log: PathBuf,
    cancel: CancelToken,
    done: Arc<AtomicBool>,
    ready: impl Fn(&[Value]) -> bool + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            if ready(&read_log(&log)) {
                cancel.cancel();
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    })
}

// ─── Golden replay ───────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchCase {
    adapter: String,
    name: String,
    source: String,
    scenario: Value,
    executable: Option<String>,
    env: Option<Object>,
    google_migration_required: Option<bool>,
    abort: Option<String>,
    sort_log: Option<bool>,
    snapshot: Value,
    log: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchGolden {
    offset_minutes: i32,
    now: f64,
    sources: Object,
    cases: Vec<FetchCase>,
}

/// Whether a fake's log shows what a cancellation waits for.
fn abort_ready(abort: &str, log: &[Value]) -> bool {
    match abort {
        "rateLimitsSent" => log
            .iter()
            .any(|entry| entry["method"] == "account/rateLimits/read"),
        "usageSent" => log
            .iter()
            .any(|entry| entry["stdin"]["request"]["subtype"] == "get_usage"),
        "authStarted" => log.iter().any(|entry| entry.get("auth").is_some()),
        "bothStarted" => log.len() >= 2,
        _ => false,
    }
}

fn run_fetch_case(golden: &FetchGolden, case: &FetchCase) -> (Value, Vec<Value>) {
    let zone = Zone::fixed_minutes(golden.offset_minutes);
    let name = match case.adapter.as_str() {
        "codex" => "codex",
        "claude" => "claude",
        _ => "agy",
    };
    let source = golden.sources[&case.source].as_str().unwrap();
    let tool = if case.source == "fixture" {
        Tool::script(name, source)
    } else {
        Tool::fake(name, source, &case.scenario)
    };
    let mut env = IsolatedEnv::new();
    for (key, value) in case.env.iter().flatten() {
        let value = value.as_str().unwrap();
        let value = if value == "<log>" {
            tool.log.to_string_lossy().into_owned()
        } else {
            value.to_string()
        };
        env.set(key, &value);
    }
    let host = host(&env);
    let project = host.cwd.clone();
    let executable = match case.executable.as_deref() {
        None | Some("fake") => tool.path(),
        Some("missing") => format!("{}/missing/{name}", tool.root),
        Some(bare) => bare.to_string(),
    };
    let (provider_id, adapter): (ProviderId, Box<dyn UsageAdapter>) = match case.adapter.as_str() {
        "codex" => {
            let mut adapter = CodexUsageAdapter::new(host.clone());
            adapter.zone = zone;
            (ProviderId::Openai, Box::new(adapter))
        }
        "claude" => {
            let mut adapter = ClaudeCodeUsageAdapter::new(host.clone());
            adapter.zone = zone;
            (ProviderId::Anthropic, Box::new(adapter))
        }
        _ => {
            let mut adapter = AntigravityUsageAdapter::new(host.clone());
            adapter.zone = zone;
            (ProviderId::Google, Box::new(adapter))
        }
    };
    let config = match provider_id {
        ProviderId::Openai => ProviderWorkspaceOverride {
            codex_command_path: Some(executable),
            ..ProviderWorkspaceOverride::default()
        },
        ProviderId::Anthropic => ProviderWorkspaceOverride {
            claude_command_path: Some(executable),
            ..ProviderWorkspaceOverride::default()
        },
        _ => ProviderWorkspaceOverride {
            antigravity_command_path: Some(executable),
            ..ProviderWorkspaceOverride::default()
        },
    };
    let mut context = context(provider_id, config, &project);
    // The reference script names every scope `<provider>|<backend>|`.
    context.scope_key = format!(
        "{}|{}|",
        context.route.provider_id.id(),
        context.route.backend_kind.id()
    );
    context.google_migration_required = case.google_migration_required;

    let cancel = CancelToken::new();
    let done = Arc::new(AtomicBool::new(false));
    let watcher = match case.abort.as_deref() {
        None => None,
        Some("before") => {
            cancel.cancel();
            None
        }
        Some(abort) => {
            let abort = abort.to_string();
            Some(cancel_when(
                tool.log.clone(),
                cancel.clone(),
                Arc::clone(&done),
                move |log| abort_ready(&abort, log),
            ))
        }
    };
    let snapshot = adapter
        .fetch(&context, &cancel, &ManualClock::new(golden.now))
        .unwrap_or_else(|error| panic!("{}: the read failed: {error}", case.name));
    done.store(true, Ordering::SeqCst);
    if let Some(watcher) = watcher {
        watcher.join().unwrap();
    }
    // Let a fake that is still writing its log finish.
    thread::sleep(Duration::from_millis(50));
    let mut log = tool.read_log();
    if case.sort_log == Some(true) {
        let mut lines: Vec<String> = log.iter().map(ubume_json::stringify).collect();
        lines.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        log = lines
            .iter()
            .map(|line| ubume_json::parse(line).unwrap())
            .collect();
    }
    let pairs = [
        (tool.root.as_str(), "<fake>"),
        (project.as_str(), "<project>"),
    ];
    let snapshot = replace(to_value(&snapshot).unwrap(), &pairs);
    let log = log
        .into_iter()
        .map(|entry| replace(entry, &pairs))
        .collect();
    (snapshot, log)
}

#[test]
fn adapters_read_fake_tools_as_the_reference_does() {
    let golden: FetchGolden = load_golden("core", "usage_adapters_fetch.json");
    // A few at a time: each case starts one or two Node processes.
    let results: Vec<(Value, Vec<Value>)> = golden
        .cases
        .chunks(6)
        .flat_map(|batch| {
            thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .iter()
                    .map(|case| scope.spawn(|| run_fetch_case(&golden, case)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut report = Report::default();
    for (case, (snapshot, log)) in golden.cases.iter().zip(results) {
        report.check(
            || format!("{} {}: snapshot", case.adapter, case.name),
            canon(snapshot),
            canon(case.snapshot.clone()),
        );
        report.check(
            || format!("{} {}: what the tool was asked", case.adapter, case.name),
            Value::Array(log),
            Value::Array(case.log.clone()),
        );
    }
    report.finish("usage readers against fake tools");
}

// ─── The reference's Codex tests ─────────────────────────────────────────────────────────

/// The reference test's fake app server, unchanged.
fn fake_app_server() -> String {
    format!(
        r#"{FAKE_STDIO_READER}
if (process.argv[2] !== "app-server") {{ process.exit(3); }}
if (scenario.stall) {{ setInterval(() => {{}}, 1000); }}
onLine((message) => {{
  log({{ method: message.method }});
  if (scenario.stall) return;
  if (scenario.garbage && message.method !== "initialize") {{ process.stdout.write("not json\n"); return; }}
  send({{ method: "configWarning", params: {{}} }});
  // A server-initiated request whose id collides with ours must not be taken as a response.
  send({{ id: message.id, method: "item/commandExecution/requestApproval", params: {{}} }});
  if (message.method === "initialize") send({{ id: message.id, result: {{ userAgent: "fake" }} }});
  else if (message.method === "account/read") send({{ id: message.id, result: scenario.account }});
  else if (message.method === "account/rateLimits/read") {{
    if (scenario.rateLimitError) send({{ id: message.id, error: {{ code: -32000, message: scenario.rateLimitError }} }});
    else send({{ id: message.id, result: scenario.rateLimits }});
  }} else if (message.method === "model/list") {{
    const page = message.params.cursor ? 2 : 1;
    send({{ id: message.id, result: {{ data: [{{ id: "m" + page }}], nextCursor: page === 1 ? "next" : null }} }});
  }} else send({{ id: message.id, error: {{ message: "unexpected " + message.method }} }});
}});
"#
    )
}

fn in_2h() -> f64 {
    now() / 1000.0 + 2.0 * 3600.0
}

fn in_5d() -> f64 {
    now() / 1000.0 + 5.0 * 86400.0
}

/// The shape of a live `account/rateLimits/read` reply from codex-cli 0.162.0; the values are
/// made up.
fn rate_limit_snapshot() -> Value {
    json!({
        "limitId": "codex",
        "limitName": null,
        "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": in_2h() },
        "secondary": { "usedPercent": 48, "windowDurationMins": 10080, "resetsAt": in_5d() },
        "credits": { "hasCredits": false, "unlimited": false, "balance": "0" },
        "planType": "plus",
        "rateLimitReachedType": null,
        "spendControlReached": false,
    })
}

fn chatgpt_account() -> Value {
    json!({
        "account": { "type": "chatgpt", "email": "dev@example.com", "planType": "plus" },
        "requiresOpenaiAuth": true,
        "workspaceRouting": { "chatgptAccountId": "acct-should-not-surface" },
    })
}

fn codex_fetch(env: &IsolatedEnv, codex_path: &str, cancel: &CancelToken) -> ProviderUsageSnapshot {
    let host = host(env);
    let context = context(
        ProviderId::Openai,
        ProviderWorkspaceOverride {
            codex_command_path: Some(codex_path.to_string()),
            ..ProviderWorkspaceOverride::default()
        },
        &host.cwd,
    );
    CodexUsageAdapter::new(host)
        .fetch(&context, cancel, &ManualClock::new(now()))
        .unwrap()
}

#[test]
fn adapter_reads_account_and_rate_limits_from_a_codex_app_server_without_starting_a_thread() {
    let fake = FakeExecutable::new(
        "codex",
        &fake_app_server(),
        &json!({
            "account": chatgpt_account(),
            "rateLimits": { "ordinaryUsageAllowed": true, "rateLimits": rate_limit_snapshot() },
        }),
    );
    let env = IsolatedEnv::new();
    let snapshot = codex_fetch(&env, &fake.path().to_string_lossy(), &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::Available);
    assert_eq!(snapshot.limits.len(), 2);
    let methods: Vec<Value> = fake
        .read_log()
        .iter()
        .map(|entry| entry["method"].clone())
        .collect();
    assert_eq!(
        methods,
        [
            json!("initialize"),
            json!("account/read"),
            json!("account/rateLimits/read")
        ]
    );
}

#[test]
fn adapter_reports_a_rate_limited_usage_read_as_temporarily_unavailable() {
    let fake = FakeExecutable::new(
        "codex",
        &fake_app_server(),
        &json!({ "account": chatgpt_account(), "rateLimitError": "usage endpoint returned 429" }),
    );
    let env = IsolatedEnv::new();
    let snapshot = codex_fetch(&env, &fake.path().to_string_lossy(), &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert!(snapshot.message.unwrap().contains("429"));
}

#[test]
fn adapter_reports_invalid_app_server_output_instead_of_crashing() {
    let fake = FakeExecutable::new("codex", &fake_app_server(), &json!({ "garbage": true }));
    let env = IsolatedEnv::new();
    let snapshot = codex_fetch(&env, &fake.path().to_string_lossy(), &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert!(snapshot.message.unwrap().contains("Unable to parse"));
}

#[test]
fn adapter_reports_a_missing_executable_as_unavailable() {
    let env = IsolatedEnv::new();
    let snapshot = codex_fetch(&env, "/nonexistent/ubume-test/codex", &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert!(snapshot.message.is_some());
}

fn session(
    timeout_ms: f64,
    operation: &str,
    signal: Option<CancelToken>,
) -> CodexAppServerSessionOptions {
    CodexAppServerSessionOptions {
        timeout_ms,
        cwd: None,
        signal,
        operation: operation.to_string(),
    }
}

#[test]
fn app_server_client_times_out_and_kills_a_stalled_server() {
    let fake = FakeExecutable::new("codex", &fake_app_server(), &json!({ "stall": true }));
    let env = IsolatedEnv::new();
    let started = Instant::now();
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &session(200.0, "Codex usage check", None),
        &host(&env),
        |_| Ok(1),
    );
    let error = result.unwrap_err();
    assert!(
        error.contains("Timed out waiting for Codex usage check after 200ms"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn app_server_client_honours_abort_signals() {
    let fake = FakeExecutable::new("codex", &fake_app_server(), &json!({ "stall": true }));
    let env = IsolatedEnv::new();
    let cancel = CancelToken::new();
    let aborter = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            cancel.cancel();
        })
    };
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &session(5000.0, "Codex usage check", Some(cancel)),
        &host(&env),
        |_| Ok(1),
    );
    aborter.join().unwrap();
    let error = result.unwrap_err();
    assert!(error.contains("canceled"), "{error}");
}

#[test]
fn app_server_client_correlates_sequential_requests_and_ignores_notifications() {
    let fake = FakeExecutable::new("codex", &fake_app_server(), &json!({}));
    let env = IsolatedEnv::new();
    let cursor = |value: Value| {
        let mut params = Object::new();
        params.insert("cursor".into(), value);
        Some(params)
    };
    let pages = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &session(5000.0, "Codex model discovery", None),
        &host(&env),
        |client| {
            let first = client.request("model/list", cursor(Value::Null))?;
            let second = client.request("model/list", cursor(json!("next")))?;
            Ok([first["data"].clone(), second["data"].clone()])
        },
    )
    .unwrap();
    assert_eq!(pages, [json!([{ "id": "m1" }]), json!([{ "id": "m2" }])]);
}

#[test]
fn app_server_client_reports_an_early_exit_with_stderr_context() {
    let fake = FakeExecutable::new(
        "codex",
        r#"process.stderr.write("not logged in"); process.exit(1);"#,
        &json!({}),
    );
    let env = IsolatedEnv::new();
    let error = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &session(5000.0, "Codex usage check", None),
        &host(&env),
        |_| Ok(1),
    )
    .unwrap_err();
    assert!(
        error.contains("exited before Codex usage check completed (code 1). stderr: not logged in"),
        "{error}"
    );
}

// ─── The reference's Claude Code tests ───────────────────────────────────────────────────

/// The reference test's fake Claude Code, unchanged.
fn fake_claude() -> String {
    format!(
        r#"{FAKE_STDIO_READER}
const args = process.argv.slice(2);
if (args[0] === "auth" && args[1] === "status") {{
  console.log(JSON.stringify(scenario.auth));
  process.exit(scenario.auth.loggedIn ? 0 : 1);
}}
log({{ args }});
if (scenario.stall) setInterval(() => {{}}, 1000);
send({{ type: "system", subtype: "init", session_id: "s" }});
onLine((message) => {{
  log({{ stdin: message }});
  if (scenario.stall) return;
  if (message.type !== "control_request") return;
  const reply = (body) => send({{ type: "control_response", response: {{ request_id: message.request_id, ...body }} }});
  if (message.request.subtype === "initialize") reply({{ subtype: "success", response: {{}} }});
  else if (message.request.subtype === "get_usage") {{
    if (scenario.usageError) reply({{ subtype: "error", error: scenario.usageError }});
    else reply({{ subtype: "success", response: scenario.usage }});
  }}
}});
process.stdin.on("end", () => process.exit(0));
"#
    )
}

/// The shape of a live `get_usage` reply from Claude Code 2.1.295; the values are made up.
fn usage_reply(subscription_type: &str) -> Value {
    json!({
        "session": { "total_cost_usd": 0, "total_api_duration_ms": 0, "model_usage": {} },
        "subscription_type": subscription_type,
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": { "utilization": 62, "resets_at": "2026-10-09T14:15:00+00:00" },
            "seven_day": { "utilization": 35, "resets_at": "2026-10-11T14:00:00+00:00" },
            "seven_day_opus": null,
            "seven_day_sonnet": { "utilization": 100, "resets_at": "2026-10-11T14:00:00+00:00" },
            "model_scoped": [{ "display_name": "Fable", "utilization": 18, "resets_at": "2026-10-12T09:00:00Z" }],
            "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 120, "utilization": 2.4 },
            "iguana_necktie": { "utilization": 0, "limit_dollars": 100 },
        },
        "behaviors": null,
    })
}

fn claude_fetch(fake: &FakeExecutable, cancel: &CancelToken) -> ProviderUsageSnapshot {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let context = context(
        ProviderId::Anthropic,
        ProviderWorkspaceOverride {
            claude_command_path: Some(fake.path().to_string_lossy().into_owned()),
            ..ProviderWorkspaceOverride::default()
        },
        &host.cwd,
    );
    ClaudeCodeUsageAdapter::new(host)
        .fetch(&context, cancel, &ManualClock::new(now()))
        .unwrap()
}

/// What the fake was sent on its standard input.
fn stdin_messages(log: &[Value]) -> Vec<Value> {
    log.iter()
        .filter_map(|entry| entry.get("stdin").cloned())
        .collect()
}

#[test]
fn adapter_retrieves_usage_via_control_requests_only_no_user_message_no_tools_no_hooks() {
    let fake = FakeExecutable::new(
        "claude",
        &fake_claude(),
        &json!({
            "auth": {
                "loggedIn": true,
                "authMethod": "claude.ai",
                "email": "dev@example.com",
                "subscriptionType": "pro",
            },
            "usage": usage_reply("pro"),
        }),
    );
    let snapshot = claude_fetch(&fake, &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::Available);
    assert_eq!(snapshot.account.unwrap().plan.as_deref(), Some("Pro"));
    let log = fake.read_log();
    let sent = stdin_messages(&log);
    let kinds: Vec<(Value, Value)> = sent
        .iter()
        .map(|message| {
            (
                message["type"].clone(),
                message["request"]["subtype"].clone(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("control_request"), json!("initialize")),
            (json!("control_request"), json!("get_usage")),
        ]
    );
    assert!(sent.iter().all(|message| message["type"] != "user"));
    assert_eq!(log[0]["args"], json!(CLAUDE_USAGE_ARGS));
}

#[test]
fn adapter_does_not_start_a_usage_host_when_claude_code_is_signed_out() {
    let fake = FakeExecutable::new(
        "claude",
        &fake_claude(),
        &json!({ "auth": { "loggedIn": false } }),
    );
    let snapshot = claude_fetch(&fake, &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::AuthenticationRequired);
    assert!(fake.read_log().is_empty());
}

#[test]
fn older_claude_code_without_get_usage_is_reported_as_unsupported() {
    let fake = FakeExecutable::new(
        "claude",
        &fake_claude(),
        &json!({
            "auth": { "loggedIn": true, "authMethod": "claude.ai" },
            "usageError": "get_usage is not supported in this context",
        }),
    );
    let snapshot = claude_fetch(&fake, &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::Unsupported);
    assert!(
        snapshot
            .message
            .unwrap()
            .contains("does not support usage requests")
    );
}

#[test]
fn adapter_reports_a_failed_usage_request_as_temporarily_unavailable() {
    let fake = FakeExecutable::new(
        "claude",
        &fake_claude(),
        &json!({
            "auth": { "loggedIn": true, "authMethod": "claude.ai" },
            "usageError": "usage endpoint returned 429",
        }),
    );
    let snapshot = claude_fetch(&fake, &CancelToken::new());
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert!(snapshot.message.unwrap().contains("429"));
}

#[test]
fn adapter_aborts_a_stalled_claude_code_host() {
    let fake = FakeExecutable::new(
        "claude",
        &fake_claude(),
        &json!({ "auth": { "loggedIn": true, "authMethod": "claude.ai" }, "stall": true }),
    );
    let cancel = CancelToken::new();
    let aborter = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        })
    };
    let started = Instant::now();
    let snapshot = claude_fetch(&fake, &cancel);
    aborter.join().unwrap();
    assert_eq!(snapshot.status, UsageStatus::TemporarilyUnavailable);
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ─── The reference's Antigravity tests ───────────────────────────────────────────────────

/// The reference's `agy` test fixture, as the golden recorded it.
fn agy_fixture() -> String {
    let golden: FetchGolden = load_golden("core", "usage_adapters_fetch.json");
    golden.sources["fixture"].as_str().unwrap().to_string()
}

/// Runs the Antigravity reader against the fixture in `mode`; the snapshot and the commands
/// the fixture was given, sorted.
fn with_agy(mode: &str, google_migration_required: bool) -> (ProviderUsageSnapshot, Vec<String>) {
    let tool = Tool::script("agy", &agy_fixture());
    let mut env = IsolatedEnv::new();
    env.set("UBUME_TEST_AGY_USAGE", mode);
    env.set("UBUME_TEST_AGY_LOG", &tool.log.to_string_lossy());
    let host = host(&env);
    let mut context = context(
        ProviderId::Google,
        ProviderWorkspaceOverride {
            antigravity_command_path: Some(tool.path()),
            ..ProviderWorkspaceOverride::default()
        },
        &host.cwd,
    );
    if google_migration_required {
        context.google_migration_required = Some(true);
    }
    let snapshot = AntigravityUsageAdapter::new(host)
        .fetch(&context, &CancelToken::new(), &ManualClock::new(now()))
        .unwrap();
    let mut commands: Vec<String> = tool
        .read_log()
        .iter()
        .map(|entry| {
            entry["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    commands.sort();
    (snapshot, commands)
}

#[test]
fn adapter_reads_quotas_and_credits_through_print_mode_commands() {
    let (snapshot, commands) = with_agy("ok", false);
    assert_eq!(snapshot.status, UsageStatus::Partial);
    assert_eq!(snapshot.limits.len(), 3);
    assert_eq!(
        snapshot.facts,
        [UsageFact {
            id: "agy.credits".into(),
            label: "G1 credits remaining".into(),
            value: "250".into(),
            tone: None,
        }]
    );
    assert_eq!(snapshot.message, None);
    assert!(
        snapshot
            .description
            .unwrap_or_default()
            .contains("models share a weekly limit")
    );
    assert_eq!(
        commands,
        [
            "-p /credits --output-format json",
            "-p /usage --output-format json"
        ]
    );
}

#[test]
fn adapter_maps_sign_in_missing_quota_and_turn_running_replies_to_explicit_states() {
    for (mode, status) in [
        ("auth", UsageStatus::AuthenticationRequired),
        ("no-quota", UsageStatus::Unsupported),
        ("turns", UsageStatus::TemporarilyUnavailable),
        ("garbage", UsageStatus::TemporarilyUnavailable),
    ] {
        let (snapshot, _) = with_agy(mode, false);
        assert_eq!(snapshot.status, status, "{mode}");
        assert!(snapshot.limits.is_empty(), "{mode}");
    }
}

#[test]
fn a_failed_credits_read_keeps_quota_data_and_marks_the_snapshot_partial() {
    let (snapshot, _) = with_agy("credits-fail", false);
    assert_eq!(snapshot.status, UsageStatus::Partial);
    assert_eq!(snapshot.limits.len(), 3);
    assert_eq!(
        snapshot.facts,
        [UsageFact {
            id: "agy.credits".into(),
            label: "G1 credits".into(),
            value: "Unavailable".into(),
            tone: Some(UsageFactTone::Muted),
        }]
    );
}

#[test]
fn legacy_gemini_cli_google_records_report_the_migration_instead_of_running_agy() {
    let (snapshot, commands) = with_agy("ok", true);
    assert_eq!(snapshot.status, UsageStatus::Unsupported);
    assert_eq!(snapshot.message.as_deref(), Some(LEGACY_GOOGLE_MESSAGE));
    assert!(commands.is_empty());
}
