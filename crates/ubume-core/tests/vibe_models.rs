//! Replays Vibe's model configuration and turn setup against the reference
//! (`parity/core/vibe_models.ts`): effective configuration, configured and API models merged,
//! detection and discovery over configuration trees, the child environment for a routed
//! model, agent arguments, todo steps, approval prompts, `vibe-acp` lookup and session
//! lookup.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::fs;
use std::path::Path;

use indexmap::IndexMap;
use serde::Deserialize;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::mistral_discovery::parse_mistral_models;
use ubume_core::provider_runtime::mistral_vibe::{
    FindVibeSessionOptions, build_vibe_agent_args, build_vibe_spawn_env, compose_vibe_plan,
    detect_vibe_active_model, discover_mistral_vibe_models, find_latest_vibe_session,
    is_vibe_read_only_turn, list_vibe_configured_models, merge_mistral_vibe_models,
    parse_vibe_effective_models, vibe_agent_for,
};
use ubume_core::provider_runtime::types::{
    InventoryFreshness, ModelRefreshState, ProviderChatRequest, ProviderId,
};
use ubume_core::provider_runtime::vibe_acp::{
    AcpPermissionOption, AcpToolCall, format_vibe_plan_steps, resolve_vibe_acp_executable,
    to_vibe_approval_request, vibe_permission_outcome, vibe_plan_steps,
};
use ubume_core::time::Zone;
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn value_of<T: serde::Serialize>(value: &T) -> Value {
    numbers_as_doubles(&serde_json::to_value(value).expect("serializable"))
}

/// `value` with every `from` in its text replaced by `to`.
fn swap(value: &Value, from: &str, to: &str) -> Value {
    let text = serde_json::to_string(value).expect("serializable");
    let from = serde_json::to_string(from).expect("serializable");
    let to = serde_json::to_string(to).expect("serializable");
    let replaced = text.replace(&from[1..from.len() - 1], &to[1..to.len() - 1]);
    serde_json::from_str(&replaced).expect("still JSON")
}

fn host(env: impl IntoIterator<Item = (String, String)>, home: &str, cwd: &str) -> Host {
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), env),
        home,
        cwd,
    )
}

fn env_value(env: &Env) -> Value {
    Value::Object(
        env.iter()
            .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
            .collect(),
    )
}

fn write_tree(base: &Path, tree: &IndexMap<String, String>) {
    for (path, text) in tree {
        let file = base.join(path);
        fs::create_dir_all(file.parent().expect("a parent")).expect("folders are created");
        fs::write(file, text).expect("the file is written");
    }
}

fn runtime_value() -> Value {
    ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::current(),
    ))
    .expect("serializable")
}

fn request_from(partial: &Value, runtime: &Value) -> ProviderChatRequest {
    let mut request = partial.clone();
    request["runtime"] = runtime.clone();
    serde_json::from_value(request).expect("a chat request")
}

fn tool_call_from(value: &Value) -> AcpToolCall {
    let field = |key: &str| value.get(key).filter(|value| !value.is_null()).cloned();
    AcpToolCall {
        tool_call_id: value["toolCallId"].as_str().unwrap_or_default().to_string(),
        title: field("title"),
        kind: field("kind"),
        status: field("status"),
        raw_input: field("rawInput"),
        locations: field("locations"),
        content: field("content"),
        raw_output: field("rawOutput"),
        started_at: value["startedAt"].as_f64().unwrap_or_default(),
    }
}

fn options_from(value: &Value) -> Vec<AcpPermissionOption> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| AcpPermissionOption {
            option_id: option["optionId"].as_str().unwrap_or_default().to_string(),
            kind: option["kind"].as_str().unwrap_or_default().to_string(),
            name: option
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    effective_cases: Vec<Value>,
    merge_cases: Vec<Value>,
    tree_cases: Vec<Value>,
    spawn_cases: Vec<Value>,
    agent_cases: Vec<Value>,
    plan_cases: Vec<Value>,
    approval_cases: Vec<Value>,
    acp_cases: Vec<Value>,
    session_cases: Vec<Value>,
}

fn string_map(value: &Value) -> IndexMap<String, String> {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

#[test]
fn model_configuration_matches_the_reference() {
    let golden: Golden = load_golden("core", "vibe_models.json");
    let mut report = Report::default();
    let scratch = tempfile::tempdir().expect("a temporary folder");
    let scratch = scratch.path().canonicalize().expect("the folder resolves");
    let runtime = runtime_value();

    for (index, case) in golden.effective_cases.iter().enumerate() {
        let got = match parse_vibe_effective_models(&case["payload"]) {
            Ok(result) => json!({ "result": value_of(&result) }),
            Err(error) => json!({ "error": error }),
        };
        let mut want = case.clone();
        want.as_object_mut().unwrap().remove("payload");
        report.check(
            || format!("parseVibeEffectiveModels {index} {}", case["payload"]),
            got,
            numbers_as_doubles(&want),
        );
    }

    let empty = scratch.join("empty");
    fs::create_dir_all(empty.join("vibe")).unwrap();
    fs::create_dir_all(empty.join("home")).unwrap();
    let empty_text = empty.to_string_lossy().into_owned();
    for (index, case) in golden.merge_cases.iter().enumerate() {
        let configured_host = host(
            [
                (
                    "VIBE_MODELS".to_string(),
                    case["vibeModels"].as_str().unwrap().to_string(),
                ),
                (
                    "VIBE_HOME".to_string(),
                    empty.join("vibe").to_string_lossy().into_owned(),
                ),
            ],
            &empty.join("home").to_string_lossy(),
            &empty_text,
        );
        let configured = list_vibe_configured_models(&empty_text, &configured_host);
        let api = parse_mistral_models(&case["apiBody"]).expect("API models parse");
        report.check(
            || format!("listVibeConfiguredModels {index} {}", case["vibeModels"]),
            json!({ "models": value_of(&configured.models), "configPath": configured.config_path }),
            numbers_as_doubles(&case["configured"]),
        );
        report.check(
            || format!("mergeMistralVibeModels {index}"),
            value_of(&merge_mistral_vibe_models(&configured.models, &api)),
            numbers_as_doubles(&case["merged"]),
        );
    }

    for (index, case) in golden.tree_cases.iter().enumerate() {
        let base = scratch.join("trees").join(format!("t{index}"));
        let root = base.to_string_lossy().into_owned();
        let case = swap(case, "<root>", &root);
        write_tree(&base, &string_map(&case["tree"]));
        fs::create_dir_all(base.join("home")).unwrap();
        fs::create_dir_all(base.join("work/sub/deep")).unwrap();
        let home = base.join("home").to_string_lossy().into_owned();
        let cwd = base
            .join(case["cwd"].as_str().unwrap())
            .to_string_lossy()
            .into_owned();
        let case_host = host(string_map(&case["env"]), &home, &root);
        let detected = detect_vibe_active_model(&cwd, &case_host);
        report.check(
            || format!("detectVibeActiveModel {index} {}", case["tree"]),
            json!({
                "modelId": detected.model_id,
                "source": detected.source.id(),
                "configPath": detected.config_path,
            }),
            case["detected"].clone(),
        );
        let listed = list_vibe_configured_models(&cwd, &case_host);
        report.check(
            || format!("listVibeConfiguredModels tree {index}"),
            json!({ "models": value_of(&listed.models), "configPath": listed.config_path }),
            numbers_as_doubles(&case["listed"]),
        );
        report.check(
            || format!("discoverMistralVibeModels {index} {}", case["tree"]),
            value_of(&discover_mistral_vibe_models(&cwd, &case_host, None)),
            numbers_as_doubles(&case["discovered"]),
        );
    }

    for (index, case) in golden.spawn_cases.iter().enumerate() {
        let base = scratch.join("spawn").join(format!("s{index}"));
        let root = base.to_string_lossy().into_owned();
        let case = swap(case, "<root>", &root);
        fs::create_dir_all(base.join("work")).unwrap();
        fs::create_dir_all(base.join("vibe")).unwrap();
        fs::write(
            base.join("vibe/config.toml"),
            case["configText"].as_str().unwrap(),
        )
        .unwrap();
        let env = Env::from_pairs(Platform::current(), string_map(&case["env"]));
        let case_host = Host::new(
            Platform::current(),
            env.clone(),
            &base.join("home").to_string_lossy(),
            &root,
        );
        let request = request_from(&case["request"], &runtime);
        let got = match build_vibe_spawn_env(&request, &env, &case_host, None) {
            Ok(env) => json!({ "env": env_value(&env) }),
            Err(error) => json!({ "error": error }),
        };
        report.check(
            || format!("buildVibeSpawnEnv {index} {}", case["request"]),
            got,
            case["built"].clone(),
        );
    }

    for case in &golden.agent_cases {
        let mut runtime = runtime.clone();
        runtime["mode"] = case["mode"].clone();
        let mut partial = json!({
            "prompt": "",
            "route": { "providerId": "mistral", "modelId": "", "backendKind": "mistral-vibe-cli-auth" },
            "workspaceRoot": "/ws",
        });
        if !case["runIntent"].is_null() {
            partial["runIntent"] = case["runIntent"].clone();
        }
        let request = request_from(&partial, &runtime);
        report.check(
            || format!("agent {case}"),
            json!({
                "mode": case["mode"],
                "runIntent": case["runIntent"],
                "readOnly": is_vibe_read_only_turn(&request),
                "agent": vibe_agent_for(&request).id(),
                "args": build_vibe_agent_args(&request, false),
                "legacy": build_vibe_agent_args(&request, true),
            }),
            case.clone(),
        );
    }

    for (index, case) in golden.plan_cases.iter().enumerate() {
        let steps = vibe_plan_steps(&case["entries"]);
        let prose = case["prose"].as_str().unwrap();
        report.check(
            || format!("plan steps {index} {}", case["entries"]),
            numbers_as_doubles(&json!({
                "entries": case["entries"],
                "steps": value_of(&steps),
                "formatted": format_vibe_plan_steps(&steps),
                "prose": prose,
                "composed": compose_vibe_plan(&steps, prose),
            })),
            numbers_as_doubles(case),
        );
    }

    let ws_host = host(Vec::new(), "/home/user", "/");
    for (index, case) in golden.approval_cases.iter().enumerate() {
        let tool_call = tool_call_from(&case["toolCall"]);
        let options = options_from(&case["options"]);
        let workspace = case["workspace"].as_str().unwrap();
        let request = to_vibe_approval_request(&tool_call, workspace, &options, &ws_host);
        report.check(
            || format!("toVibeApprovalRequest {index} {}", case["toolCall"]),
            json!({
                "request": request.as_ref().map(value_of).unwrap_or(Value::Null),
                "error": request.is_err(),
                "allow": vibe_permission_outcome(&options, true),
                "deny": vibe_permission_outcome(&options, false),
            }),
            json!({
                "request": numbers_as_doubles(&case["request"]),
                "error": case["error"],
                "allow": case["allow"],
                "deny": case["deny"],
            }),
        );
    }

    #[cfg(unix)]
    for (index, case) in golden.acp_cases.iter().enumerate() {
        let base = scratch.join("acp").join(format!("a{index}"));
        let root = base.to_string_lossy().into_owned();
        let case = swap(case, "<root>", &root);
        fs::create_dir_all(base.join("bin")).unwrap();
        fs::create_dir_all(base.join("tool/bin")).unwrap();
        for file in case["files"].as_array().unwrap() {
            fs::write(base.join(file.as_str().unwrap()), "#!/bin/sh\n").unwrap();
        }
        for link in case["links"].as_array().unwrap() {
            std::os::unix::fs::symlink(
                base.join(link[1].as_str().unwrap()),
                base.join(link[0].as_str().unwrap()),
            )
            .unwrap();
        }
        let case_host = host(string_map(&case["env"]), "/home/user", &root);
        let resolved =
            resolve_vibe_acp_executable(case["executable"].as_str().unwrap(), &case_host);
        report.check(
            || format!("resolveVibeAcpExecutable {index} {case}"),
            json!(resolved),
            case["resolved"].clone(),
        );
    }

    for (index, case) in golden.session_cases.iter().enumerate() {
        let base = scratch.join("sessions").join(format!("s{index}"));
        let root = base.to_string_lossy().into_owned();
        let case = swap(case, "<root>", &root);
        fs::create_dir_all(base.join("home")).unwrap();
        fs::create_dir_all(base.join("work")).unwrap();
        fs::create_dir_all(base.join("vibe")).unwrap();
        let config = case["configText"].as_str().unwrap();
        if !config.is_empty() {
            fs::write(base.join("vibe/config.toml"), config).unwrap();
        }
        let session_dir = Path::new(case["sessionDir"].as_str().unwrap()).to_path_buf();
        write_tree(&session_dir, &string_map(&case["sessions"]));
        let options = &case["options"];
        let case_host = host(
            [(
                "VIBE_HOME".to_string(),
                base.join("vibe").to_string_lossy().into_owned(),
            )],
            &base.join("home").to_string_lossy(),
            &root,
        );
        let found = find_latest_vibe_session(
            &FindVibeSessionOptions {
                workspace_root: options["workspaceRoot"].as_str().unwrap().to_string(),
                since_ms: options["sinceMs"].as_f64().unwrap(),
                prompt: options["prompt"].as_str().map(str::to_string),
                response: options["response"].as_str().map(str::to_string),
                zone: Zone::UTC,
            },
            &case_host,
        );
        report.check(
            || format!("findLatestVibeSession {index} {}", case["sessions"]),
            json!(found),
            case["found"].clone(),
        );
    }

    report.finish("vibe_models");
}

#[test]
fn published_listings_are_written_in_the_reference_key_order() {
    let golden: Value = load_golden("core", "vibe_models.json");
    let mut report = Report::default();
    for case in golden["listings"].as_array().unwrap() {
        let Ok(mut result) = parse_vibe_effective_models(&case["payload"]) else {
            continue;
        };
        // What `refreshModels` and the catalog add before the listing is published.
        result.complete = Some(true);
        result.freshness = Some(InventoryFreshness::Verified);
        result.refresh_state = Some(if result.models.is_empty() {
            ModelRefreshState::Empty
        } else {
            ModelRefreshState::Refreshed
        });
        result.verified_at = Some(1797768629252.0);
        for model in &mut result.models {
            model.provider_id = Some(ProviderId::Mistral);
            model.verified_at = Some(1797768629252.0);
        }
        report.check(
            || {
                format!(
                    "published listing of {}",
                    ubume_json::stringify(&case["payload"])
                )
            },
            ubume_json::stringify(&result.to_listing_value()),
            case["text"].as_str().unwrap().to_string(),
        );
    }
    report.finish("vibe listings");
}
