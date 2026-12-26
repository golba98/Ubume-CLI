//! The reference's own checks of the Google (Antigravity) runtime: model list parsing and
//! selectors, legacy id migration, labels, the command line a run starts, route validation
//! with stand-in commands, the runtime's fixed properties, permission modes and the retry
//! without `--mode`, and the `/effort` metadata of future models.

use std::fs;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::clock::{Clock, SystemClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::models::model_catalog::ModelCatalog;
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use ubume_core::provider_runtime::antigravity::{
    ANTIGRAVITY_DEFAULT_MODEL_ID, ANTIGRAVITY_DEFAULT_REASONING, AgyLauncher, AgyPermissionMode,
    AgyProbeOptions, AgyProcess, AgyRunOptions, AntigravityRuntime, DiscoverAgyOptions,
    MigratedModelId, ValidateAgyOptions, agy_effort_metadata, agy_permission_mode,
    apply_agy_effort_metadata, get_agy_model_selector, migrate_antigravity_legacy_model_id,
    parse_agy_models_output, resolve_agy_reasoning_capability, run_antigravity_with_runner,
};
use ubume_core::provider_runtime::types::{
    ProviderChatRequest, ProviderModel, ProviderRoute, ProviderRuntime, ReasoningControl, RunIntent,
};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_json::{Tri, Value, json};
use ubume_testkit::IsolatedEnv;

const AGY_MODELS_OUTPUT: &str = "Gemini 3.5 Flash (Medium)\nGemini 3.5 Flash (High)\nGemini 3.5 Flash (Low)\nGemini 3.1 Pro (Low)\nGemini 3.1 Pro (High)\nClaude Sonnet 4.6 (Thinking)\nClaude Opus 4.6 (Thinking)\nGPT-OSS 120B (Medium)";

const CURRENT_AGY_MODELS_OUTPUT: &str = "gemini-3.7-flash-high  Gemini 3.7 Flash (High)\ngemini-3.7-flash-medium  Gemini 3.7 Flash (Medium)\ngemini-3.7-flash-low  Gemini 3.7 Flash (Low)\ngemini-3.6-flash-high  Gemini 3.6 Flash (High)\ngemini-3.6-flash-medium  Gemini 3.6 Flash (Medium)\ngemini-3.6-flash-low  Gemini 3.6 Flash (Low)\nclaude-sonnet-4-6  Claude Sonnet 4.6 (Thinking)\nclaude-opus-4-6-thinking  Claude Opus 4.6 (Thinking)\ngpt-oss-120b-medium  GPT-OSS 120B (Medium)";

const FUTURE_OUTPUT: &str = "gemini-99.8-flash-high\tGemini 99.8 Flash (High)\ngemini-99.8-flash-medium\tGemini 99.8 Flash (Medium)\ngemini-99.8-flash-low\tGemini 99.8 Flash (Low)\nclaude-opus-4-6-thinking\tClaude Opus 4.6 (Thinking)";

const HELP: &str = "Usage of agy: --model --conversation --print";

fn discovered() -> Vec<ProviderModel> {
    parse_agy_models_output(AGY_MODELS_OUTPUT)
}

fn find<'a>(models: &'a [ProviderModel], id: &str) -> &'a ProviderModel {
    models
        .iter()
        .find(|model| model.id == id)
        .unwrap_or_else(|| panic!("{id} not found"))
}

fn level_ids(model: &ProviderModel) -> Option<Vec<String>> {
    model
        .supported_reasoning_levels
        .as_ref()
        .map(|levels| levels.iter().map(|level| level.id.clone()).collect())
}

fn control_kind(model: &ProviderModel) -> Option<&'static str> {
    model
        .reasoning_control
        .as_ref()
        .map(|control| match control {
            ReasoningControl::Unknown => "unknown",
            ReasoningControl::Unsupported => "unsupported",
            ReasoningControl::Fixed { .. } => "fixed",
            ReasoningControl::Levels { .. } => "levels",
            _ => "other",
        })
}

/// A finished command with the reference tests' defaults, changed by `fields`.
fn command_result(fields: Value) -> CommandResult {
    let text = |key: &str, default: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    };
    let mut result = CommandResult::completed();
    result.status = CommandStatus::from_id(&text("status", "completed")).unwrap();
    result.exit_code = match fields.get("exitCode") {
        Some(Value::Null) => None,
        Some(code) => code.as_i64(),
        None => Some(0),
    };
    result.signal = None;
    result.stdout = text("stdout", "Hello back!");
    result.stderr = text("stderr", "");
    result.started_at = 0.0;
    result.ended_at = 0.0;
    result.duration_ms = 0.0;
    result.user_message = text("userMessage", "Command completed.");
    result
}

fn host(platform: Platform, pairs: &[(&str, &str)]) -> Host {
    let env = Env::from_pairs(platform, pairs.iter().copied());
    Host::new(platform, env, "/home/agy", "/tmp")
}

fn runtime(host: Host) -> AntigravityRuntime {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    AntigravityRuntime::new(host, ModelCatalog::new(clock.clone()), clock)
}

fn build_request(prompt: &str, route: Value) -> ProviderChatRequest {
    ProviderChatRequest {
        model_descriptor: None,
        prompt: prompt.to_string(),
        prompt_policy: None,
        claude_command_path: None,
        antigravity_command_path: None,
        image_attachments: None,
        route: serde_json::from_value::<ProviderRoute>(route).unwrap(),
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::Linux),
        workspace_root: "/tmp".to_string(),
        project_instructions: Tri::Absent,
        local_config: Tri::Absent,
        resolved_local_agent_config: None,
        run_intent: None,
        approval_surface: None,
        conversation_history: None,
        local_context_checkpoint: None,
        local_harness_session: None,
        native_sessions: None,
        provider_config: None,
    }
}

fn default_request() -> ProviderChatRequest {
    build_request(
        "say hello back",
        json!({
            "providerId": "google",
            "modelId": ANTIGRAVITY_DEFAULT_MODEL_ID,
            "backendKind": "antigravity-cli-auth",
        }),
    )
}

/// A command that has already finished with `result`.
struct Finished(CommandResult);

impl AgyProcess for Finished {
    fn wait(&self) -> Result<CommandResult, String> {
        Ok(self.0.clone())
    }

    fn stopped(&self) -> Option<Latch> {
        None
    }

    fn cancel(&self) {}
}

/// Runs `request` with a launcher that answers each command with `respond`, until the run
/// answers or fails, and returns every command it started.
fn run_with(
    request: ProviderChatRequest,
    executable: &str,
    platform: Platform,
    models: Vec<ProviderModel>,
    host: Host,
    respond: impl Fn(&CommandSpec) -> CommandResult + Send + Sync + 'static,
) -> (Vec<CommandSpec>, Arc<RecordingHandlers>) {
    let specs: Arc<Mutex<Vec<CommandSpec>>> = Arc::default();
    let launcher: AgyLauncher = {
        let specs = Arc::clone(&specs);
        Arc::new(move |spec: CommandSpec, _streams| {
            let result = respond(&spec);
            specs.lock().unwrap().push(spec);
            Ok(Box::new(Finished(result)) as Box<dyn AgyProcess>)
        })
    };
    let handlers = RecordingHandlers::new();
    let options = AgyRunOptions {
        launcher,
        executable: executable.to_string(),
        platform,
        models,
        host,
        clock: Arc::new(SystemClock),
        timers: None,
    };
    run_antigravity_with_runner(request, handlers.clone(), options).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !handlers.events().iter().any(|event| {
        matches!(
            event,
            ProviderEvent::Response(_) | ProviderEvent::Error { .. }
        )
    }) {
        assert!(Instant::now() < deadline, "the run never settled");
        thread::sleep(Duration::from_millis(2));
    }
    let specs = specs.lock().unwrap().clone();
    (specs, handlers)
}

fn linux_host() -> Host {
    host(Platform::Linux, &[("PATH", "")])
}

fn expect_response(handlers: &RecordingHandlers) {
    assert!(
        handlers.errors().is_empty(),
        "unexpected error {:?}",
        handlers.errors()
    );
    assert_eq!(handlers.responses().len(), 1);
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// A stand-in for the commands a route check starts.
fn probe_answers(spec: &CommandSpec) -> CommandResult {
    if spec.args.first().map(String::as_str) == Some("--help") {
        return command_result(json!({ "stdout": HELP }));
    }
    if spec.args.first().map(String::as_str) == Some("models") {
        return command_result(json!({ "stdout": AGY_MODELS_OUTPUT }));
    }
    command_result(json!({ "status": "failed", "exitCode": 1 }))
}

fn js_value<T: serde::Serialize>(value: &T) -> Value {
    let mut value = ubume_json::to_value(value).unwrap();
    ubume_json::normalize(&mut value);
    value
}

// ─── Model definitions ────────────────────────────────────────────────────────

#[test]
fn gemini_3_5_flash_appears_once_not_three_times() {
    let models = discovered();
    let flash: Vec<_> = models
        .iter()
        .filter(|model| model.label.contains("Gemini 3.5 Flash"))
        .collect();
    assert_eq!(
        flash.len(),
        1,
        "Gemini 3.5 Flash should appear exactly once"
    );
    assert_eq!(flash[0].id, "gemini-3.5-flash");
}

#[test]
fn gemini_3_1_pro_appears_once_not_two_times() {
    let models = discovered();
    let pro: Vec<_> = models
        .iter()
        .filter(|model| model.label.contains("Gemini 3.1 Pro"))
        .collect();
    assert_eq!(pro.len(), 1, "Gemini 3.1 Pro should appear exactly once");
    assert_eq!(pro[0].id, "gemini-3.1-pro");
}

#[test]
fn parse_agy_models_output_preserves_the_full_discovered_catalog() {
    let labels: Vec<String> = discovered().into_iter().map(|model| model.label).collect();
    for label in [
        "Gemini 3.5 Flash",
        "Gemini 3.1 Pro",
        "Claude Sonnet 4.6 (Thinking)",
        "Claude Opus 4.6 (Thinking)",
        "GPT-OSS 120B (Medium)",
    ] {
        assert!(labels.iter().any(|item| item == label), "missing {label}");
    }
}

#[test]
fn native_two_column_agy_discovery_preserves_all_variant_slugs() {
    let models = parse_agy_models_output(CURRENT_AGY_MODELS_OUTPUT);
    assert_eq!(models.len(), 9);
    assert_eq!(models[0].model_id, "gemini-3.7-flash-high");
    assert_eq!(
        get_agy_model_selector("gemini-3.7-flash-high", Some("low"), &models).as_deref(),
        Some("gemini-3.7-flash-low")
    );
    assert_eq!(
        level_ids(&models[0]),
        Some(strings(&["low", "medium", "high"]))
    );
}

#[test]
fn current_agy_format_leaves_claude_and_gpt_oss_as_native_models_without_intelligence_levels() {
    let models = parse_agy_models_output(CURRENT_AGY_MODELS_OUTPUT);
    for id in [
        "claude-sonnet-4-6",
        "claude-opus-4-6-thinking",
        "gpt-oss-120b-medium",
    ] {
        assert_eq!(find(&models, id).supported_reasoning_levels, None);
    }
    assert_eq!(
        get_agy_model_selector("claude-sonnet-4-6", None, &models).as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(
        get_agy_model_selector("gpt-oss-120b-medium", None, &models).as_deref(),
        Some("gpt-oss-120b-medium")
    );
}

#[test]
fn gemini_3_5_flash_supports_low_medium_high_reasoning() {
    let models = discovered();
    let model = find(&models, "gemini-3.5-flash");
    assert_eq!(level_ids(model), Some(strings(&["low", "medium", "high"])));
}

#[test]
fn gemini_3_1_pro_supports_low_high_reasoning_without_medium() {
    let models = discovered();
    let model = find(&models, "gemini-3.1-pro");
    let ids = level_ids(model).expect("supported reasoning levels");
    assert_eq!(ids, strings(&["low", "high"]));
    assert!(!ids.iter().any(|id| id == "medium"));
}

#[test]
fn claude_sonnet_claude_opus_and_gpt_oss_120b_have_no_reasoning_levels() {
    let models = discovered();
    for id in [
        "claude-sonnet-4.6-thinking",
        "claude-opus-4.6-thinking",
        "gpt-oss-120b-medium",
    ] {
        assert_eq!(
            find(&models, id).supported_reasoning_levels,
            None,
            "{id} should have no supported reasoning levels"
        );
    }
}

#[test]
fn singleton_parenthesized_variants_remain_exact_model_identities() {
    let models = discovered();
    let model = find(&models, "gpt-oss-120b-medium");
    assert_eq!(model.label, "GPT-OSS 120B (Medium)");
    assert_eq!(model.supported_reasoning_levels, None);
}

#[test]
fn the_default_model_is_gemini_3_5_flash_with_high_reasoning() {
    assert_eq!(ANTIGRAVITY_DEFAULT_MODEL_ID, "gemini-3.5-flash");
    assert_eq!(ANTIGRAVITY_DEFAULT_REASONING, "high");
    let models = discovered();
    let model = find(&models, ANTIGRAVITY_DEFAULT_MODEL_ID);
    assert_eq!(model.label, "Gemini 3.5 Flash");
    assert_eq!(model.default_reasoning_level.as_deref(), Some("high"));
}

// ─── Exact CLI selector mapping ───────────────────────────────────────────────

#[test]
fn get_agy_model_selector_resolves_exact_discovered_gemini_variants() {
    let models = discovered();
    assert_eq!(
        get_agy_model_selector("gemini-3.5-flash", Some("low"), &models).as_deref(),
        Some("Gemini 3.5 Flash (Low)")
    );
    assert_eq!(
        get_agy_model_selector("gemini-3.1-pro", Some("high"), &models).as_deref(),
        Some("Gemini 3.1 Pro (High)")
    );
}

#[test]
fn get_agy_model_selector_uses_the_discovered_default_and_singleton_selector() {
    let models = discovered();
    assert_eq!(
        get_agy_model_selector("gemini-3.5-flash", None, &models).as_deref(),
        Some("Gemini 3.5 Flash (High)")
    );
    assert_eq!(
        get_agy_model_selector("claude-sonnet-4.6-thinking", None, &models).as_deref(),
        Some("Claude Sonnet 4.6 (Thinking)")
    );
}

#[test]
fn get_agy_model_selector_does_not_guess_unknown_models_or_efforts() {
    let models = discovered();
    assert_eq!(
        get_agy_model_selector("gemini-3.5-flash", Some("ultra"), &models),
        None
    );
    assert_eq!(
        get_agy_model_selector("missing", Some("high"), &models),
        None
    );
}

#[test]
fn parse_agy_models_output_preserves_unknown_repeated_variants_without_a_hardcoded_level_list() {
    let models = parse_agy_models_output("Gemini Future (Ultra)\nGemini Future (Nano)");
    assert_eq!(
        js_value(&models[0].supported_reasoning_levels),
        json!([
            { "id": "ultra", "label": "Ultra", "description": null },
            { "id": "nano", "label": "Nano", "description": null },
        ])
    );
    assert_eq!(
        get_agy_model_selector("gemini-future", Some("ultra"), &models).as_deref(),
        Some("Gemini Future (Ultra)")
    );
    assert!(parse_agy_models_output("\n").is_empty());
}

#[test]
fn discover_agy_models_uses_the_last_good_cache_when_live_discovery_fails() {
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let now = SystemClock.now_ms();
    let cache = json!({
        "version": 1,
        "providers": {
            "antigravity": { "discoveredAt": now, "models": js_value(&discovered()) },
        },
    });
    fs::write(
        home.path().join(".ubume-model-cache.json"),
        ubume_json::to_string(&cache).unwrap(),
    )
    .unwrap();
    let env = Env::from_pairs(
        Platform::Linux,
        [("PATH", ""), ("HOME", home_path.as_str())],
    );
    let runtime = runtime(Host::new(Platform::Linux, env, &home_path, "/tmp"));
    let failed = |_spec: CommandSpec| -> Result<CommandResult, String> {
        Ok(command_result(
            json!({ "status": "failed", "exitCode": 1, "stdout": "" }),
        ))
    };
    let discovery = runtime
        .discover_agy_models(&DiscoverAgyOptions {
            executable: "agy",
            cwd: "/tmp",
            run_command: Some(&failed),
            platform: Platform::Linux,
            signal: None,
        })
        .unwrap();
    let discovery = js_value(&discovery);
    assert_eq!(discovery["status"], "ready");
    assert_eq!(discovery["models"].as_array().unwrap().len(), 5);
    assert_eq!(discovery["diagnostics"]["modelSource"], "cache");
}

// ─── Legacy model id migration ────────────────────────────────────────────────

fn migrated(model_id: &str, reasoning: Option<&str>) -> MigratedModelId {
    MigratedModelId {
        model_id: model_id.to_string(),
        reasoning: reasoning.map(str::to_string),
    }
}

#[test]
fn migrate_antigravity_legacy_model_id_maps_old_compound_ids_to_family_and_reasoning() {
    for (legacy, model_id, reasoning) in [
        ("gemini-3.5-flash-high", "gemini-3.5-flash", Some("high")),
        (
            "gemini-3.5-flash-medium",
            "gemini-3.5-flash",
            Some("medium"),
        ),
        ("gemini-3.5-flash-low", "gemini-3.5-flash", Some("low")),
        ("gemini-3.1-pro-high", "gemini-3.1-pro", Some("high")),
        ("gemini-3.1-pro-low", "gemini-3.1-pro", Some("low")),
        ("gpt-oss-120b", "gpt-oss-120b-medium", None),
    ] {
        assert_eq!(
            migrate_antigravity_legacy_model_id(legacy),
            migrated(model_id, reasoning),
            "{legacy}"
        );
    }
}

#[test]
fn migrate_antigravity_legacy_model_id_passes_through_current_model_ids_unchanged() {
    for id in [
        "gemini-3.5-flash",
        "gemini-3.1-pro",
        "claude-sonnet-4.6-thinking",
        "gpt-oss-120b-medium",
    ] {
        assert_eq!(migrate_antigravity_legacy_model_id(id), migrated(id, None));
    }
}

// ─── Model label display ──────────────────────────────────────────────────────

#[test]
fn get_antigravity_model_label_falls_back_to_the_raw_model_id_for_an_unknown_id() {
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().to_string_lossy().into_owned();
    let env = Env::from_pairs(
        Platform::Linux,
        [("PATH", ""), ("HOME", home_path.as_str())],
    );
    let runtime = runtime(Host::new(Platform::Linux, env, &home_path, "/tmp"));
    assert_eq!(runtime.model_label("unknown-model"), "unknown-model");
}

// ─── Command construction ─────────────────────────────────────────────────────

const RUN_ARGS: [&str; 10] = [
    "--model",
    "Gemini 3.5 Flash (High)",
    "--mode",
    "auto",
    "--output-format",
    "stream-json",
    "--print-timeout",
    "0",
    "-p",
    "say hello back",
];

#[test]
fn run_antigravity_with_runner_passes_the_exact_discovered_selector_with_model() {
    let (specs, handlers) = run_with(
        default_request(),
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| command_result(json!({})),
    );
    expect_response(&handlers);
    assert_eq!(specs.len(), 1, "the command was not started");
    assert_eq!(specs[0].executable, "agy");
    assert_eq!(specs[0].args, strings(&RUN_ARGS));
}

#[test]
fn run_antigravity_with_runner_wraps_a_cmd_executable_in_cmd_exe_on_windows() {
    let (specs, handlers) = run_with(
        default_request(),
        "agy.cmd",
        Platform::Win32,
        discovered(),
        linux_host(),
        |_| command_result(json!({})),
    );
    expect_response(&handlers);
    assert_eq!(specs[0].executable, "cmd.exe");
    let mut args = strings(&["/d", "/s", "/c", "call", "agy.cmd"]);
    args.extend(strings(&RUN_ARGS));
    assert_eq!(specs[0].args, args);
}

#[test]
fn run_antigravity_with_runner_passes_a_cmd_executable_through_unchanged_elsewhere() {
    let (specs, handlers) = run_with(
        default_request(),
        "agy.cmd",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| command_result(json!({})),
    );
    expect_response(&handlers);
    assert_eq!(specs[0].executable, "agy.cmd");
    assert_eq!(specs[0].args, strings(&RUN_ARGS));
}

#[test]
fn run_antigravity_with_runner_does_not_synthesize_agy_model() {
    let request = build_request(
        "say hello back",
        json!({
            "providerId": "google",
            "modelId": "gemini-3.5-flash",
            "backendKind": "antigravity-cli-auth",
            "reasoning": "high",
        }),
    );
    for inherited in [None, Some("left-as-the-user-set-it")] {
        let mut pairs = vec![("PATH", "")];
        if let Some(value) = inherited {
            pairs.push(("AGY_MODEL", value));
        }
        let host = host(Platform::Linux, &pairs);
        let (specs, handlers) = run_with(
            request.clone(),
            "agy",
            Platform::Linux,
            discovered(),
            host,
            |_| command_result(json!({})),
        );
        expect_response(&handlers);
        let env = specs[0].env.as_ref().expect("the inherited environment");
        assert_eq!(env.get("AGY_MODEL"), inherited);
    }
}

#[test]
fn run_antigravity_with_runner_selects_singleton_claude_models_exactly() {
    let request = build_request(
        "say hello back",
        json!({
            "providerId": "google",
            "modelId": "claude-sonnet-4.6-thinking",
            "backendKind": "antigravity-cli-auth",
        }),
    );
    let (specs, handlers) = run_with(
        request,
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| command_result(json!({})),
    );
    expect_response(&handlers);
    assert_eq!(specs[0].args[1], "Claude Sonnet 4.6 (Thinking)");
    let env = specs[0].env.as_ref().expect("the inherited environment");
    assert_eq!(env.get("AGY_MODEL"), None);
}

#[test]
fn run_antigravity_with_runner_reports_an_error_when_agy_exits_non_zero() {
    let (_, handlers) = run_with(
        default_request(),
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| {
            command_result(json!({
                "status": "failed",
                "exitCode": 1,
                "stdout": "",
                "stderr": "auth error",
            }))
        },
    );
    assert!(handlers.responses().is_empty(), "unexpected success");
    let errors = handlers.errors();
    assert_eq!(errors.len(), 1);
    assert!(!errors[0].is_empty(), "expected a non-empty error message");
}

// ─── Route validation ─────────────────────────────────────────────────────────

#[test]
fn validate_antigravity_route_is_not_configured_when_the_agy_binary_is_missing() {
    let runtime = runtime(linux_host());
    runtime.reset_route_validation_cache_for_tests();
    let missing = |_spec: CommandSpec| -> Result<CommandResult, String> {
        Ok(command_result(json!({
            "status": "spawn_error",
            "exitCode": null,
            "userMessage": "`agy` is not installed.",
        })))
    };
    let result = runtime
        .validate_antigravity_route(&ValidateAgyOptions {
            cwd: Some("/tmp"),
            configured_path: None,
            run_command: Some(&missing),
            ..ValidateAgyOptions::default()
        })
        .unwrap();
    let result = js_value(&result);
    assert_eq!(result["status"], "not-configured");
    assert!(
        result["message"].as_str().unwrap().contains("agy"),
        "the message should mention agy"
    );
}

#[test]
fn validate_antigravity_route_is_ready_when_agy_help_succeeds() {
    let runtime = runtime(linux_host());
    runtime.reset_route_validation_cache_for_tests();
    let answers = |spec: CommandSpec| -> Result<CommandResult, String> { Ok(probe_answers(&spec)) };
    let result = runtime
        .validate_antigravity_route(&ValidateAgyOptions {
            cwd: Some("/tmp"),
            run_command: Some(&answers),
            ..ValidateAgyOptions::default()
        })
        .unwrap();
    let result = js_value(&result);
    assert_eq!(result["status"], "ready");
    assert_eq!(result["backendKind"], "antigravity-cli-auth");
}

#[test]
fn a_second_validation_in_an_unchanged_context_does_not_probe_again() {
    let runtime = runtime(linux_host());
    runtime.reset_route_validation_cache_for_tests();
    let spawns = Mutex::new(0usize);
    let answers = |spec: CommandSpec| -> Result<CommandResult, String> {
        if spec.executable != "where.exe" {
            *spawns.lock().unwrap() += 1;
        }
        Ok(probe_answers(&spec))
    };
    let options = ValidateAgyOptions {
        cwd: Some("/tmp"),
        run_command: Some(&answers),
        ..ValidateAgyOptions::default()
    };
    let first = js_value(&runtime.validate_antigravity_route(&options).unwrap());
    assert_eq!(first["status"], "ready");
    let after_first = *spawns.lock().unwrap();
    assert!(
        after_first > 0,
        "the first validation should probe the executable"
    );
    let second = js_value(&runtime.validate_antigravity_route(&options).unwrap());
    assert_eq!(second["status"], "ready");
    assert_eq!(second["backendKind"], "antigravity-cli-auth");
    assert_eq!(second["diagnostics"]["modelSource"], "session-cache");
    assert_eq!(
        *spawns.lock().unwrap(),
        after_first,
        "the second validation must not start commands"
    );
}

#[test]
fn validate_antigravity_route_wraps_a_cmd_probe_in_cmd_exe_on_windows() {
    let runtime = runtime(linux_host());
    runtime.reset_route_validation_cache_for_tests();
    let specs: Mutex<Vec<CommandSpec>> = Mutex::new(Vec::new());
    let answers = |spec: CommandSpec| -> Result<CommandResult, String> {
        let result = if spec.args.iter().any(|arg| arg == "models") {
            command_result(json!({ "stdout": AGY_MODELS_OUTPUT }))
        } else {
            command_result(json!({ "stdout": HELP }))
        };
        specs.lock().unwrap().push(spec);
        Ok(result)
    };
    let result = runtime
        .validate_antigravity_route(&ValidateAgyOptions {
            cwd: Some("/tmp"),
            configured_path: Some("agy.cmd"),
            platform: Some(Platform::Win32),
            run_command: Some(&answers),
            ..ValidateAgyOptions::default()
        })
        .unwrap();
    assert_eq!(js_value(&result)["status"], "ready");
    let specs = specs.into_inner().unwrap();
    assert_eq!(specs[0].executable, "cmd.exe");
    assert_eq!(
        specs[0].args,
        strings(&["/d", "/s", "/c", "call", "agy.cmd", "--help"])
    );
    assert_eq!(
        specs[1].args,
        strings(&["/d", "/s", "/c", "call", "agy.cmd", "models"])
    );
}

// ─── Runtime interface ────────────────────────────────────────────────────────

#[test]
fn the_runtime_exposes_route_available_and_its_backend_kind() {
    let runtime = runtime(linux_host());
    assert!(runtime.route_available());
    assert_eq!(runtime.backend_kind().id(), "antigravity-cli-auth");
    assert_eq!(runtime.provider_id().id(), "google");
}

#[test]
fn discover_models_returns_the_live_discovered_catalog() {
    let runtime = runtime(linux_host());
    let answers = |spec: CommandSpec| -> Result<CommandResult, String> { Ok(probe_answers(&spec)) };
    runtime
        .validate_antigravity_route(&ValidateAgyOptions {
            cwd: Some("/tmp"),
            run_command: Some(&answers),
            ..ValidateAgyOptions::default()
        })
        .unwrap();
    let result = js_value(&runtime.discover_models());
    assert_eq!(result["status"], "ready");
    assert_eq!(result["models"].as_array().unwrap().len(), 5);
    assert_eq!(result["providerId"], "google");
}

#[test]
fn agy_permission_mode_maps_ubume_modes_without_skipping_permissions() {
    let request = |mode: &str, intent: Option<RunIntent>| {
        let mut request = default_request();
        request.runtime.mode = Mode::from_id(mode).unwrap();
        request.run_intent = intent;
        request
    };
    assert_eq!(
        agy_permission_mode(&request("suggest", None)),
        AgyPermissionMode::Plan
    );
    assert_eq!(
        agy_permission_mode(&request("auto-edit", None)),
        AgyPermissionMode::AcceptEdits
    );
    assert_eq!(
        agy_permission_mode(&request("full-auto", None)),
        AgyPermissionMode::Auto
    );
    assert_eq!(
        agy_permission_mode(&request("full-auto", Some(RunIntent::Plan))),
        AgyPermissionMode::Plan
    );
}

#[test]
fn run_antigravity_with_runner_retries_once_without_mode_on_an_older_agy() {
    let mut request = default_request();
    request.runtime.mode = Mode::from_id("auto-edit").unwrap();
    let (specs, handlers) = run_with(
        request,
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |spec| {
            if spec.args.iter().any(|arg| arg == "--mode") {
                command_result(json!({
                    "status": "failed",
                    "exitCode": 1,
                    "stdout": "",
                    "stderr": "Error: unknown flag: --mode",
                }))
            } else {
                command_result(json!({}))
            }
        },
    );
    expect_response(&handlers);
    assert_eq!(specs.len(), 2);
    let mode = specs[0]
        .args
        .iter()
        .position(|arg| arg == "--mode")
        .unwrap();
    assert_eq!(specs[0].args[mode + 1], "accept-edits");
    assert!(!specs[1].args.iter().any(|arg| arg == "--mode"));
    let progress: Vec<String> = handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::Progress(update) => Some(update.text),
            _ => None,
        })
        .collect();
    assert!(
        progress
            .iter()
            .any(|text| text.contains("Antigravity permissions: accept-edits"))
    );
    assert!(
        progress
            .iter()
            .any(|text| text.contains("does not support --mode"))
    );
    assert!(!specs.iter().any(|spec| {
        spec.args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions")
    }));
}

#[test]
fn run_antigravity_with_runner_protects_leading_dash_prompts_and_fails_closed_in_plan_mode_if_mode_is_rejected()
 {
    let mut request = default_request();
    request.prompt = "--dangerously-do-something".to_string();
    let (specs, handlers) = run_with(
        request,
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| command_result(json!({})),
    );
    expect_response(&handlers);
    assert!(
        specs[0]
            .args
            .iter()
            .any(|arg| arg == "--print=--dangerously-do-something")
    );
    assert!(!specs[0].args.iter().any(|arg| arg == "-p"));

    let mut plan = default_request();
    plan.run_intent = Some(RunIntent::Plan);
    plan.runtime.mode = Mode::from_id("suggest").unwrap();
    let (specs, handlers) = run_with(
        plan,
        "agy",
        Platform::Linux,
        discovered(),
        linux_host(),
        |_| {
            command_result(json!({
                "status": "failed",
                "exitCode": 1,
                "stdout": "",
                "stderr": "Error: unknown flag: --mode",
            }))
        },
    );
    assert_eq!(specs.len(), 1);
    assert!(handlers.responses().is_empty());
    let errors = handlers.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].to_lowercase().contains("read-only") || errors[0].to_lowercase().contains("plan"),
        "{errors:?}"
    );
}

// ─── Future models and `/effort` metadata ─────────────────────────────────────

fn effort_metadata(data: Value) -> String {
    ubume_json::to_string(&json!({ "command": { "name": "effort", "data": data } })).unwrap()
}

#[test]
fn single_tabs_preserve_exact_future_agy_slugs_and_provider_identities() {
    let models = parse_agy_models_output(FUTURE_OUTPUT);
    assert_eq!(models.len(), 4);
    assert_eq!(models[0].model_id, "gemini-99.8-flash-high");
    assert_eq!(
        models[0].provider_id.map(|provider| provider.id()),
        Some("google")
    );
    assert_eq!(
        get_agy_model_selector(&models[0].model_id, Some("low"), &models).as_deref(),
        Some("gemini-99.8-flash-low")
    );
}

#[test]
fn repeat_refresh_fixtures_do_not_duplicate_model_identities() {
    let twice = format!("{FUTURE_OUTPUT}\n{FUTURE_OUTPUT}");
    assert_eq!(parse_agy_models_output(&twice).len(), 4);
}

#[test]
fn withdrawn_variants_cannot_be_synthesized() {
    let models = parse_agy_models_output("gemini-99.8-flash-low\tGemini 99.8 Flash (Low)");
    assert_eq!(
        get_agy_model_selector("gemini-99.8-flash-high", Some("high"), &models),
        None
    );
    assert_eq!(control_kind(&models[0]), Some("fixed"));
}

#[test]
fn opus_4_6_is_fixed_only_after_the_provider_confirms_read_only_effort_metadata() {
    let model = parse_agy_models_output(FUTURE_OUTPUT).remove(3);
    assert_eq!(control_kind(&model), Some("unknown"));
    let fixed = apply_agy_effort_metadata(&model, &effort_metadata(json!({ "adjustable": false })));
    assert_eq!(control_kind(&fixed), Some("fixed"));
    assert_eq!(fixed.supported_reasoning_levels, None);
}

#[test]
fn provider_advertised_parameter_control_and_malformed_metadata_stay_accurate() {
    let model = parse_agy_models_output(FUTURE_OUTPUT).remove(3);
    let adjusted = apply_agy_effort_metadata(
        &model,
        &effort_metadata(json!({
            "adjustable": true,
            "current": "medium",
            "available": ["low", "medium", "high"],
        })),
    );
    assert_eq!(
        adjusted
            .supported_reasoning_levels
            .map(|levels| levels.len()),
        Some(3)
    );
    // Malformed metadata leaves the very same model: no replacement is produced.
    assert!(agy_effort_metadata(&model, "bad").is_none());
    assert_eq!(apply_agy_effort_metadata(&model, "bad"), model);
    let unusable = effort_metadata(json!({ "adjustable": true, "available": [{}] }));
    assert!(agy_effort_metadata(&model, &unusable).is_none());
    assert_eq!(apply_agy_effort_metadata(&model, &unusable), model);
}

#[test]
fn execution_carries_the_exact_slug_plus_only_verified_parameter_effort() {
    let model = apply_agy_effort_metadata(
        &parse_agy_models_output(FUTURE_OUTPUT)[3],
        &effort_metadata(json!({
            "adjustable": true,
            "current": "medium",
            "available": ["low", "medium", "high"],
        })),
    );
    let mut request = build_request(
        "hello",
        json!({
            "providerId": "google",
            "modelId": model.model_id,
            "reasoning": "low",
            "backendKind": "antigravity-cli-auth",
        }),
    );
    request.runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
    let (specs, handlers) = run_with(
        request,
        "agy",
        Platform::current(),
        vec![model],
        host(Platform::current(), &[("PATH", "")]),
        |_| command_result(json!({ "stdout": "done", "userMessage": "done" })),
    );
    expect_response(&handlers);
    assert_eq!(
        specs[0].args,
        strings(&[
            "--model",
            "claude-opus-4-6-thinking",
            "--effort",
            "low",
            "--mode",
            "auto",
            "--output-format",
            "stream-json",
            "--print-timeout",
            "0",
            "-p",
            "hello",
        ])
    );
}

#[test]
fn selected_future_models_resolve_adjustable_capabilities_without_a_thinking_label() {
    let model = parse_agy_models_output("claude-future-99\tClaude Future 99").remove(0);
    let args: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let answers = |spec: CommandSpec| -> Result<CommandResult, String> {
        *args.lock().unwrap() = spec.args.clone();
        let stdout = ubume_json::to_string(&json!({
            "command": {
                "name": "effort",
                "data": { "adjustable": true, "current": "medium", "available": ["low", "medium", "high"] },
            },
            "num_turns": 0,
            "usage": { "total_tokens": 0 },
        }))
        .unwrap();
        Ok(command_result(
            json!({ "stdout": stdout, "userMessage": "done" }),
        ))
    };
    let resolved = resolve_agy_reasoning_capability(
        &model,
        &AgyProbeOptions {
            executable: "agy",
            cwd: "/tmp",
            signal: None,
            run_command: Some(&answers),
        },
        &linux_host(),
    )
    .unwrap();
    assert_eq!(
        *args.lock().unwrap(),
        strings(&[
            "--model",
            &model.model_id,
            "-p",
            "/effort",
            "--output-format",
            "json"
        ])
    );
    assert_eq!(
        level_ids(&resolved),
        Some(strings(&["low", "medium", "high"]))
    );
    assert_eq!(resolved.model_id, model.model_id);
}

// ─── Reasoning levels ─────────────────────────────────────────────────────────

/// The arguments `agy` is started with for `model_id` with `level` picked. The run has to
/// start: a level never ends it.
fn agy_args(model_id: &str, level: Option<&str>, models: Vec<ProviderModel>) -> Vec<String> {
    let request = build_request(
        "hi",
        json!({
            "providerId": "google",
            "modelId": model_id,
            "backendKind": "antigravity-cli-auth",
            "reasoning": level,
        }),
    );
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let host = Host::new(
        Platform::Linux,
        Env::from_pairs(Platform::Linux, [("HOME", root.clone())]),
        &root,
        &root,
    );
    let (specs, _) = run_with(request, "agy", Platform::Linux, models, host, |_| {
        CommandResult::completed()
    });
    specs[0].args.clone()
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn a_level_a_google_model_lacks_falls_away_instead_of_ending_the_run() {
    let args = agy_args("gemini-3.5-flash", Some("ultra"), discovered());
    assert!(
        has_pair(&args, "--model", "Gemini 3.5 Flash (High)"),
        "{args:?}"
    );
    let current = parse_agy_models_output(CURRENT_AGY_MODELS_OUTPUT);
    let args = agy_args("claude-sonnet-4-6", Some("high"), current);
    assert!(has_pair(&args, "--model", "claude-sonnet-4-6"), "{args:?}");
    assert!(!args.iter().any(|arg| arg == "--effort"), "{args:?}");
}

#[test]
fn a_parameter_level_reaches_agy_only_when_one_is_picked() {
    let current = parse_agy_models_output(CURRENT_AGY_MODELS_OUTPUT);
    let model = apply_agy_effort_metadata(
        find(&current, "claude-sonnet-4-6"),
        r#"{"command":{"name":"effort","data":{"adjustable":true,"available":["low","high"],"current":"low"}}}"#,
    );
    let args = agy_args(&model.model_id, Some("high"), vec![model.clone()]);
    assert!(has_pair(&args, "--effort", "high"), "{args:?}");
    let args = agy_args(&model.model_id, None, vec![model.clone()]);
    assert!(!args.iter().any(|arg| arg == "--effort"), "{args:?}");
    let args = agy_args(&model.model_id, Some("max"), vec![model.clone()]);
    assert!(args.iter().any(|arg| arg == "--effort"), "{args:?}");
    assert!(!args.iter().any(|arg| arg == "max"), "{args:?}");
}
