//! The reference's own cases for the Mistral Vibe runtime (`mistralVibe.test.ts`): resolving
//! and launching `vibe`, reading its model configuration, parsing its stream, finding its
//! sessions, and whole headless runs through a fake process runner.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::SystemClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::executables::executable_resolver::{VibeResolveOptions, resolve_vibe_executable};
use ubume_core::external_sessions::types::ExternalSessionSource;
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::process::command_runner::{CommandResult, CommandSpec, CommandStatus, StdinHandle};
use ubume_core::process::process_validation::RealFiles;
use ubume_core::provider_launcher::launcher::{
    CliExit, CliSpawnError, LaunchCliOptions, ProviderLaunchResult, RawModeStream,
};
use ubume_core::provider_launcher::types::ProviderConfig;
use ubume_core::provider_runtime::mistral_discovery::parse_mistral_models;
use ubume_core::provider_runtime::mistral_vibe::{
    FindVibeSessionOptions, MISTRAL_VIBE_AUTH_MESSAGE, MISTRAL_VIBE_MISSING_MESSAGE,
    MistralVibeDeps, VIBE_PLAN_TODO_INSTRUCTION, VIBE_READ_ONLY_UNSUPPORTED_MESSAGE, VibeAgent,
    VibeModelSource, VibeProcess, VibeRunner, VibeStreamOptions, VibeStreamParser,
    build_vibe_agent_args, compose_vibe_plan, detect_vibe_active_model,
    discover_mistral_vibe_models, find_latest_vibe_session, launch_mistral_vibe_cli,
    list_vibe_configured_models, merge_mistral_vibe_models, parse_vibe_effective_models,
    run_mistral_vibe, validate_mistral_vibe_route, vibe_agent_for,
};
use ubume_core::provider_runtime::native_continuation::native_continuation;
use ubume_core::provider_runtime::types::{
    DiagnosticValue, MistralExecutionClass, ProviderBackendKind, ProviderChatRequest,
    ProviderModel, ProviderModelSource, ReasoningControl, RouteReadiness,
};
use ubume_core::providers::types::{
    BackendProgressUpdate, ProviderEvent, RecordingHandlers, RunHandlers, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::session::types::{RunProgressSource, ToolStatus};
use ubume_core::time::Zone;
use ubume_core::workspace::conversation_store::NativeSessionReference;
use ubume_json::{Tri, Value, json};

const LIMIT: Duration = Duration::from_secs(20);

fn default_runtime() -> Value {
    ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::current(),
    ))
    .unwrap()
}

/// The reference's `buildRequest`: a configured native Vibe model and the default runtime,
/// with `overrides` replacing top-level fields.
fn build_request(overrides: Value) -> ProviderChatRequest {
    let model_id = "mistral-medium-3.5";
    let mut request = json!({
        "prompt": "Reply with hello.",
        "route": {
            "providerId": "mistral",
            "modelId": model_id,
            "backendKind": "mistral-vibe-cli-auth",
        },
        "runtime": default_runtime(),
        "workspaceRoot": "/workspace/project",
        "modelDescriptor": {
            "id": model_id,
            "modelId": model_id,
            "label": "Mistral Medium 3.5",
            "description": "Vibe test fixture",
            "defaultReasoningLevel": null,
            "supportedReasoningLevels": null,
            "source": "config",
            "mistralExecutionClass": "native-vibe",
            "executionVerified": false,
            "raw": { "name": "mistral-vibe-cli-latest", "alias": model_id, "provider": "mistral" },
        },
    });
    for (key, value) in overrides.as_object().unwrap() {
        request[key] = value.clone();
    }
    serde_json::from_value(request).unwrap()
}

fn with_mode(mut request: ProviderChatRequest, mode: Mode) -> ProviderChatRequest {
    request.runtime.mode = mode;
    request
}

fn command_result(status: CommandStatus, exit_code: i64, stderr: &str) -> CommandResult {
    CommandResult {
        status,
        exit_code: Some(exit_code),
        stderr: stderr.to_string(),
        started_at: 1.0,
        ended_at: 2.0,
        duration_ms: 1.0,
        ..CommandResult::completed()
    }
}

fn completed(stdout: &str) -> CommandResult {
    CommandResult {
        stdout: stdout.to_string(),
        ..command_result(CommandStatus::Completed, 0, "")
    }
}

/// A host whose home and Vibe home are empty temporary folders, so nothing real is read.
fn isolated_host(dir: &tempfile::TempDir) -> Host {
    let root = dir.path().canonicalize().unwrap();
    let root = root.to_string_lossy().into_owned();
    let env = Env::from_pairs(
        Platform::current(),
        [
            ("HOME", root.clone()),
            ("VIBE_HOME", format!("{root}/vibe-home")),
        ],
    );
    Host::new(Platform::current(), env, &root, &root)
}

// ─── A fake process runner, as the reference's `runCommandImpl` ─────────────────────────

/// A started attempt whose output is delivered before its result, as a real process's is.
struct FakeProcess {
    result: CommandResult,
    output_done: Latch,
    stopped: Latch,
}

impl VibeProcess for FakeProcess {
    fn wait(&self) -> CommandResult {
        self.output_done.wait();
        self.stopped.set();
        self.result.clone()
    }

    fn stopped(&self) -> Latch {
        self.stopped.clone()
    }

    fn cancel(&self) {}

    fn stdin(&self) -> Option<StdinHandle> {
        None
    }
}

/// One attempt: the output chunks it writes and the result it ends with.
type Attempt = Arc<dyn Fn(&CommandSpec) -> (Vec<String>, CommandResult) + Send + Sync>;

/// A runner that records every spec and plays the attempts in order, repeating the last.
fn fake_runner(specs: Arc<Mutex<Vec<CommandSpec>>>, attempts: Vec<Attempt>) -> VibeRunner {
    Arc::new(move |spec, mut streams| {
        let index = {
            let mut specs = specs.lock().unwrap();
            specs.push(spec.clone());
            specs.len() - 1
        };
        let attempt = &attempts[index.min(attempts.len() - 1)];
        let (chunks, result) = attempt(&spec);
        let output_done = Latch::new();
        let done = output_done.clone();
        let mut on_stdout = streams.on_stdout.take();
        thread::spawn(move || {
            if let Some(on_stdout) = on_stdout.as_mut() {
                for chunk in &chunks {
                    on_stdout(chunk);
                }
            }
            done.set();
        });
        Ok(Box::new(FakeProcess {
            result,
            output_done,
            stopped: Latch::new(),
        }) as Box<dyn VibeProcess>)
    })
}

fn attempt(chunks: Vec<String>, result: CommandResult) -> Attempt {
    Arc::new(move |_spec| (chunks.clone(), result.clone()))
}

/// Records every report and lets a test wait for the outcome and the teardown.
#[derive(Default)]
struct Collector {
    events: Mutex<Vec<ProviderEvent>>,
    settled: Latch,
    stopped: Mutex<Option<Latch>>,
}

impl RunHandlers for Collector {
    fn event(&self, event: ProviderEvent) {
        let settles = matches!(
            event,
            ProviderEvent::Response(_) | ProviderEvent::Error { .. }
        );
        if let ProviderEvent::RunControl(control) = &event {
            *self.stopped.lock().unwrap() = Some(control.stopped.clone());
        }
        self.events.lock().unwrap().push(event);
        if settles {
            self.settled.set();
        }
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
    }
}

impl Collector {
    fn wait(&self) {
        assert!(self.settled.wait_timeout(LIMIT), "the run never settled");
        self.wait_stopped();
    }

    fn wait_stopped(&self) {
        let stopped = self.stopped.lock().unwrap().clone().expect("run control");
        assert!(stopped.wait_timeout(LIMIT), "the run never stopped");
    }

    fn response(&self) -> Option<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .find_map(|event| match event {
                ProviderEvent::Response(text) => Some(text.clone()),
                _ => None,
            })
    }

    fn error(&self) -> Option<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .find_map(|event| match event {
                ProviderEvent::Error { message, .. } => Some(message.clone()),
                _ => None,
            })
    }

    fn progress(&self) -> Vec<BackendProgressUpdate> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::Progress(update) => Some(update.clone()),
                _ => None,
            })
            .collect()
    }

    fn native_sessions(&self) -> Vec<NativeSessionReference> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::NativeSession(session) => Some(session.clone()),
                _ => None,
            })
            .collect()
    }
}

struct Outcome {
    specs: Vec<CommandSpec>,
    collector: Arc<Collector>,
}

fn deps(host: &Host, runner: VibeRunner, find_session: Option<String>) -> MistralVibeDeps {
    MistralVibeDeps {
        runner: Some(runner),
        resolve_executable: Some(Arc::new(|_cwd: &str| Ok(Some("/bin/vibe".to_string())))),
        find_session: Some(Arc::new(move |_options, _host| find_session.clone())),
        zone: Zone::Fixed { offset_seconds: 0 },
        ..MistralVibeDeps::new(host.clone())
    }
}

/// The reference's `runVibeWith`: one run through the attempts, no session search result.
fn run_vibe_with(host: &Host, request: ProviderChatRequest, attempts: Vec<Attempt>) -> Outcome {
    let specs = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::new(Collector::default());
    let _cancel = run_mistral_vibe(
        request,
        collector.clone(),
        deps(host, fake_runner(Arc::clone(&specs), attempts), None),
    );
    collector.wait();
    let specs = specs.lock().unwrap().clone();
    Outcome { specs, collector }
}

fn arg_after(args: &[String], flag: &str) -> Vec<String> {
    args.iter()
        .enumerate()
        .filter(|(_, arg)| *arg == flag)
        .map(|(index, _)| args[index + 1].clone())
        .collect()
}

fn line(value: Value) -> String {
    format!("{}\n", ubume_json::stringify(&value))
}

/// The recorded shape of `vibe -p --output streaming` from Vibe 3.0.2: camelCase public
/// records.
fn vibe3_record(record: Value) -> String {
    let mut full = json!({
        "sessionId": "bb5733d2-5e9f-402a-72bc-8f433130b951",
        "generationStatus": "completed",
    });
    for (key, value) in record.as_object().unwrap() {
        full[key] = value.clone();
    }
    line(full)
}

fn vibe3_todo_effect() -> String {
    vibe3_record(json!({
        "id": "effect-todo",
        "type": "effect",
        "title": "vibe.todo",
        "detail": {
            "toolName": "vibe.todo",
            "kind": "todo",
            "input": {
                "action": "write",
                "todos": [
                    { "id": "1", "content": "Add subtract(a, b) to math.js", "status": "pending", "priority": "high" },
                    { "id": "2", "content": "Document add and subtract in README.md", "status": "pending" },
                    { "id": "3", "content": "Dropped idea", "status": "cancelled" },
                ],
            },
        },
        "state": { "status": "completed", "outputText": "", "durationMs": 1 },
    }))
}

fn reply(content: &str) -> Attempt {
    attempt(
        vec![line(json!({ "role": "assistant", "content": content }))],
        completed(""),
    )
}

// ─── Resolving the executable ─────────────────────────────────────────────────────────────

#[test]
fn resolve_vibe_executable_uses_the_exact_command_v_vibe_probe() {
    let observed = Mutex::new(String::new());
    let shell = |command: &str, _cwd: &str, _timeout: Option<f64>| {
        *observed.lock().unwrap() = command.to_string();
        Ok(CommandResult {
            stdout: "/home/test/.local/bin/vibe\n".to_string(),
            ..CommandResult::completed()
        })
    };
    let host = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/test",
        "/",
    );
    let executable = resolve_vibe_executable(
        VibeResolveOptions {
            cwd: Some("/workspace"),
            platform: Some(Platform::Linux),
            run_shell_command: Some(&shell),
            run_command: None,
        },
        &host,
        &RealFiles,
    )
    .unwrap();
    assert_eq!(*observed.lock().unwrap(), "command -v vibe");
    assert_eq!(executable.as_deref(), Some("/home/test/.local/bin/vibe"));
}

#[test]
fn resolve_vibe_executable_returns_null_when_command_v_cannot_find_vibe() {
    let shell = |_command: &str, _cwd: &str, _timeout: Option<f64>| {
        Ok(CommandResult {
            status: CommandStatus::Failed,
            exit_code: Some(1),
            ..CommandResult::completed()
        })
    };
    let host = Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/test",
        "/",
    );
    let executable = resolve_vibe_executable(
        VibeResolveOptions {
            cwd: None,
            platform: Some(Platform::Linux),
            run_shell_command: Some(&shell),
            run_command: None,
        },
        &host,
        &RealFiles,
    )
    .unwrap();
    assert_eq!(executable, None);
}

// ─── Model configuration ─────────────────────────────────────────────────────────────────

fn host_at(home: &std::path::Path, cwd: &std::path::Path, env: &[(&str, String)]) -> Host {
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), env.iter().cloned()),
        &home.to_string_lossy(),
        &cwd.to_string_lossy(),
    )
}

#[test]
fn detect_vibe_active_model_follows_environment_project_and_user_config_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = root.join("workspace").join("nested");
    let home = root.join("home");
    std::fs::create_dir_all(root.join("workspace").join(".vibe")).unwrap();
    std::fs::create_dir_all(home.join(".vibe")).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        home.join(".vibe").join("config.toml"),
        "active_model = \"user-model\"\n",
    )
    .unwrap();
    let project_config = root.join("workspace").join(".vibe").join("config.toml");
    std::fs::write(&project_config, "active_model = \"project-model\"\n").unwrap();
    let ws = workspace.to_string_lossy().into_owned();

    let detected = detect_vibe_active_model(&ws, &host_at(&home, &root, &[]));
    assert_eq!(detected.model_id, "project-model");
    assert_eq!(detected.source, VibeModelSource::ProjectConfig);
    assert_eq!(
        detected.config_path.as_deref(),
        Some(project_config.to_string_lossy().as_ref())
    );
    let from_env = detect_vibe_active_model(
        &ws,
        &host_at(
            &home,
            &root,
            &[("VIBE_ACTIVE_MODEL", "env-model".to_string())],
        ),
    );
    assert_eq!(from_env.model_id, "env-model");
    std::fs::remove_dir_all(root.join("workspace").join(".vibe")).unwrap();
    assert_eq!(
        detect_vibe_active_model(&ws, &host_at(&home, &root, &[])).model_id,
        "user-model"
    );
}

#[test]
fn detect_vibe_active_model_falls_back_safely_when_configuration_is_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".vibe")).unwrap();
    std::fs::write(home.join(".vibe").join("config.toml"), "active_model = [\n").unwrap();
    let detected = detect_vibe_active_model(&root.to_string_lossy(), &host_at(&home, &root, &[]));
    assert_eq!(detected.model_id, "Vibe default");
    assert_eq!(detected.source, VibeModelSource::Default);
    assert_eq!(detected.config_path, None);
}

#[test]
fn configured_vibe_models_prefer_the_project_config_deduplicate_aliases_and_keep_the_active_model_first()
 {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = root.join("workspace").join("nested");
    let home = root.join("home");
    std::fs::create_dir_all(root.join("workspace").join(".vibe")).unwrap();
    std::fs::create_dir_all(home.join(".vibe")).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        root.join("workspace").join(".vibe").join("config.toml"),
        [
            "active_model = \"project-model\"",
            "[[models]]",
            "name = \"project/model\"",
            "alias = \"project-model\"",
            "provider = \"mistral\"",
            "[[models]]",
            "name = \"shared/project\"",
            "alias = \"shared\"",
        ]
        .join("\n"),
    )
    .unwrap();
    std::fs::write(
        home.join(".vibe").join("config.toml"),
        [
            "[[models]]",
            "name = \"shared/user\"",
            "alias = \"shared\"",
            "[[models]]",
            "name = \"user/model\"",
            "alias = \"user-model\"",
        ]
        .join("\n"),
    )
    .unwrap();
    let ws = workspace.to_string_lossy().into_owned();

    let listed = list_vibe_configured_models(&ws, &host_at(&home, &root, &[]));
    let ids: Vec<&str> = listed
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(ids, ["project-model", "shared", "user-model"]);
    assert_eq!(
        listed.models[0].description.as_deref(),
        Some("project/model via mistral")
    );

    let host = host_at(
        &home,
        &root,
        &[
            ("HOME", home.to_string_lossy().into_owned()),
            (
                "VIBE_HOME",
                home.join(".vibe").to_string_lossy().into_owned(),
            ),
        ],
    );
    let discovery = discover_mistral_vibe_models(&ws, &host, None);
    let ids: Vec<&str> = discovery
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["project-model", "Vibe default", "shared", "user-model"]
    );
    assert_eq!(
        discovery.diagnostics.as_ref().unwrap().get("selectedModel"),
        Some(&DiagnosticValue::Text("project-model".to_string()))
    );
    assert_eq!(discovery.models[1].label, "Vibe current/default");
    assert_eq!(
        discovery.models[0].mistral_execution_class,
        Some(MistralExecutionClass::NativeVibe)
    );
}

fn no_vibe_host(dir: &tempfile::TempDir, models: Value) -> (String, Host) {
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("no-vibe-home");
    let cwd = root.join("no-vibe-project");
    let host = host_at(
        &home,
        &root,
        &[
            (
                "VIBE_HOME",
                home.join(".vibe").to_string_lossy().into_owned(),
            ),
            ("VIBE_MODELS", ubume_json::stringify(&models)),
        ],
    );
    (cwd.to_string_lossy().into_owned(), host)
}

#[test]
fn vibe_environment_model_config_is_parsed_as_a_list_and_local_providers_stay_classified() {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, host) = no_vibe_host(
        &dir,
        json!([
            { "name": "custom-endpoint-model", "alias": "custom", "provider": "mistral" },
            { "name": "devstral", "alias": "local", "provider": "llamacpp" },
        ]),
    );
    let listed = list_vibe_configured_models(&cwd, &host);
    let ids: Vec<&str> = listed
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    assert_eq!(ids, ["custom", "local"]);
    assert_eq!(
        listed.models[0].mistral_execution_class,
        Some(MistralExecutionClass::NativeVibe)
    );
    assert_eq!(
        listed.models[1].mistral_execution_class,
        Some(MistralExecutionClass::LocalVibe)
    );
}

fn raw_list(model: &ubume_core::provider_runtime::types::ProviderModel, key: &str) -> Vec<String> {
    match &model.raw {
        Tri::Value(raw) => raw[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect(),
        _ => panic!("no raw record"),
    }
}

#[test]
fn mistral_aliases_collapse_to_one_route_while_preserving_configured_aliases() {
    let api_models = parse_mistral_models(&json!({
        "data": [
            {
                "id": "mistral-large-4",
                "aliases": ["mistral-large-4-0"],
                "capabilities": { "completion_chat": true, "reasoning": true },
            },
            {
                "id": "mistral-large-4-0",
                "aliases": ["mistral-large-4"],
                "capabilities": { "completion_chat": true, "reasoning": true },
            },
        ],
    }))
    .unwrap();
    let custom = merge_mistral_vibe_models(&[], &api_models);
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].model_id, "mistral-large-4");
    assert_eq!(
        custom[0].mistral_execution_class,
        Some(MistralExecutionClass::CustomVibe)
    );
    assert!(raw_list(&custom[0], "aliases").contains(&"mistral-large-4-0".to_string()));

    let configured_model = serde_json::from_value(json!({
        "id": "mistral-large-4-0",
        "modelId": "mistral-large-4-0",
        "label": "Mistral Large 4 hosted alias",
        "description": null,
        "defaultReasoningLevel": null,
        "supportedReasoningLevels": null,
        "source": "config",
        "mistralExecutionClass": "native-vibe",
        "executionVerified": false,
        "raw": {
            "name": "mistral-large-4",
            "alias": "mistral-large-4-0",
            "provider": "mistral",
            "displayName": "Mistral Large 4 hosted alias",
        },
    }))
    .unwrap();
    let configured = merge_mistral_vibe_models(&[configured_model], &api_models);
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].model_id, "mistral-large-4-0");
    assert_eq!(
        configured[0].mistral_execution_class,
        Some(MistralExecutionClass::NativeVibe)
    );
    assert!(raw_list(&configured[0], "variantIds").contains(&"mistral-large-4".to_string()));
}

#[test]
fn native_vibe_models_survive_absent_api_metadata_and_match_request_names_rather_than_colliding_selectors()
 {
    let dir = tempfile::tempdir().unwrap();
    let (cwd, host) = no_vibe_host(
        &dir,
        json!([{
            "name": "native-request",
            "alias": "friendly-selector",
            "provider": "mistral",
            "temperature": 0.7,
        }]),
    );
    let configured = list_vibe_configured_models(&cwd, &host).models;
    assert_eq!(
        merge_mistral_vibe_models(&configured, &[])[0].mistral_execution_class,
        Some(MistralExecutionClass::NativeVibe)
    );
    let merged = merge_mistral_vibe_models(
        &configured,
        &parse_mistral_models(&json!({
            "data": [
                {
                    "id": "native-request",
                    "aliases": ["native-version"],
                    "capabilities": { "completion_chat": true, "reasoning": true },
                },
                { "id": "friendly-selector", "capabilities": { "completion_chat": true, "reasoning": false } },
            ],
        }))
        .unwrap(),
    );
    assert_eq!(merged[0].model_id, "friendly-selector");
    assert_eq!(merged[0].canonical_id.as_deref(), Some("native-request"));
    assert_eq!(
        merged[0]
            .capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.reasoning),
        Some(true)
    );
    assert_eq!(merged[0].source, Some(ProviderModelSource::Config));
    let Tri::Value(raw) = &merged[0].raw else {
        panic!("no raw record");
    };
    assert_eq!(
        raw["vibeConfig"]["configuration"],
        json!({ "name": "native-request", "alias": "friendly-selector", "provider": "mistral", "temperature": 0.7 })
    );
}

// ─── The stream parser ───────────────────────────────────────────────────────────────────

fn parser(options: VibeStreamOptions) -> (VibeStreamParser, Arc<RecordingHandlers>) {
    let handlers = RecordingHandlers::new();
    let parser = VibeStreamParser::new(handlers.clone(), options, Arc::new(SystemClock));
    (parser, handlers)
}

fn deltas(handlers: &RecordingHandlers) -> Vec<String> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::AssistantDelta(delta) => Some(delta),
            _ => None,
        })
        .collect()
}

fn progress_texts(handlers: &RecordingHandlers) -> Vec<String> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::Progress(update) => Some(update.text),
            _ => None,
        })
        .collect()
}

#[test]
fn stream_parser_emits_reasoning_assistant_text_and_tool_lifecycle_without_duplicating_trailing_text()
 {
    let (mut parser, handlers) = parser(VibeStreamOptions::default());
    let assistant = ubume_json::stringify(&json!({
        "role": "assistant",
        "reasoning_content": "Check the workspace",
        "content": [{ "text": "First answer" }],
        "tool_calls": [
            { "id": "tool-1", "function": { "name": "read_file", "arguments": "{\"path\":\"README.md\"}" } },
        ],
    }));
    let tool = ubume_json::stringify(
        &json!({ "role": "tool", "tool_call_id": "tool-1", "content": "Read complete" }),
    );
    parser.push(&assistant[..20]);
    parser.push(&format!("{}\n{tool}\nFirst answer", &assistant[20..]));
    parser.flush();

    assert_eq!(deltas(&handlers), ["First answer"]);
    assert_eq!(progress_texts(&handlers), ["Check the workspace"]);
    let tools: Vec<_> = handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolActivity(activity) => Some(activity),
            _ => None,
        })
        .collect();
    let lifecycle: Vec<(&str, ToolStatus)> = tools
        .iter()
        .map(|tool| (tool.id.as_str(), tool.status))
        .collect();
    assert_eq!(
        lifecycle,
        [
            ("tool-1", ToolStatus::Running),
            ("tool-1", ToolStatus::Completed)
        ]
    );
    assert_eq!(tools[1].summary, Tri::Value("Read complete".to_string()));
    assert_eq!(parser.final_text(), "First answer");
}

#[test]
fn stream_parser_falls_back_to_plain_text_when_no_assistant_json_is_present() {
    let (mut parser, _handlers) = parser(VibeStreamOptions::default());
    parser.push("plain response without newline");
    parser.flush();
    assert_eq!(parser.assistant_text(), "");
    assert_eq!(parser.final_text(), "plain response without newline");
}

#[test]
fn stream_parser_suppresses_replayed_history_until_the_resumed_turns_user_prompt() {
    let (mut parser, handlers) = parser(VibeStreamOptions {
        start_after_user_prompt: Some("current prompt".to_string()),
    });
    for message in [
        json!({ "role": "user", "content": "prior prompt" }),
        json!({ "role": "assistant", "reasoning_content": "prior reasoning", "content": "prior answer" }),
        json!({ "role": "user", "content": "current prompt" }),
        json!({ "role": "assistant", "reasoning_content": "current reasoning", "content": "current answer" }),
    ] {
        parser.push(&line(message));
    }
    parser.push("current answer\n");
    assert_eq!(deltas(&handlers), ["current answer"]);
    assert_eq!(progress_texts(&handlers), ["current reasoning"]);
    assert_eq!(parser.final_text(), "current answer");
}

// ─── Launching the native CLI ────────────────────────────────────────────────────────────

fn make_provider() -> ProviderConfig {
    serde_json::from_value(json!({
        "id": "mistral",
        "displayName": "Mistral Vibe CLI",
        "currentModel": "mistral-medium-3.5",
        "backendType": "mistral-vibe-cli-auth",
        "routeMode": "launch-only",
        "enabled": true,
        "statusLabel": "Launch only",
        "launchCommand": { "executable": "vibe", "args": [] },
        "isDefault": false,
        "isActiveRoute": false,
        "routeUnavailableReason": "Native interactive session.",
    }))
    .unwrap()
}

fn unix_host() -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/test",
        "/",
    )
}

#[test]
fn launch_mistral_vibe_cli_launches_the_resolved_executable_with_no_arguments() {
    let observed = Mutex::new(None);
    let spawn = |executable: &str, args: &[String], cwd: &str| {
        *observed.lock().unwrap() = Some((executable.to_string(), args.to_vec(), cwd.to_string()));
        Ok::<_, CliSpawnError>(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    };
    let exists = |_: &str| true;
    let resolve = |_: &str| Ok(Some("/home/test/.local/bin/vibe".to_string()));
    let result = launch_mistral_vibe_cli(
        &make_provider(),
        "/workspace/project",
        LaunchCliOptions {
            spawn: Some(&spawn),
            command_exists: Some(&exists),
            ..LaunchCliOptions::default()
        },
        Some(&resolve),
        &unix_host(),
    )
    .unwrap();
    assert!(matches!(result, ProviderLaunchResult::Completed { .. }));
    let (executable, args, cwd) = observed.lock().unwrap().clone().unwrap();
    assert_eq!(executable, "/home/test/.local/bin/vibe");
    assert!(args.is_empty());
    assert_eq!(cwd, "/workspace/project");
}

#[test]
fn launch_mistral_vibe_cli_reports_the_install_and_authentication_requirement() {
    let spawned = AtomicBool::new(false);
    let spawn = |_: &str, _: &[String], _: &str| {
        spawned.store(true, Ordering::SeqCst);
        Ok::<_, CliSpawnError>(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    };
    let resolve = |_: &str| Ok(None);
    let result = launch_mistral_vibe_cli(
        &make_provider(),
        "/workspace",
        LaunchCliOptions {
            spawn: Some(&spawn),
            ..LaunchCliOptions::default()
        },
        Some(&resolve),
        &unix_host(),
    )
    .unwrap();
    assert_eq!(
        result,
        ProviderLaunchResult::MissingCommand {
            message: MISTRAL_VIBE_MISSING_MESSAGE.to_string()
        }
    );
    assert!(!spawned.load(Ordering::SeqCst));
}

struct RawStdin<'a> {
    raw: bool,
    events: &'a RefCell<Vec<&'static str>>,
}

impl RawModeStream for RawStdin<'_> {
    fn is_raw(&self) -> bool {
        self.raw
    }

    fn set_raw_mode(&mut self, enabled: bool) -> Result<(), String> {
        self.raw = enabled;
        self.events
            .borrow_mut()
            .push(if enabled { "raw-on" } else { "raw-off" });
        Ok(())
    }
}

#[test]
fn launch_mistral_vibe_cli_restores_terminal_state_after_sigint_termination() {
    let events = RefCell::new(Vec::new());
    let mut stdin = RawStdin {
        raw: true,
        events: &events,
    };
    let mut before = || events.borrow_mut().push("before");
    let mut after = || events.borrow_mut().push("after");
    let spawn = |_: &str, _: &[String], _: &str| {
        events.borrow_mut().push("spawn");
        Ok::<_, CliSpawnError>(CliExit {
            exit_code: None,
            signal: Some("SIGINT".to_string()),
        })
    };
    let exists = |_: &str| true;
    let resolve = |_: &str| Ok(Some("/home/test/.local/bin/vibe".to_string()));
    let result = launch_mistral_vibe_cli(
        &make_provider(),
        "/workspace",
        LaunchCliOptions {
            stdin: Some(&mut stdin),
            before_launch: Some(&mut before),
            after_launch: Some(&mut after),
            spawn: Some(&spawn),
            command_exists: Some(&exists),
            ..LaunchCliOptions::default()
        },
        Some(&resolve),
        &unix_host(),
    )
    .unwrap();
    let ProviderLaunchResult::Completed { signal, .. } = result else {
        panic!("the launch did not complete: {result:?}");
    };
    assert_eq!(signal.as_deref(), Some("SIGINT"));
    assert_eq!(
        *events.borrow(),
        ["before", "raw-off", "spawn", "raw-on", "after"]
    );
}

// ─── Sessions ────────────────────────────────────────────────────────────────────────────

#[test]
fn find_latest_vibe_session_refuses_ambiguous_concurrent_workspace_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let session_root = root.join(".vibe").join("logs").join("session");
    let workspace = root.join("workspace");
    // 2023-11-14T22:13:20.000Z.
    let started_at = 1_700_000_000_000.0;
    let write_session = |directory: &str, session_id: &str, start_time: &str, cwd: &str| {
        std::fs::create_dir_all(session_root.join(directory)).unwrap();
        std::fs::write(
            session_root.join(directory).join("meta.json"),
            ubume_json::stringify(&json!({
                "session_id": session_id,
                "start_time": start_time,
                "environment": { "working_directory": cwd },
            })),
        )
        .unwrap();
    };
    let ws = workspace.to_string_lossy().into_owned();
    let other = root.join("other").to_string_lossy().into_owned();
    write_session("session_old", "old", "2023-11-14T22:13:00.000Z", &ws);
    write_session("session_other", "other", "2023-11-14T22:13:21.000Z", &other);
    write_session("session_first", "first", "2023-11-14T22:13:21.000Z", &ws);
    write_session("session_latest", "latest", "2023-11-14T22:13:22.000Z", &ws);

    let host = host_at(&root, &root, &[]);
    let options = FindVibeSessionOptions {
        workspace_root: ws.clone(),
        since_ms: started_at,
        prompt: None,
        response: None,
        zone: Zone::Fixed { offset_seconds: 0 },
    };
    assert_eq!(find_latest_vibe_session(&options, &host), None);
    // With one candidate left the same search finds it, so the refusal above is ambiguity.
    std::fs::remove_dir_all(session_root.join("session_latest")).unwrap();
    assert_eq!(
        find_latest_vibe_session(&options, &host).as_deref(),
        Some("first")
    );
}

fn user_reply_stream(prompt: &str) -> Vec<String> {
    vec![format!(
        "{}{}",
        line(json!({ "role": "user", "content": prompt })),
        line(json!({ "role": "assistant", "content": "reply" }))
    )]
}

#[test]
fn vibe_resumes_only_the_reference_attached_to_this_conversation_including_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let specs: Arc<Mutex<Vec<CommandSpec>>> = Arc::new(Mutex::new(Vec::new()));
    let run = |request: ProviderChatRequest| -> Arc<Collector> {
        let prompt = request.prompt.clone();
        let collector = Arc::new(Collector::default());
        let counted = Arc::clone(&specs);
        let runner = fake_runner(
            Arc::clone(&specs),
            vec![Arc::new(move |_spec: &CommandSpec| {
                (user_reply_stream(&prompt), completed("reply"))
            })],
        );
        let deps = MistralVibeDeps {
            find_session: Some(Arc::new(move |_options, _host| {
                (counted.lock().unwrap().len() == 1).then(|| "chat-a-native".to_string())
            })),
            ..deps(&host, runner, None)
        };
        let _cancel = run_mistral_vibe(request, collector.clone(), deps);
        collector.wait();
        assert_eq!(collector.error(), None);
        collector
    };
    let first = run(build_request(json!({ "prompt": "first" })));
    let reference = first.native_sessions().last().cloned().unwrap();
    assert_eq!(reference.session_id, "chat-a-native");
    let saved: Value = serde_json::from_str(&serde_json::to_string(&reference).unwrap()).unwrap();
    let second = run(build_request(json!({
        "prompt": "second",
        "conversationHistory": [
            { "role": "user", "content": "first" },
            { "role": "assistant", "content": "reply" },
        ],
        "nativeSessions": [saved],
    })));
    let specs_now = specs.lock().unwrap().clone();
    assert!(specs_now[1].args.contains(&"chat-a-native".to_string()));
    assert_eq!(
        second.native_sessions().last().unwrap().session_id,
        "chat-a-native"
    );
    run(build_request(json!({ "prompt": "other chat" })));
    let specs_now = specs.lock().unwrap().clone();
    assert!(!specs_now[2].args.contains(&"--resume".to_string()));
    assert_eq!(specs_now[0].stdin_data.as_deref(), Some("first"));
    assert_eq!(specs_now[1].stdin_data.as_deref(), Some("second"));
}

#[test]
fn vibe_retries_a_missing_native_session_once_using_the_saved_dialogue() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let history = json!([
        { "role": "user", "content": "first" },
        { "role": "assistant", "content": "seed" },
    ]);
    let hash: String = Sha256::digest(ubume_json::stringify(&history).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let request = build_request(json!({
        "prompt": "retry",
        "conversationHistory": history,
        "nativeSessions": [{
            "source": "vibe",
            "sessionId": "stale-session",
            "modelId": "mistral-medium-3.5",
            "throughMessageCount": 2,
            "transcriptHash": hash,
        }],
    }));
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let outcome = run_vibe_with(
        &host,
        request,
        vec![Arc::new(move |spec: &CommandSpec| {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                assert!(spec.args.contains(&"stale-session".to_string()));
                return (
                    Vec::new(),
                    command_result(CommandStatus::Failed, 1, "session not found"),
                );
            }
            assert!(!spec.args.contains(&"--resume".to_string()));
            assert!(spec.stdin_data.as_deref().unwrap_or("").contains("seed"));
            (
                vec![line(json!({ "role": "assistant", "content": "fresh" }))],
                completed("fresh"),
            )
        })],
    );
    assert_eq!(outcome.collector.error(), None);
    assert_eq!(outcome.collector.response().as_deref(), Some("fresh"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn run_mistral_vibe_maps_missing_executable_and_authentication_failures_to_setup_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let missing = Arc::new(Collector::default());
    let specs = Arc::new(Mutex::new(Vec::new()));
    let _cancel = run_mistral_vibe(
        build_request(json!({})),
        missing.clone(),
        MistralVibeDeps {
            resolve_executable: Some(Arc::new(|_cwd: &str| Ok(None))),
            ..deps(
                &host,
                fake_runner(Arc::clone(&specs), vec![reply("x")]),
                None,
            )
        },
    );
    missing.wait();
    assert_eq!(
        missing.error().as_deref(),
        Some(MISTRAL_VIBE_MISSING_MESSAGE)
    );
    assert!(specs.lock().unwrap().is_empty());

    let auth = run_vibe_with(
        &host,
        build_request(json!({})),
        vec![attempt(
            Vec::new(),
            command_result(CommandStatus::Failed, 1, "401 unauthorized"),
        )],
    );
    assert_eq!(
        auth.collector.error().as_deref(),
        Some(MISTRAL_VIBE_AUTH_MESSAGE)
    );
}

#[test]
fn run_mistral_vibe_cancellation_before_executable_resolution_prevents_process_launch() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let release = Latch::new();
    let entered = Latch::new();
    let specs = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::new(Collector::default());
    let (gate, reached) = (release.clone(), entered.clone());
    let cancel = run_mistral_vibe(
        build_request(json!({})),
        collector.clone(),
        MistralVibeDeps {
            resolve_executable: Some(Arc::new(move |_cwd: &str| {
                reached.set();
                gate.wait();
                Ok(Some("vibe".to_string()))
            })),
            ..deps(
                &host,
                fake_runner(Arc::clone(&specs), vec![reply("x")]),
                None,
            )
        },
    );
    assert!(entered.wait_timeout(LIMIT));
    cancel.cancel();
    release.set();
    collector.wait_stopped();
    thread::sleep(Duration::from_millis(50));
    assert!(specs.lock().unwrap().is_empty());
    assert_eq!(collector.response(), None);
    assert_eq!(collector.error(), None);
}

#[test]
fn validate_mistral_vibe_route_reports_missing_and_ready_executable_states() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let none = |_: &str| Ok(None);
    let missing = validate_mistral_vibe_route("/workspace", Some(&none), &host).unwrap();
    assert_eq!(missing.status, RouteReadiness::NotConfigured);
    assert_eq!(missing.backend_kind, ProviderBackendKind::Unavailable);
    assert_eq!(
        missing.message.as_deref(),
        Some(MISTRAL_VIBE_MISSING_MESSAGE)
    );

    let found = |_: &str| Ok(Some("/home/test/.local/bin/vibe".to_string()));
    let ready = validate_mistral_vibe_route(&host.cwd, Some(&found), &host).unwrap();
    assert_eq!(ready.status, RouteReadiness::Ready);
    assert_eq!(ready.backend_kind, ProviderBackendKind::MistralVibeCliAuth);
    assert_eq!(
        ready.diagnostics.unwrap().get("resolvedCommand"),
        Some(&DiagnosticValue::Text(
            "/home/test/.local/bin/vibe".to_string()
        ))
    );
}

// ─── Agents and read-only turns ──────────────────────────────────────────────────────────

#[test]
fn vibe_agent_for_maps_ubume_modes_to_built_in_vibe_agents_and_never_auto_approve() {
    let request = |mode: Mode| with_mode(build_request(json!({})), mode);
    // Vibe 3 removed its `plan` agent; read-only turns use `ask` restricted to read-only tools.
    assert_eq!(vibe_agent_for(&request(Mode::Suggest)), VibeAgent::Ask);
    assert_eq!(
        vibe_agent_for(&request(Mode::AutoEdit)),
        VibeAgent::AcceptEdits
    );
    assert_eq!(
        vibe_agent_for(&request(Mode::FullAuto)),
        VibeAgent::SmartApprove
    );
    assert_eq!(
        vibe_agent_for(&build_request(json!({ "runIntent": "plan" }))),
        VibeAgent::Ask
    );
    assert_eq!(
        vibe_agent_for(&with_mode(
            build_request(json!({ "runIntent": "plan" })),
            Mode::FullAuto
        )),
        VibeAgent::Ask
    );
}

#[test]
fn vibe_passes_the_mapped_agent_and_retries_once_without_it_on_an_older_cli() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let request = with_mode(build_request(json!({})), Mode::AutoEdit);
    let prompt = request.prompt.clone();
    let outcome = run_vibe_with(
        &host,
        request,
        vec![Arc::new(move |spec: &CommandSpec| {
            if spec.args.contains(&"--agent".to_string()) {
                return (
                    Vec::new(),
                    command_result(
                        CommandStatus::Failed,
                        2,
                        "vibe: error: unrecognized arguments: --agent accept-edits",
                    ),
                );
            }
            (user_reply_stream(&prompt), completed("reply"))
        })],
    );
    assert_eq!(outcome.collector.error(), None);
    assert_eq!(outcome.specs.len(), 2);
    assert_eq!(
        arg_after(&outcome.specs[0].args, "--agent"),
        ["accept-edits"]
    );
    assert!(!outcome.specs[1].args.contains(&"--agent".to_string()));
    assert!(
        outcome
            .collector
            .progress()
            .iter()
            .any(|update| update.text.contains("agent accept-edits"))
    );
    assert!(!outcome.specs.iter().any(|spec| {
        spec.args
            .iter()
            .any(|arg| arg == "--auto-approve" || arg == "--yolo")
    }));
}

#[test]
fn plan_and_read_only_vibe_turns_run_agent_ask_restricted_to_read_only_tools_never_agent_plan() {
    let plan = build_request(json!({ "runIntent": "plan" }));
    let read_only = with_mode(build_request(json!({})), Mode::Suggest);
    for request in [&plan, &read_only] {
        let args = build_vibe_agent_args(request, false);
        assert_eq!(arg_after(&args, "--agent"), ["ask"]);
        assert_eq!(
            arg_after(&args, "--enabled-tools"),
            ["read_file", "grep", "todo"]
        );
    }
    let write = build_vibe_agent_args(&with_mode(build_request(json!({})), Mode::AutoEdit), false);
    assert_eq!(arg_after(&write, "--agent"), ["accept-edits"]);
    assert!(!write.contains(&"--enabled-tools".to_string()));

    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let outcome = run_vibe_with(
        &host,
        plan,
        vec![attempt(
            vec![vibe3_record(
                json!({ "id": "a1", "type": "message", "role": "assistant", "content": "## Steps" }),
            )],
            completed(""),
        )],
    );
    assert_eq!(outcome.collector.response().as_deref(), Some("## Steps"));
    assert_eq!(arg_after(&outcome.specs[0].args, "--agent"), ["ask"]);
    assert!(!outcome.specs[0].args.contains(&"plan".to_string()));
    assert!(
        outcome.specs[0]
            .stdin_data
            .as_deref()
            .unwrap()
            .ends_with(VIBE_PLAN_TODO_INSTRUCTION)
    );
}

#[test]
fn vibe_todo_steps_become_live_todo_progress_and_lead_the_plan_response() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let outcome = run_vibe_with(
        &host,
        build_request(json!({ "runIntent": "plan" })),
        vec![attempt(
            vec![
                vibe3_todo_effect(),
                vibe3_record(
                    json!({ "id": "a1", "type": "message", "role": "assistant", "content": "Prose plan." }),
                ),
            ],
            completed(""),
        )],
    );
    let todo = outcome
        .collector
        .progress()
        .into_iter()
        .find(|update| update.source == RunProgressSource::Todo)
        .unwrap();
    assert_eq!(
        todo.text,
        "[ ] Add subtract(a, b) to math.js\n[ ] Document add and subtract in README.md"
    );
    assert_eq!(
        outcome.collector.response().as_deref(),
        Some(
            "## Todo steps (Vibe)\n\n1. [ ] Add subtract(a, b) to math.js\n2. [ ] Document add and subtract in README.md\n\nProse plan."
        )
    );
    assert_eq!(compose_vibe_plan(&[], "Only prose."), "Only prose.");
}

#[test]
fn normal_vibe_turns_keep_their_prose_response_even_when_vibe_updates_todos() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let outcome = run_vibe_with(
        &host,
        with_mode(build_request(json!({})), Mode::AutoEdit),
        vec![attempt(
            vec![
                vibe3_todo_effect(),
                vibe3_record(
                    json!({ "id": "a1", "type": "message", "role": "assistant", "content": "Done." }),
                ),
            ],
            completed(""),
        )],
    );
    assert_eq!(outcome.collector.response().as_deref(), Some("Done."));
}

#[test]
fn vibe_3_camel_case_records_supply_the_native_session_id_without_a_filesystem_search() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let searched = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&searched);
    let specs = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::new(Collector::default());
    let runner = fake_runner(
        specs,
        vec![attempt(
            vec![vibe3_record(
                json!({ "id": "a1", "type": "message", "role": "assistant", "content": "hi" }),
            )],
            completed(""),
        )],
    );
    let _cancel = run_mistral_vibe(
        build_request(json!({})),
        collector.clone(),
        MistralVibeDeps {
            find_session: Some(Arc::new(move |_options, _host| {
                flag.store(true, Ordering::SeqCst);
                None
            })),
            ..deps(&host, runner, None)
        },
    );
    collector.wait();
    assert_eq!(collector.error(), None);
    assert!(
        !searched.load(Ordering::SeqCst),
        "the filesystem search must not run when the stream names the session"
    );
    let sessions: Vec<String> = collector
        .native_sessions()
        .into_iter()
        .map(|session| session.session_id)
        .collect();
    assert_eq!(sessions, ["bb5733d2-5e9f-402a-72bc-8f433130b951"]);
}

#[test]
fn a_pre_3_vibe_without_the_ask_agent_retries_once_with_its_native_read_only_plan_agent() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let outcome = run_vibe_with(
        &host,
        build_request(json!({ "runIntent": "plan" })),
        vec![
            attempt(
                Vec::new(),
                command_result(CommandStatus::Failed, 1, "Error: Agent 'ask' not found."),
            ),
            reply("legacy plan"),
        ],
    );
    assert_eq!(outcome.collector.response().as_deref(), Some("legacy plan"));
    assert_eq!(outcome.specs.len(), 2);
    assert_eq!(arg_after(&outcome.specs[1].args, "--agent"), ["plan"]);
    assert!(
        outcome
            .collector
            .progress()
            .iter()
            .any(|update| update.text.contains("read-only plan agent"))
    );
}

#[test]
fn read_only_vibe_turns_fail_closed_instead_of_retrying_without_their_restriction() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    for stderr in [
        "vibe: error: unrecognized arguments: --agent ask",
        "vibe: error: unrecognized arguments: --enabled-tools read_file",
    ] {
        let outcome = run_vibe_with(
            &host,
            build_request(json!({ "runIntent": "plan" })),
            vec![attempt(
                Vec::new(),
                command_result(CommandStatus::Failed, 2, stderr),
            )],
        );
        assert_eq!(
            outcome.collector.error().as_deref(),
            Some(VIBE_READ_ONLY_UNSUPPORTED_MESSAGE)
        );
        assert_eq!(outcome.specs.len(), 1);
    }
    let legacy_missing = run_vibe_with(
        &host,
        build_request(json!({ "runIntent": "plan" })),
        vec![
            attempt(
                Vec::new(),
                command_result(CommandStatus::Failed, 1, "Error: Agent 'ask' not found."),
            ),
            attempt(
                Vec::new(),
                command_result(CommandStatus::Failed, 1, "Error: Agent 'plan' not found."),
            ),
        ],
    );
    assert_eq!(
        legacy_missing.collector.error().as_deref(),
        Some(VIBE_READ_ONLY_UNSUPPORTED_MESSAGE)
    );
    assert_eq!(legacy_missing.specs.len(), 2);
}

#[test]
fn concurrent_vibe_runs_with_different_intents_keep_independent_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let plan_host = host.clone();
    let plan = thread::spawn(move || {
        run_vibe_with(
            &plan_host,
            build_request(json!({ "runIntent": "plan" })),
            vec![reply("ok")],
        )
        .specs
    });
    let write = run_vibe_with(
        &host,
        with_mode(build_request(json!({})), Mode::FullAuto),
        vec![reply("ok")],
    )
    .specs;
    let plan = plan.join().unwrap();
    assert_eq!(arg_after(&plan[0].args, "--agent"), ["ask"]);
    assert_eq!(arg_after(&write[0].args, "--agent"), ["smart-approve"]);
    assert!(!write[0].args.contains(&"--enabled-tools".to_string()));
}

fn vibe_env(spec: &CommandSpec) -> Vec<(String, String)> {
    spec.env
        .as_ref()
        .unwrap()
        .iter()
        .filter(|(key, _)| key.starts_with("VIBE_"))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[test]
fn vibe_plan_turns_keep_the_selected_model_and_reasoning_environment() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let plan = run_vibe_with(
        &host,
        build_request(json!({
            "runIntent": "plan",
            "route": {
                "providerId": "mistral",
                "modelId": "mistral-medium-3.5",
                "backendKind": "mistral-vibe-cli-auth",
            },
        })),
        vec![reply("ok")],
    );
    let normal = run_vibe_with(&host, build_request(json!({})), vec![reply("ok")]);
    let plan_env = vibe_env(&plan.specs[0]);
    assert_eq!(plan_env, vibe_env(&normal.specs[0]));
    // Only `VIBE_HOME` came from the surroundings; the routed model added the rest.
    assert!(plan_env.iter().any(|(key, _)| key == "VIBE_MODELS"));
    assert!(plan_env.iter().any(|(key, _)| key == "VIBE_ACTIVE_MODEL"));
}

#[test]
fn a_vibe_plans_session_stays_resumable_by_the_approved_execution_turn() {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let plan = build_request(json!({ "runIntent": "plan" }));
    let specs = Arc::new(Mutex::new(Vec::new()));
    let collector = Arc::new(Collector::default());
    let runner = fake_runner(
        specs,
        vec![attempt(
            vec![
                vibe3_todo_effect(),
                vibe3_record(
                    json!({ "id": "a1", "type": "message", "role": "assistant", "content": "Prose plan." }),
                ),
            ],
            completed(""),
        )],
    );
    // The real session search: the stream names the session, so it never runs.
    let _cancel = run_mistral_vibe(
        plan.clone(),
        collector.clone(),
        MistralVibeDeps {
            runner: Some(runner),
            resolve_executable: Some(Arc::new(|_cwd: &str| Ok(Some("/bin/vibe".to_string())))),
            ..MistralVibeDeps::new(host.clone())
        },
    );
    collector.wait();
    let response = collector.response().unwrap();
    assert!(response.starts_with("## Todo steps (Vibe)"));
    let sessions = serde_json::to_value(collector.native_sessions()).unwrap();
    let execution = with_mode(
        build_request(json!({
            "runIntent": "approved-execution",
            "conversationHistory": [
                { "role": "user", "content": plan.prompt },
                { "role": "assistant", "content": response },
            ],
            "nativeSessions": sessions,
        })),
        Mode::AutoEdit,
    );
    assert_eq!(
        native_continuation(&execution, ExternalSessionSource::Vibe)
            .map(|session| session.session_id)
            .as_deref(),
        Some("bb5733d2-5e9f-402a-72bc-8f433130b951")
    );
}

// ─── Reasoning levels ────────────────────────────────────────────────────────────────────

/// A run on `descriptor` with `level` picked. It has to reach `vibe`: a level never ends it.
fn run_picked(descriptor: &ProviderModel, level: Option<&str>) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let host = isolated_host(&dir);
    let request = build_request(json!({
        "route": {
            "providerId": "mistral",
            "modelId": descriptor.model_id,
            "backendKind": "mistral-vibe-cli-auth",
            "reasoning": level,
        },
        "modelDescriptor": ubume_json::to_value(descriptor).unwrap(),
    }));
    run_vibe_with(&host, request, vec![attempt(Vec::new(), completed(""))])
}

/// The model entry the fake `vibe` is started with when `level` is picked for `descriptor`.
fn entry_vibe_gets(descriptor: &ProviderModel, level: Option<&str>) -> Value {
    let outcome = run_picked(descriptor, level);
    let env = outcome.specs[0].env.as_ref().expect("an environment");
    let models = env.get("VIBE_MODELS").expect("VIBE_MODELS");
    ubume_json::parse(models).unwrap()[0].clone()
}

/// The API's model `magistral` with these capabilities.
fn api_model(capabilities: Value) -> ProviderModel {
    parse_mistral_models(&json!({ "data": [{ "id": "magistral", "capabilities": capabilities }] }))
        .unwrap()
        .remove(0)
}

/// The model Vibe reports for `entry`, as the picker gets it.
fn reported(entry: Value) -> ProviderModel {
    parse_vibe_effective_models(&json!({ "models": [entry] }))
        .unwrap()
        .models
        .remove(1)
}

#[test]
fn vibe_gets_the_picked_level_of_the_ones_it_reports() {
    let model = reported(json!({
        "name": "devstral", "alias": "devstral", "provider": "mistral",
        "thinking": "low", "thinking_levels": ["off", "low", "max"],
    }));
    for (picked, sent) in [(Some("max"), "max"), (Some("off"), "off"), (None, "low")] {
        let entry = entry_vibe_gets(&model, picked);
        assert_eq!(entry["thinking"], sent, "{picked:?}");
        assert_eq!(entry["thinking_levels"], json!(["off", "low", "max"]));
    }
}

#[test]
fn a_level_vibe_no_longer_reports_does_not_stop_the_run() {
    let model = reported(json!({
        "name": "devstral", "alias": "devstral", "provider": "mistral",
        "thinking": "low", "thinking_levels": ["low", "high"],
    }));
    assert_eq!(entry_vibe_gets(&model, Some("medium"))["thinking"], "low");
}

#[test]
fn an_entry_without_levels_keeps_its_thinking_until_one_is_picked() {
    let configured = reported(json!({
        "name": "devstral", "alias": "devstral", "provider": "mistral", "thinking": "high",
    }));
    let bare = reported(json!({ "name": "devstral", "alias": "devstral", "provider": "mistral" }));
    assert_eq!(entry_vibe_gets(&configured, None)["thinking"], "high");
    assert_eq!(entry_vibe_gets(&bare, None).get("thinking"), None);
    for model in [configured, bare] {
        assert_eq!(entry_vibe_gets(&model, Some("max"))["thinking"], "high");
        assert_eq!(entry_vibe_gets(&model, Some("low"))["thinking"], "low");
    }
}

#[test]
fn a_reasoning_model_from_the_api_gets_no_thinking_setting_by_default() {
    let model = parse_mistral_models(&json!({ "data": [{
        "id": "magistral", "capabilities": { "completion_chat": true, "reasoning": true }
    }] }))
    .unwrap()
    .remove(0);
    let entry = entry_vibe_gets(&model, None);
    assert_eq!(entry.get("thinking"), None);
    assert_eq!(entry.get("thinking_levels"), None);
    // Vibe calls Mistral's `none` `low`.
    for (picked, sent) in [("none", "low"), ("high", "high")] {
        let entry = entry_vibe_gets(&model, Some(picked));
        assert_eq!(entry["thinking"], sent);
        assert_eq!(entry["thinking_levels"], json!(["low", "high"]));
    }
}

/// The models of `VIBE_MODELS` as the static configuration gives them.
fn configured_models(entries: Value) -> Vec<ProviderModel> {
    let dir = tempfile::tempdir().unwrap();
    let mut host = isolated_host(&dir);
    host.env
        .set("VIBE_MODELS", &ubume_json::stringify(&entries));
    list_vibe_configured_models(&host.cwd, &host).models
}

#[test]
fn an_entry_without_levels_gets_the_ones_vibe_takes() {
    let models = configured_models(json!([{ "name": "devstral", "provider": "mistral" }]));
    let ids: Vec<&str> = models[0]
        .supported_reasoning_levels
        .iter()
        .flatten()
        .map(|level| level.id.as_str())
        .collect();
    // No `max`: Vibe before 2.7.6 refuses a configuration that has it.
    assert_eq!(ids, ["off", "low", "medium", "high"]);
    assert_eq!(
        entry_vibe_gets(&models[0], Some("high"))["thinking"],
        "high"
    );
    assert_eq!(
        entry_vibe_gets(&models[0], Some("high")).get("thinking_levels"),
        None
    );
}

#[test]
fn an_entry_claims_a_default_only_when_vibe_would_start_on_it() {
    for (entry, default) in [
        (json!({ "thinking": "medium" }), Some("medium")),
        (json!({}), Some("off")),
        (
            json!({ "thinking": "low", "thinking_levels": ["low", "high"] }),
            Some("low"),
        ),
        (
            json!({ "thinking": "off", "thinking_levels": ["low", "high"] }),
            None,
        ),
        (json!({ "thinking_levels": ["low", "high"] }), None),
        (json!({ "thinking": "silly" }), None),
    ] {
        let mut whole = json!({ "name": "devstral", "provider": "mistral" });
        for (key, value) in entry.as_object().unwrap() {
            whole[key.as_str()] = value.clone();
        }
        let model = configured_models(json!([whole.clone()])).remove(0);
        assert_eq!(model.default_reasoning_level.as_deref(), default, "{entry}");
        let Some(ReasoningControl::Levels {
            r#default: named, ..
        }) = &model.reasoning_control
        else {
            panic!("{entry} has levels");
        };
        assert_eq!(named, default.unwrap_or_default(), "{entry}");
        let probed = reported(whole);
        assert_eq!(
            probed.default_reasoning_level.as_deref(),
            default,
            "{entry}"
        );
    }
}

#[test]
fn a_reasoning_model_from_the_api_claims_no_default() {
    let model = api_model(json!({ "completion_chat": true, "reasoning": true }));
    assert_eq!(model.default_reasoning_level, None);
    let Some(ReasoningControl::Levels { r#default, .. }) = &model.reasoning_control else {
        panic!("levels");
    };
    assert_eq!(r#default, "");
}

#[test]
fn nothing_picked_leaves_a_configured_thinking_setting_alone() {
    for thinking in ["off", "medium"] {
        // As a saved list from the API and the configuration has it: the API's levels, and
        // an entry that lists none of its own.
        let mut model = api_model(json!({ "completion_chat": true, "reasoning": true }));
        model.raw = Tri::Value(json!({ "vibeConfig": {
            "name": "magistral", "alias": "magistral", "provider": "mistral",
            "thinking": thinking,
        }}));
        let entry = entry_vibe_gets(&model, None);
        assert_eq!(entry["thinking"], thinking);
        // Vibe would reset a setting that is not in a list sent with it.
        assert_eq!(entry.get("thinking_levels"), None, "{thinking}");
    }
}

#[test]
fn a_model_the_api_says_nothing_about_is_declared_as_not_thinking() {
    let model = api_model(json!({ "completion_chat": true }));
    let entry = entry_vibe_gets(&model, None);
    assert_eq!(entry["thinking"], "off");
    assert_eq!(entry["thinking_levels"], json!(["off"]));
}

#[test]
fn a_run_says_when_vibe_gets_another_level_than_was_picked() {
    let model = reported(json!({
        "name": "devstral", "alias": "devstral", "provider": "mistral",
        "thinking": "low", "thinking_levels": ["low", "high"],
    }));
    let notices = |level: Option<&str>| {
        run_picked(&model, level)
            .collector
            .progress()
            .into_iter()
            .filter(|update| update.id == "reasoning-level")
            .map(|update| update.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        notices(Some("max")),
        ["devstral does not offer Max reasoning, so High is used."]
    );
    assert!(notices(Some("low")).is_empty());
    assert!(notices(None).is_empty());
}
