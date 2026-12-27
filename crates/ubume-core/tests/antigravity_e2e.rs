//! Replays `golden/core/antigravity_e2e.json` (`parity/core/antigravity_e2e.ts`): the Google
//! runtime end to end against the reference's fake `agy`, a Node script started for real. Each
//! scenario gets a fresh runtime and plays the same actions: route checks (some with their
//! limits cut short), model discovery and refresh, labels and whole runs. Compared per action:
//! the result or every handler call, the process lifecycle of a run, the limits the checks
//! asked for, and every command the fake was started with (arguments, working folder,
//! standard input and whether the environment reached it). Two scenarios also refresh a model
//! catalog through the runtime and read it back, to compare when a reasoning probe amends the
//! catalog's copy of a model. After every scenario no process the fake started may still be
//! alive, which covers the cancelled run.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, SystemClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::executables::executable_resolver::default_run_command;
use ubume_core::host::Host;
use ubume_core::models::model_cache::{CachedProviderModels, save_cached_provider_models};
use ubume_core::models::model_catalog::{CatalogContext, CatalogSnapshot, ModelCatalog};
use ubume_core::process::command_runner::{CommandResult, CommandSpec};
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::antigravity::{
    AntigravityRuntime, ValidateAgyOptions, parse_agy_models_output,
};
use ubume_core::provider_runtime::types::{
    ProviderChatRequest, ProviderRoute, ProviderRouteValidationRequest, ProviderRuntime,
    RefreshModelsOptions,
};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_core::workspace::conversation_store::{ConversationMessage, NativeSessionReference};
use ubume_json::{Map, Tri, Value, json};
use ubume_testkit::{FakeExecutable, Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    fake_source: String,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    executable: String,
    fake: Option<Value>,
    cache: Option<String>,
    actions: Vec<Value>,
    outcomes: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestParts {
    prompt: String,
    route: ProviderRoute,
    runtime: RuntimeParts,
    #[serde(default)]
    conversation_history: Option<Vec<ConversationMessage>>,
    #[serde(default)]
    native_sessions: Option<Vec<NativeSessionReference>>,
}

#[derive(Deserialize)]
struct RuntimeParts {
    mode: String,
}

/// The limit the reference's wrapper gives each check instead of the one asked for.
const CUT_LIMIT_MS: f64 = 1500.0;

/// The sandbox the reference script builds: a search path holding only `node` and system
/// folders, an isolated home and a project folder.
struct Sandbox {
    root: PathBuf,
    path: String,
    _dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new()
            .prefix("ubume-agy-e2e-")
            .tempdir()
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["home", "data", "project", "xdg", "bin"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let node = find_node().expect("node is needed for the fake agy");
        std::os::unix::fs::symlink(node, root.join("bin/node")).unwrap();
        let path = format!("{}:/usr/bin:/bin", text(&root.join("bin")));
        for name in ["agy", "gemini", "antigravity"] {
            assert!(
                !path
                    .split(':')
                    .any(|folder| Path::new(folder).join(name).exists()),
                "{name} resolves on the sandbox path"
            );
        }
        Sandbox {
            root,
            path,
            _dir: dir,
        }
    }

    fn project(&self) -> String {
        text(&self.root.join("project"))
    }

    fn home(&self) -> String {
        text(&self.root.join("home"))
    }

    fn host(&self, agy: Option<&str>) -> Host {
        let mut pairs = vec![
            ("PATH".to_string(), self.path.clone()),
            ("HOME".to_string(), self.home()),
            ("USERPROFILE".to_string(), self.home()),
            ("UBUME_DATA_DIR".to_string(), text(&self.root.join("data"))),
            (
                "CODEXA_DATA_DIR".to_string(),
                text(&self.root.join("legacy-data")),
            ),
            ("XDG_DATA_HOME".to_string(), text(&self.root.join("xdg"))),
            ("XDG_CONFIG_HOME".to_string(), text(&self.root.join("xdg"))),
            ("UBUME_AGY_MARK".to_string(), "inherited".to_string()),
        ];
        if let Some(agy) = agy {
            pairs.push(("AGY_EXECUTABLE".to_string(), agy.to_string()));
        }
        let env = Env::from_pairs(Platform::current(), pairs);
        Host::new(Platform::current(), env, &self.home(), &self.project())
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn find_node() -> Option<PathBuf> {
    let path = std::env::var("PATH").ok()?;
    path.split(':')
        .map(|folder| Path::new(folder).join("node"))
        .find(|candidate| candidate.is_file())
}

/// A value as the reference holds it, with its paths and times written the way the script
/// writes them.
fn normalized(value: &Value, fake_dir: &str, sandbox: &Sandbox) -> Value {
    let root = text(&sandbox.root);
    let project = sandbox.project();
    match value {
        Value::String(text) => Value::String(
            text.replace(fake_dir, "<FAKE>")
                .replace(&project, "<PROJECT>")
                .replace(&root, "<ROOT>"),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| normalized(item, fake_dir, sandbox))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| {
                    let time = matches!(key.as_str(), "verifiedAt" | "startedAt" | "completedAt")
                        && item.is_number();
                    let item = if time {
                        json!("<TIME>")
                    } else {
                        normalized(item, fake_dir, sandbox)
                    };
                    (key.clone(), item)
                })
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

/// The activity as the reference reports it: no golden knows the row details.
fn plain(
    activity: &ubume_core::session::types::RunToolActivity,
) -> ubume_core::session::types::RunToolActivity {
    ubume_core::session::types::RunToolActivity {
        details: Default::default(),
        ..activity.clone()
    }
}

/// A value as the reference holds it: numbers as JavaScript numbers.
fn js_value<T: serde::Serialize>(value: &T) -> Value {
    let mut value = ubume_json::to_value(value).unwrap();
    ubume_json::normalize(&mut value);
    value
}

fn recorded(event: &ProviderEvent) -> Option<Value> {
    Some(match event {
        ProviderEvent::ExecutionDiagnostic(_) | ProviderEvent::ProcessLifecycle(_) => return None,
        ProviderEvent::Progress(update) => {
            json!(["progress", update.id, update.source.id(), update.text])
        }
        ProviderEvent::RunControl(_) => json!(["runControl"]),
        ProviderEvent::AssistantDelta(text) => json!(["delta", text]),
        ProviderEvent::FinalAnswerObserved(text) => json!(["final", text]),
        ProviderEvent::Response(text) => json!(["response", text]),
        ProviderEvent::Error {
            message,
            raw_output,
            failure,
        } => json!([
            "error",
            message,
            raw_output,
            failure.as_ref().map(|failure| js_value(failure.as_ref()))
        ]),
        ProviderEvent::ToolActivity(tool) => json!(["tool", js_value(&plain(tool))]),
        ProviderEvent::NativeSession(reference) => json!(["nativeSession", js_value(reference)]),
        ProviderEvent::ContextUsage(usage) => json!(["usage", js_value(usage)]),
        other => json!(["unexpected", format!("{other:?}")]),
    })
}

fn lifecycle(events: &[ProviderEvent]) -> Value {
    Value::Array(
        events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::ProcessLifecycle(boundary) => Some(json!(boundary.id())),
                _ => None,
            })
            .collect(),
    )
}

/// The commands in the order they ran, except that `/effort` probes (which a refresh starts
/// side by side) are put in a fixed order.
fn ordered_commands(commands: &[Value]) -> Vec<Value> {
    let probe = |command: &Value| {
        command["argv"]
            .as_array()
            .is_some_and(|argv| argv.iter().any(|arg| arg == "/effort"))
    };
    let mut ordered: Vec<(bool, String, usize, Value)> = commands
        .iter()
        .enumerate()
        .map(|(index, command)| {
            let key = if probe(command) {
                command.to_string()
            } else {
                String::new()
            };
            (probe(command), key, index, command.clone())
        })
        .collect();
    ordered.sort_by(|left, right| {
        (left.0, &left.1, if left.0 { 0 } else { left.2 }).cmp(&(
            right.0,
            &right.1,
            if right.0 { 0 } else { right.2 },
        ))
    });
    ordered.into_iter().map(|entry| entry.3).collect()
}

/// What the catalog holds for Google, as the script records it.
fn catalog_view(snapshot: Option<&CatalogSnapshot>) -> Value {
    let Some(snapshot) = snapshot else {
        return Value::Null;
    };
    let result = js_value(snapshot.result());
    json!({
        "freshness": result.get("freshness").cloned().unwrap_or(Value::Null),
        "refreshState": result.get("refreshState").cloned().unwrap_or(Value::Null),
        "models": result["models"].clone(),
    })
}

fn alive(pid: u64) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn chat_request(parts: RequestParts, project: &str) -> ProviderChatRequest {
    let mut runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
    runtime.mode = Mode::from_id(&parts.runtime.mode).unwrap();
    ProviderChatRequest {
        model_descriptor: None,
        prompt: parts.prompt,
        prompt_policy: None,
        claude_command_path: None,
        antigravity_command_path: None,
        image_attachments: None,
        route: parts.route,
        runtime,
        workspace_root: project.to_string(),
        project_instructions: Tri::Absent,
        local_config: Tri::Absent,
        resolved_local_agent_config: None,
        run_intent: None,
        approval_surface: None,
        conversation_history: parts.conversation_history,
        local_context_checkpoint: None,
        local_harness_session: None,
        native_sessions: parts.native_sessions,
        provider_config: None,
    }
}

/// Runs one request the way the script does: until it answers or fails (or, when asked,
/// cancels it at its first streamed text), then until its run control reports it stopped.
fn play_run(
    runtime: &AntigravityRuntime,
    request: ProviderChatRequest,
    cancel_on_delta: bool,
) -> (Value, Value) {
    let handlers = RecordingHandlers::new();
    let cancel = runtime.run(request, handlers.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let events = handlers.events();
        let settled = events.iter().any(|event| {
            matches!(
                event,
                ProviderEvent::Response(_) | ProviderEvent::Error { .. }
            )
        });
        let delta = events
            .iter()
            .any(|event| matches!(event, ProviderEvent::AssistantDelta(_)));
        if cancel_on_delta && delta {
            if let Some(cancel) = &cancel {
                cancel.cancel();
            }
            break;
        }
        if settled {
            break;
        }
        assert!(Instant::now() < deadline, "the run never settled");
        thread::sleep(Duration::from_millis(5));
    }
    if let Some(stopped) = handlers.stopped() {
        assert!(
            stopped.wait_timeout(Duration::from_secs(30)),
            "the run never stopped"
        );
    }
    thread::sleep(Duration::from_millis(60));
    let events = handlers.events();
    (
        Value::Array(events.iter().filter_map(recorded).collect()),
        lifecycle(&events),
    )
}

#[test]
fn the_google_runtime_matches_the_reference_end_to_end() {
    let golden: Golden = load_golden("core", "antigravity_e2e.json");
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        let sandbox = Sandbox::new();
        let fake_name = if scenario.executable == "gemini" {
            "gemini"
        } else {
            "agy"
        };
        let fake = FakeExecutable::new(
            fake_name,
            &golden.fake_source,
            scenario.fake.as_ref().unwrap_or(&json!({})),
        );
        let fake_dir = text(fake.path().parent().unwrap());
        let warmed = Command::new(fake.path())
            .arg("--warm-up")
            .env_clear()
            .env("PATH", &sandbox.path)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(warmed.success(), "the fake starts");
        let agy = match scenario.executable.as_str() {
            "unset" => None,
            "missing" => Some(text(&sandbox.root.join("missing-agy"))),
            _ => Some(text(fake.path())),
        };
        let host = sandbox.host(agy.as_deref());
        let cache_file = format!("{}/.ubume-model-cache.json", sandbox.home());
        fs::write(&cache_file, "").unwrap();
        if let Some(cache) = &scenario.cache {
            let entry = CachedProviderModels {
                discovered_at: 1_700_000_000_000.0,
                backend_kind: None,
                models: parse_agy_models_output(cache),
            };
            save_cached_provider_models(&host, ProviderId::Google, &entry, None);
        }
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let catalog = ModelCatalog::new(clock.clone());
        let runtime = Arc::new(AntigravityRuntime::new(
            host.clone(),
            catalog.clone(),
            clock.clone(),
        ));
        let project = sandbox.project();
        let mut pids = Vec::new();
        for (index, (action, want)) in scenario.actions.iter().zip(&scenario.outcomes).enumerate() {
            let before = fake.read_log().len();
            let kind = action["kind"].as_str().unwrap();
            let mut outcome = Map::new();
            outcome.insert("kind".into(), json!(kind));
            match kind {
                "validate" => {
                    let route: ProviderRoute = match action.get("route") {
                        Some(route) => serde_json::from_value(route.clone()).unwrap(),
                        None => serde_json::from_value(json!({
                            "providerId": "google",
                            "modelId": "gemini-3.7-flash",
                            "backendKind": "antigravity-cli-auth",
                        }))
                        .unwrap(),
                    };
                    let request = ProviderRouteValidationRequest {
                        force_refresh: action.get("forceRefresh").and_then(Value::as_bool),
                        provider_config: None,
                        route,
                        workspace_root: project.clone(),
                        claude_command_path: Tri::Absent,
                        antigravity_command_path: match action
                            .get("configured")
                            .and_then(Value::as_str)
                        {
                            Some(path) => Tri::Value(path.to_string()),
                            None => Tri::Absent,
                        },
                        local_config: Tri::Absent,
                        local_backend: None,
                    };
                    let result = runtime
                        .validate_route(&request, &CancelToken::new())
                        .unwrap()
                        .unwrap();
                    let mut result = js_value(&result);
                    // The reference refused this route for its level (see the script).
                    if want["result"].get("status").is_none() {
                        let fields = result.as_object_mut().unwrap();
                        assert_eq!(fields.remove("status"), Some(json!("ready")));
                        fields.remove("message");
                        assert_eq!(fields.remove("failure"), None);
                    }
                    outcome.insert("result".into(), result);
                }
                "validateDirect" => {
                    let shortened = action.get("shortened").and_then(Value::as_bool) == Some(true);
                    let limits: Mutex<Vec<Value>> = Mutex::new(Vec::new());
                    let cut = |spec: CommandSpec| -> Result<CommandResult, String> {
                        limits
                            .lock()
                            .unwrap()
                            .push(spec.timeout_ms.map_or(Value::Null, |limit| json!(limit)));
                        let spec = CommandSpec {
                            timeout_ms: Some(CUT_LIMIT_MS),
                            ..spec
                        };
                        default_run_command(spec, &host)
                    };
                    let options = ValidateAgyOptions {
                        cwd: Some(&project),
                        run_command: if shortened { Some(&cut) } else { None },
                        force_refresh: action.get("forceRefresh").and_then(Value::as_bool)
                            == Some(true),
                        ..ValidateAgyOptions::default()
                    };
                    let result = runtime.validate_antigravity_route(&options).unwrap();
                    outcome.insert("result".into(), js_value(&result));
                    if shortened {
                        let mut limits = Value::Array(limits.into_inner().unwrap());
                        ubume_json::normalize(&mut limits);
                        outcome.insert("limits".into(), limits);
                    }
                }
                "discover" => {
                    outcome.insert("result".into(), js_value(&runtime.discover_models()));
                }
                "refresh" => {
                    let provider_config =
                        action
                            .get("currentModel")
                            .and_then(Value::as_str)
                            .map(|model| ProviderWorkspaceOverride {
                                current_model: Some(model.to_string()),
                                ..ProviderWorkspaceOverride::default()
                            });
                    let options = RefreshModelsOptions {
                        cwd: project.clone(),
                        local_config: Tri::Absent,
                        local_backend: None,
                        provider_config,
                        force_refresh: None,
                    };
                    let result = runtime
                        .refresh_models(&options, &CancelToken::new())
                        .unwrap()
                        .unwrap();
                    outcome.insert("result".into(), js_value(&result));
                }
                "catalogRefresh" => {
                    let snapshot = catalog.refresh(
                        runtime.clone() as Arc<dyn ProviderRuntime>,
                        &host,
                        &CatalogContext::new(&project),
                    );
                    outcome.insert("result".into(), catalog_view(Some(&snapshot)));
                }
                "catalog" => {
                    let snapshot = catalog.get(ProviderId::Google);
                    outcome.insert("result".into(), catalog_view(snapshot.as_ref()));
                }
                "configured" => {
                    outcome.insert("result".into(), json!(runtime.is_route_configured()));
                }
                "label" => {
                    let id = action["id"].as_str().unwrap();
                    outcome.insert("id".into(), json!(id));
                    outcome.insert("result".into(), json!(runtime.model_label(id)));
                }
                "run" => {
                    let mut parts = want["request"].clone();
                    parts["workspaceRoot"] = json!(project);
                    let request = chat_request(serde_json::from_value(parts).unwrap(), &project);
                    let cancel_on_delta =
                        action.get("cancelOnDelta").and_then(Value::as_bool) == Some(true);
                    let (events, boundaries) = play_run(&runtime, request, cancel_on_delta);
                    outcome.insert("request".into(), want["request"].clone());
                    outcome.insert("cancelOnDelta".into(), json!(cancel_on_delta));
                    outcome.insert("events".into(), events);
                    outcome.insert("lifecycle".into(), boundaries);
                }
                other => panic!("unknown action {other}"),
            }
            let commands: Vec<Value> = fake.read_log()[before..]
                .iter()
                .map(|entry| {
                    let mut entry = entry.clone();
                    if let Some(pid) = entry
                        .as_object_mut()
                        .and_then(|fields| fields.remove("pid"))
                        .and_then(|pid| pid.as_u64())
                    {
                        pids.push(pid);
                    }
                    entry
                })
                .collect();
            outcome.insert("commands".into(), Value::Array(commands));
            let got = normalized(&Value::Object(outcome), &fake_dir, &sandbox);
            for field in ["result", "limits", "events", "lifecycle", "request", "id"] {
                if want.get(field).is_some() || got.get(field).is_some() {
                    report.check(
                        || format!("{} / action {index} ({kind}) {field}", scenario.name),
                        got.get(field).cloned(),
                        want.get(field).cloned(),
                    );
                }
            }
            report.check(
                || format!("{} / action {index} ({kind}) commands", scenario.name),
                ordered_commands(got["commands"].as_array().unwrap()),
                ordered_commands(want["commands"].as_array().unwrap()),
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|pid| alive(*pid)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let left: Vec<u64> = pids.iter().copied().filter(|pid| alive(*pid)).collect();
        report.check(
            || format!("{} / processes left running", scenario.name),
            left,
            Vec::new(),
        );
    }
    report.finish("antigravity_e2e");
}

// ─── Reasoning levels ─────────────────────────────────────────────────────────

/// What the runtime, as the app calls it, does with `level` picked for `model_id`: the
/// arguments `agy` is started with and the line that says another level is used.
fn run_with_level(model_id: &str, level: &str) -> (Vec<String>, Option<String>) {
    let golden: Golden = load_golden("core", "antigravity_e2e.json");
    let models = "gemini-9-flash-low  Gemini 9 Flash (Low)\ngemini-9-flash-medium  Gemini 9 Flash (Medium)\nclaude-sonnet-4-6  Claude Sonnet 4.6 (Thinking)\nclaude-opus-4-6-thinking  Claude Opus 4.6 (Thinking)\n";
    let effort = |data: Value| {
        let out = json!({ "command": { "name": "effort", "data": data } });
        json!([{ "out": format!("{out}\n"), "exit": 0 }])
    };
    let answer = json!({ "event": "result", "result": { "status": "SUCCESS", "response": "done", "conversation_id": "c" } });
    let scenario = json!({
        "models": [{ "out": models, "exit": 0 }],
        "effort": {
            "claude-opus-4-6-thinking": effort(json!({ "adjustable": true, "current": "low", "available": ["low", "high"] })),
            "claude-sonnet-4-6": effort(json!({ "adjustable": false })),
        },
        "runs": [{ "steps": [{ "out": format!("{answer}\n"), "exit": 0 }] }],
    });
    let sandbox = Sandbox::new();
    let fake = FakeExecutable::new("agy", &golden.fake_source, &scenario);
    let warmed = Command::new(fake.path())
        .arg("--warm-up")
        .env_clear()
        .env("PATH", &sandbox.path)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(warmed.success(), "the fake starts");
    let host = sandbox.host(Some(&text(fake.path())));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let runtime = AntigravityRuntime::new(host, ModelCatalog::new(clock.clone()), clock);
    let parts: RequestParts = serde_json::from_value(json!({
        "prompt": "hi",
        "route": {
            "providerId": "google", "modelId": model_id,
            "backendKind": "antigravity-cli-auth", "reasoning": level,
        },
        "runtime": { "mode": "auto-edit" },
    }))
    .unwrap();
    let (events, _) = play_run(&runtime, chat_request(parts, &sandbox.project()), false);
    let events = events.as_array().unwrap();
    assert!(
        events.iter().any(|event| event[0] == "response"),
        "the run answers: {events:?}"
    );
    let args = fake
        .read_log()
        .into_iter()
        .map(|entry| {
            entry["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .rfind(|args| {
            args.iter()
                .any(|arg| arg == "--conversation" || arg == "--mode")
        })
        .expect("agy runs");
    let notice = events
        .iter()
        .find(|event| event[1] == "reasoning-level")
        .map(|event| event[3].as_str().unwrap().to_string());
    (args, notice)
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == flag)?;
    args.get(at + 1).map(String::as_str)
}

#[test]
fn a_level_in_the_name_becomes_the_nearest_one_through_the_runtime() {
    // Asked for by the family's name: the first of the family is `low`, its default.
    let (args, notice) = run_with_level("gemini-9-flash", "max");
    assert_eq!(value_after(&args, "--model"), Some("gemini-9-flash-medium"));
    assert_eq!(
        notice.as_deref(),
        Some("gemini-9-flash does not offer Max reasoning, so Medium is used.")
    );
}

#[test]
fn a_parameter_level_a_model_lacks_becomes_the_nearest_one_through_the_runtime() {
    let (args, notice) = run_with_level("claude-opus-4-6-thinking", "max");
    assert_eq!(value_after(&args, "--effort"), Some("high"));
    assert_eq!(
        notice.as_deref(),
        Some("claude-opus-4-6-thinking does not offer Max reasoning, so High is used.")
    );
}

#[test]
fn a_level_for_a_fixed_model_does_not_stop_the_runtime() {
    let (args, notice) = run_with_level("claude-sonnet-4-6", "high");
    assert_eq!(value_after(&args, "--model"), Some("claude-sonnet-4-6"));
    assert_eq!(value_after(&args, "--effort"), None);
    assert_eq!(
        notice.as_deref(),
        Some("claude-sonnet-4-6 does not offer High reasoning, so its default is used.")
    );
}
