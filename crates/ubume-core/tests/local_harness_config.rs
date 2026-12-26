//! Replays the local harness configuration and messages against the reference
//! (`parity/core/local_harness_config.ts`): harness settings and their errors, route and
//! transcript fingerprints, JSON hashes, endpoint sanitizing, the scrypt credential
//! fingerprint under fixed salts, the child environment, output budgets, the sandbox and the
//! message helpers. Also ports the reference's configuration tests.

use serde::Deserialize;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::runtime_types::ResolvedSandboxMode;
use ubume_core::env::{Env, Platform};
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::anthropic_discovery::parse_anthropic_models;
use ubume_core::provider_runtime::local_harness::config::{
    HarnessConfig, HarnessThinking, build_harness_env, hash_json, process_settings,
    resolve_default_max_output_tokens, resolve_harness_config, resolve_harness_sandbox_mode,
    route_fingerprint, sanitized_endpoint, secret_fingerprint, secret_fingerprint_with_salt,
    session_fits, transcript_hash,
};
use ubume_core::provider_runtime::local_harness::messages::{
    describe_local_route, format_model_request_failure, format_tokens, redact_stderr,
    text_from_content,
};
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderId, RunIntent,
};
use ubume_json::{Object, Tri, Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Failure {
    message: String,
    code: Value,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestCase {
    request: Value,
    runtime: Value,
    env: Object,
    sandbox: String,
    transcript: String,
    describe: Vec<String>,
    config: Option<Object>,
    fingerprint: Option<String>,
    harness_env: Option<Object>,
    error: Option<String>,
    failures: Vec<Failure>,
}

#[derive(Deserialize)]
struct HashCase {
    value: Value,
    hash: String,
}

#[derive(Deserialize)]
struct EndpointCase {
    url: String,
    sanitized: String,
}

#[derive(Deserialize)]
struct FingerprintCase {
    salt: String,
    secret: String,
    hash: String,
}

#[derive(Deserialize)]
struct WindowCase {
    value: Value,
    tokens: u64,
}

#[derive(Deserialize)]
struct TokenCase {
    value: f64,
    text: String,
}

#[derive(Deserialize)]
struct RedactionCase {
    stderr: String,
    secrets: Vec<String>,
    text: String,
}

#[derive(Deserialize)]
struct ContentCase {
    value: Value,
    text: String,
}

#[derive(Deserialize)]
struct Golden {
    requests: Vec<RequestCase>,
    hashes: Vec<HashCase>,
    endpoints: Vec<EndpointCase>,
    fingerprints: Vec<FingerprintCase>,
    windows: Vec<WindowCase>,
    tokens: Vec<TokenCase>,
    redactions: Vec<RedactionCase>,
    contents: Vec<ContentCase>,
}

/// The child environment entries the reference golden records.
const HARNESS_ENV_KEYS: [&str; 17] = [
    "NODE_OPTIONS",
    "UBUME_DSH_MAX_RSS_BYTES",
    "DSH_HOME",
    "DSH_TELEMETRY_DISABLED",
    "DSH_PERMISSION_MODE",
    "UBUME_DSH_PERMISSION_PRESET",
    "UBUME_DSH_APPROVAL_POLICY",
    "UBUME_DSH_BASE_URL",
    "UBUME_DSH_API_KEY",
    "UBUME_DSH_MODEL",
    "UBUME_DSH_CONTEXT_WINDOW",
    "UBUME_DSH_MAX_TOKENS",
    "UBUME_DSH_STREAMING",
    "UBUME_DSH_TOOLS",
    "UBUME_DSH_VISION",
    "UBUME_DSH_REASONING_EFFORT",
    "UBUME_DSH_THINKING",
];

/// The request of a case: the reference's default runtime with the case's policy applied.
fn build_request(request: &Value, patch: &Value) -> ProviderChatRequest {
    let mut runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .unwrap();
    runtime["planMode"] = patch["planMode"].clone();
    runtime["reasoningLevel"] = patch["reasoningLevel"].clone();
    for key in [
        "sandboxMode",
        "approvalPolicy",
        "networkAccess",
        "writableRoots",
    ] {
        runtime["policy"][key] = patch[key].clone();
    }
    let mut request = request.clone();
    request["runtime"] = runtime;
    serde_json::from_value(request).unwrap()
}

/// A harness configuration as the reference writes it.
fn config_value(config: &HarnessConfig) -> Object {
    let mut object = Object::new();
    if let Some(protocol) = config.protocol {
        object.insert("protocol".into(), Value::from(protocol.id()));
    }
    object.insert("baseUrl".into(), Value::from(config.base_url.as_str()));
    object.insert("apiKey".into(), Value::from(config.api_key.as_str()));
    object.insert("model".into(), Value::from(config.model.as_str()));
    object.insert("streaming".into(), Value::from(config.streaming));
    object.insert("tools".into(), Value::from(config.tools));
    object.insert("contextWindow".into(), Value::from(config.context_window));
    object.insert("maxTokens".into(), Value::from(config.max_tokens));
    object.insert("supportsVision".into(), Value::from(config.supports_vision));
    object.insert(
        "reasoningEffort".into(),
        config
            .reasoning_effort
            .as_deref()
            .map_or(Value::Null, Value::from),
    );
    object
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

#[test]
fn configuration_and_messages_match_the_reference() {
    let golden: Golden = load_golden("core", "local_harness_config.json");
    let mut report = Report::default();
    for (index, case) in golden.requests.iter().enumerate() {
        let request = build_request(&case.request, &case.runtime);
        let mut env = Env::from_pairs(Platform::current(), std::iter::empty::<(String, String)>());
        for (name, value) in &case.env {
            if let Some(value) = value.as_str() {
                env.set(name, value);
            }
        }
        let what = |part: &str| format!("request {index} {part}: {}", case.request);
        report.check(
            || what("sandbox"),
            resolve_harness_sandbox_mode(&request).id(),
            case.sandbox.as_str(),
        );
        report.check(
            || what("transcript"),
            transcript_hash(&request),
            case.transcript.clone(),
        );
        report.check(
            || what("describe"),
            describe_local_route(&request),
            case.describe.clone(),
        );
        match resolve_harness_config(&request, &env) {
            Ok(config) => {
                report.check(|| what("error"), None, case.error.clone());
                report.check(
                    || what("config"),
                    Some(config_value(&config)),
                    case.config.clone(),
                );
                report.check(
                    || what("fingerprint"),
                    Some(route_fingerprint(&config, &request)),
                    case.fingerprint.clone(),
                );
                let harness_env = build_harness_env(&request, &config, "/dsh/home", &env);
                let mut got = Object::new();
                for name in HARNESS_ENV_KEYS {
                    if let Some(value) = harness_env.get(name) {
                        got.insert(name.to_string(), Value::from(value));
                    }
                }
                // The Messages API agent is also told how the model thinks, which the
                // reference's runtime never was. Only that entry is taken out.
                if config.protocol.is_some() {
                    assert!(got.shift_remove("UBUME_DSH_THINKING").is_some());
                }
                let wanted = case.harness_env.clone().unwrap_or_default();
                report.check(|| what("harness env"), got, wanted);
            }
            Err(error) => {
                report.check(|| what("error"), Some(error), case.error.clone());
            }
        }
        for failure in &case.failures {
            let code = (failure.code != json!("<undefined>")).then_some(&failure.code);
            report.check(
                || what(&format!("failure {:?} {}", failure.message, failure.code)),
                format_model_request_failure(&failure.message, code, &request),
                failure.text.clone(),
            );
        }
    }
    for case in &golden.hashes {
        report.check(
            || format!("hash {}", case.value),
            hash_json(&case.value),
            case.hash.clone(),
        );
    }
    for case in &golden.endpoints {
        report.check(
            || format!("endpoint {:?}", case.url),
            sanitized_endpoint(&case.url),
            case.sanitized.clone(),
        );
    }
    for case in &golden.fingerprints {
        report.check(
            || format!("scrypt {:?} {}", case.secret, case.salt),
            secret_fingerprint_with_salt(&case.secret, &hex(&case.salt)),
            case.hash.clone(),
        );
    }
    for case in &golden.windows {
        let value = match &case.value {
            Value::Number(number) => number.as_f64(),
            Value::String(text) if text == "Infinity" => Some(f64::INFINITY),
            Value::String(text) if text == "NaN" => Some(f64::NAN),
            _ => None,
        };
        report.check(
            || format!("window {}", case.value),
            resolve_default_max_output_tokens(value),
            case.tokens,
        );
    }
    for case in &golden.tokens {
        report.check(
            || format!("tokens {}", case.value),
            format_tokens(case.value),
            case.text.clone(),
        );
    }
    for case in &golden.redactions {
        report.check(
            || format!("redact {:?} {:?}", case.stderr, case.secrets),
            redact_stderr(&case.stderr, &case.secrets),
            case.text.clone(),
        );
    }
    for case in &golden.contents {
        report.check(
            || format!("content {}", case.value),
            text_from_content(&case.value),
            case.text.clone(),
        );
    }
    report.finish("local harness configuration");
}

fn request(model: &str) -> ProviderChatRequest {
    build_request(
        &json!({
            "prompt": "inspect the workspace",
            "route": { "providerId": "local", "modelId": model, "backendKind": "local-openai-compatible" },
            "workspaceRoot": "/workspace",
            "localConfig": {
                "enabled": true,
                "type": "openai-compatible",
                "baseUrl": "http://127.0.0.1:8080/v1",
                "apiKey": "test-key",
                "models": { model: {
                    "contextLength": 32_768,
                    "maxOutputTokens": 4_096,
                    "supportsStreaming": true,
                    "supportsToolCalls": true,
                } },
            },
        }),
        &json!({
            "sandboxMode": "workspace-write",
            "approvalPolicy": "on-request",
            "networkAccess": false,
            "writableRoots": [],
            "reasoningLevel": "medium",
            "planMode": false,
        }),
    )
}

fn no_env() -> Env {
    Env::from_pairs(Platform::current(), std::iter::empty::<(String, String)>())
}

#[test]
fn the_salted_fingerprint_is_stable_secret_free_and_hex() {
    let first = secret_fingerprint("test-api-key");
    assert_eq!(first, secret_fingerprint("test-api-key"));
    assert_ne!(first, secret_fingerprint("different-api-key"));
    assert!(!first.contains("test-api-key"));
    assert_eq!(first.len(), 64);
    assert!(
        first
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );
    // The salt is this process's own, so it is not one of the fixed test salts.
    assert_ne!(
        first,
        secret_fingerprint_with_salt("test-api-key", &[0u8; 16])
    );
}

#[test]
fn local_endpoint_model_and_limits_feed_the_profile() {
    let config = resolve_harness_config(&request("Ornith-32B"), &no_env()).unwrap();
    assert_eq!(config.base_url, "http://127.0.0.1:8080/v1");
    assert_eq!(config.api_key, "test-key");
    assert_eq!(config.model, "Ornith-32B");
    assert_eq!(config.context_window, 32_768);
    assert_eq!(config.max_tokens, 4_096);
    assert!(!config.supports_vision && config.streaming && config.tools);
    assert_eq!(config.reasoning_effort, None);
    assert_eq!(config.protocol, None);
}

#[test]
fn permission_modes_map_to_the_harness_sandbox() {
    let mut req = request("Ornith-32B");
    assert_eq!(resolve_harness_sandbox_mode(&req).id(), "workspace-write");
    req.runtime.policy.sandbox_mode = ResolvedSandboxMode::ReadOnly;
    assert_eq!(resolve_harness_sandbox_mode(&req).id(), "read-only");
    req.runtime.policy.sandbox_mode = ResolvedSandboxMode::DangerFullAccess;
    assert_eq!(
        resolve_harness_sandbox_mode(&req).id(),
        "danger-full-access"
    );
    req.run_intent = Some(RunIntent::Plan);
    assert_eq!(resolve_harness_sandbox_mode(&req).id(), "read-only");
}

#[test]
fn approved_plan_execution_is_writable_once_plan_mode_is_off() {
    let mut req = request("Ornith-32B");
    req.run_intent = Some(RunIntent::ApprovedExecution);
    req.runtime.plan_mode = false;
    assert_eq!(resolve_harness_sandbox_mode(&req).id(), "workspace-write");
}

#[test]
fn a_text_only_model_uses_chat_unless_agent_mode_was_asked_for() {
    let mut req = request("plain-chat-model");
    let set_tools = |req: &mut ProviderChatRequest, tools: bool| {
        let mut value = ubume_json::to_value(&*req).unwrap();
        value["localConfig"]["models"]["plain-chat-model"]["supportsToolCalls"] = json!(tools);
        *req = serde_json::from_value(value).unwrap();
    };
    set_tools(&mut req, false);
    assert!(!resolve_harness_config(&req, &no_env()).unwrap().tools);
    set_tools(&mut req, true);
    assert!(resolve_harness_config(&req, &no_env()).unwrap().tools);
    let mut value = ubume_json::to_value(&req).unwrap();
    value["localConfig"]["interactionMode"] = json!("chat");
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    assert!(!resolve_harness_config(&req, &no_env()).unwrap().tools);
}

#[test]
fn an_explicitly_tool_incompatible_model_fails_before_startup() {
    let mut value = ubume_json::to_value(&request("plain-chat-model")).unwrap();
    value["localConfig"]["interactionMode"] = json!("agent");
    value["localConfig"]["models"]["plain-chat-model"]["supportsToolCalls"] = json!(false);
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    let error = resolve_harness_config(&req, &no_env()).unwrap_err();
    assert!(
        error.contains("without tool/function-calling support"),
        "{error}"
    );
}

#[test]
fn unsloth_never_falls_back_to_the_default_endpoint() {
    let mut value = ubume_json::to_value(&request("Ornith-32B")).unwrap();
    value["route"]["localBackend"] = json!("unsloth");
    value["localConfig"] = json!({ "currentModel": "Ornith-32B", "localBackend": "unsloth" });
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    let error = resolve_harness_config(&req, &no_env()).unwrap_err();
    assert!(
        error.contains("selected Unsloth connection was not resolved"),
        "{error}"
    );
}

#[test]
fn the_resolved_local_connection_is_used() {
    let mut value = ubume_json::to_value(&request("Ornith-32B")).unwrap();
    value["route"]["localBackend"] = json!("unsloth");
    value["resolvedLocalAgentConfig"] = json!({
        "localBackend": "unsloth",
        "baseUrl": "http://127.0.0.1:8888/v1",
        "apiKey": "ephemeral-key",
        "modelId": "Ornith-32B",
        "contextWindow": 128_000,
        "maxTokens": 8_192,
        "supportsStreaming": true,
        "supportsToolCalls": true,
        "supportsSystemPrompt": true,
        "supportsVision": false,
    });
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    let config = resolve_harness_config(&req, &no_env()).unwrap();
    assert_eq!(config.base_url, "http://127.0.0.1:8888/v1");
    assert_eq!(config.api_key, "ephemeral-key");
    assert_eq!(config.context_window, 128_000);
    assert_eq!(config.max_tokens, 8_192);
    assert!(config.streaming && config.tools && !config.supports_vision);
}

#[test]
fn reasoning_effort_needs_the_model_to_opt_in_and_changes_the_fingerprint() {
    let mut value = ubume_json::to_value(&request("gpt-oss-20b")).unwrap();
    value["localConfig"]["models"]["gpt-oss-20b"]["supportsReasoningEffort"] = json!(true);
    value["runtime"]["reasoningLevel"] = json!("low");
    let low_request: ProviderChatRequest = serde_json::from_value(value.clone()).unwrap();
    let low = resolve_harness_config(&low_request, &no_env()).unwrap();
    assert_eq!(low.reasoning_effort.as_deref(), Some("low"));
    value["runtime"]["reasoningLevel"] = json!("high");
    let high_request: ProviderChatRequest = serde_json::from_value(value).unwrap();
    let high = resolve_harness_config(&high_request, &no_env()).unwrap();
    assert_eq!(high.reasoning_effort.as_deref(), Some("high"));
    assert_ne!(
        route_fingerprint(&low, &high_request),
        route_fingerprint(&high, &high_request)
    );
    let mut opted_out = ubume_json::to_value(&request("qwen")).unwrap();
    opted_out["runtime"]["reasoningLevel"] = json!("high");
    let opted_out: ProviderChatRequest = serde_json::from_value(opted_out).unwrap();
    assert_eq!(
        resolve_harness_config(&opted_out, &no_env())
            .unwrap()
            .reasoning_effort,
        None
    );
}

#[test]
fn the_default_output_budget_follows_the_context_window() {
    let mut value = ubume_json::to_value(&request("big-context")).unwrap();
    let model = value["localConfig"]["models"]["big-context"]
        .as_object_mut()
        .unwrap();
    model.remove("maxOutputTokens");
    model.insert("contextLength".into(), json!(131_072));
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    assert_eq!(
        resolve_harness_config(&req, &no_env()).unwrap().max_tokens,
        32_768
    );
}

#[test]
fn a_small_context_keeps_the_minimum_budget() {
    let mut value = ubume_json::to_value(&request("small")).unwrap();
    let model = value["localConfig"]["models"]["small"]
        .as_object_mut()
        .unwrap();
    model.remove("maxOutputTokens");
    model.insert("contextLength".into(), json!(8_192));
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    assert_eq!(
        resolve_harness_config(&req, &no_env()).unwrap().max_tokens,
        2_048
    );
}

#[test]
fn workspace_identity_changes_the_route_fingerprint() {
    let first = request("Qwen");
    let mut second = request("Qwen");
    second.workspace_root = "/elsewhere".to_string();
    let config = resolve_harness_config(&first, &no_env()).unwrap();
    assert_ne!(
        route_fingerprint(&config, &first),
        route_fingerprint(&config, &second)
    );
}

/// A Claude model as the API lists it, chosen with `level` for the API's agent mode.
fn claude_request(level: Option<&str>, thinking: Value) -> ProviderChatRequest {
    let descriptor = parse_anthropic_models(&json!({ "data": [{
        "id": "claude-test",
        "max_input_tokens": 1_000_000,
        "max_tokens": 128_000,
        "capabilities": {
            "effort": {
                "supported": true,
                "low": { "supported": true },
                "high": { "supported": true },
                "max": { "supported": true },
            },
            "thinking": thinking,
        },
    }] }))
    .unwrap()
    .remove(0);
    let mut req = request("claude-test");
    req.route.provider_id = ProviderId::Anthropic;
    req.route.backend_kind = ProviderBackendKind::AnthropicApiKey;
    req.route.reasoning = level.map(str::to_string);
    req.route.local_backend = None;
    req.local_config = Tri::Value(ProviderWorkspaceOverride::default());
    req.model_descriptor = Some(descriptor);
    req
}

#[test]
fn a_claude_model_gets_the_chosen_level_and_room_for_the_answer() {
    let adaptive = json!({ "types": { "adaptive": { "supported": true } } });
    let config = |level| {
        resolve_harness_config(&claude_request(level, adaptive.clone()), &no_env()).unwrap()
    };
    let max = config(Some("max"));
    assert_eq!(max.reasoning_effort.as_deref(), Some("max"));
    assert_eq!(max.thinking, HarnessThinking::Adaptive);
    assert_eq!((max.context_window, max.max_tokens), (200_000, 32_768));
    // Default sends nothing; a level the model does not offer becomes the next lower one.
    for level in [None, Some("")] {
        assert_eq!(config(level).reasoning_effort, None, "{level:?}");
    }
    assert_eq!(
        config(Some("medium")).reasoning_effort.as_deref(),
        Some("low")
    );
    // The API would refuse a request with a level the model does not know.
    let mut undescribed = claude_request(Some("low"), adaptive.clone());
    undescribed.model_descriptor = None;
    let undescribed = resolve_harness_config(&undescribed, &no_env()).unwrap();
    assert_eq!(undescribed.reasoning_effort, None);
    let old = json!({ "types": {
        "adaptive": { "supported": false }, "enabled": { "supported": true },
    } });
    let budget = resolve_harness_config(&claude_request(Some("low"), old), &no_env()).unwrap();
    assert_eq!(budget.thinking, HarnessThinking::Budget);
}

#[test]
fn the_runtime_is_told_the_level_and_never_inherits_one() {
    let adaptive = json!({ "types": { "adaptive": { "supported": true } } });
    let mut outside = no_env();
    outside.set("UBUME_DSH_REASONING_EFFORT", "max");
    outside.set("UBUME_DSH_THINKING", "budget");
    let env = |level| {
        let request = claude_request(level, adaptive.clone());
        let config = resolve_harness_config(&request, &outside).unwrap();
        build_harness_env(&request, &config, "/dsh", &outside)
    };
    assert_eq!(env(None).get("UBUME_DSH_REASONING_EFFORT"), None);
    // How the model thinks goes with every run: saved thinking is checked at Default too.
    assert_eq!(env(None).get("UBUME_DSH_THINKING"), Some("adaptive"));
    assert_eq!(
        env(Some("low")).get("UBUME_DSH_REASONING_EFFORT"),
        Some("low")
    );
    assert_eq!(env(Some("low")).get("UBUME_DSH_THINKING"), Some("adaptive"));
    // A local server is told nothing new.
    let request = request("gpt-oss-20b");
    let config = resolve_harness_config(&request, &outside).unwrap();
    let local = build_harness_env(&request, &config, "/dsh", &outside);
    assert_eq!(local.get("UBUME_DSH_THINKING"), None);
}

#[test]
fn the_fingerprint_holds_the_level_as_the_text_it_always_was() {
    // Saved chats resume only while the fingerprint is made of the same bytes.
    let mut value = ubume_json::to_value(&request("gpt-oss-20b")).unwrap();
    value["localConfig"]["models"]["gpt-oss-20b"]["supportsReasoningEffort"] = json!(true);
    value["runtime"]["reasoningLevel"] = json!("medium");
    let req: ProviderChatRequest = serde_json::from_value(value).unwrap();
    let config = resolve_harness_config(&req, &no_env()).unwrap();
    let mut other = config.clone();
    other.thinking = HarnessThinking::Budget;
    assert_eq!(
        route_fingerprint(&config, &req),
        route_fingerprint(&other, &req)
    );
}

fn fingerprint(request: &ProviderChatRequest) -> String {
    route_fingerprint(
        &resolve_harness_config(request, &no_env()).unwrap(),
        request,
    )
}

#[test]
fn a_saved_claude_chat_resumes_whatever_the_level_and_the_models_limits() {
    let adaptive = json!({ "types": { "adaptive": { "supported": true } } });
    // What a version before the levels and limits hashed for the same chat.
    let mut before = claude_request(None, adaptive.clone());
    before.model_descriptor = None;
    let mut old = resolve_harness_config(&before, &no_env()).unwrap();
    assert_eq!(
        (old.context_window, old.max_tokens, &old.reasoning_effort),
        (32_768, 8192, &None)
    );
    let saved = route_fingerprint(&old, &before);
    for level in [None, Some("low"), Some("max")] {
        let request = claude_request(level, adaptive.clone());
        assert_eq!(fingerprint(&request), saved, "{level:?}");
        let config = resolve_harness_config(&request, &no_env()).unwrap();
        assert!(session_fits(&saved, &config, &request), "{level:?}");
    }
    // The rest of the fingerprint still counts.
    old.model = "claude-other".to_string();
    assert_ne!(route_fingerprint(&old, &before), saved);
}

#[test]
fn a_new_level_or_limit_starts_the_runtime_anew() {
    let adaptive = json!({ "types": { "adaptive": { "supported": true } } });
    let settings = |request: ProviderChatRequest| {
        process_settings(&resolve_harness_config(&request, &no_env()).unwrap())
    };
    let low = settings(claude_request(Some("low"), adaptive.clone()));
    assert_eq!(low, settings(claude_request(Some("low"), adaptive.clone())));
    assert_ne!(low, settings(claude_request(Some("max"), adaptive.clone())));
    assert_ne!(low, settings(claude_request(None, adaptive.clone())));
    let mut undescribed = claude_request(Some("low"), adaptive.clone());
    undescribed.model_descriptor = None;
    assert_ne!(low, settings(undescribed));
    let old = json!({ "types": {
        "adaptive": { "supported": false }, "enabled": { "supported": true },
    } });
    assert_ne!(low, settings(claude_request(Some("low"), old)));
}

#[test]
fn a_saved_local_chat_resumes_when_only_the_level_differs() {
    let with = |level: Option<&str>, limit: u64| {
        let mut value = ubume_json::to_value(&request("gpt-oss-20b")).unwrap();
        let model = &mut value["localConfig"]["models"]["gpt-oss-20b"];
        model["supportsReasoningEffort"] = json!(true);
        model["maxOutputTokens"] = json!(limit);
        if let Some(level) = level {
            value["runtime"]["reasoningLevel"] = json!(level);
        }
        let request: ProviderChatRequest = serde_json::from_value(value).unwrap();
        let config = resolve_harness_config(&request, &no_env()).unwrap();
        (config, request)
    };
    let (config, request) = with(Some("medium"), 4096);
    for saved in [None, Some("low"), Some("medium"), Some("high")] {
        // The level is set by hand, since Default has no name a setting could hold.
        let mut other = config.clone();
        other.reasoning_effort = saved.map(str::to_string);
        let saved_print = route_fingerprint(&other, &request);
        assert!(session_fits(&saved_print, &config, &request), "{saved:?}");
    }
    let (other, changed) = with(Some("medium"), 2048);
    assert!(!session_fits(
        &route_fingerprint(&other, &changed),
        &config,
        &request
    ));
}

#[test]
fn a_context_length_set_for_the_model_is_the_window() {
    let adaptive = json!({ "types": { "adaptive": { "supported": true } } });
    let mut request = claude_request(None, adaptive);
    request.local_config = Tri::Value(
        serde_json::from_value(json!({
            "models": { "claude-test": { "contextLength": 64_000 } },
        }))
        .unwrap(),
    );
    let config = resolve_harness_config(&request, &no_env()).unwrap();
    assert_eq!(config.context_window, 64_000);
}
