//! The direct Anthropic API model inventory against the reference: goldens from
//! `parity/core/claude_anthropic_discovery.ts`, and the reference's `anthropicDiscovery.test.ts`.
//! Fetches go to a loopback server answering with the scenario's scripted pages.

use std::sync::Arc;

use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::http::SystemHttp;
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::anthropic_discovery::{
    anthropic_api_base, fetch_anthropic_models, parse_anthropic_models,
};
use ubume_core::provider_runtime::types::{ProviderId, ProviderModel};
use ubume_json::{Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, Report, load_golden};

/// Every object's fields in name order and every number as a double: the shared model types
/// fix their own field order.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(record) => {
            let mut fields: Vec<(&String, &Value)> = record.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| (key.clone(), canonical(value)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn text(value: &Value) -> String {
    ubume_json::stringify(&canonical(value))
}

fn host(vars: &[(&str, &str)]) -> Host {
    let mut env = Env::new(Platform::current());
    for (key, value) in vars {
        env.set(key, value);
    }
    Host::new(Platform::current(), env, "/home/user", "/")
}

/// The one deliberate difference from the reference in this file: a context window that is not
/// a whole number of at most 64 bits (the golden holds `2.5`) reads as not reported, because
/// token counts are whole numbers here (as in DIVERGENCES.md entry 24). The reference keeps
/// the number. Rewrites the reference's models in `want` to that and counts the rewrites, so
/// the replay still compares every other field; `fractional_context_windows_read_as_not_reported`
/// asserts the difference itself.
fn expect_whole_context_windows(want: &mut Value) -> usize {
    let Some(models) = want.get_mut("models").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut rewritten = 0;
    for model in models {
        let window = &mut model["contextWindow"];
        if let Some(tokens) = window.as_f64()
            && !(tokens.fract() == 0.0 && tokens > 0.0 && tokens < 18_446_744_073_709_551_616.0)
        {
            *window = Value::Null;
            rewritten += 1;
        }
    }
    rewritten
}

fn config(value: &Value) -> ProviderWorkspaceOverride {
    ProviderWorkspaceOverride {
        api_key: value["apiKey"].as_str().map(str::to_string),
        base_url: value["baseUrl"].as_str().map(str::to_string),
        ..Default::default()
    }
}

#[test]
fn inventory_parsing_matches_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic_discovery.json");
    let mut report = Report::default();
    let mut divergent = 0;
    for (index, case) in golden["parses"].as_array().unwrap().iter().enumerate() {
        let got = match parse_anthropic_models(&case["body"]) {
            Ok(models) => json!({ "models": serde_json::to_value(&models).unwrap() }),
            Err(error) => json!({ "error": error }),
        };
        let mut want = case.clone();
        want.as_object_mut().unwrap().shift_remove("body");
        divergent += expect_whole_context_windows(&mut want);
        report.check(
            || format!("parse {index}: {}", ubume_json::stringify(&case["body"])),
            text(&got),
            text(&want),
        );
    }
    for case in golden["bases"].as_array().unwrap() {
        let mut vars = Vec::new();
        if let Some(environment) = case["environment"].as_str() {
            vars.push(("ANTHROPIC_BASE_URL", environment));
        }
        let configured = case["configured"]
            .as_str()
            .map(|base| config(&json!({ "baseUrl": base })));
        report.check(
            || format!("base {case}"),
            anthropic_api_base(configured.as_ref(), &host(&vars)),
            case["base"].as_str().unwrap().to_string(),
        );
    }
    println!(
        "anthropic_discovery parsing: {divergent} fractional context windows read as not reported"
    );
    report.finish("anthropic_discovery parsing");
}

#[test]
fn paginated_fetches_match_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic_discovery.json");
    let mut report = Report::default();
    let mut divergent = 0;
    for case in golden["runs"].as_array().unwrap() {
        let scenario = &case["scenario"];
        let name = scenario["name"].as_str().unwrap().to_string();
        let pages: Vec<Value> = scenario["pages"].as_array().unwrap().clone();
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        let server = LoopbackServer::start(move |_| {
            let index = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match pages.get(index) {
                Some(page) => LoopbackResponse::text(
                    page["status"].as_u64().unwrap() as u16,
                    page["body"].as_str().unwrap(),
                ),
                None => LoopbackResponse::status(500),
            }
        });
        let origin = server.url().to_string();
        let mut provider_config = json!({ "baseUrl": origin });
        if let Some(fields) = scenario["config"].as_object() {
            for (key, value) in fields {
                let value = value
                    .as_str()
                    .map(|text| Value::String(text.replace("http://127.0.0.1:41999", &origin)))
                    .unwrap_or_else(|| value.clone());
                provider_config[key.as_str()] = value;
            }
        }
        let mut vars = Vec::new();
        if let Some(key) = scenario["envKey"].as_str() {
            vars.push(("ANTHROPIC_API_KEY", key));
        }
        let result = fetch_anthropic_models(
            Some(&config(&provider_config)),
            None,
            &SystemHttp,
            &host(&vars),
        );
        let requests: Vec<Value> = server
            .requests()
            .iter()
            .map(|request| {
                json!({
                    "url": format!("<origin>{}", request.path),
                    "apiKey": request.header("x-api-key"),
                    "version": request.header("anthropic-version"),
                })
            })
            .collect();
        report.check(
            || format!("{name}: requests"),
            text(&Value::Array(requests)),
            text(&case["requests"]),
        );
        let mut want = case["result"].clone();
        divergent += expect_whole_context_windows(&mut want);
        report.check(
            || format!("{name}: result"),
            text(&serde_json::to_value(&result).unwrap()),
            text(&want),
        );
    }
    println!(
        "anthropic_discovery fetches: {divergent} fractional context windows read as not reported"
    );
    report.finish("anthropic_discovery fetches");
}

// ── The reference's tests ────────────────────────────────────────────────────────────────

fn sample() -> Value {
    json!({
        "id": "claude-future-99-8",
        "display_name": "Claude Future 99.8",
        "line": "future",
        "max_input_tokens": 131072,
        "capabilities": {
            "image_input": {"supported": true},
            "thinking": {"supported": true},
            "effort": {
                "supported": true,
                "low": {"supported": true},
                "medium": {"supported": false},
                "max": {"supported": true},
            },
        },
    })
}

#[test]
fn api_metadata_exposes_only_advertised_effort_levels_and_exact_ids() {
    let models = parse_anthropic_models(&json!({
        "data": [sample(), sample(), {"id": "retired", "lifecycle": "retired"}, {"id": "unknown"}],
    }))
    .unwrap();
    let ids: Vec<&str> = models.iter().map(|model| model.model_id.as_str()).collect();
    assert_eq!(ids, ["claude-future-99-8", "unknown"]);
    let levels: Vec<&str> = models[0]
        .supported_reasoning_levels
        .as_ref()
        .unwrap()
        .iter()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(levels, ["low", "max"]);
    assert_eq!(models[0].context_window.value(), Some(&131072));
    assert_eq!(models[1].capabilities.as_ref().unwrap().vision, None);
    assert_eq!(
        serde_json::to_value(models[1].reasoning_control.as_ref().unwrap()).unwrap(),
        json!({"kind": "unknown"})
    );
}

#[test]
fn malformed_inventories_are_rejected_and_empty_ones_accepted() {
    assert!(parse_anthropic_models(&json!({})).is_err());
    assert!(parse_anthropic_models(&json!({"data": [{}, null]})).is_err());
    assert!(
        parse_anthropic_models(&json!({"data": []}))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn http_failures_are_explicit_and_never_echo_the_key() {
    for status in [401u16, 403, 429, 500] {
        let server =
            LoopbackServer::start(move |_| LoopbackResponse::text(status, "secret-fixture"));
        let provider_config = config(&json!({"apiKey": "secret-fixture", "baseUrl": server.url()}));
        let result = fetch_anthropic_models(Some(&provider_config), None, &SystemHttp, &host(&[]));
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["freshness"], "unverified");
        assert!(
            !value["message"]
                .as_str()
                .unwrap()
                .contains("secret-fixture")
        );
        assert_eq!(
            value["refreshState"],
            if matches!(status, 401 | 403) {
                "auth-required"
            } else {
                "failed"
            }
        );
    }
}

#[test]
fn a_cancelled_fetch_fails_without_models() {
    let server = LoopbackServer::start(|_| LoopbackResponse::text(200, "").then_stall());
    let provider_config = config(&json!({"apiKey": "k", "baseUrl": server.url()}));
    let cancel = ubume_core::cancel::CancelToken::new();
    let canceller = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        canceller.cancel();
    });
    let started = std::time::Instant::now();
    let result = fetch_anthropic_models(
        Some(&provider_config),
        Some(&cancel),
        &SystemHttp,
        &host(&[]),
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["refreshState"], "failed");
    assert_eq!(value["models"], json!([]));
}

#[test]
fn pagination_authenticates_with_the_configured_key_and_endpoint_without_changing_ids() {
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&served);
    let server = LoopbackServer::start(move |_| {
        let body = if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            json!({ "data": [sample()], "has_more": true, "last_id": "claude-future-99-8" })
        } else {
            json!({ "data": [sample(), { "id": "new" }], "has_more": false })
        };
        LoopbackResponse::json(200, &body)
    });
    let provider_config = config(&json!({
        "apiKey": "fixture",
        "baseUrl": format!("{}/v1", server.url()),
    }));
    let result = fetch_anthropic_models(Some(&provider_config), None, &SystemHttp, &host(&[]));
    let ids: Vec<&str> = result
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(ids, ["claude-future-99-8", "new"]);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.header("x-api-key"), Some("fixture"));
    }
    assert!(
        requests[1].path.contains("after_id=claude-future-99-8"),
        "{}",
        requests[1].path
    );
    assert_eq!(
        serde_json::to_value(&result).unwrap()["freshness"],
        "verified"
    );
}

#[test]
fn invalid_pagination_fails_rather_than_keeping_a_partial_verified_catalog() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::json(
            200,
            &json!({ "data": [sample()], "has_more": true, "last_id": "claude-future-99-8" }),
        )
    });
    let provider_config = config(&json!({ "apiKey": "fixture", "baseUrl": server.url() }));
    let result = fetch_anthropic_models(Some(&provider_config), None, &SystemHttp, &host(&[]));
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["refreshState"], "failed");
    assert_eq!(value["models"], json!([]));
}

#[test]
fn model_discovery_never_follows_a_redirect_with_the_key() {
    let second = LoopbackServer::start(|_| {
        LoopbackResponse::json(200, &json!({ "data": [sample()], "has_more": false }))
    });
    let target = format!("{}/v1/models", second.url());
    let first =
        LoopbackServer::start(move |_| LoopbackResponse::status(302).header("location", &target));
    let provider_config = config(&json!({ "apiKey": "fixture", "baseUrl": first.url() }));
    let result = fetch_anthropic_models(Some(&provider_config), None, &SystemHttp, &host(&[]));
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["refreshState"], "failed");
    assert_eq!(first.requests().len(), 1);
    assert!(
        second.requests().is_empty(),
        "the redirect target saw a request"
    );
}

#[test]
fn api_bases_that_are_not_https_or_loopback_use_anthropics_own_endpoint() {
    let base =
        |url: &str| anthropic_api_base(Some(&config(&json!({ "baseUrl": url }))), &host(&[]));
    assert_eq!(
        base("http://remote.example/v1"),
        "https://api.anthropic.com/v1"
    );
    assert_eq!(
        base("https://user:pass@h/v1"),
        "https://api.anthropic.com/v1"
    );
    assert_eq!(base("nope"), "https://api.anthropic.com/v1");
    assert_eq!(base("https://h/v1/"), "https://h/v1");
    assert_eq!(base("http://127.1/v1"), "http://127.1/v1");
    assert_eq!(base("http://[::1]:9/"), "http://[::1]:9/v1");
    assert_eq!(base("http://LOCALHOST./v1"), "https://api.anthropic.com/v1");
    assert_eq!(
        anthropic_api_base(
            None,
            &host(&[("ANTHROPIC_BASE_URL", "http://remote.example")])
        ),
        "https://api.anthropic.com/v1"
    );
}

#[test]
fn fractional_context_windows_read_as_not_reported() {
    // The deliberate difference `expect_whole_context_windows` describes: the reference keeps
    // 2.5, 0.5 and 1e21 as the context window.
    let window = |tokens: Value| {
        parse_anthropic_models(&json!({ "data": [{ "id": "m", "max_input_tokens": tokens }] }))
            .unwrap()[0]
            .context_window
    };
    assert_eq!(window(json!(131072)).value(), Some(&131072));
    assert_eq!(window(json!(1)).value(), Some(&1));
    for tokens in [
        json!(2.5),
        json!(0.5),
        json!(1e21),
        json!(0),
        json!(-1),
        json!("200000"),
    ] {
        assert!(window(tokens.clone()).is_null(), "{tokens}");
    }
}

/// What the catalog publishes for these models: `{ ...model, providerId, verifiedAt }`, written
/// in the key order of the provider's discovery (`parity` `published`).
fn published_text(mut models: Vec<ProviderModel>, provider: ProviderId) -> String {
    for model in &mut models {
        model.provider_id = Some(provider);
        model.verified_at = Some(1797768629252.0);
    }
    let mut value = ubume_json::to_value(&models).expect("models serialize");
    ubume_core::provider_runtime::types::order_models_value(provider.id(), &mut value);
    ubume_json::stringify(&value)
}

#[test]
fn published_models_are_written_in_the_reference_key_order() {
    let golden: Value = load_golden("core", "claude_anthropic_discovery.json");
    let mut report = Report::default();
    for case in golden["listings"].as_array().unwrap() {
        let Ok(models) = parse_anthropic_models(&case["body"]) else {
            continue;
        };
        // The documented whole-number difference of context windows applies here too.
        let mut want = json!({
            "models": ubume_json::from_str::<Value>(case["text"].as_str().unwrap()).unwrap()
        });
        expect_whole_context_windows(&mut want);
        report.check(
            || {
                format!(
                    "published models of {}",
                    ubume_json::stringify(&case["body"])
                )
            },
            published_text(models, ProviderId::Anthropic),
            ubume_json::stringify(&want["models"]),
        );
    }
    report.finish("anthropic listings");
}
