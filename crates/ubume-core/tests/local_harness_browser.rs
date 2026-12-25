//! Replays the browser tool surface against the reference
//! (`parity/core/local_harness_browser.ts`): argument validation, display descriptions,
//! display-safe URLs, URL admission, loopback detection, desktop-display detection and the
//! capability branches that need no installed browser. Also ports the reference's browser
//! schema, capability and URL policy tests.

use serde::Deserialize;
use ubume_core::computer_use::browser::tools::{
    BROWSER_INTERACTIONS, browser_description, browser_tool_names, is_browser_tool,
    safe_browser_url, validate_browser_arguments,
};
use ubume_core::computer_use::browser::{browser_url, is_loopback_url};
use ubume_core::computer_use::capability::{has_desktop_display, resolve_browser_capability};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Validation {
    tool: String,
    args: Object,
    result: Value,
    is_browser_tool: bool,
    description: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UrlCase {
    url: String,
    loopback: bool,
    safe: String,
    without_network: Value,
    with_network: Value,
}

#[derive(Deserialize)]
struct DisplayCase {
    env: Object,
    platform: String,
    display: bool,
}

#[derive(Deserialize)]
struct CapabilityCase {
    env: Object,
    platform: String,
    capability: Value,
}

#[derive(Deserialize)]
struct Golden {
    tools: Vec<String>,
    interactions: Vec<String>,
    validations: Vec<Validation>,
    urls: Vec<UrlCase>,
    displays: Vec<DisplayCase>,
    capabilities: Vec<CapabilityCase>,
}

fn platform(name: &str) -> Platform {
    match name {
        "linux" => Platform::Linux,
        "darwin" => Platform::Darwin,
        "win32" => Platform::Win32,
        _ => Platform::Other,
    }
}

fn env_of(platform: Platform, vars: &Object) -> Env {
    Env::from_pairs(
        platform,
        vars.iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_string())),
    )
}

fn url_result(
    result: Result<String, ubume_core::computer_use::browser::tools::BrowserToolError>,
) -> Value {
    match result {
        Ok(href) => json!({ "ok": true, "href": href }),
        Err(error) => json!({ "ok": false, "code": error.code, "message": error.message }),
    }
}

#[test]
fn the_browser_surface_matches_the_reference() {
    let golden: Golden = load_golden("core", "local_harness_browser.json");
    let mut report = Report::default();
    report.check(
        || "tool names".to_string(),
        browser_tool_names(),
        golden.tools.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    report.check(
        || "interactions".to_string(),
        BROWSER_INTERACTIONS.to_vec(),
        golden
            .interactions
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    for (index, case) in golden.validations.iter().enumerate() {
        let what = |part: &str| format!("validation {index} {part}: {} {:?}", case.tool, case.args);
        let result = match validate_browser_arguments(&case.tool, &case.args) {
            Ok(()) => json!({ "ok": true }),
            Err(error) => json!({ "ok": false, "code": error.code, "message": error.message }),
        };
        report.check(|| what("result"), result, case.result.clone());
        report.check(
            || what("is browser tool"),
            is_browser_tool(&case.tool),
            case.is_browser_tool,
        );
        if let Some(description) = &case.description {
            report.check(
                || what("description"),
                browser_description(&case.tool, &case.args),
                description.clone(),
            );
        }
    }
    for case in &golden.urls {
        let what = |part: &str| format!("url {:?} {part}", case.url);
        report.check(
            || what("loopback"),
            is_loopback_url(&case.url),
            case.loopback,
        );
        report.check(
            || what("safe"),
            safe_browser_url(&case.url),
            case.safe.clone(),
        );
        report.check(
            || what("without network"),
            url_result(browser_url(&case.url, false)),
            case.without_network.clone(),
        );
        report.check(
            || what("with network"),
            url_result(browser_url(&case.url, true)),
            case.with_network.clone(),
        );
    }
    for case in &golden.displays {
        let platform = platform(&case.platform);
        report.check(
            || format!("display {:?} {}", case.env, case.platform),
            has_desktop_display(&env_of(platform, &case.env), platform),
            case.display,
        );
    }
    let home = tempfile::tempdir().unwrap();
    let root = home.path().to_string_lossy().into_owned();
    for case in &golden.capabilities {
        let platform = platform(&case.platform);
        let env = env_of(platform, &case.env);
        let host = Host::new(platform, env.clone(), &root, &root);
        report.check(
            || format!("capability {:?} {}", case.env, case.platform),
            resolve_browser_capability(&env, &host).to_value(),
            case.capability.clone(),
        );
    }
    report.finish("local harness browser surface");
}

fn args(value: Value) -> Object {
    value.as_object().cloned().unwrap_or_default()
}

#[test]
fn browser_schemas_validate_every_tool_and_reject_malformed_calls() {
    assert_eq!(browser_tool_names().len(), 14);
    for (tool, call) in [
        ("browser_open", json!({})),
        (
            "browser_navigate",
            json!({ "url": "http://localhost:3000" }),
        ),
        ("browser_inspect", json!({})),
        ("browser_click", json!({ "element": "e7" })),
        ("browser_type", json!({ "element": "e8", "text": "" })),
        ("browser_press", json!({ "key": "Control+A" })),
        (
            "browser_select",
            json!({ "element": "e9", "values": ["one"] }),
        ),
        ("browser_scroll", json!({ "direction": "down" })),
        ("browser_back", json!({})),
        ("browser_forward", json!({})),
        ("browser_reload", json!({})),
        ("browser_screenshot", json!({})),
        ("browser_wait", json!({ "text": "Ready" })),
        ("browser_close", json!({})),
    ] {
        assert!(
            validate_browser_arguments(tool, &args(call.clone())).is_ok(),
            "{tool} {call}"
        );
    }
    for (tool, call) in [
        ("browser_click", json!({})),
        ("browser_click", json!({ "role": "button" })),
        (
            "browser_click",
            json!({ "element": "e1", "selector": "button" }),
        ),
        ("browser_type", json!({ "element": "e1", "text": 4 })),
        ("browser_wait", json!({ "delayMs": 6000 })),
        (
            "browser_wait",
            json!({ "text": "Ready", "loadState": "load" }),
        ),
        ("browser_wait", json!({ "text": "Ready", "timeoutMs": 0 })),
        ("browser_select", json!({ "element": "e1", "values": [] })),
        ("browser_press", json!({ "key": "not a key" })),
        (
            "browser_scroll",
            json!({ "direction": "down", "pixels": 999_999 }),
        ),
        ("browser_close", json!({ "unexpected": true })),
    ] {
        assert!(
            validate_browser_arguments(tool, &args(call.clone())).is_err(),
            "{tool} {call}"
        );
    }
    assert!(
        !browser_description(
            "browser_type",
            &args(json!({ "element": "e2", "text": "private-password" }))
        )
        .contains("private-password")
    );
}

#[test]
fn capability_depends_on_the_environment_and_reports_setup_failures() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().to_string_lossy().into_owned();
    let capability = |vars: Value| {
        let env = env_of(Platform::Linux, &args(vars));
        let host = Host::new(Platform::Linux, env.clone(), &root_path, &root_path);
        resolve_browser_capability(&env, &host)
    };
    assert_eq!(
        capability(json!({ "UBUME_BROWSER_ENABLED": "0" })).to_value()["status"],
        "unavailable"
    );
    let missing = capability(json!({ "UBUME_BROWSER_EXECUTABLE_PATH": "/missing/ubume-chromium" }));
    assert!(missing.reason.contains("install"), "{}", missing.reason);
    assert!(
        missing.reason.starts_with("Chromium executable missing"),
        "{}",
        missing.reason
    );
    let linux =
        |vars: Value| has_desktop_display(&env_of(Platform::Linux, &args(vars)), Platform::Linux);
    assert!(linux(json!({ "WAYLAND_DISPLAY": "wayland-0" })));
    assert!(!linux(json!({ "DISPLAY": ":0", "SSH_TTY": "/dev/pts/1" })));
    assert!(!linux(json!({})));
    assert_eq!(
        capability(json!({ "UBUME_BROWSER_MODE": "invalid" })).to_value()["status"],
        "unavailable"
    );
}

#[test]
fn the_url_policy_keeps_loopback_development_and_refuses_other_schemes_and_hosts() {
    for url in [
        "http://localhost:3000",
        "http://127.0.0.1:5173",
        "http://[::1]:8080",
    ] {
        assert!(browser_url(url, false).is_ok(), "{url}");
    }
    for url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "not a URL",
        "http://user:pass@localhost:3000",
    ] {
        assert!(browser_url(url, true).is_err(), "{url}");
    }
    assert!(!is_loopback_url("https://localhost.evil.invalid"));
    assert!(!is_loopback_url("ftp://127.0.0.1:21/"));
    assert!(!is_loopback_url("http://user:pass@127.0.0.1:3000/"));
    assert!(is_loopback_url("ws://localhost:1/"));
    let denied = browser_url("https://github.com", false).unwrap_err();
    assert!(
        denied.message.contains("network access"),
        "{}",
        denied.message
    );
}
