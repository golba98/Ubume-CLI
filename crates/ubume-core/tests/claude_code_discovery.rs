//! Claude Code capability discovery against the reference: goldens from
//! `parity/core/claude_code_discovery.ts`. Each scenario scripts the command runner, writes
//! settings and package metadata files, and sets environment variables; the reference's own
//! discovery tests (`claudeCodeDiscovery.test.ts`) are the first scenarios, under their names.
//! Every comparison is of the whole result, field order included.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use ubume_core::clock::ManualClock;
use ubume_core::env::{Env, Platform};
use ubume_core::executables::executable_resolver::reset_claude_executable_cache_for_tests;
use ubume_core::host::Host;
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus};
use ubume_core::provider_runtime::claude_code_discovery::{
    ClaudeCodeModel, ClaudeCodeModelSource, DiscoverClaudeCodeOptions,
    claude_code_models_to_provider_models, claude_help_supports_host_approvals,
    discover_claude_code_capabilities, discover_models_from_claude_package_metadata,
    find_claude_model, get_claude_model_default_effort, model_supports_claude_effort,
    parse_claude_auth_status, parse_claude_effort_levels_from_help,
    parse_claude_permission_modes_from_help,
};
use ubume_core::provider_runtime::models::{
    anthropic_fallback_models, get_known_claude_code_effort,
};
use ubume_core::provider_runtime::types::ProviderModel;
use ubume_json::{Tri, Value, json};
use ubume_testkit::{Report, load_golden};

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

#[cfg(unix)]
#[test]
fn discovery_matches_the_reference_goldens() {
    let golden: Value = load_golden("core", "claude_code_discovery.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();
    for case in golden["runs"].as_array().unwrap() {
        let name = case["scenario"]["name"].as_str().unwrap().to_string();
        let outcome = run(&case["scenario"], now);
        report.check(
            || format!("{name}: calls"),
            text(&outcome.calls),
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
