//! Replays the parts of the Codex run package that start nothing against the reference
//! (`parity/core/codex_run_pure.ts`): help-text capabilities, the sign-in texts and rules,
//! model lists and the model cache's choices, and launch preparation.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};
use ubume_core::clock::SystemClock;
use ubume_core::codex::codex_auth::{
    CodexAuthProbeResult, CodexAuthState, get_auth_state_label, get_auth_status_message,
    get_login_guidance, get_logout_guidance, get_run_gate_decision, infer_auth_state_from_probe,
    is_likely_auth_failure,
};
use ubume_core::codex::codex_capabilities::{CodexCliCapabilities, parse_codex_cli_capabilities};
use ubume_core::codex::codex_exec_args::BuildCodexExecArgsOptions;
use ubume_core::codex::codex_launch::{
    PrepareCodexExecLaunchDependencies, PrepareCodexExecLaunchOptions, prepare_codex_exec_launch,
};
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::env::{Env, Platform};
use ubume_core::executables::codex_executable::LaunchError;
use ubume_core::host::Host;
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapabilities, CodexModelCapabilityCache, DiscoverCodexModelCapabilitiesOptions,
    GetCodexModelCapabilitiesOptions, ModelListResponse, create_fallback_model_capabilities,
    find_model_capability, format_model_capabilities_list, get_preferred_model_from_capabilities,
    normalize_codex_model_list_responses,
};
use ubume_core::provider_runtime::types::ProviderImageAttachment;
use ubume_testkit::{Report, load_golden};

/// A value as JSON text would carry it, so whole numbers stored as floats compare equal.
fn canon<T: Serialize>(value: &T) -> Value {
    let value = serde_json::to_value(value).expect("serializable");
    serde_json::from_str(&ubume_json::stringify(&value)).expect("round trip")
}

fn host(platform: Platform, env: &[(String, String)]) -> Host {
    Host::new(
        platform,
        Env::from_pairs(platform, env.iter().cloned()),
        "/home/test",
        "/",
    )
}

#[test]
fn a_configured_level_changes_only_what_default_means() {
    let page = ModelListResponse {
        data: Some(json!([
            { "model": "all", "defaultReasoningEffort": "low",
              "supportedReasoningEfforts": ["low", "medium", "high"] },
            { "model": "two", "supportedReasoningEfforts": ["low", "medium"] },
            { "model": "says nothing" },
        ])),
        next_cursor: None,
    };
    let listed = normalize_codex_model_list_responses(&[page], 0.0, None).expect("three models");
    let defaults = |models: &CodexModelCapabilities| -> Vec<Option<String>> {
        let levels = models.models.iter();
        levels
            .map(|model| model.default_reasoning_level.clone())
            .collect()
    };
    let level = |name: &str| Some(name.to_string());
    assert_eq!(defaults(&listed), [level("low"), None, None]);

    let configured = listed.clone().with_configured_default("high");
    // A model that lacks the level runs with the nearest one, and an unknown one gets it as it is.
    assert_eq!(
        defaults(&configured),
        [level("high"), level("medium"), level("high")]
    );
    let mut restored = configured;
    for (model, before) in restored.models.iter_mut().zip(&listed.models) {
        model
            .default_reasoning_level
            .clone_from(&before.default_reasoning_level);
    }
    assert_eq!(restored, listed, "nothing else changed");
    assert_eq!(listed.clone().with_configured_default(""), listed);
}

// ─── Capabilities ────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct CapabilityCase {
    exec: String,
    top: String,
    resume: String,
    output: Value,
}

#[derive(Deserialize)]
struct CapabilityGolden {
    cases: Vec<CapabilityCase>,
}

#[test]
fn help_text_capabilities_match_the_reference() {
    let golden: CapabilityGolden = load_golden("core", "codex_run_capabilities.json");
    let mut report = Report::default();
    for case in &golden.cases {
        report.check(
            || format!("{:?} | {:?}", case.exec, case.resume),
            canon(&parse_codex_cli_capabilities(
                &case.exec,
                &case.top,
                &case.resume,
            )),
            canon(&case.output),
        );
    }
    report.finish("codex_run_capabilities");
}

// ─── Auth ────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Label {
    state: CodexAuthState,
    label: String,
}

#[derive(Deserialize)]
struct StatusMessage {
    result: CodexAuthProbeResult,
    output: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gate {
    state: CodexAuthState,
    warn_on_unknown: Option<bool>,
    output: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Infer {
    exit_code: Option<i64>,
    stdout: String,
    stderr: String,
    output: CodexAuthState,
}

#[derive(Deserialize)]
struct Failure {
    message: String,
    output: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthGolden {
    labels: Vec<Label>,
    login: String,
    logout: String,
    status_messages: Vec<StatusMessage>,
    gates: Vec<Gate>,
    infer: Vec<Infer>,
    failures: Vec<Failure>,
}

#[test]
fn sign_in_texts_and_rules_match_the_reference() {
    let golden: AuthGolden = load_golden("core", "codex_run_auth.json");
    let mut report = Report::default();
    for case in &golden.labels {
        report.check(
            || format!("label {:?}", case.state),
            get_auth_state_label(case.state).to_string(),
            case.label.clone(),
        );
    }
    report.check(
        || "login guidance".into(),
        get_login_guidance(),
        golden.login.clone(),
    );
    report.check(
        || "logout guidance".into(),
        get_logout_guidance(),
        golden.logout.clone(),
    );
    for case in &golden.status_messages {
        report.check(
            || format!("status message {:?}", case.result),
            get_auth_status_message(&case.result),
            case.output.clone(),
        );
    }
    for case in &golden.gates {
        let decision = get_run_gate_decision(case.state, case.warn_on_unknown);
        let mut got = json!({ "allowRun": decision.allow_run });
        if let Some(message) = decision.block_message {
            got["blockMessage"] = json!(message);
        }
        if let Some(message) = decision.warning_message {
            got["warningMessage"] = json!(message);
        }
        report.check(
            || format!("gate {:?} {:?}", case.state, case.warn_on_unknown),
            got,
            case.output.clone(),
        );
    }
    for case in &golden.infer {
        report.check(
            || {
                format!(
                    "infer {:?} {:?} {:?}",
                    case.exit_code, case.stdout, case.stderr
                )
            },
            infer_auth_state_from_probe(case.exit_code, &case.stdout, &case.stderr),
            case.output,
        );
    }
    for case in &golden.failures {
        report.check(
            || format!("auth failure {:?}", case.message),
            is_likely_auth_failure(&case.message),
            case.output,
        );
    }
    report.finish("codex_run_auth");
}

// ─── Models ──────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Lookup {
    name: String,
    found: Option<String>,
    preferred: String,
    list: String,
}

#[derive(Deserialize)]
struct NormalizeCase {
    responses: Vec<Value>,
    executable: Option<String>,
    output: Value,
    #[serde(default)]
    lookups: Vec<Lookup>,
}

#[derive(Deserialize)]
struct FallbackCase {
    error: Option<String>,
    output: Value,
}

#[derive(Deserialize)]
struct FallbackList {
    model: String,
    list: String,
    preferred: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheStepInput {
    now: f64,
    discover: String,
    #[serde(default)]
    force_refresh: Option<bool>,
    #[serde(default)]
    seed: Option<String>,
    #[serde(default)]
    include_hidden: Option<bool>,
    #[serde(default)]
    executable: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    resolve_fails: Option<bool>,
}

#[derive(Deserialize)]
struct CacheStep {
    step: CacheStepInput,
    discovered: bool,
    verified: bool,
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsGolden {
    normalize: Vec<NormalizeCase>,
    fallbacks: Vec<FallbackCase>,
    fallback_lists: Vec<FallbackList>,
    errored_list: String,
    empty_list: String,
    cache: Vec<CacheStep>,
}

/// A `model/list` page as discovery reads it.
fn page(value: &Value) -> ModelListResponse {
    let record = value.as_object();
    let field = |name: &str| record.and_then(|record| record.get(name)).cloned();
    ModelListResponse {
        data: field("data"),
        next_cursor: field("nextCursor"),
    }
}

fn one_model(id: &str, discovered_at: f64, executable: Option<&str>) -> CodexModelCapabilities {
    normalize_codex_model_list_responses(
        &[page(&json!({
            "data": [{ "id": id, "model": id, "displayName": id.to_uppercase(), "supportedReasoningEfforts": ["low"] }],
        }))],
        discovered_at,
        executable,
    )
    .expect("one usable model")
}

#[test]
fn model_lists_match_the_reference() {
    let golden: ModelsGolden = load_golden("core", "codex_run_models.json");
    let mut report = Report::default();
    for case in &golden.normalize {
        let pages: Vec<ModelListResponse> = case.responses.iter().map(page).collect();
        let result =
            normalize_codex_model_list_responses(&pages, 123.0, case.executable.as_deref());
        let got = match &result {
            Ok(capabilities) => json!({ "ok": canon(capabilities) }),
            Err(message) => json!({ "error": message }),
        };
        report.check(
            || format!("normalize {:?}", case.responses),
            got,
            canon(&case.output),
        );
        let Ok(capabilities) = result else { continue };
        for lookup in &case.lookups {
            report.check(
                || format!("find {:?} in {:?}", lookup.name, case.responses),
                find_model_capability(Some(&capabilities), &lookup.name)
                    .map(|found| found.id.clone()),
                lookup.found.clone(),
            );
            report.check(
                || format!("preferred {:?}", lookup.name),
                get_preferred_model_from_capabilities(&capabilities, &lookup.name),
                lookup.preferred.clone(),
            );
            report.check(
                || format!("list for {:?}", lookup.name),
                format_model_capabilities_list(&capabilities, &lookup.name),
                lookup.list.clone(),
            );
        }
    }
    for case in &golden.fallbacks {
        let executable = case.error.as_ref().map(|_| "codex.cmd");
        report.check(
            || format!("fallback {:?}", case.error),
            canon(&create_fallback_model_capabilities(
                case.error.as_deref(),
                456.0,
                executable,
            )),
            canon(&case.output),
        );
    }
    let fallback = create_fallback_model_capabilities(None, 1.0, None);
    for case in &golden.fallback_lists {
        report.check(
            || format!("fallback list {}", case.model),
            format_model_capabilities_list(&fallback, &case.model),
            case.list.clone(),
        );
        report.check(
            || format!("fallback preferred {}", case.model),
            get_preferred_model_from_capabilities(&fallback, &case.model),
            case.preferred.clone(),
        );
    }
    report.check(
        || "errored list".into(),
        format_model_capabilities_list(
            &create_fallback_model_capabilities(Some("app-server exited"), 1.0, None),
            "gpt-5.4",
        ),
        golden.errored_list.clone(),
    );
    let mut empty = create_fallback_model_capabilities(None, 1.0, None);
    empty.models.clear();
    empty.status = ubume_core::models::codex_model_capabilities::ModelCapabilityStatus::Ready;
    report.check(
        || "empty list".into(),
        format_model_capabilities_list(&empty, "gpt-5.4"),
        golden.empty_list.clone(),
    );

    // The cache's choices, step by step, with replaced discovery.
    let cache = CodexModelCapabilityCache::new();
    let calls = AtomicUsize::new(0);
    let seeded = one_model("seeded", 5.0, None);
    let host = host(Platform::Linux, &[]);
    for case in &golden.cache {
        let step = &case.step;
        let before = calls.load(Ordering::SeqCst);
        let live = |options: &DiscoverCodexModelCapabilitiesOptions| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(one_model(
                &format!("model-{call}"),
                options.now.unwrap_or(0.0),
                Some("codex"),
            ))
        };
        let failing = |_: &DiscoverCodexModelCapabilitiesOptions| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Err(format!("discovery {call} failed"))
        };
        let seed_choice = step.seed.clone();
        let seed = || (seed_choice.as_deref() == Some("seeded")).then(|| seeded.clone());
        let resolve = |_: Option<&str>| Err("Codex executable not found".to_string());
        let persist = |_: &CodexModelCapabilities| {};
        let result = cache.get(
            &GetCodexModelCapabilitiesOptions {
                cwd: Some(step.cwd.clone().unwrap_or_else(|| "/work".to_string())),
                executable: if step.resolve_fails == Some(true) {
                    None
                } else {
                    Some(
                        step.executable
                            .clone()
                            .unwrap_or_else(|| "codex".to_string()),
                    )
                },
                include_hidden: step.include_hidden,
                force_refresh: step.force_refresh,
                ttl_ms: Some(1000.0),
                now: Some(step.now),
                resolve_executable: Some(&resolve),
                discover: Some(if step.discover == "live" {
                    &live
                } else {
                    &failing
                }),
                seed: Some(&seed),
                persist: Some(&persist),
                ..GetCodexModelCapabilitiesOptions::default()
            },
            &host,
            &SystemClock,
        );
        let what = format!("cache step at {}", step.now);
        report.check(
            || format!("{what}: discovered"),
            calls.load(Ordering::SeqCst) > before,
            case.discovered,
        );
        report.check(
            || format!("{what}: verified"),
            result.verified,
            case.verified,
        );
        report.check(
            || format!("{what}: result"),
            canon(&result.capabilities),
            canon(&case.result),
        );
    }
    report.finish("codex_run_models");
}

// ─── Launch ──────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ModuleCase {
    url: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchOptions {
    cwd: String,
    structured_output: Option<bool>,
    probe_capabilities: Option<bool>,
    native_session_id: Option<String>,
    codex_command_path: Option<String>,
    image_attachments: Option<Vec<ProviderImageAttachment>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resolved {
    configured_path: Option<String>,
    cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchCase {
    runtime: ResolvedRuntimeConfig,
    options: LaunchOptions,
    capability_index: usize,
    probe: String,
    resolve: String,
    module_url: String,
    env: serde_json::Map<String, Value>,
    output: Value,
    diagnostics: Vec<String>,
    probes: usize,
    resolved: Vec<Resolved>,
}

#[derive(Deserialize)]
struct LaunchGolden {
    modules: Vec<ModuleCase>,
    capabilities: Vec<CodexCliCapabilities>,
    cases: Vec<LaunchCase>,
}

fn launch_value(
    result: &Result<ubume_core::codex::codex_launch::CodexExecLaunch, LaunchError>,
) -> Value {
    let launch = match result {
        Ok(launch) => launch,
        Err(error) => return json!({ "thrown": { "code": error.code, "message": error.message } }),
    };
    let mut value = match &launch.args {
        Ok(args) => json!({ "ok": true, "args": args.args, "strategy": args.strategy.id() }),
        Err(message) => json!({ "ok": false, "strategy": "fail", "error": message }),
    };
    let mut context = serde_json::Map::new();
    for (key, field) in [
        ("launchKind", &launch.launch_context.launch_kind),
        ("packageRoot", &launch.launch_context.package_root),
        ("launcherScript", &launch.launch_context.launcher_script),
    ] {
        if let Some(field) = field {
            context.insert(key.into(), json!(field));
        }
    }
    value["executable"] = json!(launch.executable);
    value["capabilities"] = canon(&launch.capabilities);
    value["responsibleModulePath"] = json!(launch.responsible_module_path);
    value["responsibleModuleKind"] = json!(launch.responsible_module_kind.id());
    value["launchContext"] = Value::Object(context);
    value
}

#[test]
fn launch_preparation_matches_the_reference() {
    let golden: LaunchGolden = load_golden("core", "codex_run_launch.json");
    let mut report = Report::default();
    let runtime = golden.cases[0].runtime.clone();
    let darwin = host(Platform::Darwin, &[]);
    for case in &golden.modules {
        let resolve = |_: Option<&str>, _: &str| Ok("codex".to_string());
        let deps = PrepareCodexExecLaunchDependencies {
            resolve_executable: Some(&resolve),
            ..PrepareCodexExecLaunchDependencies::default()
        };
        let result = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: BuildCodexExecArgsOptions {
                    runtime: &runtime,
                    cwd: "/repo",
                    process_cwd: "/",
                    flavor: ubume_core::path::Flavor::Posix,
                    structured_output: None,
                    image_attachments: None,
                    native_session_id: None,
                    run_intent: None,
                },
                probe_capabilities: None,
                codex_command_path: None,
            },
            &case.url,
            &deps,
            &darwin,
        );
        let got = match result {
            Ok(launch) => json!({
                "path": launch.responsible_module_path,
                "kind": launch.responsible_module_kind.id(),
            }),
            Err(error) => json!({ "error": { "code": error.code, "message": error.message } }),
        };
        let want = match &case.error {
            Some(error) => json!({ "error": error }),
            None => json!({ "path": case.path, "kind": case.kind }),
        };
        report.check(|| format!("module {:?}", case.url), got, want);
    }

    for case in &golden.cases {
        let env: Vec<(String, String)> = case
            .env
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_string()))
            .collect();
        let host = host(Platform::Darwin, &env);
        let diagnostics = Mutex::new(Vec::new());
        let probes = AtomicUsize::new(0);
        let resolved = Mutex::new(Vec::new());
        let capabilities = golden.capabilities[case.capability_index].clone();
        let resolve = |configured: Option<&str>, cwd: &str| {
            resolved
                .lock()
                .unwrap()
                .push((configured.map(str::to_string), cwd.to_string()));
            if case.resolve == "fails" {
                Err(LaunchError {
                    code: Some("ENOENT".into()),
                    message: "spawn codex ENOENT".into(),
                })
            } else {
                Ok("C:/tools/codex.cmd".to_string())
            }
        };
        let probe = |_: &str| {
            probes.fetch_add(1, Ordering::SeqCst);
            if case.probe == "fails" {
                Err(LaunchError {
                    code: None,
                    message: "help probe failed".into(),
                })
            } else {
                Ok(capabilities.clone())
            }
        };
        let logger = |message: &str| diagnostics.lock().unwrap().push(message.to_string());
        let deps = PrepareCodexExecLaunchDependencies {
            resolve_executable: Some(&resolve),
            get_capabilities: Some(&probe),
            diagnostics_logger: Some(&logger),
        };
        let options = &case.options;
        let result = prepare_codex_exec_launch(
            &PrepareCodexExecLaunchOptions {
                exec: BuildCodexExecArgsOptions {
                    runtime: &case.runtime,
                    cwd: &options.cwd,
                    process_cwd: "/",
                    flavor: ubume_core::path::Flavor::Posix,
                    structured_output: options.structured_output,
                    image_attachments: options.image_attachments.as_deref(),
                    native_session_id: options.native_session_id.as_deref(),
                    run_intent: None,
                },
                probe_capabilities: options.probe_capabilities,
                codex_command_path: options.codex_command_path.as_deref(),
            },
            &case.module_url,
            &deps,
            &host,
        );
        let what = format!(
            "launch {:?} {:?}",
            case.module_url,
            serde_json::to_string(&case.options.cwd)
        );
        report.check(
            || format!("{what}: result"),
            launch_value(&result),
            canon(&case.output),
        );
        report.check(
            || format!("{what}: diagnostics"),
            diagnostics.into_inner().unwrap(),
            case.diagnostics.clone(),
        );
        report.check(
            || format!("{what}: probes"),
            probes.load(Ordering::SeqCst),
            case.probes,
        );
        report.check(
            || format!("{what}: resolution"),
            resolved.into_inner().unwrap(),
            case.resolved
                .iter()
                .map(|request| (request.configured_path.clone(), request.cwd.clone()))
                .collect::<Vec<_>>(),
        );
    }
    report.finish("codex_run_launch");
}
