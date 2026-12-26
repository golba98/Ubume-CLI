//! The Codex run package's short-lived child processes against fake `codex` scripts: app
//! server sessions, live model discovery with the cache file it writes, and sign-in probes,
//! compared with the reference running the same scripts
//! (`parity/core/codex_run_app_server.ts`). The reference's own tests for these modules
//! follow.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::SystemClock;
use ubume_core::codex::codex_app_server_client::{
    CodexAppServerSessionOptions, with_codex_app_server,
};
use ubume_core::codex::codex_auth::{CodexAuthProbeOptions, probe_codex_auth_status};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapabilityCache, DiscoverCodexModelCapabilitiesOptions,
    GetCodexModelCapabilitiesOptions, ModelCapabilitySource, ModelCapabilityStatus,
    ModelListResponse, create_fallback_model_capabilities, find_model_capability,
    format_model_capabilities_list, get_preferred_model_from_capabilities,
    normalize_codex_model_list_responses, normalize_reasoning_for_model_capabilities,
};
use ubume_testkit::{FakeExecutable, IsolatedEnv, Report, load_golden};

fn canon<T: Serialize>(value: &T) -> Value {
    let value = serde_json::to_value(value).expect("serializable");
    serde_json::from_str(&ubume_json::stringify(&value)).expect("round trip")
}

fn host(env: &IsolatedEnv) -> Host {
    let platform = Platform::current();
    let home = env.home().to_string_lossy().into_owned();
    let cwd = env.project().to_string_lossy().into_owned();
    Host::new(platform, Env::from_pairs(platform, env.vars()), &home, &cwd)
}

/// A variable a macOS process sets for itself at start when it did not inherit one.
const SELF_SET: &str = "__CF_USER_TEXT_ENCODING";

/// Replaces the environment a fake logged with how it differs from the host's, as the parity
/// script does: variables added or changed, then those removed, each sorted by name.
fn env_changes(host: &Host, mut entry: Value) -> Value {
    let Some(Value::Object(child)) = entry.get("env").cloned() else {
        return entry;
    };
    let parent: std::collections::BTreeMap<&str, &str> = host.env.iter().collect();
    let mut keys: Vec<&String> = child.keys().collect();
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut added = serde_json::Map::new();
    for key in keys {
        if key == SELF_SET && !parent.contains_key(key.as_str()) {
            continue;
        }
        if parent.get(key.as_str()).copied() != child[key].as_str() {
            added.insert(key.clone(), child[key].clone());
        }
    }
    let mut removed: Vec<&str> = parent
        .keys()
        .copied()
        .filter(|key| !child.contains_key(*key))
        .collect();
    removed.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    entry["env"] = json!({ "added": added, "removed": removed });
    entry
}

fn replace(value: Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(from, to)),
        Value::Array(items) => items
            .into_iter()
            .map(|item| replace(item, from, to))
            .collect(),
        Value::Object(record) => Value::Object(
            record
                .into_iter()
                .map(|(key, item)| {
                    let item = if key == "checkedAt" && item.is_number() {
                        json!(0)
                    } else {
                        replace(item, from, to)
                    };
                    (key, item)
                })
                .collect(),
        ),
        other => other,
    }
}

fn root_of(fake: &FakeExecutable) -> String {
    fake.dir()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

// ─── Golden replay ───────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Request {
    method: String,
    params: Option<ubume_json::Object>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionCase {
    name: String,
    source: String,
    timeout_ms: f64,
    operation: String,
    requests: Vec<Request>,
    not_executable: bool,
    output: Value,
    log: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveryCase {
    name: String,
    source: String,
    scenario: Value,
    include_hidden: bool,
    verified: bool,
    result: Value,
    persisted: usize,
    log: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthCase {
    name: String,
    source: String,
    scenario: Value,
    missing: bool,
    not_executable: bool,
    result: Value,
    log: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    sessions: Vec<SessionCase>,
    discovery: Vec<DiscoveryCase>,
    persisted_file: String,
    auth: Vec<AuthCase>,
}

fn run_session(case: &SessionCase) -> (Value, Vec<Value>) {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", &case.source, &Value::Null);
    if case.not_executable {
        std::fs::set_permissions(fake.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let root = root_of(&fake);
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &CodexAppServerSessionOptions {
            timeout_ms: case.timeout_ms,
            cwd: Some(root.clone()),
            signal: None,
            operation: case.operation.clone(),
        },
        &host,
        |client| {
            let mut answers = Vec::new();
            for request in &case.requests {
                answers.push(client.request(&request.method, request.params.clone())?);
            }
            Ok(answers)
        },
    );
    thread::sleep(Duration::from_millis(50));
    let output = match result {
        Ok(answers) => json!({ "ok": answers }),
        Err(message) => json!({ "error": message }),
    };
    let log = fake
        .read_log()
        .into_iter()
        .map(|entry| replace(env_changes(&host, entry), &root, "<root>"))
        .collect();
    (replace(output, &root, "<root>"), log)
}

fn run_discovery(case: &DiscoveryCase) -> (Value, bool, usize, Vec<Value>) {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", &case.source, &case.scenario);
    let root = root_of(&fake);
    let persisted = AtomicUsize::new(0);
    let persist = |_: &CodexModelCapabilities| {
        persisted.fetch_add(1, Ordering::SeqCst);
    };
    let seed = || None;
    let lookup = CodexModelCapabilityCache::new().get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some(fake.path().to_string_lossy().into_owned()),
            cwd: Some(root.clone()),
            include_hidden: Some(case.include_hidden),
            force_refresh: Some(true),
            now: Some(1000.0),
            seed: Some(&seed),
            persist: Some(&persist),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    thread::sleep(Duration::from_millis(50));
    let log = fake
        .read_log()
        .into_iter()
        .map(|entry| replace(env_changes(&host, entry), &root, "<root>"))
        .collect();
    (
        replace(canon(&lookup.capabilities), &root, "<root>"),
        lookup.verified,
        persisted.load(Ordering::SeqCst),
        log,
    )
}

fn run_auth(case: &AuthCase) -> (Value, Vec<Value>) {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", &case.source, &case.scenario);
    if case.not_executable {
        std::fs::set_permissions(fake.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let root = root_of(&fake);
    let command_path = if case.missing {
        "/nonexistent/codex".to_string()
    } else {
        fake.path().to_string_lossy().into_owned()
    };
    let result = probe_codex_auth_status(
        &CodexAuthProbeOptions {
            codex_command_path: Some(command_path),
            cwd: Some(root.clone()),
            signal: None,
        },
        &host,
        Arc::new(SystemClock),
    );
    let log = fake
        .read_log()
        .into_iter()
        .map(|entry| replace(env_changes(&host, entry), &root, "<root>"))
        .collect();
    (replace(canon(&result), &root, "<root>"), log)
}

/// Runs `run` over `cases`, at most `parallel` at a time, keeping their order. The reference
/// ran its cases one after another; a few at a time keeps a fake that must start and log
/// within a two-second deadline from waiting behind dozens of others.
fn run_bounded<C: Sync, R: Send>(
    cases: &[C],
    parallel: usize,
    run: impl Fn(&C) -> R + Sync,
) -> Vec<R> {
    cases
        .chunks(parallel)
        .flat_map(|batch| {
            thread::scope(|scope| {
                let handles: Vec<_> = batch.iter().map(|case| scope.spawn(|| run(case))).collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect::<Vec<_>>()
            })
        })
        .collect()
}

#[test]
fn child_processes_behave_as_the_reference() {
    let golden: Golden = load_golden("core", "codex_run_app_server.json");
    let sessions = run_bounded(&golden.sessions, 4, run_session);
    let discovery = run_bounded(&golden.discovery, 4, run_discovery);
    let auth = run_bounded(&golden.auth, 4, run_auth);
    let mut report = Report::default();
    for (case, (output, log)) in golden.sessions.iter().zip(sessions) {
        report.check(
            || format!("session {}: result", case.name),
            output,
            case.output.clone(),
        );
        report.check(
            || format!("session {}: requests", case.name),
            log,
            case.log.clone(),
        );
    }
    for (case, (result, verified, persisted, log)) in golden.discovery.iter().zip(discovery) {
        report.check(
            || format!("discovery {}: result", case.name),
            result,
            canon(&case.result),
        );
        report.check(
            || format!("discovery {}: verified", case.name),
            verified,
            case.verified,
        );
        report.check(
            || format!("discovery {}: saved", case.name),
            persisted,
            case.persisted,
        );
        report.check(
            || format!("discovery {}: requests", case.name),
            log,
            case.log.clone(),
        );
    }
    for (case, (result, log)) in golden.auth.iter().zip(auth) {
        report.check(
            || format!("auth {}: result", case.name),
            result,
            case.result.clone(),
        );
        report.check(
            || format!("auth {}: commands", case.name),
            log,
            case.log.clone(),
        );
    }

    // The cache file a successful discovery writes.
    let env = IsolatedEnv::new();
    let host = host(&env);
    let case = &golden.discovery[0];
    let fake = FakeExecutable::new("codex", &case.source, &case.scenario);
    let seed = || None;
    let lookup = CodexModelCapabilityCache::new().get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some(fake.path().to_string_lossy().into_owned()),
            cwd: Some(root_of(&fake)),
            force_refresh: Some(true),
            now: Some(1000.0),
            seed: Some(&seed),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert!(lookup.verified);
    let file = std::fs::read_to_string(env.home().join(".ubume-model-cache.json"))
        .expect("the discovery is saved");
    report.check(
        || "saved model cache".into(),
        file.replace(&host.home, "<home>"),
        golden.persisted_file.clone(),
    );
    report.finish("codex_run_app_server");
}

// ─── The reference's app-server tests ────────────────────────────────────────────────────

fn pid_alive(pid: i64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn app_server_cancellation_waits_for_an_ignoring_fake_process_to_stop() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new(
        "codex",
        "log({ pid: process.pid }); process.on('SIGTERM', () => {}); setInterval(() => {}, 1000);",
        &Value::Null,
    );
    let signal = CancelToken::new();
    let started = Instant::now();
    let result = thread::scope(|scope| {
        let pending = scope.spawn(|| {
            with_codex_app_server(
                &fake.path().to_string_lossy(),
                &CodexAppServerSessionOptions {
                    timeout_ms: 6000.0,
                    cwd: Some(root_of(&fake)),
                    signal: Some(signal.clone()),
                    operation: "offline cancellation".into(),
                },
                &host,
                |_| Ok("unreachable"),
            )
        });
        wait_for("the app-server fake to start", || {
            fake.read_log().len() == 1
        });
        thread::sleep(Duration::from_millis(30));
        signal.cancel();
        pending.join().unwrap()
    });
    let error = result.expect_err("the session is cancelled");
    assert!(error.contains("canceled"), "{error}");
    // The fake ignores the polite stop: the session waits for the kill.
    assert!(started.elapsed() >= Duration::from_millis(1400));
    let pid = fake.read_log()[0]["pid"].as_i64().unwrap();
    assert!(!pid_alive(pid), "the fake is gone once the session returns");
}

#[test]
fn app_server_discovery_uses_the_workspace_and_decodes_fragmented_unicode() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new(
        "codex",
        r#"
log({ pid: process.pid });
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const request=JSON.parse(line);
  if (request.id == null) return;
  const result=request.method==='initialize'?{}:{cwd:process.cwd(),text:'你好🌸'};
  const data=Buffer.from(JSON.stringify({id:request.id,result})+'\n');
  const split=Math.max(1,data.indexOf(Buffer.from('你'))+1);
  process.stdout.write(data.subarray(0,split));
  setTimeout(()=>process.stdout.write(data.subarray(split)),5);
});
"#,
        &Value::Null,
    );
    let root = root_of(&fake);
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &CodexAppServerSessionOptions {
            timeout_ms: 3000.0,
            cwd: Some(root.clone()),
            signal: None,
            operation: "offline discovery".into(),
        },
        &host,
        |client| client.request("ping", None),
    )
    .expect("the session answers");
    assert_eq!(result, json!({ "cwd": root, "text": "你好🌸" }));
    let pid = fake.read_log()[0]["pid"].as_i64().unwrap();
    assert!(!pid_alive(pid));
}

#[test]
fn an_already_canceled_discovery_never_starts_a_child() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex", "log({ started: true });", &Value::Null);
    let signal = CancelToken::new();
    signal.cancel();
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &CodexAppServerSessionOptions {
            timeout_ms: 1000.0,
            cwd: None,
            signal: Some(signal),
            operation: "offline discovery".into(),
        },
        &host,
        |_| Ok("unexpected"),
    );
    assert_eq!(result, Err("offline discovery canceled.".to_string()));
    thread::sleep(Duration::from_millis(200));
    assert!(fake.read_log().is_empty());
}

// ─── The reference's catalog persistence tests for Codex ─────────────────────────────────

#[test]
fn canceling_codex_discovery_terminates_a_stalled_native_app_server() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new("codex-fixture", "setInterval(()=>{},1000);", &Value::Null);
    let signal = CancelToken::new();
    let canceller = signal.clone();
    let timer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        canceller.cancel();
    });
    let started = Instant::now();
    let seed = || None;
    let result = CodexModelCapabilityCache::new().get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some(fake.path().to_string_lossy().into_owned()),
            signal: Some(signal),
            timeout_ms: Some(5000.0),
            force_refresh: Some(true),
            seed: Some(&seed),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    timer.join().unwrap();
    assert_eq!(result.capabilities.status, ModelCapabilityStatus::Fallback);
    assert!(
        result
            .capabilities
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("canceled"),
        "{:?}",
        result.capabilities.error
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_ready_codex_disk_seed_is_not_classified_as_verified_live_discovery() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let mut seed_value = create_fallback_model_capabilities(None, 1.0, None);
    seed_value.status = ModelCapabilityStatus::Ready;
    seed_value.source = ModelCapabilitySource::Runtime;
    let cache = CodexModelCapabilityCache::new();
    let seed = || Some(seed_value.clone());
    let failing =
        |_: &DiscoverCodexModelCapabilitiesOptions| Err("temporary unavailable".to_string());
    let result = cache.get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("/fixture/cached-codex".into()),
            force_refresh: Some(true),
            discover: Some(&failing),
            seed: Some(&seed),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert_eq!(result.capabilities, seed_value);
    assert!(!result.verified);
    let live = |_: &DiscoverCodexModelCapabilitiesOptions| Ok(seed_value.clone());
    let persist = |_: &CodexModelCapabilities| {};
    let result = cache.get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("/fixture/live-codex".into()),
            force_refresh: Some(true),
            discover: Some(&live),
            persist: Some(&persist),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert!(result.verified);
}

// ─── The reference's model capability tests ──────────────────────────────────────────────

fn page(value: Value) -> ModelListResponse {
    let record = value.as_object().cloned().unwrap_or_default();
    ModelListResponse {
        data: record.get("data").cloned(),
        next_cursor: record.get("nextCursor").cloned(),
    }
}

fn sample() -> ModelListResponse {
    page(json!({
        "data": [
            {
                "id": "gpt-5.4",
                "model": "gpt-5.4",
                "displayName": "gpt-5.4",
                "description": "Frontier model",
                "hidden": false,
                "isDefault": true,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low", "description": "Fast" },
                    { "reasoningEffort": "medium", "description": "Balanced" },
                    { "reasoningEffort": "high", "description": "Deep" },
                    { "reasoningEffort": "xhigh", "description": "Deepest" },
                ],
            },
            {
                "id": "gpt-5.1-codex-mini",
                "model": "gpt-5.1-codex-mini",
                "displayName": "Codex Mini",
                "description": "Small model",
                "hidden": false,
                "isDefault": false,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "medium", "description": "Dynamic" },
                    { "reasoningEffort": "high", "description": "Deep" },
                ],
            },
        ],
        "nextCursor": null,
    }))
}

fn sample_capabilities() -> CodexModelCapabilities {
    normalize_codex_model_list_responses(&[sample()], 0.0, None).unwrap()
}

#[test]
fn normalizes_model_list_responses_with_per_model_reasoning_metadata() {
    let capabilities =
        normalize_codex_model_list_responses(&[sample()], 123.0, Some("codex.cmd")).unwrap();
    assert_eq!(capabilities.status, ModelCapabilityStatus::Ready);
    assert_eq!(capabilities.source, ModelCapabilitySource::Runtime);
    assert_eq!(capabilities.executable.as_deref(), Some("codex.cmd"));
    assert_eq!(capabilities.models.len(), 2);
    assert_eq!(capabilities.models[0].model, "gpt-5.4");
    assert_eq!(capabilities.models[0].reasoning_level_count, Some(4));
    let ids: Vec<&str> = capabilities.models[0]
        .supported_reasoning_levels
        .as_ref()
        .unwrap()
        .iter()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(ids, ["low", "medium", "high", "xhigh"]);
    assert_eq!(capabilities.models[1].label, "Codex Mini");
    assert_eq!(capabilities.models[1].reasoning_level_count, Some(2));
}

#[test]
fn normalization_rejects_empty_or_malformed_discovery_output() {
    let error = normalize_codex_model_list_responses(&[page(json!({ "data": [] }))], 0.0, None)
        .unwrap_err();
    assert!(error.to_lowercase().contains("no usable models"));
    let error = normalize_codex_model_list_responses(
        &[page(json!({ "data": [{ "id": "", "model": "" }] }))],
        0.0,
        None,
    )
    .unwrap_err();
    assert!(error.to_lowercase().contains("no usable models"));
}

#[test]
fn fallback_keeps_models_but_does_not_invent_reasoning_support() {
    let capabilities =
        create_fallback_model_capabilities(Some("offline"), 456.0, Some("codex.cmd"));
    assert_eq!(capabilities.status, ModelCapabilityStatus::Fallback);
    assert_eq!(capabilities.error.as_deref(), Some("offline"));
    assert!(!capabilities.models.is_empty());
    assert!(!capabilities.models[0].available);
    assert_eq!(capabilities.models[0].supported_reasoning_levels, None);
    assert_eq!(capabilities.models[0].reasoning_level_count, None);
}

#[test]
fn a_picked_level_stays_or_becomes_the_nearest_one_codex_lists() {
    let capabilities = sample_capabilities();
    for (model, picked, used) in [
        ("gpt-5.4", "high", "high"),
        ("gpt-5.4", "max", "xhigh"),
        ("gpt-5.4", "minimal", "low"),
        ("gpt-5.4", "", ""),
        ("gpt-5.1-codex-mini", "xhigh", "high"),
        ("gpt-5.1-codex-mini", "low", "medium"),
        // Codex judges a level for a model that it did not describe.
        ("missing-model", "xhigh", "xhigh"),
    ] {
        assert_eq!(
            normalize_reasoning_for_model_capabilities(model, picked, Some(&capabilities)),
            used,
            "{model} {picked}"
        );
    }
}

#[test]
fn handles_unavailable_selected_model_with_runtime_default() {
    let capabilities = sample_capabilities();
    assert_eq!(
        get_preferred_model_from_capabilities(&capabilities, "missing-model"),
        "gpt-5.4"
    );
    assert!(find_model_capability(Some(&capabilities), "Codex Mini").is_none());
    assert_eq!(
        find_model_capability(Some(&capabilities), "gpt-5.1-codex-mini")
            .map(|found| found.model.as_str()),
        Some("gpt-5.1-codex-mini")
    );
}

#[test]
fn formats_model_list_with_dynamic_reasoning_counts() {
    let message = format_model_capabilities_list(&sample_capabilities(), "gpt-5.1-codex-mini");
    assert!(message.contains("Detected from Codex runtime"));
    assert!(
        message
            .lines()
            .any(|line| line.contains("gpt-5.4") && line.contains("4 reasoning levels"))
    );
    assert!(
        message
            .lines()
            .any(|line| line.contains("gpt-5.1-codex-mini")
                && line.contains("2 reasoning levels")
                && line.ends_with('*'))
    );
}

fn one_model(id: &str, discovered_at: f64) -> CodexModelCapabilities {
    normalize_codex_model_list_responses(
        &[page(json!({
            "data": [{
                "id": id,
                "model": id,
                "displayName": id,
                "hidden": false,
                "isDefault": true,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [{ "reasoningEffort": "medium", "description": "Default" }],
            }],
        }))],
        discovered_at,
        Some("codex"),
    )
    .unwrap()
}

#[test]
fn caches_successful_discovery_and_refreshes_when_forced() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let cache = CodexModelCapabilityCache::new();
    let calls = AtomicUsize::new(0);
    let discover = |_: &DiscoverCodexModelCapabilitiesOptions| {
        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(one_model(&format!("model-{call}"), call as f64))
    };
    let persist = |_: &CodexModelCapabilities| {};
    let get = |now: f64, force_refresh: Option<bool>| {
        cache
            .get(
                &GetCodexModelCapabilitiesOptions {
                    executable: Some("codex".into()),
                    discover: Some(&discover),
                    persist: Some(&persist),
                    now: Some(now),
                    ttl_ms: Some(1000.0),
                    force_refresh,
                    ..GetCodexModelCapabilitiesOptions::default()
                },
                &host,
                &SystemClock,
            )
            .capabilities
    };
    let first = get(100.0, None);
    let cached = get(200.0, None);
    let refreshed = get(300.0, Some(true));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(first.models[0].model, "model-1");
    assert_eq!(cached.models[0].model, "model-1");
    assert_eq!(refreshed.models[0].model, "model-2");
}

#[test]
fn concurrent_callers_share_a_single_in_flight_discovery() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let cache = CodexModelCapabilityCache::new();
    let calls = AtomicUsize::new(0);
    let gate = ubume_core::latch::Latch::new();
    let discover = |_: &DiscoverCodexModelCapabilitiesOptions| {
        calls.fetch_add(1, Ordering::SeqCst);
        gate.wait();
        Ok(one_model("model-a", 1.0))
    };
    let persist = |_: &CodexModelCapabilities| {};
    let options = GetCodexModelCapabilitiesOptions {
        executable: Some("codex".into()),
        discover: Some(&discover),
        persist: Some(&persist),
        now: Some(100.0),
        ttl_ms: Some(1000.0),
        ..GetCodexModelCapabilitiesOptions::default()
    };
    let results = thread::scope(|scope| {
        let handles: Vec<_> = (0..3)
            .map(|_| scope.spawn(|| cache.get(&options, &host, &SystemClock)))
            .collect();
        wait_for("the first discovery to start", || {
            calls.load(Ordering::SeqCst) == 1
        });
        thread::sleep(Duration::from_millis(100));
        gate.set();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "discovery runs exactly once"
    );
    for result in results {
        assert_eq!(result.capabilities.models[0].model, "model-a");
    }
}

#[test]
fn falls_back_safely_when_discovery_fails() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let discover = |_: &DiscoverCodexModelCapabilitiesOptions| Err("broken json".to_string());
    let seed = || None;
    let persist = |_: &CodexModelCapabilities| {};
    let result = CodexModelCapabilityCache::new().get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("codex".into()),
            discover: Some(&discover),
            seed: Some(&seed),
            persist: Some(&persist),
            now: Some(100.0),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert_eq!(result.capabilities.status, ModelCapabilityStatus::Fallback);
    assert!(
        result
            .capabilities
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("broken json")
    );
    assert_eq!(
        result.capabilities.models[0].supported_reasoning_levels,
        None
    );
}

#[test]
fn failed_discovery_returns_seeded_capabilities_and_stays_retryable() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let cache = CodexModelCapabilityCache::new();
    let seeded: CodexModelCapabilities = serde_json::from_value(json!({
        "status": "ready",
        "source": "runtime",
        "models": [{
            "id": "gpt-5.6-sol",
            "model": "gpt-5.6-sol",
            "label": "GPT-5.6-Sol",
            "description": null,
            "available": true,
            "hidden": false,
            "isDefault": true,
            "defaultReasoningLevel": "medium",
            "supportedReasoningLevels": [{ "id": "low", "label": "Low", "description": null }],
            "reasoningLevelCount": 1,
            "source": "runtime",
            "raw": null,
        }],
        "discoveredAt": 50,
        "executable": null,
        "error": null,
    }))
    .unwrap();
    let seed = || Some(seeded.clone());
    let persist = |_: &CodexModelCapabilities| {};
    let failing =
        |_: &DiscoverCodexModelCapabilitiesOptions| Err("app-server unavailable".to_string());
    let from_seed = cache.get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("codex".into()),
            discover: Some(&failing),
            seed: Some(&seed),
            persist: Some(&persist),
            now: Some(100.0),
            ttl_ms: Some(1000.0),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert_eq!(from_seed.capabilities.status, ModelCapabilityStatus::Ready);
    assert_eq!(from_seed.capabilities.models[0].model, "gpt-5.6-sol");

    // The seeded result does not occupy the cache: the next call retries live discovery.
    let retried = AtomicUsize::new(0);
    let live = |_: &DiscoverCodexModelCapabilitiesOptions| {
        retried.fetch_add(1, Ordering::SeqCst);
        normalize_codex_model_list_responses(
            &[page(
                json!({ "data": [{ "id": "model-live", "model": "model-live", "displayName": "Live" }] }),
            )],
            2.0,
            Some("codex"),
        )
    };
    let after = cache.get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("codex".into()),
            discover: Some(&live),
            seed: Some(&seed),
            persist: Some(&persist),
            now: Some(100.0),
            ttl_ms: Some(1000.0),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert_eq!(
        retried.load(Ordering::SeqCst),
        1,
        "a seeded answer does not suppress the retry"
    );
    assert_eq!(after.capabilities.models[0].model, "model-live");
}

#[test]
fn successful_discovery_is_persisted_for_the_next_launch() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let persisted = std::sync::Mutex::new(Vec::new());
    let discover = |_: &DiscoverCodexModelCapabilitiesOptions| {
        normalize_codex_model_list_responses(
            &[page(
                json!({ "data": [{ "id": "model-p", "model": "model-p", "displayName": "Persist Me" }] }),
            )],
            7.0,
            Some("codex"),
        )
    };
    let seed = || None;
    let persist = |capabilities: &CodexModelCapabilities| {
        persisted.lock().unwrap().push(capabilities.clone())
    };
    let result = CodexModelCapabilityCache::new().get(
        &GetCodexModelCapabilitiesOptions {
            executable: Some("codex".into()),
            discover: Some(&discover),
            seed: Some(&seed),
            persist: Some(&persist),
            now: Some(100.0),
            ..GetCodexModelCapabilitiesOptions::default()
        },
        &host,
        &SystemClock,
    );
    assert_eq!(result.capabilities.status, ModelCapabilityStatus::Ready);
    let persisted = persisted.into_inner().unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].models[0].model, "model-p");
}

#[test]
fn an_app_server_line_over_8_mib_fails_the_session_and_stops_the_process() {
    let env = IsolatedEnv::new();
    let host = host(&env);
    let fake = FakeExecutable::new(
        "codex",
        r#"
log({ pid: process.pid });
process.stdin.once('data', () => {
  const block = 'x'.repeat(1024 * 1024);
  for (let i = 0; i < 9; i++) process.stdout.write(block);
});
setInterval(() => {}, 1000);
"#,
        &Value::Null,
    );
    let result = with_codex_app_server(
        &fake.path().to_string_lossy(),
        &CodexAppServerSessionOptions {
            timeout_ms: 20000.0,
            cwd: Some(root_of(&fake)),
            signal: None,
            operation: "oversized discovery".into(),
        },
        &host,
        |_| Ok("unreachable"),
    );
    assert_eq!(
        result.unwrap_err(),
        "Codex app-server response line exceeded 8 MiB limit."
    );
    let pid = fake.read_log()[0]["pid"].as_i64().unwrap();
    assert!(!pid_alive(pid));
}

#[test]
fn a_probe_stream_over_8_mib_is_an_error_and_stops_the_process() {
    use ubume_core::executables::codex_executable::capture_codex_process_output;
    for (stream, expected) in [
        ("stdout", "Codex probe stdout exceeded 8 MiB limit."),
        ("stderr", "Codex probe stderr exceeded 8 MiB limit."),
    ] {
        let env = IsolatedEnv::new();
        let host = host(&env);
        let fake = FakeExecutable::new(
            "codex",
            &format!(
                r#"
log({{ pid: process.pid }});
const block = 'x'.repeat(1024 * 1024);
for (let i = 0; i < 9; i++) process.{stream}.write(block);
setInterval(() => {{}}, 1000);
"#
            ),
            &Value::Null,
        );
        let error = capture_codex_process_output(
            &fake.path().to_string_lossy(),
            &["--version".to_string()],
            20000.0,
            &host,
        )
        .unwrap_err();
        assert_eq!(error.message, expected);
        assert_eq!(error.code, None);
        let pid = fake.read_log()[0]["pid"].as_i64().unwrap();
        wait_for("the capped probe to stop", || !pid_alive(pid));
    }
}

#[test]
fn auth_summaries_never_carry_terminal_control_sequences() {
    use ubume_core::codex::codex_auth::{
        CodexAuthProbeResult, CodexAuthState, get_auth_status_message,
    };
    let result = CodexAuthProbeResult {
        state: CodexAuthState::Unknown,
        raw_summary: "[login status] exit:1 - \u{1b}[31mbad\u{1b}]0;title\u{7}\u{1b}[0m"
            .to_string(),
        recommended_action: "run \u{1b}[2Jcodex login".to_string(),
        checked_at: 0.0,
    };
    let message = get_auth_status_message(&result);
    assert!(!message.contains('\u{1b}'), "{message:?}");
    assert!(message.contains("bad"));
}
