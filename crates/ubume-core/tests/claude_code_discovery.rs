//! Claude Code capability discovery against the reference: goldens from
//! `parity/core/claude_code_discovery.ts`. Each scenario scripts the command runner, writes
//! settings and package metadata files, and sets environment variables; the reference's own
//! discovery tests (`claudeCodeDiscovery.test.ts`) are the first scenarios, under their names.
//! Every comparison is of the whole result, field order included.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use ubume_core::cancel::CancelToken;
use ubume_core::clock::ManualClock;
use ubume_core::env::{Env, Platform};
use ubume_core::executables::executable_resolver::{
    default_run_command, reset_claude_executable_cache_for_tests,
};
use ubume_core::host::Host;
use ubume_core::models::reasoning_control::ReasoningTool;
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use ubume_core::provider_runtime::claude_code_control::CLAUDE_CONTROL_ARGS;
use ubume_core::provider_runtime::claude_code_discovery::{
    ClaudeCodeCapabilityDiscovery, ClaudeCodeModel, ClaudeCodeModelSource,
    DiscoverClaudeCodeOptions, claude_code_models_to_provider_models,
    claude_help_supports_host_approvals, discover_claude_code_capabilities,
    discover_models_from_claude_package_metadata, find_claude_model,
    get_claude_model_default_effort, model_supports_claude_effort, parse_claude_auth_status,
    parse_claude_effort_levels_from_help, parse_claude_permission_modes_from_help,
};
use ubume_core::provider_runtime::models::{
    anthropic_fallback_models, get_known_claude_code_effort,
};
use ubume_core::provider_runtime::types::{ProviderModel, ReasoningControl};
use ubume_json::{Tri, Value, json};
use ubume_testkit::{FakeExecutable, IsolatedEnv, Report, load_golden};

/// The executable cache is process-wide; discoveries in one test binary take turns.
static RESOLVER: Mutex<()> = Mutex::new(());

fn resolver_lock() -> MutexGuard<'static, ()> {
    RESOLVER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

/// JSON text with numbers as doubles: equal only when values and field order are.
fn text(value: &Value) -> String {
    ubume_json::stringify(&numbers_as_doubles(value))
}

/// Every object's fields in name order, for records whose field order belongs to a shared type.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        Value::Object(record) => {
            let mut fields: Vec<(&String, &Value)> = record.iter().collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| (key.clone(), sorted(value)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

/// A command result from the reference's JSON shape.
pub fn command_result(value: &Value) -> CommandResult {
    let mut result = CommandResult::completed();
    if let Some(status) = value["status"].as_str() {
        result.status = CommandStatus::from_id(status).expect("a known status");
    }
    result.exit_code = value["exitCode"].as_i64();
    result.signal = value["signal"].as_str().map(str::to_string);
    result.stdout = value["stdout"].as_str().unwrap_or_default().to_string();
    result.stderr = value["stderr"].as_str().unwrap_or_default().to_string();
    result.user_message = value["userMessage"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    result.duration_ms = value["durationMs"].as_f64().unwrap_or(0.0);
    result
}

/// The answer the scenario's rules give a call: the first rule whose executable and leading
/// arguments match; `where.exe` only matches a rule that names it.
fn answer(scenario: &Value, executable: &str, args: &[String]) -> CommandResult {
    let rule = scenario["rules"].as_array().unwrap().iter().find(|rule| {
        match rule["exe"].as_str() {
            Some(exe) if exe != executable => return false,
            None if executable == "where.exe" => return false,
            _ => {}
        }
        rule["args"]
            .as_array()
            .map(|wanted| {
                wanted
                    .iter()
                    .enumerate()
                    .all(|(index, arg)| args.get(index).map(String::as_str) == arg.as_str())
            })
            .unwrap_or(true)
    });
    command_result(rule.map_or(&scenario["fallback"], |rule| &rule["result"]))
}

struct Sandbox {
    _temp: tempfile::TempDir,
    root: String,
}

impl Sandbox {
    fn new() -> Sandbox {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().display().to_string();
        for dir in ["home", "project", "work"] {
            std::fs::create_dir_all(Path::new(&root).join(dir)).unwrap();
        }
        Sandbox { _temp: temp, root }
    }

    fn path(&self, parts: &[&str]) -> String {
        let mut path = std::path::PathBuf::from(&self.root);
        for part in parts {
            path.push(part);
        }
        path.display().to_string()
    }

    fn fill(&self, text: &str) -> String {
        text.replace("<root>", &self.root)
    }

    fn mask(&self, value: &Value) -> Value {
        ubume_json::parse(&ubume_json::stringify(value).replace(&self.root, "<root>")).unwrap()
    }
}

fn write(path: &str, text: &str) {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

struct Outcome {
    calls: Value,
    output: Value,
    error: Value,
    provider_models: Value,
    lookups: Value,
}

#[cfg(unix)]
fn run(scenario: &Value, now: f64) -> Outcome {
    let _guard = resolver_lock();
    reset_claude_executable_cache_for_tests();
    let sandbox = Sandbox::new();
    let mut env = Env::new(Platform::current());
    env.set("HOME", &sandbox.path(&["home"]));
    env.set("USERPROFILE", &sandbox.path(&["home"]));
    env.set("CLAUDE_CONFIG_DIR", &sandbox.path(&["claude"]));
    env.set("PATH", "/usr/bin:/bin");
    env.set("TMPDIR", &sandbox.path(&["tmp"]));
    if let Some(vars) = scenario["env"].as_object() {
        for (key, value) in vars {
            env.set(key, &sandbox.fill(value.as_str().unwrap()));
        }
    }

    let settings_path = match &scenario["settings"] {
        Value::Null if scenario.as_object().unwrap().contains_key("settings") => Tri::Null,
        Value::String(text) => {
            let path = sandbox.path(&["work", "settings.json"]);
            write(&path, text);
            Tri::Value(path)
        }
        _ => {
            let layers = &scenario["layers"];
            if let Some(text) = layers["user"].as_str() {
                write(&sandbox.path(&["claude", "settings.json"]), text);
            }
            if let Some(text) = layers["project"].as_str() {
                write(
                    &sandbox.path(&["project", ".claude", "settings.json"]),
                    text,
                );
            }
            if let Some(text) = layers["local"].as_str() {
                write(
                    &sandbox.path(&["project", ".claude", "settings.local.json"]),
                    text,
                );
            }
            Tri::Absent
        }
    };
    let metadata_paths = match scenario["metadata"].as_array() {
        Some(files) => Some(
            files
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    let path = sandbox.path(&["work", &format!("metadata-{index}.bin")]);
                    if let Some(text) = text.as_str() {
                        write(&path, text);
                    }
                    path
                })
                .collect::<Vec<_>>(),
        ),
        None => {
            let bin = sandbox.path(&["work", "bin"]);
            let package = sandbox.path(&["work", "lib", "node_modules", "claude-code"]);
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::create_dir_all(Path::new(&package).join("bin")).unwrap();
            let files = &scenario["pathFiles"];
            if let Some(text) = files["claude"].as_str() {
                let target = Path::new(&package).join("bin").join("claude.js");
                std::fs::write(&target, text).unwrap();
                std::os::unix::fs::symlink(&target, Path::new(&bin).join("claude")).unwrap();
            }
            if let Some(text) = files["packageJson"].as_str() {
                std::fs::write(Path::new(&package).join("package.json"), text).unwrap();
            }
            env.set(
                "PATH",
                &format!("{}::{bin}", sandbox.path(&["work", "empty"])),
            );
            None
        }
    };
    let host = Host::new(
        Platform::current(),
        env,
        &sandbox.path(&["home"]),
        &sandbox.path(&["project"]),
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let runner = move |spec: CommandSpec| -> Result<CommandResult, String> {
        recorded.lock().unwrap().push(json!({
            "executable": spec.executable,
            "args": spec.args,
            "cwd": spec.cwd,
            "timeoutMs": spec.timeout_ms,
        }));
        Ok(answer(scenario, &spec.executable, &spec.args))
    };
    let options = DiscoverClaudeCodeOptions {
        cwd: sandbox.path(&["project"]),
        run_command: Some(&runner),
        configured_path: scenario["configuredPath"]
            .as_str()
            .map(|path| sandbox.fill(path)),
        settings_path,
        timeout_ms: scenario["timeoutMs"].as_f64(),
        metadata_paths,
        managed_settings_path: Some(sandbox.path(&["managed", "managed-settings.json"])),
    };
    let clock = ManualClock::new(now);
    let result = discover_claude_code_capabilities(&options, &host, &clock);
    let (output, error, provider_models, lookups) = match &result {
        Ok(discovery) => {
            let models = claude_code_models_to_provider_models(&discovery.models);
            let mut ids: Vec<String> = [
                "opus",
                "sonnet",
                "haiku",
                "fable",
                "OPUS",
                "claude-opus-4-6",
                "claude-opus-5-5",
                "custom-model",
                "missing",
            ]
            .iter()
            .map(|id| (*id).to_string())
            .collect();
            for model in &models {
                for id in [Some(&model.model_id), model.canonical_id.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
            }
            let lookups: Vec<Value> = ids
                .iter()
                .map(|id| {
                    let found = find_claude_model(id, &models).map(|model| model.model_id.clone());
                    let supports: Vec<bool> =
                        ["low", "medium", "high", "xhigh", "max", "ultra", ""]
                            .iter()
                            .map(|effort| model_supports_claude_effort(id, Some(effort), &models))
                            .collect();
                    json!({
                        "id": id,
                        "found": found,
                        "defaultEffort": get_claude_model_default_effort(id, &models),
                        "supports": supports,
                    })
                })
                .collect();
            (
                serde_json::to_value(discovery).unwrap(),
                Value::Null,
                serde_json::to_value(&models).unwrap(),
                Value::Array(lookups),
            )
        }
        Err(error) => (
            Value::Null,
            Value::String(error.clone()),
            json!([]),
            json!([]),
        ),
    };
    let calls = Value::Array(calls.lock().unwrap().clone());
    Outcome {
        calls: sandbox.mask(&calls),
        output: sandbox.mask(&output),
        error: sandbox.mask(&error),
        provider_models: sandbox.mask(&provider_models),
        lookups,
    }
}

/// The arguments of the one call that asks for the models.
fn discovery_args() -> Vec<&'static str> {
    [&CLAUDE_CONTROL_ARGS[..], &["--setting-sources", "user"]].concat()
}

#[cfg(unix)]
#[test]
fn discovery_matches_the_reference_goldens() {
    let golden: Value = load_golden("core", "claude_code_discovery.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();
    for case in golden["runs"].as_array().unwrap() {
        let name = case["scenario"]["name"].as_str().unwrap().to_string();
        let outcome = run(&case["scenario"], now);
        // Ubume also asks a signed-in Claude Code with stream-json input for its models
        // (`initialize`). The reference never does, and no scripted runner answers it, so
        // that one call is left out; every result is compared as before.
        let calls: Vec<Value> = outcome
            .calls
            .as_array()
            .unwrap()
            .iter()
            .filter(|call| call["args"] != json!(discovery_args()))
            .cloned()
            .collect();
        report.check(
            || format!("{name}: calls"),
            text(&Value::Array(calls)),
            text(&case["calls"]),
        );
        report.check(
            || format!("{name}: discovery"),
            text(&sorted(&outcome.output)),
            text(&sorted(&case["output"])),
        );
        report.check(
            || format!("{name}: error"),
            outcome.error,
            case["error"].clone(),
        );
        report.check(
            || format!("{name}: provider models"),
            text(&sorted(&outcome.provider_models)),
            text(&sorted(&case["providerModels"])),
        );
        report.check(
            || format!("{name}: lookups"),
            text(&outcome.lookups),
            text(&case["lookups"]),
        );
    }
    for case in golden["auths"].as_array().unwrap() {
        let input = case["text"].as_str().unwrap();
        let got = parse_claude_auth_status(input)
            .map_or(Value::Null, |auth| serde_json::to_value(auth).unwrap());
        report.check(|| format!("auth {input:?}"), got, case["result"].clone());
    }
    for (index, case) in golden["helps"].as_array().unwrap().iter().enumerate() {
        let input = case["text"].as_str().unwrap();
        report.check(
            || format!("help {index} effort: {input:?}"),
            json!(parse_claude_effort_levels_from_help(input)),
            case["effort"].clone(),
        );
        report.check(
            || format!("help {index} modes: {input:?}"),
            json!(parse_claude_permission_modes_from_help(input)),
            case["modes"].clone(),
        );
        report.check(
            || format!("help {index} host approvals: {input:?}"),
            json!(claude_help_supports_host_approvals(input)),
            case["host"].clone(),
        );
    }
    report.finish("claude_code_discovery");
}

// ── The reference's direct tests ─────────────────────────────────────────────────────────

#[test]
fn auth_status_keeps_only_known_fields() {
    let auth = parse_claude_auth_status(
        r#"{"loggedIn":true,"authMethod":"firstParty","apiProvider":"anthropic","subscriptionType":"pro","extraField":"ignored"}"#,
    )
    .unwrap();
    assert!(auth.logged_in);
    assert_eq!(auth.auth_method.as_deref(), Some("firstParty"));
    assert_eq!(auth.api_provider.as_deref(), Some("anthropic"));
    assert_eq!(auth.subscription_type.as_deref(), Some("pro"));
    let auth = parse_claude_auth_status(r#"{"loggedIn":false,"extraField":123}"#).unwrap();
    assert!(!auth.logged_in);
    assert_eq!(auth.auth_method, None);
    for text in [
        "{bad json",
        "plain string",
        "\"valid json string but not object\"",
        "42",
        "[]",
        "null",
    ] {
        assert_eq!(parse_claude_auth_status(text), None, "{text}");
    }
}

#[test]
fn effort_help_lists_the_valid_values() {
    let help =
        "Usage: claude [options]\n  --effort <level>  Effort level (low, medium, high, xhigh, max)";
    assert_eq!(
        parse_claude_effort_levels_from_help(help),
        Some(
            ["low", "medium", "high", "xhigh", "max"]
                .iter()
                .map(|level| (*level).to_string())
                .collect()
        )
    );
    assert_eq!(
        parse_claude_effort_levels_from_help("Usage: claude [options]"),
        None
    );
    let wrapped = "  --effort <level>                      Effort level for the current session\n                                        (low, medium, high, xhigh, max)\n  --output-format <format>              Output (text, json, stream-json)";
    assert_eq!(
        parse_claude_effort_levels_from_help(wrapped).map(|levels| levels.len()),
        Some(5)
    );
    assert_eq!(
        parse_claude_effort_levels_from_help(&wrapped.replace('\n', "\r\n"))
            .map(|levels| levels.len()),
        Some(5)
    );
    assert_eq!(
        parse_claude_effort_levels_from_help(
            "  --effort <level> Set effort\n  --format <value> (text, json)"
        ),
        None
    );
}

#[test]
fn an_empty_model_list_maps_to_no_provider_models() {
    assert!(claude_code_models_to_provider_models(&[]).is_empty());
}

#[test]
fn the_fallback_models_are_short_aliases_without_versions_or_invented_effort() {
    let aliases = ["fable", "opus", "sonnet", "haiku"];
    let fallback = anthropic_fallback_models();
    assert_eq!(fallback[0].model_id, "fable");
    assert_eq!(fallback[0].family.as_deref(), Some("fable"));
    for model in &fallback {
        assert!(
            !model
                .label
                .chars()
                .zip(model.label.chars().skip(1))
                .any(|(a, b)| a.is_ascii_digit() && b == '.'),
            "{}",
            model.label
        );
        assert!(aliases.contains(&model.model_id.as_str()));
        assert!(
            model
                .canonical_id
                .as_deref()
                .is_none_or(|id| aliases.contains(&id))
        );
        assert_eq!(model.supported_reasoning_levels, None);
        assert_eq!(model.default_reasoning_level, None);
        assert_eq!(model.effort_verified, Some(false));
    }
}

#[test]
fn known_effort_never_extends_to_unknown_versions() {
    assert_eq!(get_known_claude_code_effort("claude-opus-55-1"), None);
    assert_eq!(
        get_known_claude_code_effort("us.anthropic.claude-opus-4-6-v1:0").map(|known| known.levels),
        Some(
            ["low", "medium", "high", "max"]
                .iter()
                .map(|level| (*level).to_string())
                .collect()
        )
    );
    assert_eq!(
        get_known_claude_code_effort("claude-haiku-4-5-20251001").map(|known| known.levels.len()),
        Some(0)
    );
}

#[test]
fn package_metadata_prefers_major_only_ids_over_older_versions() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("claude-binary-strings.txt");
    std::fs::write(
        &path,
        "claude-opus-4-8\nclaude-sonnet-4-6\nclaude-sonnet-5\nclaude-haiku-4-5-20251001",
    )
    .unwrap();
    let host = Host::new(Platform::current(), Env::new(Platform::current()), "/", "/");
    let found = discover_models_from_claude_package_metadata(
        "claude",
        Some(&[path.display().to_string()]),
        &host,
    )
    .expect("package metadata is found");
    let sonnet = found
        .models
        .iter()
        .find(|model| model.family == "sonnet")
        .unwrap();
    assert_eq!(
        (
            sonnet.canonical_id.as_str(),
            sonnet.version.as_deref(),
            sonnet.label.as_str()
        ),
        ("claude-sonnet-5", Some("5"), "Claude Sonnet 5")
    );
    let canonical = |family: &str| {
        found
            .models
            .iter()
            .find(|model| model.family == family)
            .map(|model| model.canonical_id.clone())
    };
    assert_eq!(canonical("opus").as_deref(), Some("claude-opus-4-8"));
    assert_eq!(canonical("haiku").as_deref(), Some("claude-haiku-4-5"));
}

fn claude_model(value: &str, source: ClaudeCodeModelSource, levels: &[&str]) -> ClaudeCodeModel {
    ClaudeCodeModel {
        label: String::new(),
        family: "sonnet".to_string(),
        value: value.to_string(),
        canonical_id: value.to_string(),
        source,
        version: None,
        is_fallback: source == ClaudeCodeModelSource::Fallback,
        discovery_kind: None,
        effort_levels: levels.iter().map(|level| (*level).to_string()).collect(),
        default_effort: "medium".to_string(),
        effort_source: source,
        effort_verified: false,
        description: None,
        reasoning_control: None,
        is_default: false,
    }
}

fn provider_models(value: Value) -> Vec<ProviderModel> {
    serde_json::from_value(value).unwrap()
}

#[test]
fn provider_models_carry_effort_levels_and_the_verified_flag() {
    let mut model = claude_model(
        "claude-custom-sonnet-1",
        ClaudeCodeModelSource::ClaudeCode,
        &["low", "medium", "high"],
    );
    model.label = "Custom Claude Model".to_string();
    model.canonical_id = "canonical-sonnet".to_string();
    model.effort_verified = true;
    model.description = Some("A very nice custom model".to_string());
    let mapped = claude_code_models_to_provider_models(&[model]);
    assert_eq!(mapped.len(), 1);
    let first = &mapped[0];
    assert_eq!(first.id, "claude-custom-sonnet-1");
    assert_eq!(first.model_id, "claude-custom-sonnet-1");
    assert_eq!(first.label, "Custom Claude Model");
    assert_eq!(
        first.description.as_deref(),
        Some("A very nice custom model")
    );
    assert_eq!(first.default_reasoning_level.as_deref(), Some("medium"));
    let ids: Vec<&str> = first
        .supported_reasoning_levels
        .as_ref()
        .unwrap()
        .iter()
        .map(|level| level.id.as_str())
        .collect();
    assert_eq!(ids, ["low", "medium", "high"]);
    assert_eq!(first.source.map(|source| source.id()), Some("claude-code"));
    assert_eq!(first.canonical_id.as_deref(), Some("canonical-sonnet"));
    assert_eq!(first.family.as_deref(), Some("sonnet"));
    assert_eq!(
        first.effort_source.map(|source| source.id()),
        Some("claude-code")
    );
    assert_eq!(first.effort_verified, Some(true));
}

#[test]
fn provider_model_descriptions_name_the_source() {
    let mut fallback = claude_model(
        "claude-3-5-sonnet-fallback",
        ClaudeCodeModelSource::Fallback,
        &["medium"],
    );
    fallback.label = "Sonnet Fallback".to_string();
    let mut settings = claude_model(
        "claude-3-5-sonnet-settings",
        ClaudeCodeModelSource::Settings,
        &["medium"],
    );
    settings.label = "Sonnet Settings".to_string();
    let mapped = claude_code_models_to_provider_models(&[fallback, settings]);
    assert!(
        mapped[0]
            .description
            .as_deref()
            .unwrap()
            .contains("Fallback defaults; effort metadata unverified")
    );
    assert!(
        mapped[1]
            .description
            .as_deref()
            .unwrap()
            .contains("From Claude settings")
    );
}

#[test]
fn the_default_effort_matches_by_model_id_family_and_canonical_id() {
    let models = provider_models(json!([{
        "id": "claude-opus-model",
        "modelId": "claude-opus-model",
        "label": "Opus Model",
        "defaultReasoningLevel": "high",
        "supportedReasoningLevels": [],
        "canonicalId": "canonical-opus",
        "family": "opus",
    }]));
    assert_eq!(
        get_claude_model_default_effort("claude-opus-model", &models),
        "high"
    );
    assert_eq!(get_claude_model_default_effort("opus", &models), "high");
    assert_eq!(
        get_claude_model_default_effort("canonical-opus", &models),
        "high"
    );
    assert_eq!(
        get_claude_model_default_effort("nonexistent", &models),
        "medium"
    );
}

#[test]
fn effort_support_checks_the_listed_levels() {
    let models = provider_models(json!([{
        "id": "sonnet-model",
        "modelId": "sonnet-model",
        "label": "Sonnet Model",
        "defaultReasoningLevel": "medium",
        "supportedReasoningLevels": [
            {"id": "low", "label": "Low"},
            {"id": "medium", "label": "Medium"},
        ],
        "canonicalId": "canonical-sonnet",
        "family": "sonnet",
    }]));
    assert!(model_supports_claude_effort(
        "sonnet-model",
        Some("low"),
        &models
    ));
    assert!(model_supports_claude_effort(
        "sonnet-model",
        Some("medium"),
        &models
    ));
    assert!(!model_supports_claude_effort(
        "sonnet-model",
        Some("high"),
        &models
    ));
    assert!(!model_supports_claude_effort("sonnet-model", None, &models));
    assert!(!model_supports_claude_effort(
        "nonexistent-model",
        Some("low"),
        &models
    ));
}

const WRAPPED_EFFORT_HELP: &str = "  --effort <level>                      Effort level for the current session\n                                        (low, medium, high, xhigh, max)\n  --output-format <format>              Output (text, json, stream-json)";

/// The reference's `effortDiscovery(rawModels)`: signed in, the wrapped effort help, the given
/// model list, no settings and no package metadata.
fn effort_discovery(raw_models: &Value) -> Vec<ProviderModel> {
    let _guard = resolver_lock();
    reset_claude_executable_cache_for_tests();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().display().to_string();
    let mut env = Env::new(Platform::current());
    env.set("HOME", &format!("{root}/home"));
    env.set("PATH", &format!("{root}/empty"));
    let host = Host::new(Platform::current(), env, &format!("{root}/home"), &root);
    let models = ubume_json::stringify(raw_models);
    let run = move |spec: CommandSpec| -> Result<CommandResult, String> {
        let mut result = CommandResult::completed();
        match spec
            .args
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            ["auth", ..] => result.stdout = r#"{"loggedIn":true,"apiProvider":"anthropic"}"#.into(),
            ["--help", ..] => result.stdout = WRAPPED_EFFORT_HELP.into(),
            ["model", "list", ..] => result.stdout = models.clone(),
            _ => {
                result.status = CommandStatus::Failed;
                result.exit_code = Some(1);
            }
        }
        Ok(result)
    };
    let discovery = discover_claude_code_capabilities(
        &DiscoverClaudeCodeOptions {
            cwd: root.clone(),
            run_command: Some(&run),
            configured_path: None,
            settings_path: Tri::Null,
            timeout_ms: None,
            metadata_paths: Some(Vec::new()),
            managed_settings_path: Some(format!("{root}/managed.json")),
        },
        &host,
        &ManualClock::new(0.0),
    )
    .unwrap();
    claude_code_models_to_provider_models(&discovery.models)
}

#[test]
fn claude_discovery_exposes_exact_supported_efforts() {
    use ubume_core::provider_runtime::models::provider_models_to_codex_capabilities;
    for (id, xhigh) in [
        ("claude-fable-5", true),
        ("claude-fable-5-1", true),
        ("claude-opus-4-7", true),
        ("claude-opus-4-8", true),
        ("claude-opus-5", true),
        ("claude-opus-5-5", true),
        ("claude-sonnet-5", true),
        ("claude-sonnet-5-5", true),
        ("claude-haiku-5-5", true),
        ("claude-opus-4-6", false),
        ("claude-sonnet-4-6", false),
    ] {
        let model = effort_discovery(&json!([id])).remove(0);
        let mut wanted = vec!["low", "medium", "high"];
        if xhigh {
            wanted.push("xhigh");
        }
        wanted.push("max");
        let levels: Vec<&str> = model
            .supported_reasoning_levels
            .as_ref()
            .unwrap()
            .iter()
            .map(|level| level.id.as_str())
            .collect();
        assert_eq!(levels, wanted, "{id}");
        assert_eq!(
            serde_json::to_value(&model.reasoning_control).unwrap()["kind"],
            "levels",
            "{id}"
        );
        assert_eq!(model.effort_verified, Some(true), "{id}");
        // The reference then asks Codex's reasoning normaliser, which the codex-run package
        // ports; the capability list it reads offers the same levels.
        let capabilities =
            provider_models_to_codex_capabilities(&[model], id, &ManualClock::new(0.0));
        let offered: Vec<String> = capabilities.models[0]
            .supported_reasoning_levels
            .as_ref()
            .unwrap()
            .iter()
            .map(|level| level.id.clone())
            .collect();
        assert_eq!(offered, wanted, "{id}");
        assert!(capabilities.models[0].is_default, "{id}");
    }
}

#[test]
fn claude_model_lookup_never_inherits_newer_alias_capabilities() {
    let models = effort_discovery(&json!([
        "claude-opus-5-5",
        "claude-opus-4-6",
        "claude-haiku-4-5",
        "claude-sonnet-99-1",
        "sonnet"
    ]));
    assert!(!model_supports_claude_effort(
        "claude-opus-4-6",
        Some("xhigh"),
        &models
    ));
    assert!(model_supports_claude_effort(
        "claude-opus-4-6",
        Some("max"),
        &models
    ));
    assert!(!model_supports_claude_effort(
        "claude-opus-4-5",
        Some("max"),
        &models
    ));
    let kind = |index: usize| {
        serde_json::to_value(&models[index].reasoning_control).unwrap()["kind"].clone()
    };
    assert_eq!(kind(2), "unsupported");
    assert_eq!(kind(3), "unknown");
    assert_eq!(kind(4), "unknown");
}

#[test]
fn claude_preserves_explicit_empty_fixed_and_single_level_controls() {
    let models = effort_discovery(&json!([
        { "id": "claude-opus-5-5", "effortLevels": [] },
        { "id": "claude-sonnet-5", "effortLevels": ["high"], "reasoningControl": { "kind": "fixed", "label": "Always High" } },
        { "id": "custom-model", "effortLevels": ["max"], "defaultEffort": "max" },
    ]));
    assert_eq!(
        serde_json::to_value(&models[0].reasoning_control).unwrap()["kind"],
        "unsupported"
    );
    assert_eq!(models[0].default_reasoning_level, None);
    assert_eq!(
        serde_json::to_value(&models[1].reasoning_control).unwrap(),
        json!({ "kind": "fixed", "label": "Always High" })
    );
    assert!(!model_supports_claude_effort(
        &models[1].model_id,
        Some("high"),
        &models
    ));
    assert_eq!(models[1].supported_reasoning_levels, Some(Vec::new()));
    assert!(model_supports_claude_effort(
        "custom-model",
        Some("max"),
        &models
    ));
}

// ── Models from `initialize` ─────────────────────────────────────────────────────────────

/// The table behind Claude Code's answer, for the case where it gives none.
#[test]
fn the_table_knows_the_levels_and_default_of_each_current_model() {
    for (model, default) in [
        ("claude-fable-5", "high"),
        ("claude-fable-5-1", "high"),
        ("claude-fable-5-2", "medium"),
        ("claude-opus-4-7", "xhigh"),
        ("claude-opus-4-8", "high"),
        ("claude-opus-5", "high"),
        ("claude-opus-5-5", "medium"),
        ("claude-opus-5-6", "medium"),
        ("claude-sonnet-5", "high"),
        ("claude-sonnet-5-5", "medium"),
        ("claude-sonnet-5-6", "medium"),
        ("claude-haiku-5-5", "medium"),
    ] {
        let known = get_known_claude_code_effort(model).expect(model);
        assert_eq!(
            known.levels,
            ["low", "medium", "high", "xhigh", "max"],
            "{model}"
        );
        assert_eq!(known.default, default, "{model}");
    }
}

/// A fake Claude Code. `scenario.mode` says how it answers `initialize`.
#[cfg(unix)]
const FAKE_CLAUDE: &str = r#"
const args = process.argv.slice(2);
if (args[0] === "auth") {
  console.log(JSON.stringify({ loggedIn: scenario.mode !== "signed-out", apiProvider: "firstParty" }));
  process.exit(scenario.mode === "signed-out" ? 1 : 0);
}
if (args[0] === "--help") {
  console.log("  --effort <level>  Effort (low, medium, high, xhigh, max)");
  if (scenario.mode !== "old") console.log("  --input-format <format>  Input format");
  process.exit(0);
}
if (args[0] !== "-p") process.exit(1);
log({ args });
let input = "";
process.stdin.on("data", (chunk) => { input += chunk; });
process.stdin.on("end", () => {
  for (const line of input.split("\n").filter(Boolean)) log({ stdin: JSON.parse(line) });
  const id = scenario.mode === "other-id" ? "someone-else" : "ubume-init";
  const reply = (body) => JSON.stringify({ type: "control_response", response: { request_id: id, ...body } }) + "\n";
  const answer = reply({ subtype: "success", response: { commands: [], models: scenario.models } });
  if (scenario.mode === "hang") return setInterval(() => {}, 1000);
  if (scenario.mode === "error") process.stdout.write(reply({ subtype: "error", error: "boom" }));
  else if (scenario.mode === "no-models") process.stdout.write(reply({ subtype: "success", response: {} }));
  else if (scenario.mode === "dies") { process.stdout.write(answer.slice(0, answer.length / 2)); process.exitCode = 3; }
  else if (scenario.mode === "rubbish") process.stdout.write("\u0000 not json {\n[1,2\nnull\n");
  else if (scenario.mode === "too-long") process.stdout.write(reply({ subtype: "success", response: { models: scenario.models, commands: "x".repeat(5 * 1024 * 1024) } }));
  else process.stdout.write('{"type":"system","subtype":"init"}\n' + answer);
});
"#;

/// Discovery through the real process runner against [`FAKE_CLAUDE`], with these Claude
/// settings files (`user`, `project` or `managed`) and environment variables. Returns what
/// the fake was asked too.
#[cfg(unix)]
fn ask_fake_claude(
    mode: &str,
    models: Value,
    settings: &[(&str, &str)],
    vars: &[(&str, &str)],
    cancel_after: Option<std::time::Duration>,
) -> (ClaudeCodeCapabilityDiscovery, Vec<serde_json::Value>) {
    let _guard = resolver_lock();
    reset_claude_executable_cache_for_tests();
    let fake = FakeExecutable::new(
        "claude",
        FAKE_CLAUDE,
        &json!({ "mode": mode, "models": models }),
    );
    let env = IsolatedEnv::new();
    let mut process_env = Env::from_pairs(Platform::current(), env.vars());
    let root = env.root().display().to_string();
    process_env.set("CLAUDE_CONFIG_DIR", &format!("{root}/claude"));
    for (name, value) in vars {
        process_env.set(name, value);
    }
    let host = Host::new(
        Platform::current(),
        process_env,
        &env.home().display().to_string(),
        &env.project().display().to_string(),
    );
    let managed = format!("{root}/managed-settings.json");
    for (layer, text) in settings {
        let path = match *layer {
            "user" => format!("{root}/claude/settings.json"),
            "project" => format!("{}/.claude/settings.json", host.cwd),
            _ => managed.clone(),
        };
        write(&path, text);
    }
    let signal = CancelToken::new();
    let run = |spec: CommandSpec| {
        let spec = CommandSpec {
            signal: Some(signal.clone()),
            ..spec
        };
        // Cancel once the slow part, the question for the models, has started.
        if let Some(delay) = cancel_after.filter(|_| spec.stdin_data.is_some()) {
            let signal = signal.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                signal.cancel();
            });
        }
        let question = spec.stdin_data.is_some();
        let started = std::time::Instant::now();
        let result = default_run_command(spec, &host);
        // The question may take ten seconds. A shorter limit or a cancel has to end it sooner.
        // The programs started before it are not measured: a busy computer takes long for them.
        assert!(
            !question || started.elapsed() < std::time::Duration::from_secs(8),
            "{mode}: {:?}",
            started.elapsed()
        );
        result
    };
    let discovery = discover_claude_code_capabilities(
        &DiscoverClaudeCodeOptions {
            cwd: host.cwd.clone(),
            run_command: Some(&run),
            configured_path: Some(fake.path().display().to_string()),
            settings_path: Tri::Absent,
            timeout_ms: (mode == "hang" && cancel_after.is_none()).then_some(1_500.0),
            metadata_paths: Some(Vec::new()),
            managed_settings_path: Some(managed),
        },
        &host,
        &ManualClock::new(0.0),
    )
    .unwrap();
    (discovery, fake.read_log())
}

/// What a current Claude Code lists, with the values made up.
#[cfg(unix)]
fn listed_models() -> Value {
    let all = ["low", "medium", "high", "xhigh", "max"];
    json!([
        { "value": "default", "displayName": "Default (recommended)", "description": "Opus 5.6",
          "resolvedModel": "claude-opus-5-6[1m]", "supportsEffort": true, "supportedEffortLevels": all },
        { "value": "sonnet", "displayName": "Sonnet", "description": "Sonnet 5.6 for daily work",
          "resolvedModel": "claude-sonnet-5-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high"], "supportsAdaptiveThinking": true },
        { "value": "haiku", "displayName": "Haiku", "description": "Fastest",
          "resolvedModel": "claude-haiku-4-5-20251001" },
        { "value": "claude-next-9", "displayName": "Next", "description": "A model the table lacks",
          "supportsEffort": true, "supportedEffortLevels": ["high", "max"] },
        { "value": "fable", "displayName": "Fable", "resolvedModel": "claude-fable-5-2",
          "supportsEffort": false },
        { "value": "--dangerous", "displayName": "Bad id" },
        { "value": "two words", "displayName": "Bad id" },
        "not an object"
    ])
}

#[cfg(unix)]
fn levels(model: &ProviderModel) -> Vec<&str> {
    model
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect()
}

#[cfg(unix)]
#[test]
fn claude_code_tells_its_own_models_and_levels() {
    let (discovery, log) = ask_fake_claude("models", listed_models(), &[], &[], None);
    assert_eq!(discovery.model_source, ClaudeCodeModelSource::ClaudeCode);
    let models = claude_code_models_to_provider_models(&discovery.models);
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(
        ids,
        ["opus[1m]", "sonnet", "haiku", "claude-next-9", "fable"]
    );

    let sonnet = find_claude_model("sonnet", &models).unwrap();
    assert_eq!(sonnet.label, "Claude Sonnet 5.6");
    assert_eq!(
        sonnet.description.as_deref(),
        Some("Sonnet 5.6 for daily work")
    );
    // Claude Code's own levels, though the table gives this model five.
    assert_eq!(levels(sonnet), ["low", "medium", "high"]);
    assert_eq!(sonnet.default_reasoning_level.as_deref(), Some("medium"));
    assert_eq!(sonnet.effort_verified, Some(true));
    assert_eq!(
        sonnet.effort_source.map(|source| source.id()),
        Some("claude-code")
    );

    // The `default` entry is the only one with Opus, so it takes the alias.
    let opus = find_claude_model("opus", &models).unwrap();
    assert_eq!(opus.id, "opus[1m]");
    assert_eq!(opus.label, "Claude Opus 5.6 (1M context)");
    assert_eq!(opus.default_reasoning_level.as_deref(), Some("medium"));

    // It says nothing about effort, so the table decides: Haiku 4.5 has none.
    let haiku = find_claude_model("haiku", &models).unwrap();
    assert_eq!(haiku.canonical_id.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(haiku.reasoning_control, Some(ReasoningControl::Unsupported));

    let fable = find_claude_model("claude-fable-5-2", &models).unwrap();
    assert_eq!(fable.reasoning_control, Some(ReasoningControl::Unsupported));

    let unknown = find_claude_model("claude-next-9", &models).unwrap();
    assert_eq!(levels(unknown), ["high", "max"]);
    // The table does not know it, so no default is claimed.
    assert_eq!(unknown.default_reasoning_level, None);

    // One exchange, with no tools and no hooks, and no user message.
    assert_eq!(log.len(), 2);
    assert_eq!(log[0]["args"], serde_json::json!(discovery_args()));
    assert_eq!(log[1]["stdin"]["request"]["subtype"], "initialize");
}

#[cfg(unix)]
#[test]
fn a_saved_alias_still_finds_its_model() {
    let listed = json!([
        { "value": "default", "resolvedModel": "claude-sonnet-5-6" },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5-6" },
        { "value": "claude-opus-4-8", "resolvedModel": "claude-opus-4-8" },
        { "value": "haiku" }
    ]);
    let (discovery, _) = ask_fake_claude("models", listed, &[], &[], None);
    let models = claude_code_models_to_provider_models(&discovery.models);
    // `default` offers nothing that `sonnet` does not.
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["sonnet", "claude-opus-4-8", "haiku"]);
    for (saved, id) in [
        ("sonnet", "sonnet"),
        ("claude-sonnet-5-6", "sonnet"),
        ("opus", "claude-opus-4-8"),
        ("haiku", "haiku"),
    ] {
        assert_eq!(find_claude_model(saved, &models).unwrap().id, id, "{saved}");
    }
}

#[cfg(unix)]
#[test]
fn the_users_claude_settings_keep_their_say_over_the_answer() {
    let settings = r#"{"effortLevel":"low","maxEffortLevel":"high",
        "availableModels":["claude-sonnet-5-6","opus"],
        "modelSettings":{"claude-opus-5-6":{"effortLevel":"high"}}}"#;
    let (discovery, _) = ask_fake_claude(
        "models",
        listed_models(),
        &[("project", settings)],
        &[],
        None,
    );
    let models = claude_code_models_to_provider_models(&discovery.models);
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["opus[1m]", "sonnet"]);
    assert_eq!(levels(&models[0]), ["low", "medium", "high"]);
    assert_eq!(models[0].default_reasoning_level.as_deref(), Some("high"));
    assert_eq!(models[1].default_reasoning_level.as_deref(), Some("low"));
}

/// Without a usable answer the result is what it was before Claude Code was asked.
#[cfg(unix)]
#[test]
fn without_a_usable_answer_discovery_goes_the_old_way() {
    for mode in [
        "no-models",
        "error",
        "hang",
        "dies",
        "rubbish",
        "too-long",
        "signed-out",
        "old",
        "other-id",
    ] {
        let (discovery, log) = ask_fake_claude(mode, listed_models(), &[], &[], None);
        assert_eq!(
            discovery.model_source,
            ClaudeCodeModelSource::Fallback,
            "{mode}"
        );
        let ids: Vec<&str> = discovery.models.iter().map(|m| m.value.as_str()).collect();
        assert_eq!(ids, ["fable", "opus", "sonnet", "haiku"], "{mode}");
        let asked = !matches!(mode, "signed-out" | "old");
        assert_eq!(!log.is_empty(), asked, "{mode}");
    }
}

#[cfg(unix)]
#[test]
fn cancelling_stops_the_question_for_the_models() {
    let (discovery, _) = ask_fake_claude(
        "hang",
        json!([]),
        &[],
        &[],
        Some(std::time::Duration::from_millis(500)),
    );
    assert_eq!(discovery.model_source, ClaudeCodeModelSource::Fallback);
}

/// Ubume sends no effort when the user picked none, so the default it shows has to be what
/// Claude Code then uses.
#[cfg(unix)]
#[test]
fn the_default_level_is_the_one_claude_code_would_use() {
    let listed = json!([
        { "value": "opus", "resolvedModel": "claude-opus-5-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"] },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-4-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high", "max"] },
    ]);
    let defaults = |settings: &[(&str, &str)], vars: &[(&str, &str)]| {
        let (discovery, _) = ask_fake_claude("models", listed.clone(), settings, vars, None);
        claude_code_models_to_provider_models(&discovery.models)
            .into_iter()
            .map(|model| model.default_reasoning_level.unwrap_or_default())
            .collect::<Vec<_>>()
    };
    assert_eq!(defaults(&[], &[]), ["medium", "high"]);
    // The user's own `effortLevel` does not reach the newest models; a project's does.
    let low = r#"{"effortLevel":"low"}"#;
    assert_eq!(defaults(&[("user", low)], &[]), ["medium", "low"]);
    assert_eq!(defaults(&[("project", low)], &[]), ["low", "low"]);
    // A level the model lacks runs as the next one down, and `max` is not a setting.
    let xhigh = r#"{"effortLevel":"xhigh"}"#;
    assert_eq!(defaults(&[("project", xhigh)], &[]), ["xhigh", "high"]);
    let max = r#"{"effortLevel":"max"}"#;
    assert_eq!(defaults(&[("project", max)], &[]), ["medium", "high"]);
    // A highest level holds the default down.
    let cap = r#"{"maxEffortLevel":"low"}"#;
    assert_eq!(defaults(&[("managed", cap)], &[]), ["low", "low"]);
}

#[cfg(unix)]
#[test]
fn the_effort_variable_beats_every_setting() {
    let listed = json!([
        { "value": "opus", "resolvedModel": "claude-opus-5-6", "description": "Most capable",
          "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"] },
    ]);
    let project = r#"{"effortLevel":"low"}"#;
    for (value, default, note) in [
        ("max", "max", true),
        ("HIGH", "high", true),
        ("auto", "medium", false),
        ("nonsense", "low", false),
    ] {
        let (discovery, _) = ask_fake_claude(
            "models",
            listed.clone(),
            &[("project", project)],
            &[("CLAUDE_CODE_EFFORT_LEVEL", value)],
            None,
        );
        let model = claude_code_models_to_provider_models(&discovery.models).remove(0);
        assert_eq!(
            model.default_reasoning_level.as_deref(),
            Some(default),
            "{value}"
        );
        let wanted = if note {
            format!("Most capable - CLAUDE_CODE_EFFORT_LEVEL sets {default}")
        } else {
            "Most capable".to_string()
        };
        assert_eq!(
            model.description.as_deref(),
            Some(wanted.as_str()),
            "{value}"
        );
    }
    // A settings file may set it too, and it holds without any answer from Claude Code.
    let (discovery, _) = ask_fake_claude(
        "old",
        json!([]),
        &[(
            "user",
            r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"low"},"model":"claude-opus-5-6"}"#,
        )],
        &[],
        None,
    );
    let models = claude_code_models_to_provider_models(&discovery.models);
    let opus = find_claude_model("claude-opus-5-6", &models).unwrap();
    assert_eq!(opus.default_reasoning_level.as_deref(), Some("low"));
}

/// The capability list every screen reads, for `current` in use with these listed models.
#[cfg(unix)]
fn capability_of(
    models: &[ProviderModel],
    current: &str,
) -> ubume_core::models::codex_model_capabilities::CodexModelCapability {
    use ubume_core::provider_runtime::models::route_models_to_codex_capabilities;
    let list = route_models_to_codex_capabilities(
        models,
        current,
        ReasoningTool::ClaudeCode,
        &ManualClock::new(0.0),
    );
    let found: Vec<_> = list
        .models
        .into_iter()
        .filter(|entry| entry.model == current)
        .collect();
    assert_eq!(found.len(), 1, "{current}");
    found[0].clone()
}

#[cfg(unix)]
fn offered(
    capability: &ubume_core::models::codex_model_capabilities::CodexModelCapability,
) -> Vec<&str> {
    capability
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect()
}

#[cfg(unix)]
#[test]
fn a_model_in_use_that_claude_code_does_not_list_stays_described() {
    let listed = json!([
        { "value": "default", "resolvedModel": "claude-sonnet-5-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high"] },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "medium", "high"] },
        { "value": "claude-opus-5-6", "resolvedModel": "claude-opus-5-6", "supportsEffort": true,
          "supportedEffortLevels": ["low", "max"] },
    ]);
    let (discovery, _) = ask_fake_claude("models", listed, &[], &[], None);
    let models = claude_code_models_to_provider_models(&discovery.models);

    // Another name of a listed model: described like it, and not listed twice.
    for (current, levels) in [
        ("default", vec!["low", "medium", "high"]),
        ("sonnet[1m]", vec!["low", "medium", "high"]),
        ("opus", vec!["low", "max"]),
    ] {
        let entry = capability_of(&models, current);
        assert_eq!(offered(&entry), levels, "{current}");
        assert!(entry.hidden, "{current}");
    }
    // A full name: the table's levels, or Claude Code's own where it names that model.
    let older = capability_of(&models, "claude-opus-4-8");
    assert_eq!(offered(&older), ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(older.default_reasoning_level.as_deref(), Some("high"));
    assert_eq!(older.label, "Claude Opus 4.8");
    assert!(!older.hidden);
    let named = capability_of(&models, "claude-sonnet-5-6");
    assert_eq!(offered(&named), ["low", "medium", "high"]);
    assert!(!named.hidden);
    // Nothing is claimed for a name nobody knows, or an alias nothing listed stands for.
    for current in ["my-gateway/model-x", "claude-opus-9-9", "fable"] {
        let entry = capability_of(&models, current);
        assert!(offered(&entry).is_empty(), "{current}");
        assert_eq!(entry.default_reasoning_level, None, "{current}");
        assert!(!entry.hidden, "{current}");
    }
}

#[test]
fn another_providers_list_gains_no_entry_for_the_model_in_use() {
    use ubume_core::provider_runtime::models::route_models_to_codex_capabilities;
    let models = provider_models(json!([{
        "id": "claude-sonnet-4-6", "modelId": "claude-sonnet-4-6",
        "label": "Through another provider", "source": "discovered",
    }]));
    let list = route_models_to_codex_capabilities(
        &models,
        "opus",
        ReasoningTool::ClaudeCode,
        &ManualClock::new(0.0),
    );
    assert_eq!(list.models.len(), 1);
}

#[cfg(unix)]
#[test]
fn a_default_without_its_real_model_means_claude_code_is_too_old() {
    let listed = json!([
        { "value": "default", "description": "Opus 5.6" },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5-6" },
    ]);
    let (discovery, _) = ask_fake_claude("models", listed, &[], &[], None);
    assert_eq!(discovery.model_source, ClaudeCodeModelSource::Fallback);
}

#[cfg(unix)]
#[test]
fn levels_listed_out_of_order_are_read_by_rank() {
    let listed = json!([{ "value": "opus", "resolvedModel": "claude-opus-5-6",
        "supportsEffort": true, "supportedEffortLevels": ["high", "low"] }]);
    let (discovery, _) = ask_fake_claude(
        "models",
        listed,
        &[],
        &[("CLAUDE_CODE_EFFORT_LEVEL", "medium")],
        None,
    );
    assert_eq!(discovery.models[0].effort_levels, ["low", "high"]);
    assert_eq!(discovery.models[0].default_effort, "low");
}

#[cfg(unix)]
#[test]
fn no_default_is_claimed_for_a_model_the_table_does_not_know() {
    let listed = json!([{ "value": "claude-next-9", "supportsEffort": true,
        "supportedEffortLevels": ["low", "medium", "high"] }]);
    let default = |settings: &[(&str, &str)], vars: &[(&str, &str)]| {
        let (discovery, _) = ask_fake_claude("models", listed.clone(), settings, vars, None);
        claude_code_models_to_provider_models(&discovery.models)
            .remove(0)
            .default_reasoning_level
    };
    let medium = r#"{"effortLevel":"medium"}"#;
    assert_eq!(default(&[], &[]), None);
    assert_eq!(default(&[("user", medium)], &[]), None);
    assert_eq!(
        default(&[("project", medium)], &[]).as_deref(),
        Some("medium")
    );
    let per_model = r#"{"modelSettings":{"claude-next-9":{"effortLevel":"low"}}}"#;
    assert_eq!(default(&[("user", per_model)], &[]).as_deref(), Some("low"));
    assert_eq!(
        default(&[], &[("CLAUDE_CODE_EFFORT_LEVEL", "high")]).as_deref(),
        Some("high")
    );
}

#[cfg(unix)]
#[test]
fn a_third_party_provider_keeps_the_models_claude_code_names() {
    let listed = json!([{ "value": "sonnet", "resolvedModel": "claude-sonnet-4-6" }]);
    let (discovery, _) = ask_fake_claude(
        "models",
        listed,
        &[],
        &[("CLAUDE_CODE_USE_BEDROCK", "1")],
        None,
    );
    assert_eq!(discovery.models[0].canonical_id, "claude-sonnet-4-6");
    assert_eq!(discovery.models[0].label, "Claude Sonnet 4.6");
}

#[cfg(unix)]
#[test]
fn no_more_than_64_listed_models_are_taken() {
    let listed: Vec<Value> = (0..100)
        .map(|index| json!({ "value": format!("model-{index}") }))
        .collect();
    let (discovery, _) = ask_fake_claude("models", json!(listed), &[], &[], None);
    assert_eq!(discovery.models.len(), 64);
}
