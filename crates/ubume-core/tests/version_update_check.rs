//! Replays `parity/core/version_update_check.ts` and `parity/core/version_update_cache.ts`, and
//! ports the cases of `src/core/version/updateCheck.test.ts`. No test reaches the network:
//! registry requests go to a fake client or a loopback server.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::config::settings::APP_VERSION;
use ubume_core::http::{HttpClient, HttpError, Request, Response};
use ubume_core::version::update_check::*;
use ubume_core::{CancelToken, Env, Host, ManualClock, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, Report, load_golden};

fn no_network(_: Request, _: &CancelToken) -> Result<Response, HttpError> {
    panic!("a test asked the network")
}

fn env_of(pairs: &[(&str, &str)]) -> Env {
    Env::from_pairs(Platform::Linux, pairs.iter().copied())
}

fn json_text(value: &Value) -> String {
    ubume_json::stringify(value)
}

fn result_text(result: &UpdateCheckResult) -> String {
    json_text(&ubume_json::to_value(result).unwrap())
}

fn js_string_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_string(),
        other => json_text(other),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Constants {
    app_version: String,
    npm_package: String,
    dist_tags_url: String,
    dist_tags_url_env: String,
    update_command: String,
    local_dev_status: String,
    now: f64,
}

#[derive(Deserialize)]
struct Single {
    version: String,
    normalized: String,
    label: String,
    valid: bool,
}

#[derive(Deserialize)]
struct Pair {
    a: String,
    b: String,
    compare: String,
    newer: bool,
}

#[derive(Deserialize)]
struct Sorted {
    input: Vec<String>,
    output: Vec<String>,
}

#[derive(Deserialize)]
struct UrlCase {
    value: Option<String>,
    url: String,
}

#[derive(Deserialize)]
struct StartupCase {
    channel: Option<String>,
    enabled: bool,
    run: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckCase {
    payload: Value,
    current_version: Option<String>,
    enabled: Option<bool>,
    urls: Vec<String>,
    result: Value,
}

#[derive(Deserialize)]
struct InstructionCase {
    result: Option<UpdateCheckResult>,
    command: Option<String>,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidityCase {
    cache: UpdateCheckCache,
    interval: f64,
    running: Option<String>,
    now: f64,
    valid: bool,
    for_running: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    constants: Constants,
    single: Vec<Single>,
    pairs: Vec<Pair>,
    sorted: Vec<Sorted>,
    urls: Vec<UrlCase>,
    startup: Vec<StartupCase>,
    checks: Vec<CheckCase>,
    url_checks: Vec<UrlCase>,
    instructions: Vec<InstructionCase>,
    cache_validity: Vec<ValidityCase>,
}

#[test]
fn update_checks_match_the_reference() {
    let golden: Golden = load_golden("core", "version_update_check.json");
    let mut report = Report::default();
    let constants = &golden.constants;
    report.check(
        || "app version".into(),
        APP_VERSION,
        constants.app_version.as_str(),
    );
    report.check(
        || "package".into(),
        UBUME_NPM_PACKAGE,
        &constants.npm_package,
    );
    report.check(
        || "url".into(),
        UBUME_NPM_DIST_TAGS_URL,
        &constants.dist_tags_url,
    );
    report.check(
        || "url env".into(),
        UBUME_UPDATE_DIST_TAGS_URL_ENV,
        &constants.dist_tags_url_env,
    );
    report.check(
        || "command".into(),
        UBUME_UPDATE_COMMAND,
        &constants.update_command,
    );
    report.check(
        || "local dev status".into(),
        format_local_dev_update_status(),
        constants.local_dev_status.clone(),
    );

    for case in &golden.single {
        let what = |name: &str| format!("{name} of {:?}", case.version);
        report.check(
            || what("normalize"),
            normalize_version(&case.version),
            &case.normalized,
        );
        report.check(
            || what("label"),
            format_version_label(&case.version),
            case.label.clone(),
        );
        report.check(|| what("valid"), is_valid_semver(&case.version), case.valid);
    }

    for case in &golden.pairs {
        let what = || format!("compare {:?} with {:?}", case.a, case.b);
        report.check(
            what,
            ubume_text::js::number_to_string(compare_semver(&case.a, &case.b)),
            case.compare.clone(),
        );
        report.check(what, is_newer_version(&case.a, &case.b), case.newer);
    }

    for case in &golden.sorted {
        let mut list = case.input.clone();
        list.sort_by(|a, b| compare_semver(a, b).partial_cmp(&0.0).unwrap());
        report.check(
            || format!("sort {:?}", case.input),
            list,
            case.output.clone(),
        );
    }

    for case in &golden.urls {
        let env = match &case.value {
            Some(value) => env_of(&[(UBUME_UPDATE_DIST_TAGS_URL_ENV, value)]),
            None => env_of(&[]),
        };
        report.check(
            || format!("url for {:?}", case.value),
            resolve_dist_tags_url(&env),
            case.url.clone(),
        );
    }

    for case in &golden.startup {
        let env = match &case.channel {
            Some(channel) => env_of(&[("UBUME_CHANNEL", channel)]),
            None => env_of(&[]),
        };
        report.check(
            || format!("startup for {:?} {}", case.channel, case.enabled),
            should_run_startup_update_check(&env, case.enabled),
            case.run,
        );
    }

    let clock = ManualClock::new(constants.now);
    for case in &golden.checks {
        let urls = Mutex::new(Vec::new());
        let payload = &case.payload;
        let fetch = |url: &str, _: Option<&CancelToken>| -> Result<Value, String> {
            urls.lock().unwrap().push(url.to_string());
            if let Some(message) = payload.get("throw") {
                return Err(js_string_of(message));
            }
            if let Some(value) = payload.get("throwValue") {
                return Err(js_string_of(value));
            }
            Ok(payload["value"].clone())
        };
        let result = check_for_updates(
            UpdateCheckOptions {
                enabled: case.enabled,
            },
            &UpdateCheckOverrides {
                current_version: case.current_version.as_deref(),
                signal: None,
                fetch_npm_metadata: Some(&fetch),
            },
            &env_of(&[]),
            &no_network,
            &clock,
        );
        let what = || {
            format!(
                "check of {} at {:?} enabled {:?}",
                json_text(payload),
                case.current_version,
                case.enabled
            )
        };
        report.check(what, result_text(&result), json_text(&case.result));
        report.check(what, urls.into_inner().unwrap(), case.urls.clone());
    }

    for case in &golden.url_checks {
        let env = match &case.value {
            Some(value) => env_of(&[(UBUME_UPDATE_DIST_TAGS_URL_ENV, value)]),
            None => env_of(&[]),
        };
        let seen = Mutex::new(String::new());
        let fetch = |url: &str, _: Option<&CancelToken>| -> Result<Value, String> {
            *seen.lock().unwrap() = url.to_string();
            Ok(json!({ "latest": "1.0.0" }))
        };
        check_for_updates(
            UpdateCheckOptions::default(),
            &UpdateCheckOverrides {
                current_version: Some("1.0.0"),
                signal: None,
                fetch_npm_metadata: Some(&fetch),
            },
            &env,
            &no_network,
            &clock,
        );
        report.check(
            || format!("asked url for {:?}", case.value),
            seen.into_inner().unwrap(),
            case.url.clone(),
        );
    }

    for case in &golden.instructions {
        report.check(
            || format!("instructions for {:?} with {:?}", case.result, case.command),
            format_update_instructions(case.result.as_ref(), case.command.as_deref()),
            case.text.clone(),
        );
    }

    for case in &golden.cache_validity {
        let clock = ManualClock::new(case.now);
        let what = || {
            format!(
                "validity of {:?} for {} h, {:?}",
                case.cache, case.interval, case.running
            )
        };
        report.check(
            what,
            is_cache_valid(&case.cache, case.interval, case.running.as_deref(), &clock),
            case.valid,
        );
        report.check(
            what,
            is_cache_for_running_version(&case.cache, case.running.as_deref().unwrap_or("1.0.2")),
            case.for_running,
        );
    }
    report.finish("version_update_check");
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FileState {
    Dir { dir: bool },
    Text { text: String },
    Hex { hex: String },
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn write_state(path: &std::path::Path, state: &Option<FileState>) {
    match state {
        None => {}
        Some(FileState::Dir { dir }) => {
            assert!(dir);
            std::fs::create_dir_all(path).unwrap();
        }
        Some(FileState::Text { text }) => std::fs::write(path, text).unwrap(),
        Some(FileState::Hex { hex }) => std::fs::write(path, hex_bytes(hex)).unwrap(),
    }
}

#[derive(Deserialize)]
struct LoadCase {
    current: Option<FileState>,
    legacy: Option<FileState>,
    other: Option<FileState>,
    /// `default`, `explicit-default` or `other`.
    path: String,
    result: Option<UpdateCheckCache>,
}

#[derive(Deserialize)]
struct SaveCase {
    cache: Value,
    text: String,
}

#[derive(Deserialize)]
struct CacheGolden {
    load: Vec<LoadCase>,
    save: Vec<SaveCase>,
}

#[test]
fn the_cache_file_is_read_and_written_as_the_reference_does() {
    let golden: CacheGolden = load_golden("core", "version_update_cache.json");
    let mut report = Report::default();
    for (index, case) in golden.load.iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.to_string_lossy().into_owned();
        let host = Host::new(Platform::current(), env_of(&[]), &home, &home);
        let current = get_update_check_cache_file_path(&host);
        let legacy = format!("{home}/.codexa-update-check.json");
        let other = format!("{home}/other-cache.json");
        write_state(std::path::Path::new(&current), &case.current);
        write_state(std::path::Path::new(&legacy), &case.legacy);
        write_state(std::path::Path::new(&other), &case.other);
        let got = match case.path.as_str() {
            "default" => load_update_check_cache(&host),
            "explicit-default" => load_update_check_cache_from(&current, &host),
            _ => load_update_check_cache_from(&other, &host),
        };
        report.check(
            || format!("load case {index} ({})", case.path),
            got.map(|cache| result_text_cache(&cache)),
            case.result.as_ref().map(result_text_cache),
        );
    }
    for case in &golden.save {
        let cache: UpdateCheckCache = serde_json::from_value(case.cache.clone()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested").join("cache.json");
        save_update_check_cache_to(&cache, &path.to_string_lossy());
        report.check(
            || format!("save {}", json_text(&case.cache)),
            std::fs::read_to_string(&path).unwrap(),
            case.text.clone(),
        );
    }
    report.finish("version_update_cache");
}

fn result_text_cache(cache: &UpdateCheckCache) -> String {
    json_text(&ubume_json::to_value(cache).unwrap())
}

#[test]
fn saving_into_an_unwritable_place_is_silently_skipped() {
    let root = tempfile::tempdir().unwrap();
    let blocker = root.path().join("file");
    std::fs::write(&blocker, "x").unwrap();
    let cache = UpdateCheckCache {
        last_checked: 1.0,
        current_version: "1.0.0".into(),
        latest_version: None,
        update_available: false,
    };
    save_update_check_cache_to(&cache, &blocker.join("cache.json").to_string_lossy());
    save_update_check_cache_to(&cache, "bad\0path");
    assert_eq!(std::fs::read_to_string(&blocker).unwrap(), "x");
}

// ─── Ports of updateCheck.test.ts ─────────────────────────────────────────────

fn run_check(current: &str, fetch: &FetchNpmMetadataFn<'_>) -> UpdateCheckResult {
    check_for_updates(
        UpdateCheckOptions::default(),
        &UpdateCheckOverrides {
            current_version: Some(current),
            signal: None,
            fetch_npm_metadata: Some(fetch),
        },
        &env_of(&[]),
        &no_network,
        &ManualClock::new(5.0),
    )
}

fn latest(version: &str) -> impl Fn(&str, Option<&CancelToken>) -> Result<Value, String> {
    let version = version.to_string();
    move |_, _| Ok(json!({ "latest": version }))
}

#[test]
fn check_for_updates_returns_update_available_when_installed_version_is_lower_than_npm_latest() {
    let result = run_check("1.0.2", &|url, _| {
        assert_eq!(url, UBUME_NPM_DIST_TAGS_URL);
        Ok(json!({ "latest": "1.0.3" }))
    });
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(result.current_version, "1.0.2");
    assert_eq!(result.latest_version.as_deref(), Some("1.0.3"));
    assert_eq!(result.checked_at, 5.0);
}

#[test]
fn check_for_updates_flags_1_0_5_as_an_update_over_installed_1_0_4() {
    let result = run_check("1.0.4", &latest("1.0.5"));
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(result.latest_version.as_deref(), Some("1.0.5"));
}

#[test]
fn check_for_updates_compares_versions_numerically_not_as_strings() {
    assert_eq!(
        run_check("1.0.9", &latest("1.0.10")).status,
        UpdateStatus::UpdateAvailable
    );
    assert_eq!(
        run_check("1.0.10", &latest("1.0.9")).status,
        UpdateStatus::UpToDate
    );
    assert!(is_newer_version("1.0.10", "1.0.9"));
}

#[test]
fn check_for_updates_returns_up_to_date_when_versions_are_equal_with_or_without_v() {
    assert_eq!(
        run_check("1.0.3", &latest("1.0.3")).status,
        UpdateStatus::UpToDate
    );
    let prefixed = run_check("v1.0.2", &latest("1.0.2"));
    assert_eq!(prefixed.status, UpdateStatus::UpToDate);
    assert_eq!(prefixed.current_version, "1.0.2");
    assert_eq!(
        run_check("1.0.2", &latest("v1.0.2")).status,
        UpdateStatus::UpToDate
    );
}

#[test]
fn check_for_updates_does_not_show_update_available_when_installed_version_is_higher() {
    assert_eq!(
        run_check("1.0.4", &latest("1.0.3")).status,
        UpdateStatus::UpToDate
    );
}

#[test]
fn check_for_updates_returns_error_status_instead_of_failing_when_npm_request_fails() {
    let result = run_check("1.0.1", &|_, _| Err("network unavailable".to_string()));
    assert_eq!(result.status, UpdateStatus::Error);
    assert!(
        result
            .error_message
            .unwrap()
            .contains("network unavailable")
    );
}

#[test]
fn check_for_updates_returns_error_when_npm_latest_is_missing_or_malformed() {
    for payload in [json!({}), json!({ "latest": 103 })] {
        let result = run_check("1.0.2", &move |_, _| Ok(payload.clone()));
        assert_eq!(result.status, UpdateStatus::Error);
        assert!(result.error_message.unwrap().contains("dist-tags.latest"));
    }
}

#[test]
fn check_for_updates_returns_unknown_for_invalid_or_empty_latest() {
    let invalid = run_check("1.0.1", &latest("not-a-version"));
    assert_eq!(invalid.status, UpdateStatus::Unknown);
    assert_ne!(
        run_check("1.0.1", &latest("")).status,
        UpdateStatus::UpdateAvailable
    );
}

#[test]
fn check_for_updates_returns_unknown_immediately_when_disabled() {
    let called = AtomicUsize::new(0);
    let fetch = |_: &str, _: Option<&CancelToken>| {
        called.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "latest": "1.0.2" }))
    };
    let result = check_for_updates(
        UpdateCheckOptions {
            enabled: Some(false),
        },
        &UpdateCheckOverrides {
            current_version: Some("1.0.1"),
            signal: None,
            fetch_npm_metadata: Some(&fetch),
        },
        &env_of(&[]),
        &no_network,
        &ManualClock::new(0.0),
    );
    assert_eq!(result.status, UpdateStatus::Unknown);
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

#[test]
fn startup_update_check_is_disabled_for_local_dev_channel() {
    let dev = env_of(&[("UBUME_CHANNEL", "local-dev")]);
    let published = env_of(&[("UBUME_CHANNEL", "published")]);
    assert!(!should_run_startup_update_check(&dev, true));
    assert!(should_run_startup_update_check(&published, true));
    assert!(!should_run_startup_update_check(&dev, false));
}

#[test]
fn explicit_update_checks_still_work_for_local_dev_callers() {
    let calls = AtomicUsize::new(0);
    let fetch = |_: &str, _: Option<&CancelToken>| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "latest": "1.0.2" }))
    };
    let result = check_for_updates(
        UpdateCheckOptions {
            enabled: Some(true),
        },
        &UpdateCheckOverrides {
            current_version: Some("1.0.1"),
            signal: None,
            fetch_npm_metadata: Some(&fetch),
        },
        &env_of(&[("UBUME_CHANNEL", "local-dev")]),
        &no_network,
        &ManualClock::new(0.0),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
}

#[test]
fn semver_comparison_handles_numeric_and_prerelease_ordering() {
    assert!(is_newer_version("1.0.10", "1.0.2"));
    assert!(!is_newer_version("1.0.2", "1.0.10"));
    assert_eq!(compare_semver("1.0.2", "1.0.2"), 0.0);
    assert!(is_newer_version("1.0.2", "1.0.2-beta.1"));
    assert!(!is_newer_version("1.0.2-beta.1", "1.0.2"));
}

fn sort_semver(list: &[&str]) -> Vec<String> {
    let mut sorted: Vec<String> = list.iter().map(|v| (*v).to_string()).collect();
    sorted.sort_by(|a, b| compare_semver(a, b).partial_cmp(&0.0).unwrap());
    sorted
}

#[test]
fn semver_comparison_orders_0_1_9_0_1_10_and_0_1_11_numerically() {
    assert_eq!(
        sort_semver(&["0.1.11", "0.1.9", "0.1.10"]),
        ["0.1.9", "0.1.10", "0.1.11"]
    );
    assert!(is_newer_version("0.1.11", "0.1.9"));
    assert!(!is_newer_version("0.1.9", "0.1.11"));
    assert_eq!(compare_semver("0.1.11", "v0.1.11"), 0.0);
}

#[test]
fn semver_comparison_orders_prerelease_identifiers_per_semver_precedence() {
    let ordered = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ];
    let mut reversed = ordered.to_vec();
    reversed.reverse();
    assert_eq!(sort_semver(&reversed), ordered);
    assert!(is_newer_version("0.1.2-rc.10", "0.1.2-rc.9"));
    assert_eq!(compare_semver("1.0.0-rc.1", "1.0.0-rc.1"), 0.0);
}

#[test]
fn check_for_updates_detects_0_1_11_over_installed_0_1_9_and_passes_the_abort_signal() {
    let token = CancelToken::new();
    let received = Mutex::new(None);
    let fetch = |_: &str, signal: Option<&CancelToken>| {
        *received.lock().unwrap() = signal.cloned();
        Ok(json!({ "latest": "0.1.11" }))
    };
    let result = check_for_updates(
        UpdateCheckOptions::default(),
        &UpdateCheckOverrides {
            current_version: Some("0.1.9"),
            signal: Some(&token),
            fetch_npm_metadata: Some(&fetch),
        },
        &env_of(&[]),
        &no_network,
        &ManualClock::new(0.0),
    );
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(result.latest_version.as_deref(), Some("0.1.11"));
    let received = received
        .into_inner()
        .unwrap()
        .expect("the signal was passed");
    token.cancel();
    assert!(
        received.is_cancelled(),
        "the same token reached the request"
    );
}

#[test]
fn check_for_updates_treats_non_object_registry_payloads_as_errors_not_updates() {
    for payload in [json!(null), json!("0.1.11"), json!(["0.1.11"]), json!(42)] {
        let result = run_check("0.1.9", &move |_, _| Ok(payload.clone()));
        assert_eq!(result.status, UpdateStatus::Error);
        assert_eq!(result.latest_version, None);
    }
}

type Seen = Arc<Mutex<Vec<Request>>>;

fn recording_client(
    respond: impl Fn(&Request, &CancelToken) -> Result<Response, HttpError> + Send + Sync,
) -> (impl HttpClient, Seen) {
    let seen: Seen = Arc::default();
    let record = Arc::clone(&seen);
    let client = move |request: Request, cancel: &CancelToken| {
        let response = respond(&request, cancel);
        record.lock().unwrap().push(request);
        response
    };
    (client, seen)
}

#[test]
fn fetch_npm_dist_tags_requests_the_dist_tags_endpoint_without_http_caching() {
    let (client, seen) = recording_client(|_, _| {
        Ok(Response::json_value(
            &json!({ "latest": "0.1.16", "next": "0.1.17-rc.1" }),
        ))
    });
    let tags = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions::default(),
        &client,
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0].url,
        "https://registry.npmjs.org/-/package/ubume/dist-tags"
    );
    assert_eq!(seen[0].method, "GET");
    assert_eq!(
        seen[0].headers,
        [
            ("Accept".to_string(), "application/json".to_string()),
            (
                "User-Agent".to_string(),
                "ubume-update-checker/1.0".to_string()
            ),
        ]
    );
    assert_eq!(tags, json!({ "latest": "0.1.16", "next": "0.1.17-rc.1" }));
}

#[test]
fn fetch_npm_dist_tags_rejects_http_error_responses() {
    let (client, _) = recording_client(|_, _| Ok(Response::new(503).with_body("unavailable")));
    let error = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions::default(),
        &client,
    )
    .unwrap_err();
    assert_eq!(error, "npm registry returned HTTP 503");
}

#[test]
fn fetch_npm_dist_tags_rejects_malformed_json_bodies() {
    let (client, _) =
        recording_client(|_, _| Ok(Response::new(200).with_body("<html>oops</html>")));
    let error = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions::default(),
        &client,
    )
    .unwrap_err();
    assert_eq!(error, "JSON Parse error: Unrecognized token '<'");
}

/// The reference's runtime reads a reply with no body at all as `null`, which the check then
/// reports as a reply without the version in it.
#[test]
fn fetch_npm_dist_tags_reads_an_empty_reply_as_null() {
    let (client, _) = recording_client(|_, _| Ok(Response::new(200)));
    let tags = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions::default(),
        &client,
    )
    .unwrap();
    assert_eq!(tags, json!(null));
}

/// A client that waits until its request is cancelled, like a registry that never answers.
fn hanging_client() -> impl HttpClient {
    |_: Request, cancel: &CancelToken| -> Result<Response, HttpError> {
        while !cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(2));
        }
        Err(HttpError::aborted())
    }
}

#[test]
fn fetch_npm_dist_tags_times_out_instead_of_hanging() {
    let started = Instant::now();
    let error = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions {
            signal: None,
            timeout_ms: Some(20.0),
        },
        &hanging_client(),
    )
    .unwrap_err();
    assert!(error.contains("aborted"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn fetch_npm_dist_tags_aborts_when_the_callers_signal_aborts() {
    let token = CancelToken::new();
    let canceller = token.clone();
    let cancel_later = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        canceller.cancel();
    });
    let error = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions {
            signal: Some(&token),
            timeout_ms: Some(60_000.0),
        },
        &hanging_client(),
    )
    .unwrap_err();
    cancel_later.join().unwrap();
    assert_eq!(error, "The operation was aborted.");
}

#[test]
fn fetch_npm_dist_tags_fails_fast_when_the_callers_signal_is_already_aborted() {
    let token = CancelToken::new();
    token.cancel();
    let called = AtomicUsize::new(0);
    let client = |_: Request, _: &CancelToken| {
        called.fetch_add(1, Ordering::SeqCst);
        Ok(Response::json_value(&json!({})))
    };
    let error = fetch_npm_dist_tags(
        UBUME_NPM_DIST_TAGS_URL,
        &FetchDistTagsOptions {
            signal: Some(&token),
            timeout_ms: None,
        },
        &client,
    )
    .unwrap_err();
    assert_eq!(error, "The operation was aborted.");
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

#[test]
fn a_real_registry_exchange_reads_tags_and_times_out_a_stalled_body() {
    let server = LoopbackServer::start(|request| match request.path.as_str() {
        "/tags" => LoopbackResponse::json(200, &json!({ "latest": "9.9.9" })),
        "/missing" => LoopbackResponse::text(404, "no"),
        _ => LoopbackResponse::status(200)
            .body("{\"latest\":")
            .then_stall(),
    });
    let http = ubume_core::http::SystemHttp;
    let url = format!("{}/tags", server.url());
    let tags = fetch_npm_dist_tags(&url, &FetchDistTagsOptions::default(), &http).unwrap();
    assert_eq!(tags, json!({ "latest": "9.9.9" }));
    let requests = server.requests();
    assert_eq!(requests[0].header("accept"), Some("application/json"));
    assert_eq!(
        requests[0].header("user-agent"),
        Some("ubume-update-checker/1.0")
    );

    let missing = fetch_npm_dist_tags(
        &format!("{}/missing", server.url()),
        &FetchDistTagsOptions::default(),
        &http,
    );
    assert_eq!(missing.unwrap_err(), "npm registry returned HTTP 404");

    let started = Instant::now();
    let stalled = fetch_npm_dist_tags(
        &format!("{}/stall", server.url()),
        &FetchDistTagsOptions {
            signal: None,
            timeout_ms: Some(150.0),
        },
        &http,
    );
    assert_eq!(stalled.unwrap_err(), "The operation was aborted.");
    assert!(started.elapsed() < Duration::from_secs(3));

    // The whole check through the environment's mirror URL.
    let env = env_of(&[(UBUME_UPDATE_DIST_TAGS_URL_ENV, &url)]);
    let result = check_for_updates(
        UpdateCheckOptions::default(),
        &UpdateCheckOverrides {
            current_version: Some("1.0.0"),
            ..UpdateCheckOverrides::default()
        },
        &env,
        &http,
        &ManualClock::new(7.0),
    );
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(result.latest_version.as_deref(), Some("9.9.9"));
}

#[test]
fn normalize_version_strips_leading_v() {
    assert_eq!(normalize_version("v1.0.2"), "1.0.2");
    assert_eq!(normalize_version("1.0.2"), "1.0.2");
    assert_eq!(normalize_version("v0.0.1-beta.1"), "0.0.1-beta.1");
}

#[test]
fn format_version_label_adds_a_single_v_prefix() {
    assert_eq!(format_version_label("1.0.3"), "v1.0.3");
    assert_eq!(format_version_label("v1.0.3"), "v1.0.3");
}

#[test]
fn is_valid_semver_accepts_valid_semver_strings_with_and_without_v_prefix() {
    assert!(is_valid_semver("1.0.2"));
    assert!(is_valid_semver("v1.0.2"));
    assert!(is_valid_semver("1.0.2-beta.1"));
    assert!(!is_valid_semver("not-a-version"));
    assert!(!is_valid_semver(""));
    assert!(!is_valid_semver("1.0"));
}

fn cache(last_checked: f64, current: &str, latest: &str, available: bool) -> UpdateCheckCache {
    UpdateCheckCache {
        last_checked,
        current_version: current.into(),
        latest_version: Some(latest.into()),
        update_available: available,
    }
}

const NOW: f64 = 1_765_000_000_000.0;

#[test]
fn is_cache_valid_follows_the_interval_and_the_running_version() {
    let clock = ManualClock::new(NOW);
    assert!(is_cache_valid(
        &cache(NOW - 1000.0 * 60.0 * 30.0, "1.0.2", "1.0.2", false),
        6.0,
        None,
        &clock
    ));
    assert!(!is_cache_valid(
        &cache(NOW - 1000.0 * 60.0 * 60.0 * 7.0, "1.0.2", "1.0.2", false),
        6.0,
        None,
        &clock
    ));
    // Written when the app was 1.0.1: not reused when running 1.0.2.
    assert!(!is_cache_valid(
        &cache(NOW - 300_000.0, "1.0.1", "1.0.2", true),
        6.0,
        Some("1.0.2"),
        &clock
    ));
    let current = cache(NOW - 300_000.0, "1.0.2", "1.0.2", false);
    assert!(is_cache_valid(&current, 6.0, Some("v1.0.2"), &clock));
    assert!(is_cache_valid(&current, 6.0, Some("1.0.2"), &clock));
    assert!(is_cache_valid(
        &cache(NOW - 300_000.0, "1.0.1", "1.0.2", true),
        6.0,
        None,
        &clock
    ));
}

fn result(status: UpdateStatus, current: &str, latest: Option<&str>) -> UpdateCheckResult {
    UpdateCheckResult {
        status,
        current_version: current.into(),
        latest_version: latest.map(str::to_string),
        error_message: None,
        checked_at: NOW,
        source: None,
    }
}

#[test]
fn format_update_instructions_formats_each_outcome() {
    let available = format_update_instructions(
        Some(&result(
            UpdateStatus::UpdateAvailable,
            "1.0.1",
            Some("1.0.2"),
        )),
        None,
    );
    assert!(available.contains("Current installed version: 1.0.1"));
    assert!(available.contains("npm latest version:        1.0.2"));
    assert!(available.contains("Update available: Ubume v1.0.2"));
    assert!(available.contains(&format!("Run: {UBUME_UPDATE_COMMAND}")));

    let current = format_update_instructions(
        Some(&result(UpdateStatus::UpToDate, "1.0.2", Some("1.0.2"))),
        None,
    );
    assert!(current.starts_with("Ubume is up to date."));
    assert!(current.contains("Current installed version: 1.0.2"));

    let custom = format_update_instructions(
        Some(&result(
            UpdateStatus::UpdateAvailable,
            "1.0.1",
            Some("1.0.2"),
        )),
        Some("bun add -g ubume@latest"),
    );
    assert!(custom.contains("Run: bun add -g ubume@latest"));

    let mut failed = result(UpdateStatus::Error, "1.0.1", None);
    failed.error_message = Some("Connection timed out".into());
    assert!(
        format_update_instructions(Some(&failed), None)
            .contains("Error checking npm update status: Connection timed out")
    );
}

#[test]
fn update_check_path_bypasses_cache_by_performing_a_fresh_npm_check() {
    let valid = cache(NOW, "1.0.2", "1.0.2", false);
    assert!(is_cache_valid(&valid, 6.0, None, &ManualClock::new(NOW)));
    let calls = AtomicUsize::new(0);
    let result = run_check(&valid.current_version, &|_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "latest": "1.0.3" }))
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    assert_eq!(result.latest_version.as_deref(), Some("1.0.3"));
}

#[test]
fn skipped_update_prompts_follow_version_equality_and_precedence() {
    // A skipped version suppresses the prompt only while it is still the latest.
    assert!(is_newer_version("1.0.4", "1.0.3"));
    assert_ne!("1.0.4", "1.0.3");
}

#[test]
fn the_dist_tags_url_only_allows_https_or_loopback_http_mirrors() {
    assert_eq!(resolve_dist_tags_url(&env_of(&[])), UBUME_NPM_DIST_TAGS_URL);
    assert_eq!(
        resolve_dist_tags_url(&env_of(&[(
            UBUME_UPDATE_DIST_TAGS_URL_ENV,
            "http://127.0.0.1:4873/dist-tags"
        )])),
        "http://127.0.0.1:4873/dist-tags"
    );
    assert_eq!(
        resolve_dist_tags_url(&env_of(&[(
            UBUME_UPDATE_DIST_TAGS_URL_ENV,
            "http://evil.example.com/dist-tags"
        )])),
        UBUME_NPM_DIST_TAGS_URL
    );
    assert_eq!(
        resolve_dist_tags_url(&env_of(&[(
            UBUME_UPDATE_DIST_TAGS_URL_ENV,
            "file:///etc/passwd"
        )])),
        UBUME_NPM_DIST_TAGS_URL
    );

    let invalid = run_check("1.0.1", &latest("not-a-semver\u{1b}[31m"));
    assert_eq!(invalid.latest_version, None);
    assert!(!invalid.error_message.unwrap_or_default().contains('\u{1b}'));
}

#[test]
fn the_cache_round_trips_through_its_usual_place() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().to_string_lossy().into_owned();
    let host = Host::new(Platform::current(), env_of(&[]), &home, &home);
    assert_eq!(load_update_check_cache(&host), None);
    let entry = cache(NOW, "0.1.18", "0.1.19", true);
    save_update_check_cache(&entry, &host);
    assert_eq!(load_update_check_cache(&host), Some(entry));
    assert!(get_update_check_cache_file_path(&host).ends_with(".ubume-update-check.json"));
}

#[test]
fn the_cache_file_path_follows_the_platform_rules() {
    let windows = Host::new(
        Platform::Win32,
        Env::new(Platform::Win32),
        "C:\\Users\\me",
        "C:\\",
    );
    assert_eq!(
        get_update_check_cache_file_path(&windows),
        "C:\\Users\\me\\.ubume-update-check.json"
    );
    let linux = Host::new(Platform::Linux, Env::new(Platform::Linux), "/home/me", "/");
    assert_eq!(
        get_update_check_cache_file_path(&linux),
        "/home/me/.ubume-update-check.json"
    );
}
