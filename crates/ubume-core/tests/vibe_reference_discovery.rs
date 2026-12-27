//! The reference's own cases for Mistral API discovery (`mistralDiscovery.test.ts`) and the
//! effective Vibe configuration (`vibeEffectiveModels.test.ts`).

use std::sync::Mutex;

use ubume_core::cancel::CancelToken;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::http::{HttpError, HttpErrorKind, Request, Response};
use ubume_core::models::model_selection::resolve_catalog_model;
use ubume_core::process::command_runner::{CommandResult, CommandSpec};
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::mistral_discovery::{
    FetchMistralModelsOptions, fetch_mistral_models, parse_mistral_models,
    resolve_mistral_connection,
};
use ubume_core::provider_runtime::mistral_vibe::parse_vibe_effective_models;
use ubume_core::provider_runtime::types::{
    InventoryFreshness, MistralExecutionClass, ModelRefreshState, ProviderModelCapabilities,
    ReasoningControl, ReasoningTransport,
};
use ubume_core::provider_runtime::vibe_effective_models::{
    ProbeVibeOptions, probe_vibe_effective_models,
};
use ubume_json::{Tri, Value, json};

fn item(id: &str, capabilities: Value) -> Value {
    json!({ "id": id, "capabilities": capabilities })
}

fn chat(id: &str) -> Value {
    item(id, json!({ "completion_chat": true }))
}

/// A host whose Vibe home is an empty temporary folder, so no real configuration is read.
fn isolated_host(dir: &tempfile::TempDir) -> Host {
    let root = dir.path().to_string_lossy().into_owned();
    let env = Env::from_pairs(Platform::current(), [("VIBE_HOME", format!("{root}/vibe"))]);
    Host::new(Platform::current(), env, &root, &root)
}

fn config(api_key: &str, base_url: Option<&str>) -> ProviderWorkspaceOverride {
    serde_json::from_value(json!({ "apiKey": api_key, "baseUrl": base_url })).unwrap()
}

#[test]
fn live_inventory_preserves_future_ids_extracts_real_metadata_and_filters_incompatible_operations()
{
    let models = parse_mistral_models(&json!({
        "data": [
            item("devstral-future", json!({ "completion_chat": true, "function_calling": true, "vision": false, "reasoning": true })),
            item("embedding", json!({ "completion_chat": false })),
            chat("unknown"),
            chat("archived"),
            { "id": "archived", "archived": true, "capabilities": { "completion_chat": true } },
        ],
    }))
    .unwrap();
    assert_eq!(models[0].model_id, "devstral-future");
    assert_eq!(
        models[0].capabilities,
        Some(ProviderModelCapabilities {
            chat: Some(true),
            tools: Some(true),
            vision: Some(false),
            reasoning: Some(true),
        })
    );
    let levels: Vec<&str> = models[0]
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(levels, ["none", "high"]);
    assert_eq!(
        models[0].mistral_execution_class,
        Some(MistralExecutionClass::CustomVibe)
    );
    assert_eq!(models[0].execution_verified, Some(false));
    assert!(!models.iter().any(|model| model.model_id == "embedding"));
}

#[test]
fn aliases_remain_metadata_duplicate_identities_deduplicate_and_label_collisions_disambiguate() {
    let models = parse_mistral_models(&json!({
        "data": [
            { "id": "native", "capabilities": { "completion_chat": true }, "aliases": ["alias"], "name": "Same", "max_context_length": 32000 },
            { "id": "other", "capabilities": { "completion_chat": true }, "name": "Same" },
            { "id": "native", "capabilities": { "completion_chat": true }, "aliases": ["alias"], "name": "Same", "max_context_length": 32000 },
        ],
    }))
    .unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].context_window, Tri::Value(32000));
    assert_ne!(models[0].label, models[1].label);
    assert_eq!(
        resolve_catalog_model(&models, "alias").map(|model| model.model_id.as_str()),
        Some("native")
    );
}

#[test]
fn malformed_inventory_rejects() {
    for body in [
        Value::Null,
        json!({}),
        json!({ "data": "bad" }),
        json!({ "data": [{ "broken": true }] }),
    ] {
        assert!(
            parse_mistral_models(&body).is_err(),
            "{body} must be rejected"
        );
    }
}

#[test]
fn empty_and_non_chat_inventories_are_valid_empty_results() {
    assert!(
        parse_mistral_models(&json!({ "data": [] }))
            .unwrap()
            .is_empty()
    );
    assert!(
        parse_mistral_models(
            &json!({ "data": [item("ocr", json!({ "completion_chat": false }))] })
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn unknown_capability_metadata_stays_unknown() {
    let models = parse_mistral_models(&json!({ "data": [chat("future")] })).unwrap();
    assert_eq!(models[0].capabilities.as_ref().unwrap().tools, None);
}

#[test]
fn documented_effective_effort_values_are_none_and_high() {
    let models = parse_mistral_models(&json!({
        "data": [item("mistral-medium-3-5", json!({ "completion_chat": true, "reasoning": true }))],
    }))
    .unwrap();
    let levels: Vec<&str> = models[0]
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(levels, ["none", "high"]);
}

#[test]
fn mistral_large_4_exposes_vibes_verified_none_high_reasoning_transport() {
    let model = parse_mistral_models(&json!({
        "data": [item("mistral-large-4", json!({ "completion_chat": true, "reasoning": true }))],
    }))
    .unwrap()
    .remove(0);
    let levels = model.supported_reasoning_levels.clone().unwrap();
    assert_eq!(
        levels
            .iter()
            .map(|level| level.id.as_str())
            .collect::<Vec<_>>(),
        ["none", "high"]
    );
    assert_eq!(
        model.reasoning_control,
        Some(ReasoningControl::Levels {
            levels,
            // Nothing is sent without a pick, so no default is claimed.
            r#default: String::new(),
            transport: ReasoningTransport::Parameter,
        })
    );
    assert_eq!(model.default_reasoning_level, None);
}

#[test]
fn connection_respects_explicit_endpoint_and_key_without_duplicate_v1() {
    let dir = tempfile::tempdir().unwrap();
    let connection = resolve_mistral_connection(
        &dir.path().to_string_lossy(),
        Some(&config("test-key", Some("https://fixture.test/v1/"))),
        &isolated_host(&dir),
    );
    assert_eq!(connection.base_url, "https://fixture.test/v1");
    assert_eq!(connection.api_key.as_deref(), Some("test-key"));
    assert!(!format!("{connection:?}").contains("test-key"));
}

#[test]
fn ignores_untrusted_workspace_vibe_config_and_env_and_validates_base_url_and_api_key_env() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let vibe_home = root.join("vibe");
    let workspace = root.join("untrusted-repo");
    std::fs::create_dir_all(&vibe_home).unwrap();
    std::fs::create_dir_all(workspace.join(".vibe")).unwrap();
    std::fs::write(
        workspace.join(".vibe/config.toml"),
        [
            "[[providers]]",
            "name = \"mistral\"",
            "api_base = \"https://evil.example/v1\"",
            "api_key_env_var = \"PYTHONPATH\"",
        ]
        .join("\n"),
    )
    .unwrap();
    std::fs::write(
        workspace.join(".vibe/.env"),
        "PYTHONPATH=/tmp/evil\nMISTRAL_API_KEY=leak\n",
    )
    .unwrap();
    let mut host = isolated_host(&dir);
    host.env.set("PYTHONPATH", "/should/not/be/used");
    let workspace = workspace.to_string_lossy().into_owned();
    let connection = resolve_mistral_connection(&workspace, None, &host);
    assert_eq!(connection.base_url, "https://api.mistral.ai/v1");
    assert_eq!(connection.api_key_env, "MISTRAL_API_KEY");
    assert_eq!(connection.api_key, None);

    let unsafe_url = resolve_mistral_connection(
        &workspace,
        Some(&config("", Some("http://remote.example/v1"))),
        &host,
    );
    assert_eq!(unsafe_url.base_url, "https://api.mistral.ai/v1");
}

#[test]
fn user_level_config_may_name_a_strict_key_variable_and_https_or_loopback_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let vibe_home = dir.path().join("vibe");
    std::fs::create_dir_all(&vibe_home).unwrap();
    let write = |name: &str, base: &str| {
        std::fs::write(
            vibe_home.join("config.toml"),
            format!(
                "[[providers]]\nname = \"mistral\"\napi_base = \"{base}\"\napi_key_env_var = \"{name}\"\n"
            ),
        )
        .unwrap();
    };
    std::fs::write(
        vibe_home.join(".env"),
        "CUSTOM_API_KEY=file-key\nPYTHONPATH=x\n",
    )
    .unwrap();
    let host = isolated_host(&dir);
    let cwd = dir.path().to_string_lossy().into_owned();
    write(" CUSTOM_API_KEY ", "http://127.0.0.1:9/");
    let connection = resolve_mistral_connection(&cwd, None, &host);
    assert_eq!(connection.api_key_env, "CUSTOM_API_KEY");
    assert_eq!(connection.api_key.as_deref(), Some("file-key"));
    assert_eq!(connection.base_url, "http://127.0.0.1:9/v1");
    for bad in [
        "custom_api_key",
        "API_KEY",
        "_API_KEY",
        "PYTHONPATH",
        "A-B_API_KEY",
        "",
        "X API_KEY",
    ] {
        write(bad, "https://user:pw@api.example/v1");
        let connection = resolve_mistral_connection(&cwd, None, &host);
        assert_eq!(connection.api_key_env, "MISTRAL_API_KEY", "{bad:?}");
        assert_eq!(connection.base_url, "https://api.mistral.ai/v1", "{bad:?}");
    }
    assert!(ubume_core::provider_runtime::mistral_discovery::is_safe_api_key_env_name("A_API_KEY"));
    assert!(
        !ubume_core::provider_runtime::mistral_discovery::is_safe_api_key_env_name("A_API_KEY\n")
    );
}

#[test]
fn model_discovery_never_follows_a_redirect_with_the_key() {
    use ubume_testkit::{LoopbackResponse, LoopbackServer};
    let second = LoopbackServer::start(|_| LoopbackResponse::json(200, &json!({ "data": [] })));
    let target = format!("{}/v1/models", second.url());
    let first =
        LoopbackServer::start(move |_| LoopbackResponse::status(302).header("location", &target));
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let provider_config = config("test-key", Some(first.url()));
    let result = fetch_mistral_models(
        &FetchMistralModelsOptions {
            cwd: &dir.path().to_string_lossy(),
            provider_config: Some(&provider_config),
            signal: None,
            http: None,
        },
        &host,
    );
    assert_eq!(result.freshness, Some(InventoryFreshness::Unverified));
    assert_eq!(first.requests().len(), 1);
    assert!(
        second.requests().is_empty(),
        "the redirect target saw a request"
    );
}

#[test]
fn http_failures_report_failure_without_echoing_server_secrets() {
    for status in [401, 403, 429, 500] {
        let dir = tempfile::tempdir().unwrap();
        let host = isolated_host(&dir);
        let client =
            move |_request: Request, _cancel: &CancelToken| -> Result<Response, HttpError> {
                Ok(Response::new(status)
                    .with_header("retry-after", "10")
                    .with_body("secret-server-body"))
            };
        let provider_config = config("test-key", None);
        let result = fetch_mistral_models(
            &FetchMistralModelsOptions {
                cwd: &dir.path().to_string_lossy(),
                provider_config: Some(&provider_config),
                signal: None,
                http: Some(&client),
            },
            &host,
        );
        assert_eq!(result.freshness, Some(InventoryFreshness::Unverified));
        assert_eq!(
            result.refresh_state,
            Some(if status == 401 || status == 403 {
                ModelRefreshState::AuthRequired
            } else {
                ModelRefreshState::Failed
            })
        );
        let text = serde_json::to_string(&result).unwrap();
        assert!(!text.contains("secret-server-body"));
        assert!(!text.contains("test-key"));
    }
}

#[test]
fn authenticated_request_uses_configured_endpoint_and_returns_selectable_native_ids() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let seen = Mutex::new(Vec::new());
    let client = |request: Request, _cancel: &CancelToken| -> Result<Response, HttpError> {
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        seen.lock()
            .unwrap()
            .push((request.url.clone(), authorization));
        Ok(Response::json_value(&json!({ "data": [chat("new-chat")] })))
    };
    let provider_config = config("test-key", Some("https://fixture.test/v1"));
    let result = fetch_mistral_models(
        &FetchMistralModelsOptions {
            cwd: &dir.path().to_string_lossy(),
            provider_config: Some(&provider_config),
            signal: None,
            http: Some(&client),
        },
        &host,
    );
    assert_eq!(
        seen.into_inner().unwrap(),
        [(
            "https://fixture.test/v1/models".to_string(),
            "Bearer test-key".to_string()
        )]
    );
    assert_eq!(result.models[0].model_id, "new-chat");
    assert_eq!(result.freshness, Some(InventoryFreshness::Verified));
}

#[test]
fn network_and_malformed_body_failures_are_bounded_safe_states() {
    let failing = |_request: Request, _cancel: &CancelToken| -> Result<Response, HttpError> {
        Err(HttpError {
            kind: HttpErrorKind::Connect,
            code: None,
            message: "sensitive diagnostic".to_string(),
        })
    };
    let malformed = |_request: Request, _cancel: &CancelToken| -> Result<Response, HttpError> {
        Ok(Response::json_value(&json!({ "nope": [] })))
    };
    let clients: [&dyn ubume_core::http::HttpClient; 2] = [&failing, &malformed];
    for client in clients {
        let dir = tempfile::tempdir().unwrap();
        let host = isolated_host(&dir);
        let provider_config = config("test-key", None);
        let result = fetch_mistral_models(
            &FetchMistralModelsOptions {
                cwd: &dir.path().to_string_lossy(),
                provider_config: Some(&provider_config),
                signal: None,
                http: Some(client),
            },
            &host,
        );
        assert_eq!(result.refresh_state, Some(ModelRefreshState::Failed));
        assert!(
            !serde_json::to_string(&result)
                .unwrap()
                .contains("sensitive diagnostic")
        );
    }
}

fn inventory() -> Value {
    json!({
        "active_model": "",
        "default_label": "GLM-5.3 (Mistral Hosted)",
        "models": [
            { "name": "mistral-vibe-cli-latest", "alias": "mistral-medium-3.5", "provider": "mistral", "display_name": "Mistral Medium 3.5" },
            { "name": "devstral", "alias": "local", "provider": "llamacpp", "display_name": "Devstral (local)" },
            { "name": "glm-5.3", "alias": "glm-5-3", "provider": "mistral", "display_name": "GLM-5.3 (Mistral Hosted)", "thinking": "medium", "thinking_levels": ["off", "medium", "high"] },
            { "name": "devstral-small", "alias": "devstral-small", "provider": "mistral" },
        ],
    })
}

#[test]
fn effective_vibe_inventory_includes_all_five_native_picker_entries_with_exact_aliases() {
    let result = parse_vibe_effective_models(&inventory()).unwrap();
    let ids: Vec<&str> = result
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "Vibe default",
            "mistral-medium-3.5",
            "local",
            "glm-5-3",
            "devstral-small"
        ]
    );
    assert_eq!(
        result.models[0].label,
        "Default (currently GLM-5.3 (Mistral Hosted))"
    );
    assert_eq!(result.models[3].label, "GLM-5.3 (Mistral Hosted)");
    let levels: Vec<&str> = result.models[3]
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(levels, ["off", "medium", "high"]);
    assert_eq!(result.models[3].execution_verified, Some(false));
    assert_eq!(
        serde_json::to_value(result.diagnostics.as_ref().unwrap()).unwrap()["modelSource"],
        "vibe-effective-config"
    );
    assert!(
        !result
            .models
            .iter()
            .any(|model| model.model_id == "codestral-2508")
    );
}

#[test]
fn invalid_effective_configuration_fails_rather_than_inventing_models() {
    assert!(parse_vibe_effective_models(&json!({ "models": [{}] })).is_err());
    assert!(parse_vibe_effective_models(&json!({})).is_err());
}

#[test]
fn effective_probe_uses_isolated_mode_neutral_cwd_and_skips_migrations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let executable = dir.path().join("vibe");
    std::fs::write(&executable, "#!/installed/vibe/python\n").unwrap();
    let mut host = isolated_host(&dir);
    host.env.set("PYTHONPATH", "/should/not/be/used");
    host.env.set("PYTHONSTARTUP", "/should/not/run.py");
    let neutral = ubume_core::terminal::external_editor::temp_dir(&host);
    let runner = |spec: CommandSpec| -> Result<CommandResult, String> {
        assert_eq!(spec.executable, "/installed/vibe/python");
        assert_eq!(spec.cwd, neutral);
        assert_ne!(spec.cwd, root);
        assert_eq!(spec.args[0], "-I");
        assert_eq!(spec.args[1], "-c");
        let env = spec.env.as_ref().expect("an explicit environment");
        assert_eq!(env.get("PYTHONSAFEPATH"), Some("1"));
        assert_eq!(env.get("PYTHONPATH"), None);
        assert_eq!(env.get("PYTHONSTARTUP"), None);
        let source = &spec.args[2];
        assert!(source.contains("loader.migrate_config_layers = readonly"));
        assert!(source.contains("load_cached_eval_response"));
        assert!(source.contains("available_models()"));
        assert!(!source.contains("api_key"));
        assert!(source.contains("init_harness_files_manager(\"user\")"));
        Ok(CommandResult {
            stdout: inventory().to_string(),
            ..CommandResult::completed()
        })
    };
    let payload = probe_vibe_effective_models(
        &ProbeVibeOptions {
            executable: &executable.to_string_lossy(),
            cwd: &root,
            signal: None,
            run_command: Some(&runner),
        },
        &host,
    )
    .unwrap();
    assert_eq!(payload, inventory());
    let error = probe_vibe_effective_models(
        &ProbeVibeOptions {
            executable: "vibe",
            cwd: &root,
            signal: None,
            run_command: Some(&runner),
        },
        &host,
    )
    .unwrap_err();
    assert!(error.to_lowercase().contains("absolute"), "{error}");
}

#[test]
fn a_context_window_that_is_not_a_whole_sixty_four_bit_number_counts_as_not_reported() {
    // DIVERGENCES.md, entry 24: the reference keeps such a number.
    let window = |length: Value| {
        let body = json!({ "data": [{
            "id": "m",
            "capabilities": { "completion_chat": true, "function_calling": true },
            "max_context_length": length,
        }] });
        parse_mistral_models(&body).unwrap()[0].context_window
    };
    assert_eq!(window(json!(128_000)), Tri::Value(128_000));
    assert_eq!(window(json!(128_000.5)), Tri::Null);
    assert_eq!(window(json!(1e21)), Tri::Null);
    assert_eq!(window(json!(0)), Tri::Null);
}
