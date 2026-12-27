//! The Anthropic runtime against the reference: goldens from `parity/core/claude_anthropic.ts`
//! (helpers, validation with a scripted runner and what follows from it, whole Claude Code
//! runs through a scripted launcher), and the reference's `anthropic.test.ts`: the Messages
//! API against a loopback server, and real Claude Code stand-ins started as child processes.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::models::reasoning_control::{KnownReasoning, ReasoningTool};
use ubume_core::provider_runtime::claude_code_discovery::find_claude_model;
use ubume_core::usage::normalize::build_usage_scope_key;

use ubume_core::cancel::CancelToken;
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers,
};
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceOverride};
use ubume_core::provider_runtime::anthropic::{
    ANTHROPIC_API_TIMEOUT_MS, AnthropicRuntime, AnthropicRuntimeOptions, ClaudeCommandRunner,
    ClaudeDiscoveryPaths, ClaudeLauncher, ClaudeProcess, ValidateAnthropicRouteOptions,
    anthropic_api_timeout_ms, build_claude_stdin_prompt, ensure_claude_stream_json_verbose,
    map_model_id_to_claude_arg, map_reasoning_to_effort,
};
use ubume_core::provider_runtime::execution::ManualTimers;
use ubume_core::provider_runtime::types::{
    ProviderBackendKind, ProviderChatRequest, ProviderModel, ProviderModelDiscoveryResult,
    ProviderRuntime, RefreshModelsOptions,
};
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, SharedRunHandlers, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::time::Zone;
use ubume_core::usage::local_usage_tracker::LocalUsageTracker;
use ubume_core::usage::observed_rate_limits::ObservedRateLimits;
use ubume_core::usage::registry::UsageRegistry;
use ubume_json::{Tri, Value, json};
use ubume_testkit::{LoopbackResponse, LoopbackServer, Report, load_golden};

// ── Shared pieces ────────────────────────────────────────────────────────────────────────

/// Every object's fields in name order and every number as a double: the shared types fix
/// their own field order.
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

struct Sandbox {
    _temp: tempfile::TempDir,
    root: String,
}

impl Sandbox {
    fn new() -> Sandbox {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().display().to_string();
        for dir in ["home", "project", "empty-path"] {
            std::fs::create_dir_all(format!("{root}/{dir}")).unwrap();
        }
        Sandbox { _temp: temp, root }
    }

    fn project(&self) -> String {
        format!("{}/project", self.root)
    }

    fn host(&self, vars: Option<&Value>) -> Host {
        self.host_with_path(vars, &format!("{}/empty-path", self.root))
    }

    /// A host whose search path is `path`: child-process tests need Node for their fake tool.
    fn host_with_path(&self, vars: Option<&Value>, path: &str) -> Host {
        let mut env = Env::new(Platform::current());
        env.set("HOME", &format!("{}/home", self.root));
        env.set("PATH", path);
        env.set("TMPDIR", &format!("{}/tmp", self.root));
        if let Some(vars) = vars.and_then(Value::as_object) {
            for (key, value) in vars {
                env.set(key, value.as_str().unwrap());
            }
        }
        Host::new(
            Platform::current(),
            env,
            &format!("{}/home", self.root),
            &self.project(),
        )
    }

    fn mask(&self, value: &Value) -> Value {
        ubume_json::parse(&ubume_json::stringify(value).replace(&self.root, "<root>")).unwrap()
    }

    fn fill(&self, value: &Value) -> Value {
        ubume_json::parse(&ubume_json::stringify(value).replace("<root>", &self.root)).unwrap()
    }

    fn runtime(&self, host: Host, now: f64) -> AnthropicRuntime {
        let mut options = AnthropicRuntimeOptions::new(host);
        options.clock = Some(Arc::new(ManualClock::new(now)));
        options.discovery_paths = ClaudeDiscoveryPaths {
            metadata_paths: None,
            managed_settings_path: Some(format!("{}/managed/managed-settings.json", self.root)),
        };
        AnthropicRuntime::new(options)
    }
}

/// The reference's base request with `overrides` applied; `mode` sets the runtime mode.
fn request(sandbox: &Sandbox, overrides: &Value) -> ProviderChatRequest {
    let mut runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::current(),
    ))
    .unwrap();
    let mut overrides = sandbox.fill(overrides);
    if let Some(mode) = overrides.as_object_mut().unwrap().shift_remove("mode") {
        runtime["mode"] = mode;
    }
    let mut request = json!({
        "prompt": "Say hi.",
        "route": {
            "providerId": "anthropic",
            "modelId": "claude-sonnet-4-20250514",
            "backendKind": "anthropic-api-key",
            "reasoning": "high",
        },
        "runtime": runtime,
        "workspaceRoot": sandbox.project(),
        "projectInstructions": { "path": "AGENTS.md", "content": "Be brief." },
    });
    for (key, value) in overrides.as_object().unwrap() {
        request[key.as_str()] = value.clone();
    }
    serde_json::from_value(request.clone())
        .unwrap_or_else(|error| panic!("{error}: {}", ubume_json::stringify(&request)))
}

/// A command result from the reference's JSON shape.
fn command_result(value: &Value) -> CommandResult {
    let mut result = CommandResult::completed();
    if let Some(status) = value["status"].as_str() {
        result.status = CommandStatus::from_id(status).unwrap();
    }
    if value
        .as_object()
        .is_some_and(|record| record.contains_key("exitCode"))
    {
        result.exit_code = value["exitCode"].as_i64();
    }
    result.stdout = value["stdout"].as_str().unwrap_or_default().to_string();
    result.stderr = value["stderr"].as_str().unwrap_or_default().to_string();
    result.user_message = value["userMessage"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    result.error_code = value["errorCode"].as_str().map(str::to_string);
    result
}

fn rule_runner(scenario: &Value, calls: Arc<Mutex<Vec<Value>>>) -> ClaudeCommandRunner {
    let scenario = scenario.clone();
    Arc::new(move |spec: CommandSpec| {
        calls.lock().unwrap().push(json!({
            "executable": spec.executable,
            "args": spec.args,
            "cwd": spec.cwd,
            "timeoutMs": spec.timeout_ms,
        }));
        let rule = scenario["rules"].as_array().unwrap().iter().find(|rule| {
            match rule["exe"].as_str() {
                Some(exe) if exe != spec.executable => return false,
                None if spec.executable == "where.exe" => return false,
                _ => {}
            }
            rule["args"].as_array().is_none_or(|wanted| {
                wanted
                    .iter()
                    .enumerate()
                    .all(|(index, arg)| spec.args.get(index).map(String::as_str) == arg.as_str())
            })
        });
        Ok(command_result(
            rule.map_or(&scenario["fallback"], |rule| &rule["result"]),
        ))
    })
}

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

/// Records events in the reference's shape and notices the end of the run.
#[derive(Default)]
struct Recorder {
    log: Mutex<Vec<Value>>,
    ended: Latch,
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        let entry = match event {
            ProviderEvent::Progress(update) => {
                json!(["progress", update.id, update.source.id(), update.text])
            }
            ProviderEvent::AssistantDelta(text) => json!(["delta", text]),
            ProviderEvent::FinalAnswerObserved(text) => json!(["final", text]),
            ProviderEvent::ToolActivity(activity) => {
                json!(["tool", recorded_tool(activity)])
            }
            ProviderEvent::NativeSession(session) => {
                json!(["native", serde_json::to_value(&session).unwrap()])
            }
            ProviderEvent::ContextUsage(usage) => {
                json!(["usage", serde_json::to_value(&usage).unwrap()])
            }
            ProviderEvent::Response(text) => {
                self.ended.set();
                json!(["response", text])
            }
            ProviderEvent::Error {
                message,
                raw_output,
                failure,
            } => {
                self.ended.set();
                json!([
                    "error",
                    message,
                    raw_output,
                    failure.map(|failure| serde_json::to_value(&failure).unwrap())
                ])
            }
            _ => return,
        };
        self.log.lock().unwrap().push(entry);
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ubume_core::providers::types::ToolApprovalDecision::Deny)
    }
}

impl Recorder {
    fn finished(&self) -> Vec<Value> {
        assert!(
            self.ended.wait_timeout(Duration::from_secs(10)),
            "the run reported neither a response nor an error"
        );
        std::thread::sleep(Duration::from_millis(30));
        self.log.lock().unwrap().clone()
    }
}

/// A stand-in process whose result is already known; it never writes output as it runs.
struct Finished(CommandResult);

impl ClaudeProcess for Finished {
    fn wait(&self) -> CommandResult {
        self.0.clone()
    }

    fn stopped(&self) -> Latch {
        Latch::already_set()
    }

    fn cancel(&self) {}
}

fn scripted_launcher(attempts: Vec<Value>, specs: Arc<Mutex<Vec<Value>>>) -> ClaudeLauncher {
    let attempt = Arc::new(AtomicUsize::new(0));
    Arc::new(move |spec: CommandSpec, _handlers: CommandStreamHandlers| {
        specs.lock().unwrap().push(json!({
            "executable": spec.executable,
            "args": spec.args,
            "cwd": spec.cwd,
            "timeoutMs": spec.timeout_ms,
            "stdinData": spec.stdin_data,
            "keepStdinOpen": spec.keep_stdin_open,
            "effortEnv": spec.env.as_ref().and_then(|env| env.get("CLAUDE_CODE_EFFORT_LEVEL")),
        }));
        let index = attempt
            .fetch_add(1, Ordering::SeqCst)
            .min(attempts.len() - 1);
        Ok(Box::new(Finished(command_result(&attempts[index]))) as Box<dyn ClaudeProcess>)
    })
}

fn models(value: &Value) -> Option<Vec<ProviderModel>> {
    value
        .as_array()
        .map(|_| serde_json::from_value(value.clone()).unwrap())
}

/// A deliberate difference: the direct API's default deadline is ten minutes, not two, because
/// one answer may now be 16,000 tokens long, thinking included.
fn expected_timeout(reference: f64) -> f64 {
    if reference == 120_000.0 {
        ANTHROPIC_API_TIMEOUT_MS
    } else {
        reference
    }
}

/// A deliberate difference: where the reference refuses a run with this message, the model
/// does not offer the effort, so the run goes ahead at the next lower one it does offer, or at
/// none when it has none.
fn is_effort_refusal(message: &Value) -> bool {
    message
        .as_str()
        .is_some_and(|message| message.contains("does not advertise effort"))
}

/// The level a run takes for the one its route names.
fn settled_level(request: &ProviderChatRequest, listed: &[ProviderModel]) -> String {
    let models = match &request.model_descriptor {
        Some(descriptor) => std::slice::from_ref(descriptor),
        None => listed,
    };
    let picked = request.route.reasoning.as_deref().unwrap_or_default();
    KnownReasoning::from(find_claude_model(&request.route.model_id, models))
        .settle(ReasoningTool::ClaudeCode, picked)
}

/// The API cases whose model does not offer the level they name (`xhigh`, or `high` with spaces
/// around it): the reference sends no effort for them, and `high` is sent now.
const SENT_HIGH: [&str; 13] = [
    "random 3",
    "random 9",
    "random 12",
    "random 51",
    "random 63",
    "random 80",
    "random 88",
    "random 91",
    "random 102",
    "random 106",
    "random 107",
    "random 117",
    "random 119",
];

/// The command lines without the level: its flag, its value and the variable that repeats it.
fn without_effort(args: &mut Vec<Value>) {
    if let Some(at) = args.iter().position(|arg| arg == "--effort") {
        args.drain(at..(at + 2).min(args.len()));
    }
}

/// `body` with `output_config.effort` where the request writes it, after the token limit.
fn with_effort(body: &Value, effort: &str) -> Value {
    let mut written = ubume_json::Object::new();
    for (key, value) in body.as_object().unwrap() {
        written.insert(key.clone(), value.clone());
        if key == "max_tokens" {
            written.insert("output_config".into(), json!({ "effort": effort }));
        }
    }
    Value::Object(written)
}

// ── Goldens ──────────────────────────────────────────────────────────────────────────────

#[test]
fn helpers_match_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic.json");
    let mut report = Report::default();
    for case in golden["efforts"].as_array().unwrap() {
        report.check(
            || format!("effort {}", case["reasoning"]),
            json!(map_reasoning_to_effort(case["reasoning"].as_str())),
            case["effort"].clone(),
        );
    }
    for case in golden["verbose"].as_array().unwrap() {
        let args: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
        report.check(
            || format!("verbose {args:?}"),
            json!(ensure_claude_stream_json_verbose(args.clone())),
            case["result"].clone(),
        );
    }
    for case in golden["timeouts"].as_array().unwrap() {
        let config = match &case["apiTimeoutMs"] {
            Value::String(text) if text == "absent" => None,
            // Labels for the non-finite numbers JSON cannot hold; any other text is a value
            // of the wrong type, which the typed field cannot hold either.
            Value::String(text) => Some(ProviderWorkspaceOverride {
                api_timeout_ms: match text.as_str() {
                    "NaN" => Some(f64::NAN),
                    "Infinity" => Some(f64::INFINITY),
                    "-Infinity" => Some(f64::NEG_INFINITY),
                    _ => None,
                },
                ..Default::default()
            }),
            other => Some(ProviderWorkspaceOverride {
                api_timeout_ms: other.as_f64(),
                ..Default::default()
            }),
        };
        report.check(
            || format!("timeout {}", case["apiTimeoutMs"]),
            json!(anthropic_api_timeout_ms(config.as_ref())),
            json!(expected_timeout(case["result"].as_f64().unwrap())),
        );
    }
    report.check(
        || "timeout without config".to_string(),
        anthropic_api_timeout_ms(None),
        expected_timeout(golden["noConfigTimeout"].as_f64().unwrap()),
    );
    report.finish("anthropic helpers");
}

#[cfg(unix)]
#[test]
fn validation_and_its_consequences_match_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();
    for case in golden["validationRuns"].as_array().unwrap() {
        let scenario = &case["scenario"];
        let name = scenario["name"].as_str().unwrap().to_string();
        let sandbox = Sandbox::new();
        let runtime = sandbox.runtime(sandbox.host(Some(&scenario["env"])), now);
        runtime.reset_for_tests(None);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let validation = runtime.validate_anthropic_route(&ValidateAnthropicRouteOptions {
            cwd: sandbox.project(),
            command_runner: Some(rule_runner(scenario, Arc::clone(&calls))),
            timeout_ms: scenario["timeoutMs"].as_f64(),
            configured_path: scenario["configuredPath"].as_str().map(str::to_string),
        });
        // Ubume also asks a signed-in Claude Code with stream-json input for its models
        // (`initialize`), which the reference never does. No scripted runner answers it, so
        // that one call is left out; the rest is compared as before.
        let calls: Vec<Value> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| {
                let asked = [
                    &ubume_core::provider_runtime::claude_code_control::CLAUDE_CONTROL_ARGS[..],
                    &["--setting-sources", "user"],
                ]
                .concat();
                call["args"] != json!(asked)
            })
            .cloned()
            .collect();
        let calls = Value::Array(calls);
        report.check(
            || format!("{name}: calls"),
            text(&sandbox.mask(&calls)),
            text(&case["calls"]),
        );
        report.check(
            || format!("{name}: validation"),
            text(&sandbox.mask(&serde_json::to_value(&validation).unwrap())),
            text(&case["validation"]),
        );
        report.check(
            || format!("{name}: models"),
            text(&serde_json::to_value(runtime.discover_models()).unwrap()),
            text(&case["models"]),
        );
        for (index, described) in case["described"].as_array().unwrap().iter().enumerate() {
            let overrides = &described["overrides"];
            let request = request(&sandbox, overrides);
            let args = |built: Result<Vec<String>, String>| match built {
                Ok(args) => json!({ "args": args }),
                Err(error) => json!({ "error": error }),
            };
            let permission = runtime.claude_permission_mode_for(&request);
            let backends: Vec<&str> = [
                ProviderBackendKind::ClaudeCodeAuth,
                ProviderBackendKind::AnthropicApiKey,
                ProviderBackendKind::Unavailable,
            ]
            .into_iter()
            .map(|kind| {
                runtime
                    .resolve_anthropic_execution_backend(kind, request.provider_config.as_ref())
                    .id()
            })
            .collect();
            let mut got = json!({
                "overrides": overrides,
                "streaming": args(runtime.build_claude_code_args(&request)),
                "plain": args(runtime.build_claude_code_plain_text_args(&request)),
                "stdinPrompt": build_claude_stdin_prompt(&request),
                "hostApprovals": runtime.claude_uses_host_approvals(&request),
                "permission": { "mode": permission.mode.id(), "requested": permission.requested.id() },
                "backends": backends,
            });
            // Where the reference refuses it holds no command line. Ours is held against the
            // one with no level picked, which other cases hold against the reference.
            let mut want = described.clone();
            let level = settled_level(&request, &runtime.active_models());
            let mut unpicked = request.clone();
            unpicked.route.reasoning = None;
            for (key, built) in [
                ("streaming", args(runtime.build_claude_code_args(&unpicked))),
                (
                    "plain",
                    args(runtime.build_claude_code_plain_text_args(&unpicked)),
                ),
            ] {
                if !is_effort_refusal(&want[key]["error"]) {
                    continue;
                }
                want[key] = sandbox.mask(&built);
                if let Some(line) = got[key]["args"].as_array_mut() {
                    let named = line
                        .iter()
                        .position(|arg| arg == "--effort")
                        .and_then(|at| line.get(at + 1))
                        .and_then(Value::as_str);
                    assert_eq!(
                        named,
                        Some(level.as_str()).filter(|level| !level.is_empty()),
                        "{name}: {overrides}"
                    );
                    without_effort(line);
                }
            }
            report.check(
                || format!("{name}: request {index} {overrides}"),
                text(&sandbox.mask(&got)),
                text(&want),
            );
        }
    }
    report.finish("anthropic validation");
}

#[cfg(unix)]
#[test]
fn claude_code_runs_match_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();
    for case in golden["runs"].as_array().unwrap() {
        let scenario = &case["scenario"];
        let name = scenario["name"].as_str().unwrap().to_string();
        let sandbox = Sandbox::new();
        // The reference's runs finish within a millisecond, so their elapsed times read zero;
        // a clock that stands still keeps that true however slowly this machine starts threads.
        let options = || {
            let mut options = AnthropicRuntimeOptions::new(sandbox.host(Some(&scenario["env"])));
            options.clock = Some(Arc::new(ManualClock::new(now)));
            options.execution_clock = Some(Arc::new(ManualTimers::new()));
            options.discovery_paths = ClaudeDiscoveryPaths {
                metadata_paths: None,
                managed_settings_path: Some(format!(
                    "{}/managed/managed-settings.json",
                    sandbox.root
                )),
            };
            options
        };
        let runtime = AnthropicRuntime::new(options());
        runtime.reset_for_tests(models(&scenario["models"]));
        let request = request(&sandbox, &scenario["overrides"]);
        let level = settled_level(&request, &runtime.active_models());
        // The reference also records the request's route afterwards, to show a rejected
        // effort is not lowered in place; here the run owns its request, so the caller's
        // route cannot change and there is nothing to compare.
        let executable = match &scenario["executable"] {
            Value::Null if scenario.as_object().unwrap().contains_key("executable") => None,
            Value::String(path) => Some(path.clone()),
            _ => Some("claude".to_string()),
        };
        let run = |runtime: &AnthropicRuntime, request: ProviderChatRequest| {
            let specs = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::new(Recorder::default());
            runtime.run_claude_code_with_runner(
                request,
                Arc::clone(&recorder) as SharedRunHandlers,
                Some(scripted_launcher(
                    scenario["attempts"].as_array().unwrap().clone(),
                    Arc::clone(&specs),
                )),
                executable.clone(),
            );
            let events = Value::Array(recorder.finished());
            let specs = specs.lock().unwrap().clone();
            (specs, events)
        };
        let mut unpicked = request.clone();
        unpicked.route.reasoning = None;
        let (mut specs, events) = run(&runtime, request);
        if is_effort_refusal(&case["events"][0][1]) {
            // The reference starts nothing, so it recorded no command. Ours are held against
            // the run of the same scenario with no level picked, which goes the way other
            // cases hold against the reference: the number of attempts, the arguments, the
            // prompt and what goes to standard input are the same, `--effort` aside.
            let other = AnthropicRuntime::new(options());
            other.reset_for_tests(models(&scenario["models"]));
            let (mut baseline, _) = run(&other, unpicked);
            let want = Some(level.as_str()).filter(|level| !level.is_empty());
            let named = specs.iter().all(|spec| {
                let args: Vec<String> = serde_json::from_value(spec["args"].clone()).unwrap();
                spec["effortEnv"].as_str() == want && value_after(&args, "--effort") == want
            });
            for spec in specs.iter_mut().chain(&mut baseline) {
                without_effort(spec["args"].as_array_mut().unwrap());
                spec["effortEnv"] = Value::Null;
            }
            let refused = events
                .as_array()
                .unwrap()
                .iter()
                .any(|event| is_effort_refusal(&event[1]));
            report.check(
                || format!("{name}: level"),
                (specs.is_empty(), named, refused),
                (false, true, false),
            );
            report.check(
                || format!("{name}: specs but for the level"),
                text(&sandbox.mask(&Value::Array(specs))),
                text(&sandbox.mask(&Value::Array(baseline))),
            );
        } else {
            report.check(
                || format!("{name}: specs"),
                text(&sandbox.mask(&Value::Array(specs))),
                text(&case["specs"]),
            );
            report.check(
                || format!("{name}: events"),
                text(&sandbox.mask(&events)),
                text(&case["events"]),
            );
        }
        report.check(
            || format!("{name}: models after"),
            text(&serde_json::to_value(runtime.discover_models().models).unwrap()),
            text(&case["models"]),
        );
    }
    report.finish("anthropic runs");
}

/// Replaces the golden's `<origin>` (the reference's `http://127.0.0.1:41999`) with `origin` in
/// every string.
fn with_origin(value: &Value, origin: &str) -> Value {
    ubume_json::parse(&ubume_json::stringify(value).replace("<origin>", origin)).unwrap()
}

fn observed_json(observed: Option<ObservedRateLimits>) -> Value {
    let Some(observed) = observed else {
        return Value::Null;
    };
    let mut windows = ubume_json::Object::new();
    for (kind, window) in &observed.windows {
        let mut entry = ubume_json::Object::new();
        if let Some(limit) = window.limit {
            entry.insert("limit".into(), json!(limit));
        }
        if let Some(remaining) = window.remaining {
            entry.insert("remaining".into(), json!(remaining));
        }
        if let Some(reset) = &window.reset {
            entry.insert("reset".into(), json!(reset));
        }
        windows.insert(kind.clone(), Value::Object(entry));
    }
    json!({ "observedAt": observed.observed_at, "windows": windows })
}

#[test]
fn api_runs_match_the_reference() {
    let golden: Value = load_golden("core", "claude_anthropic_api.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();
    for case in golden["runs"].as_array().unwrap() {
        let scenario = &case["scenario"];
        let name = scenario["name"].as_str().unwrap().to_string();
        let reply = scenario["reply"].clone();
        let server = LoopbackServer::start(move |_| {
            let mut response = LoopbackResponse::status(reply["status"].as_u64().unwrap() as u16)
                .body(reply["body"].as_str().unwrap());
            for (key, value) in reply["headers"].as_object().into_iter().flatten() {
                response = response.header(key, value.as_str().unwrap());
            }
            response
        });
        let origin = server.url().to_string();
        let unmask = |text: &str| text.replace(&origin, "<origin>");
        let sandbox = Sandbox::new();
        let env = with_origin(&scenario["env"], &origin);
        let harness_calls = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::clone(&harness_calls);
        let harness = scenario["harness"].clone();
        let mut options = AnthropicRuntimeOptions::new(sandbox.host(Some(&env)));
        options.clock = Some(Arc::new(ManualClock::new(now)));
        options.zone = Zone::UTC;
        options.local_harness = Some(Arc::new(move |request: ProviderChatRequest, _, _| {
            calls.lock().unwrap().push(json!({
                "route": serde_json::to_value(&request.route).unwrap(),
                "localConfig": serde_json::to_value(&request.local_config).unwrap(),
                "prompt": request.prompt,
            }));
            match harness["kind"].as_str() {
                Some("fail") => Err(harness["message"].as_str().unwrap().to_string()),
                Some("answer") => Ok(harness["text"].as_str().unwrap().to_string()),
                _ => Ok("Agent answer".to_string()),
            }
        }));
        let runtime = AnthropicRuntime::new(options);
        let request = request(&sandbox, &with_origin(&scenario["overrides"], &origin));
        let scope = build_usage_scope_key(
            &ubume_core::provider_runtime::types::ProviderRoute {
                backend_kind: ProviderBackendKind::AnthropicApiKey,
                ..request.route.clone()
            },
            request.provider_config.as_ref(),
        );
        let recorder = Arc::new(Recorder::default());
        runtime.run(request, Arc::clone(&recorder) as SharedRunHandlers);
        let events = recorder.finished();
        let requests: Vec<Value> = server
            .requests()
            .iter()
            .map(|request| {
                json!({
                    "url": format!("<origin>{}", request.path),
                    "method": request.method,
                    "headers": {
                        "Content-Type": request.header("content-type"),
                        "x-api-key": request.header("x-api-key"),
                        "anthropic-version": request.header("anthropic-version"),
                    },
                    "body": ubume_json::parse(&request.body_text()).unwrap(),
                })
            })
            .collect();
        // Two deliberate differences. The reference allows 1,024 tokens, which thinking alone
        // can use up; these requests name no model limit. And it leaves out a level the model
        // does not offer, where the next lower one is sent now.
        let mut want = case["requests"].clone();
        for request in want.as_array_mut().unwrap() {
            if request["body"]["max_tokens"] == 1024 {
                request["body"]["max_tokens"] = 8192.into();
            }
            if SENT_HIGH.contains(&name.as_str()) {
                assert_eq!(request["body"].get("output_config"), None, "{name}");
                request["body"] = with_effort(&request["body"], "high");
            }
        }
        report.check(
            || format!("{name}: requests"),
            unmask(&ubume_json::stringify(&Value::Array(requests))),
            ubume_json::stringify(&want),
        );
        report.check(
            || format!("{name}: events"),
            unmask(&text(&Value::Array(events))),
            text(&case["events"]),
        );
        report.check(
            || format!("{name}: harness"),
            unmask(&text(&Value::Array(harness_calls.lock().unwrap().clone()))),
            text(&case["harnessCalls"]),
        );
        report.check(
            || format!("{name}: scope"),
            unmask(&scope),
            case["scopeKey"].as_str().unwrap().to_string(),
        );
        report.check(
            || format!("{name}: observed"),
            text(&observed_json(runtime.rate_limits().get(&scope))),
            text(&case["observed"]),
        );
    }
    report.finish("anthropic api runs");
}

// ── The reference's tests: the Messages API ──────────────────────────────────────────────

fn api_request(sandbox: &Sandbox, base_url: &str, timeout_ms: Option<f64>) -> ProviderChatRequest {
    let mut config = json!({ "apiKey": "test-anthropic-key", "baseUrl": base_url });
    if let Some(timeout) = timeout_ms {
        config["apiTimeoutMs"] = json!(timeout);
    }
    request(sandbox, &json!({ "providerConfig": config }))
}

/// Runs one Messages API request against `server`; the events, once the run has ended.
fn run_api(server: &LoopbackServer, timeout_ms: Option<f64>) -> Vec<Value> {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(
        sandbox.host(Some(&json!({ "CLAUDE_EXECUTABLE": "/missing/claude" }))),
        0.0,
    );
    let recorder = Arc::new(Recorder::default());
    runtime.run(
        api_request(&sandbox, server.url(), timeout_ms),
        Arc::clone(&recorder) as SharedRunHandlers,
    );
    recorder.finished()
}

fn outcome(events: &[Value]) -> &Value {
    events
        .iter()
        .find(|event| event[0] == "response" || event[0] == "error")
        .expect("an outcome")
}

#[test]
fn prompts_go_through_the_messages_api() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::json(
            200,
            &json!({ "content": [{ "type": "text", "text": "Hi from Claude." }] }),
        )
    });
    let events = run_api(&server, None);
    assert_eq!(outcome(&events), &json!(["response", "Hi from Claude."]));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/messages");
    assert_eq!(requests[0].header("x-api-key"), Some("test-anthropic-key"));
    assert_eq!(requests[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(requests[0].json()["model"], "claude-sonnet-4-20250514");
}

#[test]
fn the_api_deadline_covers_a_server_that_never_answers() {
    let started = Instant::now();
    let server = LoopbackServer::start(|_| LoopbackResponse::status(200).then_stall());
    let events = run_api(&server, Some(150.0));
    let error = outcome(&events);
    assert_eq!(error[0], "error");
    assert!(
        error[1].as_str().unwrap().contains("timed out after 0.15s"),
        "{error}"
    );
    assert_eq!(error[3]["kind"], "network");
    assert_eq!(
        server.requests().len(),
        1,
        "a timed-out POST is never retried"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn the_api_deadline_covers_a_body_that_stops() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::stream("application/json", [r#"{"content":["#], Duration::ZERO)
            .then_stall()
    });
    let events = run_api(&server, Some(150.0));
    let error = outcome(&events);
    assert_eq!(error[0], "error");
    assert!(error[1].as_str().unwrap().contains("timed out"), "{error}");
}

#[test]
fn api_failures_are_classified() {
    let auth = LoopbackServer::start(|_| {
        LoopbackResponse::json(
            401,
            &json!({ "error": { "type": "authentication_error", "message": "invalid x-api-key" } }),
        )
    });
    assert_eq!(outcome(&run_api(&auth, None))[3]["kind"], "authentication");

    let limited = LoopbackServer::start(|_| {
        LoopbackResponse::json(
            429,
            &json!({ "error": { "type": "rate_limit_error", "message": "slow down" } }),
        )
        .header("retry-after", "7")
    });
    let failure = outcome(&run_api(&limited, None))[3].clone();
    assert_eq!(failure["kind"], "rate-limit");
    assert_eq!(failure["retryAfterMs"].as_f64(), Some(7000.0));
    assert_eq!(limited.requests().len(), 1);

    let unavailable = LoopbackServer::start(|_| LoopbackResponse::text(503, "upstream down"));
    assert_eq!(
        outcome(&run_api(&unavailable, None))[3]["kind"],
        "temporary"
    );

    let garbage = LoopbackServer::start(|_| LoopbackResponse::text(200, "<html>gateway</html>"));
    let error = outcome(&run_api(&garbage, None)).clone();
    assert_eq!(error[0], "error");
    assert!(
        error[1]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("invalid response body"),
        "{error}"
    );
}

#[test]
fn cancelling_an_api_request_stops_it_without_an_outcome() {
    let server = LoopbackServer::start(|_| LoopbackResponse::status(200).then_stall());
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let recorder = Arc::new(Recorder::default());
    let cancel = runtime
        .run(
            api_request(&sandbox, server.url(), None),
            Arc::clone(&recorder) as SharedRunHandlers,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.requests().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    cancel.cancel();
    assert!(!recorder.ended.wait_timeout(Duration::from_millis(300)));
    let outcomes: Vec<Value> = recorder
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event[0] == "response" || event[0] == "error")
        .cloned()
        .collect();
    assert!(outcomes.is_empty(), "{outcomes:?}");
}

#[test]
fn cancelling_an_api_request_closes_its_connection() {
    // The reference's server never answers and watches its socket close.
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Latch::new();
    let closed = Latch::new();
    let (seen, gone) = (accepted.clone(), closed.clone());
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        seen.set();
        let mut buffer = [0u8; 4096];
        loop {
            match socket.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        gone.set();
    });
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let recorder = Arc::new(Recorder::default());
    let cancel = runtime
        .run(
            api_request(&sandbox, &url, None),
            Arc::clone(&recorder) as SharedRunHandlers,
        )
        .unwrap();
    assert!(accepted.wait_timeout(Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!closed.is_set());
    cancel.cancel();
    assert!(
        closed.wait_timeout(Duration::from_secs(5)),
        "the in-flight request is aborted, not left running"
    );
    assert!(!recorder.ended.wait_timeout(Duration::from_millis(100)));
}

#[test]
fn api_rate_limit_headers_are_recorded_for_usage() {
    let server = LoopbackServer::start(|_| {
        LoopbackResponse::json(429, &json!({ "error": { "type": "rate_limit_error" } }))
            .header("anthropic-ratelimit-requests-limit", "50")
            .header("anthropic-ratelimit-requests-remaining", "0")
            .header("anthropic-ratelimit-requests-reset", "2026-10-09T12:01:00Z")
    });
    let sandbox = Sandbox::new();
    let host = sandbox.host(None);
    let runtime = sandbox.runtime(host.clone(), 0.0);
    let request = api_request(&sandbox, server.url(), None);
    let (route, provider_config) = (request.route.clone(), request.provider_config.clone());
    let recorder = Arc::new(Recorder::default());
    runtime.run(request, Arc::clone(&recorder) as SharedRunHandlers);
    let error = outcome(&recorder.finished()).clone();
    assert!(error[1].as_str().unwrap().contains("HTTP 429"), "{error}");
    assert_eq!(server.requests().len(), 1);
    let usage = UsageRegistry::new(host, runtime.clone(), LocalUsageTracker::default());
    let target = usage.resolve_usage_target(&route, provider_config.as_ref());
    assert_eq!(target.adapter.id(), "anthropic-api");
    let observed = runtime
        .rate_limits()
        .get(&target.scope_key)
        .expect("observed limits");
    let window = &observed.windows["requests"];
    assert_eq!(window.limit, Some(50.0));
    assert_eq!(window.remaining, Some(0.0));
    assert_eq!(window.reset.as_deref(), Some("2026-10-09T12:01:00Z"));
}

#[test]
fn a_redirect_from_the_messages_api_is_never_followed_with_the_key() {
    // The first server redirects to the second; the key must never reach the second.
    let second = LoopbackServer::start(|_| LoopbackResponse::json(200, &json!({ "content": [] })));
    let target = format!("{}/v1/messages", second.url());
    let first =
        LoopbackServer::start(move |_| LoopbackResponse::status(302).header("location", &target));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let recorder = Arc::new(Recorder::default());
    runtime.run(
        api_request(&sandbox, first.url(), None),
        Arc::clone(&recorder) as SharedRunHandlers,
    );
    let error = outcome(&recorder.finished()).clone();
    assert!(error[1].as_str().unwrap().contains("HTTP 302"), "{error}");
    assert_eq!(first.requests().len(), 1);
    assert!(
        second.requests().is_empty(),
        "the redirect target saw a request: {:?}",
        second
            .requests()
            .iter()
            .map(|r| r.headers.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn api_deadlines_reject_unusable_values() {
    for value in [f64::NAN, f64::INFINITY, 0.0, -1.0, 1.5, 2_147_483_648.0] {
        let config = ProviderWorkspaceOverride {
            api_timeout_ms: Some(value),
            ..Default::default()
        };
        assert_eq!(
            anthropic_api_timeout_ms(Some(&config)),
            ANTHROPIC_API_TIMEOUT_MS
        );
    }
    let config = ProviderWorkspaceOverride {
        api_timeout_ms: Some(45000.0),
        ..Default::default()
    };
    assert_eq!(anthropic_api_timeout_ms(Some(&config)), 45000.0);
}

// ── The reference's tests: models ────────────────────────────────────────────────────────

#[test]
fn model_ids_pass_through_unchanged() {
    for id in [
        "sonnet",
        "opus",
        "haiku",
        "claude-sonnet-4-20250514",
        "claude-opus-4-5",
        "my-custom-model",
    ] {
        assert_eq!(map_model_id_to_claude_arg(id), id);
    }
}

#[test]
fn the_fallback_aliases_are_listed_before_any_validation() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let result = runtime.discover_models();
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["status"], "ready");
    let ids: Vec<&str> = result
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect();
    for alias in ["sonnet", "opus", "haiku", "fable"] {
        assert!(ids.contains(&alias), "{ids:?}");
    }
    for model in &result.models {
        assert!(!model.model_id.starts_with("gpt-"));
        assert_eq!(model.supported_reasoning_levels, None);
        assert_eq!(model.effort_verified, Some(false));
    }
}

#[cfg(unix)]
#[test]
fn a_failed_refresh_keeps_the_previous_capability_data() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(
        sandbox.host(Some(
            &json!({ "CLAUDE_EXECUTABLE": "/definitely-missing/claude" }),
        )),
        0.0,
    );
    let scenario = json!({
        "rules": [
            { "args": ["auth"], "result": { "stdout": "{\"loggedIn\":true}" } },
            { "args": ["model", "list", "--json"], "result": { "stdout": "{\"models\":[{\"value\":\"sonnet\",\"label\":\"Sonnet 4.6\",\"family\":\"sonnet\",\"effortLevels\":[\"low\",\"medium\",\"high\",\"max\"],\"defaultEffort\":\"high\"}]}" } },
        ],
        "fallback": { "exitCode": 0 },
    });
    // The configured path wins over the missing environment executable for validation only.
    runtime.validate_anthropic_route(&ValidateAnthropicRouteOptions {
        cwd: sandbox.project(),
        command_runner: Some(rule_runner(&scenario, Arc::new(Mutex::new(Vec::new())))),
        timeout_ms: None,
        configured_path: Some("claude".to_string()),
    });
    let before = runtime.discover_models();
    assert!(
        before
            .models
            .iter()
            .any(|model| model.source.map(|source| source.id()) == Some("claude-code-command"))
    );
    let refreshed = runtime
        .refresh_models(
            &RefreshModelsOptions {
                cwd: sandbox.project(),
                local_config: Tri::Absent,
                local_backend: None,
                provider_config: None,
                force_refresh: None,
            },
            &CancelToken::new(),
        )
        .unwrap()
        .unwrap();
    let value = serde_json::to_value(&refreshed).unwrap();
    assert_eq!(value["status"], "ready");
    assert!(
        value["message"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("keeping previous claude capability data")
    );
    assert!(
        refreshed
            .models
            .iter()
            .any(|model| model.source.map(|source| source.id()) == Some("claude-code-command"))
    );
    assert_eq!(value["diagnostics"]["refreshFailed"], true);
}

// ── Real child processes ─────────────────────────────────────────────────────────────────

#[cfg(unix)]
const FAKE_CLAUDE: &str = r#"
log({ argv: process.argv.slice(2), pid: process.pid, effort: process.env.CLAUDE_CODE_EFFORT_LEVEL ?? null });
const write = (record) => process.stdout.write(JSON.stringify(record) + "\n");
const play = (records, then) => {
  let index = 0;
  const next = () => {
    if (index < records.length) { write(records[index++]); setTimeout(next, 15); }
    else then();
  };
  next();
};
if (scenario.mode === "approval") {
  ${FAKE_STDIO_READER}
  let step = 0;
  onLine((message) => {
    log({ stdin: message });
    if (step === 0) {
      step = 1;
      write({ type: "control_request", request_id: "r1", request: { subtype: "can_use_tool", tool_name: "Bash", input: { command: "ls" }, tool_use_id: "t1" } });
    } else if (message.type === "control_response") {
      play(scenario.records, () => process.exit(0));
    }
  });
} else {
  play(scenario.records, () => { if (scenario.hang) setInterval(() => {}, 1000); else process.exit(0); });
}
"#;

#[cfg(unix)]
fn fake_claude(scenario: &Value) -> ubume_testkit::FakeExecutable {
    let body = FAKE_CLAUDE.replace("${FAKE_STDIO_READER}", ubume_testkit::FAKE_STDIO_READER);
    ubume_testkit::FakeExecutable::new("claude", &body, scenario)
}

#[cfg(unix)]
fn stream_records() -> Value {
    json!([
        { "type": "system", "subtype": "init", "session_id": "sess-live" },
        { "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hel" } } },
        { "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "lo" } } },
        { "type": "result", "subtype": "success", "is_error": false, "result": "Hello", "session_id": "sess-live" },
    ])
}

#[cfg(unix)]
fn claude_request(sandbox: &Sandbox, extra: Value) -> ProviderChatRequest {
    let mut overrides = json!({
        "route": { "providerId": "anthropic", "modelId": "haiku", "backendKind": "claude-code-auth" },
        "prompt": "Hi",
    });
    for (key, value) in extra.as_object().unwrap() {
        overrides[key.as_str()] = value.clone();
    }
    request(sandbox, &overrides)
}

#[cfg(unix)]
fn node_host(sandbox: &Sandbox) -> Host {
    sandbox.host_with_path(None, &std::env::var("PATH").unwrap_or_default())
}

#[cfg(unix)]
fn process_alive(pid: i64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(unix)]
#[test]
fn a_real_stream_json_run_reports_deltas_before_the_response() {
    let fake = fake_claude(&json!({ "records": stream_records() }));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(node_host(&sandbox), 0.0);
    let recorder = Arc::new(Recorder::default());
    runtime.run_claude_code_with_runner(
        claude_request(&sandbox, json!({})),
        Arc::clone(&recorder) as SharedRunHandlers,
        None,
        Some(fake.path().display().to_string()),
    );
    let events = recorder.finished();
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| event[0].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["progress", "delta", "delta", "native", "final", "response"],
        "{events:?}"
    );
    assert_eq!(events[1][1], "Hel");
    assert_eq!(events[2][1], "lo");
    assert_eq!(events[5][1], "Hello");
    let log = fake.read_log();
    assert_eq!(
        log[0]["argv"],
        json!([
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--model",
            "haiku",
            "--permission-mode",
            "auto",
            "--",
            "Hi"
        ])
    );
    let pid = log[0]["pid"].as_i64().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_alive(pid));
}

#[cfg(unix)]
#[test]
fn a_cancelled_claude_run_leaves_no_child_process() {
    let records = json!([stream_records()[0], stream_records()[1]]);
    let fake = fake_claude(&json!({ "records": records, "hang": true }));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(node_host(&sandbox), 0.0);
    let recorder = Arc::new(Recorder::default());
    let cancel = runtime.run_claude_code_with_runner(
        claude_request(&sandbox, json!({})),
        Arc::clone(&recorder) as SharedRunHandlers,
        None,
        Some(fake.path().display().to_string()),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !recorder
        .log
        .lock()
        .unwrap()
        .iter()
        .any(|event| event[0] == "delta")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = fake.read_log()[0]["pid"].as_i64().unwrap();
    assert!(process_alive(pid));
    cancel.cancel();
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_alive(pid), "the child outlived its cancelled run");
    assert!(!recorder.ended.wait_timeout(Duration::from_millis(200)));
}

#[cfg(unix)]
#[derive(Default)]
struct Approver {
    recorder: Recorder,
    requests: Mutex<Vec<ToolApprovalRequest>>,
}

#[cfg(unix)]
impl RunHandlers for Approver {
    fn event(&self, event: ProviderEvent) {
        self.recorder.event(event);
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.requests.lock().unwrap().push(request);
        ToolApprovalResult::Decision(ubume_core::providers::types::ToolApprovalDecision::AllowOnce)
    }
}

#[cfg(unix)]
#[test]
fn host_approvals_travel_over_standard_input() {
    let fake = fake_claude(&json!({ "mode": "approval", "records": stream_records() }));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(node_host(&sandbox), 0.0);
    let approver = Arc::new(Approver::default());
    runtime.run_claude_code_with_runner(
        claude_request(&sandbox, json!({ "approvalSurface": "interactive" })),
        Arc::clone(&approver) as SharedRunHandlers,
        None,
        Some(fake.path().display().to_string()),
    );
    let events = approver.recorder.finished();
    assert_eq!(outcome(&events), &json!(["response", "Hello"]));
    let requests = approver.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let log = fake.read_log();
    let argv: Vec<&str> = log[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--input-format", "stream-json"])
    );
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--permission-prompt-tool", "stdio"])
    );
    assert!(!argv.contains(&"Hi"), "the prompt goes over standard input");
    assert_eq!(log[1]["stdin"]["type"], "user");
    assert_eq!(log[1]["stdin"]["message"]["content"], "Hi");
    let response = &log[2]["stdin"];
    assert_eq!(response["type"], "control_response");
    assert_eq!(response["response"]["request_id"], "r1");
    assert_eq!(response["response"]["response"]["behavior"], "allow");
}

// ── The reference's tests: helpers shared by the ports below ─────────────────────────────

/// The reference's `commandResult(overrides)`: a completed run with exit code 0 and the
/// default user message, with the given fields replaced.
fn result_with(overrides: Value) -> CommandResult {
    let mut result = CommandResult::completed();
    let record = overrides.as_object().unwrap();
    if let Some(status) = record.get("status").and_then(Value::as_str) {
        result.status = CommandStatus::from_id(status).unwrap();
    }
    if let Some(code) = record.get("exitCode") {
        result.exit_code = code.as_i64();
    }
    if let Some(stdout) = record.get("stdout").and_then(Value::as_str) {
        result.stdout = stdout.to_string();
    }
    if let Some(stderr) = record.get("stderr").and_then(Value::as_str) {
        result.stderr = stderr.to_string();
    }
    if let Some(message) = record.get("userMessage").and_then(Value::as_str) {
        result.user_message = message.to_string();
    }
    if let Some(code) = record.get("errorCode").and_then(Value::as_str) {
        result.error_code = Some(code.to_string());
    }
    result
}

type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// The reference's `mockRunCommand`: answers each call from `answer(executable, args)` and
/// records it.
fn mock_runner(
    calls: &Calls,
    answer: impl Fn(&str, &[String]) -> Value + Send + Sync + 'static,
) -> ClaudeCommandRunner {
    let calls = Arc::clone(calls);
    Arc::new(move |spec: CommandSpec| {
        calls
            .lock()
            .unwrap()
            .push((spec.executable.clone(), spec.args.clone()));
        Ok(result_with(answer(&spec.executable, &spec.args)))
    })
}

fn calls() -> Calls {
    Arc::new(Mutex::new(Vec::new()))
}

const EXAMPLE_EXE: &str = "C:\\Users\\Example\\.local\\bin\\claude.exe";

fn logged_in(extra: Value) -> Value {
    let mut status = json!({ "loggedIn": true });
    for (key, value) in extra.as_object().unwrap() {
        status[key.as_str()] = value.clone();
    }
    json!({ "exitCode": 0, "stdout": ubume_json::stringify(&status) })
}

/// Validates the route on a fresh runtime whose environment holds `env`.
fn validate(
    sandbox: &Sandbox,
    env: Value,
    runner: ClaudeCommandRunner,
) -> (AnthropicRuntime, Value) {
    let runtime = sandbox.runtime(sandbox.host(Some(&env)), 0.0);
    let validation = runtime.validate_anthropic_route(&ValidateAnthropicRouteOptions {
        cwd: sandbox.project(),
        command_runner: Some(runner),
        timeout_ms: None,
        configured_path: None,
    });
    (runtime, serde_json::to_value(&validation).unwrap())
}

/// The reference's `VERIFIED_EFFORT_FIXTURE`.
fn verified() -> Vec<ProviderModel> {
    ["sonnet", "opus", "claude-sonnet-4-20250514"]
        .iter()
        .map(|id| {
            let default = if *id == "opus" { "xhigh" } else { "high" };
            let levels: Vec<Value> = ["low", "medium", "high", "xhigh", "max"]
                .iter()
                .map(|level| json!({ "id": level, "label": level, "description": null }))
                .collect();
            serde_json::from_value(json!({
                "id": id,
                "modelId": id,
                "label": id,
                "description": null,
                "source": "discovered",
                "defaultReasoningLevel": default,
                "supportedReasoningLevels": levels,
            }))
            .unwrap()
        })
        .collect()
}

fn claude_route(model_id: &str, reasoning: Option<&str>) -> Value {
    let mut route = json!({
        "providerId": "anthropic",
        "modelId": model_id,
        "backendKind": "claude-code-auth",
    });
    if let Some(reasoning) = reasoning {
        route["reasoning"] = json!(reasoning);
    }
    route
}

fn position(args: &[String], flag: &str) -> Option<usize> {
    args.iter().position(|arg| arg == flag)
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    position(args, flag).and_then(|index| args.get(index + 1).map(String::as_str))
}

/// A launcher answering each attempt from `answer(args)`, recording the specs it was given.
fn mock_launcher(
    specs: &Arc<Mutex<Vec<CommandSpec>>>,
    answer: impl Fn(&[String]) -> Value + Send + Sync + 'static,
) -> ClaudeLauncher {
    let specs = Arc::clone(specs);
    Arc::new(move |spec: CommandSpec, _handlers: CommandStreamHandlers| {
        let result = result_with(answer(&spec.args));
        specs.lock().unwrap().push(spec);
        Ok(Box::new(Finished(result)) as Box<dyn ClaudeProcess>)
    })
}

/// Runs Claude Code through `launcher` with the executable `claude`; the events once the run
/// has ended.
fn run_claude(
    runtime: &AnthropicRuntime,
    request: ProviderChatRequest,
    launcher: ClaudeLauncher,
) -> Vec<Value> {
    let recorder = Arc::new(Recorder::default());
    runtime.run_claude_code_with_runner(
        request,
        Arc::clone(&recorder) as SharedRunHandlers,
        Some(launcher),
        Some("claude".to_string()),
    );
    recorder.finished()
}

// ── The reference's tests: executable resolution ─────────────────────────────────────────

#[test]
fn resolver_where_exe_exe_path_is_used_for_validation() {
    let sandbox = Sandbox::new();
    let calls = calls();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(&calls, |executable, args| {
            if executable == "where.exe" {
                return json!({ "exitCode": 0, "stdout": format!("{EXAMPLE_EXE}\n") });
            }
            if executable == EXAMPLE_EXE && args[0] == "auth" {
                return logged_in(json!({ "authMethod": "claude.ai" }));
            }
            json!({ "exitCode": 0 })
        }),
    );
    assert_eq!(validation["status"], "ready");
    assert_eq!(validation["backendKind"], "claude-code-auth");
    assert_eq!(validation["diagnostics"]["resolvedCommand"], EXAMPLE_EXE);
    let used: Vec<String> = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(executable, _)| executable != "where.exe")
        .map(|(executable, _)| executable.clone())
        .collect();
    assert!(used.iter().any(|path| path == EXAMPLE_EXE), "{used:?}");
}

#[test]
fn resolver_where_exe_cmd_path_is_used_for_auth() {
    let sandbox = Sandbox::new();
    let calls = calls();
    let cmd = "C:\\npm\\node_modules\\.bin\\claude.cmd";
    validate(
        &sandbox,
        json!({}),
        mock_runner(&calls, move |executable, _args| {
            if executable == "where.exe" {
                return json!({ "exitCode": 0, "stdout": format!("{cmd}\n") });
            }
            logged_in(json!({}))
        }),
    );
    let auth = calls
        .lock()
        .unwrap()
        .iter()
        .find(|(_, args)| args.iter().any(|arg| arg == "auth"))
        .map(|(executable, _)| executable.clone())
        .unwrap();
    assert!(auth == "cmd.exe" || auth == cmd, "{auth}");
}

#[test]
fn resolver_claude_executable_is_used_without_calling_where_exe() {
    use ubume_core::executables::executable_resolver::{
        CachedExecutableOptions, resolve_claude_executable,
    };
    use ubume_core::process::process_validation::RealFiles;
    // A bare (non-absolute) name is returned without checking that a file exists.
    let sandbox = Sandbox::new();
    let calls = calls();
    let runner = mock_runner(&calls, |_executable, args| {
        if args.first().map(String::as_str) == Some("auth") {
            return logged_in(json!({}));
        }
        json!({ "exitCode": 0 })
    });
    let run = move |spec: CommandSpec| runner(spec);
    let project = sandbox.project();
    let resolved = resolve_claude_executable(
        CachedExecutableOptions {
            run_command: Some(&run),
            cwd: Some(&project),
            configured_path: None,
        },
        &sandbox.host(Some(&json!({ "CLAUDE_EXECUTABLE": "my-claude" }))),
        &RealFiles,
    )
    .unwrap();
    assert_eq!(resolved, "my-claude");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .all(|(executable, _)| executable != "where.exe")
    );
}

#[test]
fn resolver_missing_absolute_claude_executable_is_not_configured() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({ "CLAUDE_EXECUTABLE": "C:\\nonexistent\\claude.exe" }),
        mock_runner(&calls(), |_, _| json!({ "exitCode": 0 })),
    );
    assert_eq!(validation["status"], "not-configured");
    let message = validation["message"].as_str().unwrap();
    assert!(message.contains("CLAUDE_EXECUTABLE"), "{message}");
    assert!(message.contains("does not exist"), "{message}");
}

#[test]
fn resolver_where_exe_failure_falls_back_to_a_known_path_or_bare_claude() {
    let sandbox = Sandbox::new();
    let calls = calls();
    validate(
        &sandbox,
        json!({}),
        mock_runner(&calls, |executable, _args| {
            if executable == "where.exe" {
                return json!({ "status": "failed", "exitCode": 1, "stdout": "" });
            }
            logged_in(json!({}))
        }),
    );
    let used = calls
        .lock()
        .unwrap()
        .iter()
        .find(|(_, args)| args.first().map(String::as_str) == Some("auth"))
        .map(|(executable, _)| executable.to_lowercase())
        .unwrap();
    assert!(
        used == "claude"
            || used.ends_with("claude.exe")
            || used.ends_with("claude.cmd")
            || used.ends_with("claude.bat"),
        "{used}"
    );
}

fn windows_host() -> Host {
    let mut env = Env::new(Platform::Win32);
    env.set("SystemRoot", "C:\\Windows");
    Host::new(Platform::Win32, env, "C:\\Users\\Example", "C:\\work")
}

#[test]
fn claude_spawn_spec_wraps_bat_files_in_cmd_exe_on_windows() {
    use ubume_core::executables::executable_resolver::build_claude_spawn_spec;
    let spec = build_claude_spawn_spec(
        "C:\\some\\path\\claude.bat",
        &["-p".to_string(), "hello".to_string()],
        &windows_host(),
    )
    .unwrap();
    assert_eq!(spec.executable, "cmd.exe");
    assert!(
        spec.args
            .iter()
            .any(|arg| arg == "C:\\some\\path\\claude.bat")
    );
    assert!(spec.args.iter().any(|arg| arg == "call"));
    assert!(spec.args.iter().any(|arg| arg == "/c"));
}

#[test]
fn claude_spawn_spec_leaves_exe_files_alone_on_windows() {
    use ubume_core::executables::executable_resolver::build_claude_spawn_spec;
    let spec = build_claude_spawn_spec(
        "C:\\some\\claude.exe",
        &["-p".to_string(), "hello".to_string()],
        &windows_host(),
    )
    .unwrap();
    assert_eq!(spec.executable, "C:\\some\\claude.exe");
    assert_eq!(spec.args, ["-p", "hello"]);
}

#[test]
fn claude_spawn_spec_returns_an_exe_path_or_a_bare_name_as_it_is() {
    use ubume_core::executables::executable_resolver::build_claude_spawn_spec;
    let sandbox = Sandbox::new();
    let host = sandbox.host(None);
    let spec = build_claude_spawn_spec(
        "C:\\bin\\claude.exe",
        &["auth".to_string(), "status".to_string()],
        &host,
    )
    .unwrap();
    assert_eq!(spec.executable, "C:\\bin\\claude.exe");
    assert_eq!(spec.args, ["auth", "status"]);
    let spec =
        build_claude_spawn_spec("claude", &["-p".to_string(), "hello".to_string()], &host).unwrap();
    assert_eq!(spec.executable, "claude");
    assert_eq!(spec.args, ["-p", "hello"]);
}

// ── The reference's tests: Claude Code's auth status ─────────────────────────────────────

#[test]
fn auth_status_signed_in_with_every_field() {
    use ubume_core::provider_runtime::anthropic::parse_claude_auth_status;
    let auth = parse_claude_auth_status(
        r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","subscriptionType":"pro"}"#,
    )
    .unwrap();
    assert!(auth.logged_in);
    assert_eq!(auth.auth_method.as_deref(), Some("claude.ai"));
    assert_eq!(auth.api_provider.as_deref(), Some("firstParty"));
    assert_eq!(auth.subscription_type.as_deref(), Some("pro"));
}

#[test]
fn auth_status_signed_out() {
    use ubume_core::provider_runtime::anthropic::parse_claude_auth_status;
    assert!(
        !parse_claude_auth_status(r#"{"loggedIn":false}"#)
            .unwrap()
            .logged_in
    );
}

#[test]
fn auth_status_that_is_not_json_or_not_an_object_reads_as_nothing() {
    use ubume_core::provider_runtime::anthropic::parse_claude_auth_status;
    for text in ["{bad json}", "plain text", "", "\"string\"", "42", "null"] {
        assert_eq!(parse_claude_auth_status(text), None, "{text}");
    }
}

// ── The reference's tests: route validation ──────────────────────────────────────────────

fn where_and_auth(where_stdout: &'static str, auth: Value) -> impl Fn(&str, &[String]) -> Value {
    move |executable, args| {
        if executable == "where.exe" {
            return json!({ "exitCode": 0, "stdout": where_stdout });
        }
        if args.first().map(String::as_str) == Some("auth") {
            return auth.clone();
        }
        json!({ "exitCode": 0 })
    }
}

#[test]
fn validation_signed_in_is_ready_with_auth_diagnostics() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth(
                "C:\\bin\\claude.exe\n",
                logged_in(json!({
                    "authMethod": "claude.ai",
                    "apiProvider": "firstParty",
                    "subscriptionType": "pro",
                })),
            ),
        ),
    );
    assert_eq!(validation["status"], "ready");
    assert_eq!(validation["backendKind"], "claude-code-auth");
    assert!(
        validation["message"]
            .as_str()
            .unwrap()
            .contains("claude.ai")
    );
    assert_eq!(validation["diagnostics"]["loggedIn"], true);
    assert_eq!(validation["diagnostics"]["authMethod"], "claude.ai");
    assert_eq!(validation["diagnostics"]["subscriptionType"], "pro");
}

#[test]
fn validation_signed_out_is_not_configured_with_a_login_hint() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth(
                "C:\\bin\\claude.exe\n",
                json!({ "exitCode": 0, "stdout": "{\"loggedIn\":false}" }),
            ),
        ),
    );
    assert_eq!(validation["status"], "not-configured");
    let message = validation["message"].as_str().unwrap();
    assert!(
        message.to_lowercase().contains("not signed in"),
        "{message}"
    );
    assert!(message.contains("auth login"), "{message}");
    assert_eq!(validation["diagnostics"]["loggedIn"], false);
}

#[test]
fn validation_with_auth_output_that_is_not_json_is_not_configured() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth(
                "C:\\bin\\claude.exe\n",
                json!({ "exitCode": 0, "stdout": "authenticated\n" }),
            ),
        ),
    );
    assert_eq!(validation["status"], "not-configured");
    assert!(
        validation["message"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("valid json")
    );
    assert_eq!(validation["diagnostics"]["authJsonParsed"], false);
}

#[test]
fn validation_prefers_claude_code_over_an_api_key() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({ "ANTHROPIC_API_KEY": "anthropic-key" }),
        mock_runner(&calls(), where_and_auth("claude\n", logged_in(json!({})))),
    );
    assert_eq!(validation["status"], "ready");
    assert_eq!(validation["backendKind"], "claude-code-auth");
}

#[test]
fn validation_with_failed_auth_falls_back_to_the_api_key() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({ "ANTHROPIC_API_KEY": "anthropic-key" }),
        mock_runner(
            &calls(),
            where_and_auth("claude\n", json!({ "status": "failed", "exitCode": 1 })),
        ),
    );
    assert_eq!(validation["status"], "ready");
    assert_eq!(validation["backendKind"], "anthropic-api-key");
}

#[test]
fn validation_with_failed_auth_and_no_api_key_says_not_signed_in() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth("claude\n", json!({ "status": "failed", "exitCode": 1 })),
        ),
    );
    assert_eq!(validation["status"], "not-configured");
    let message = validation["message"].as_str().unwrap();
    assert!(
        message.to_lowercase().contains("not signed in"),
        "{message}"
    );
    assert!(message.contains("auth login"), "{message}");
}

#[test]
fn validation_without_claude_code_or_an_api_key_says_command_not_found() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            |_, _| json!({ "status": "spawn_error", "exitCode": null, "errorCode": "ENOENT" }),
        ),
    );
    assert_eq!(validation["status"], "not-configured");
    let message = validation["message"].as_str().unwrap();
    assert!(
        message.contains("not found") || message.contains("Install Claude Code"),
        "{message}"
    );
}

#[test]
fn validation_auth_timeout_says_so() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth("claude\n", json!({ "status": "timeout", "exitCode": null })),
        ),
    );
    assert_eq!(validation["status"], "not-configured");
    let message = validation["message"].as_str().unwrap();
    assert!(message.to_lowercase().contains("timed out"), "{message}");
    assert!(message.contains("auth status"), "{message}");
}

#[test]
fn validation_diagnostics_include_the_resolved_command() {
    let sandbox = Sandbox::new();
    let (_, validation) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth(
                "C:\\Users\\Example\\.local\\bin\\claude.exe\n",
                logged_in(json!({ "authMethod": "claude.ai" })),
            ),
        ),
    );
    assert_eq!(validation["diagnostics"]["resolvedCommand"], EXAMPLE_EXE);
    assert_eq!(
        validation["diagnostics"]["authCommand"],
        format!("{EXAMPLE_EXE} auth status")
    );
}

// ── The reference's tests: arguments ─────────────────────────────────────────────────────

#[test]
fn reasoning_maps_to_the_same_effort() {
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        assert_eq!(
            map_reasoning_to_effort(Some(effort)).as_deref(),
            Some(effort)
        );
    }
}

#[test]
fn discovered_efforts_pass_through_and_missing_values_are_none() {
    assert_eq!(map_reasoning_to_effort(None), None);
    assert_eq!(
        map_reasoning_to_effort(Some("ultra")).as_deref(),
        Some("ultra")
    );
}

/// A runtime that knows the reference's verified effort fixture.
fn verified_runtime(sandbox: &Sandbox) -> AnthropicRuntime {
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    runtime.reset_for_tests(Some(verified()));
    runtime
}

#[test]
fn streaming_args_hold_print_model_effort_permission_mode_and_prompt() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let request = request(
        &sandbox,
        &json!({
            "route": claude_route("claude-sonnet-4-20250514", Some("high")),
            "prompt": "Hello world",
        }),
    );
    let args = runtime.build_claude_code_args(&request).unwrap();
    for wanted in [
        "-p",
        "--verbose",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--model",
        "claude-sonnet-4-20250514",
        "--effort",
        "high",
        "--permission-mode",
        "Hello world",
    ] {
        assert!(args.iter().any(|arg| arg == wanted), "{wanted}: {args:?}");
    }
    // The default Full Access mode maps to Claude's classifier mode; bypass is never used.
    assert_eq!(value_after(&args, "--permission-mode"), Some("auto"));
    assert!(!args.iter().any(|arg| arg == "bypassPermissions"));
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions")
    );
}

#[test]
fn streaming_args_carry_each_advertised_effort() {
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        let sandbox = Sandbox::new();
        let runtime = verified_runtime(&sandbox);
        let model = if effort == "xhigh" { "opus" } else { "sonnet" };
        let request = request(
            &sandbox,
            &json!({
                "route": claude_route(model, Some(effort)),
                "prompt": format!("Hello {effort}"),
            }),
        );
        let args = runtime.build_claude_code_args(&request).unwrap();
        assert_eq!(value_after(&args, "--effort"), Some(effort), "{args:?}");
    }
}

#[test]
fn streaming_args_hold_both_verbose_and_effort() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let args = runtime
        .build_claude_code_args(&request(
            &sandbox,
            &json!({ "route": claude_route("opus", Some("xhigh")) }),
        ))
        .unwrap();
    for wanted in ["-p", "--output-format", "stream-json", "--verbose"] {
        assert!(args.iter().any(|arg| arg == wanted), "{wanted}: {args:?}");
    }
    let index = position(&args, "--effort").unwrap();
    assert_eq!(&args[index..index + 2], ["--effort", "xhigh"]);
}

#[test]
fn streaming_args_leave_out_effort_without_reasoning() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let args = runtime
        .build_claude_code_args(&request(
            &sandbox,
            &json!({ "route": claude_route("claude-sonnet-4-20250514", None) }),
        ))
        .unwrap();
    assert!(!args.iter().any(|arg| arg == "--effort"), "{args:?}");
}

#[test]
fn plain_text_args_leave_out_verbose_and_stream_json() {
    // The reference's previous test left the verified list active, so `low` is advertised.
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let request = request(
        &sandbox,
        &json!({ "route": claude_route("sonnet", Some("low")), "prompt": "Hello plain text" }),
    );
    let args = runtime.build_claude_code_plain_text_args(&request).unwrap();
    assert!(args.iter().any(|arg| arg == "-p"));
    for absent in [
        "--verbose",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
    ] {
        assert!(!args.iter().any(|arg| arg == absent), "{absent}: {args:?}");
    }
    let index = position(&args, "--model").unwrap();
    assert_eq!(&args[index..index + 2], ["--model", "sonnet"]);
}

fn request_with_route(sandbox: &Sandbox, route: Value) -> ProviderChatRequest {
    request(sandbox, &json!({ "route": route, "prompt": "Hi" }))
}

#[test]
fn a_prompt_that_starts_with_a_dash_follows_a_double_dash_and_is_never_an_option() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let request = request(
        &sandbox,
        &json!({
            "route": claude_route("claude-sonnet-4-20250514", None),
            "prompt": "--dangerously-skip-permissions",
        }),
    );
    let args = runtime.build_claude_code_args(&request).unwrap();
    let tail = &args[args.len() - 2..];
    assert_eq!(tail, ["--", "--dangerously-skip-permissions"], "{args:?}");
    assert_eq!(args.iter().filter(|arg| *arg == "--").count(), 1);
}

#[test]
fn model_and_effort_arguments_that_could_be_options_or_split_are_refused() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    for bad in [
        "--permission-mode",
        "-x",
        "two words",
        "tab\there",
        "new\nline",
        "nbsp\u{a0}x",
    ] {
        let request = request(
            &sandbox,
            &json!({ "route": claude_route(bad, None), "prompt": "hi" }),
        );
        assert_eq!(
            runtime.build_claude_code_args(&request).unwrap_err(),
            "Invalid Claude model argument.",
            "{bad:?}"
        );
    }
}

#[test]
fn verbose_is_added_whenever_print_mode_uses_stream_json() {
    let args = |list: &[&str]| -> Vec<String> { list.iter().map(|arg| arg.to_string()).collect() };
    assert_eq!(
        ensure_claude_stream_json_verbose(args(&[
            "-p",
            "--output-format",
            "stream-json",
            "--model",
            "haiku",
            "Hi"
        ])),
        args(&[
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--model",
            "haiku",
            "Hi"
        ])
    );
    assert_eq!(
        ensure_claude_stream_json_verbose(args(&[
            "--print",
            "--output-format",
            "stream-json",
            "--model",
            "opus",
            "Hi"
        ])),
        args(&[
            "--print",
            "--verbose",
            "--output-format",
            "stream-json",
            "--model",
            "opus",
            "Hi"
        ])
    );
    assert_eq!(
        ensure_claude_stream_json_verbose(args(&[
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "Hi"
        ])),
        args(&["-p", "--verbose", "--output-format", "stream-json", "Hi"])
    );
    assert_eq!(
        ensure_claude_stream_json_verbose(args(&["-p", "--model", "sonnet", "Hi"])),
        args(&["-p", "--model", "sonnet", "Hi"])
    );
}

#[test]
fn both_arg_builders_keep_the_selected_model() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    for model in ["sonnet", "opus", "haiku", "claude-sonnet-4-20250514"] {
        let request = request_with_route(&sandbox, claude_route(model, None));
        for args in [
            runtime.build_claude_code_args(&request).unwrap(),
            runtime.build_claude_code_plain_text_args(&request).unwrap(),
        ] {
            assert_eq!(value_after(&args, "--model"), Some(model), "{args:?}");
        }
    }
}

#[test]
fn short_aliases_are_passed_as_they_are() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let args = runtime
        .build_claude_code_args(&request_with_route(
            &sandbox,
            claude_route("sonnet", Some("high")),
        ))
        .unwrap();
    assert!(args.iter().any(|arg| arg == "sonnet"));
    assert!(!args.iter().any(|arg| arg.starts_with("claude-sonnet")));
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    for alias in ["opus", "haiku"] {
        let args = runtime
            .build_claude_code_args(&request_with_route(&sandbox, claude_route(alias, None)))
            .unwrap();
        assert!(args.iter().any(|arg| arg == alias));
        assert!(
            !args
                .iter()
                .any(|arg| arg.starts_with(&format!("claude-{alias}")))
        );
    }
}

// ── The reference's tests: compatibility retries ─────────────────────────────────────────

#[test]
fn a_stream_json_verbose_error_falls_back_once_to_plain_text() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let specs = Arc::new(Mutex::new(Vec::new()));
    let events = run_claude(
        &runtime,
        request_with_route(&sandbox, claude_route("haiku", None)),
        mock_launcher(&specs, |args| {
            if args.iter().any(|arg| arg == "stream-json") {
                let message =
                    "Error: When using --print, --output-format=stream-json requires --verbose";
                return json!({
                    "status": "failed",
                    "exitCode": 1,
                    "stderr": message,
                    "userMessage": message,
                });
            }
            json!({ "stdout": "Hi from Claude.\n" })
        }),
    );
    assert_eq!(outcome(&events), &json!(["response", "Hi from Claude."]));
    let calls: Vec<Vec<String>> = specs
        .lock()
        .unwrap()
        .iter()
        .map(|spec| spec.args.clone())
        .collect();
    assert_eq!(calls.len(), 2, "must not retry forever");
    assert!(calls[0].iter().any(|arg| arg == "--verbose"));
    assert!(calls[0].iter().any(|arg| arg == "stream-json"));
    assert!(!calls[1].iter().any(|arg| arg == "stream-json"));
    assert!(!calls[1].iter().any(|arg| arg == "--verbose"));
    assert!(
        events
            .iter()
            .any(|event| event[0] == "progress" && event[3].as_str().unwrap().contains("--verbose"))
    );
}

#[test]
fn a_rejected_max_effort_fails_once_without_lowering_it() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let specs = Arc::new(Mutex::new(Vec::new()));
    let request = request_with_route(&sandbox, claude_route("opus", Some("max")));
    let events = run_claude(
        &runtime,
        request.clone(),
        mock_launcher(&specs, |_| {
            json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "Invalid effort max",
                "userMessage": "Invalid effort max",
            })
        }),
    );
    let error = outcome(&events);
    assert_eq!(error[0], "error");
    assert!(
        error[1]
            .as_str()
            .unwrap()
            .contains("did not retry at a lower level")
    );
    let specs = specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(value_after(&specs[0].args, "--effort"), Some("max"));
    assert_eq!(request.route.reasoning.as_deref(), Some("max"));
    let models = runtime.discover_models().models;
    let supports_max = |id: &str| {
        models
            .iter()
            .find(|model| model.model_id == id)
            .unwrap()
            .supported_reasoning_levels
            .as_ref()
            .unwrap()
            .iter()
            .any(|level| level.id == "max")
    };
    assert!(!supports_max("opus"));
    assert!(supports_max("sonnet"));
}

#[test]
fn an_invalid_medium_effort_reports_an_error_without_looping() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let mut haiku = verified().remove(0);
    haiku.id = "haiku".to_string();
    haiku.model_id = "haiku".to_string();
    runtime.reset_for_tests(Some(vec![haiku]));
    let specs = Arc::new(Mutex::new(Vec::new()));
    let events = run_claude(
        &runtime,
        request_with_route(&sandbox, claude_route("haiku", Some("medium"))),
        mock_launcher(&specs, |_| {
            json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "Invalid effort medium for selected model.",
                "userMessage": "Invalid effort medium for selected model.",
            })
        }),
    );
    assert_eq!(specs.lock().unwrap().len(), 1);
    let error = outcome(&events);
    assert!(error[1].as_str().unwrap().contains("Invalid effort medium"));
    assert!(
        error[2]
            .as_str()
            .unwrap()
            .contains("Claude Code command args")
    );
}

#[test]
fn a_non_retryable_argument_error_reports_safe_command_args_once() {
    let sandbox = Sandbox::new();
    let runtime = verified_runtime(&sandbox);
    let specs = Arc::new(Mutex::new(Vec::new()));
    let events = run_claude(
        &runtime,
        request(&sandbox, &json!({ "prompt": "Sensitive prompt body" })),
        mock_launcher(&specs, |_| {
            json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "unknown option: --bad",
                "userMessage": "unknown option: --bad",
            })
        }),
    );
    assert_eq!(specs.lock().unwrap().len(), 1);
    let error = outcome(&events);
    assert!(error[1].as_str().unwrap().contains("unknown option"));
    let raw = error[2].as_str().unwrap();
    assert!(raw.contains("Claude Code command args"), "{raw}");
    assert!(raw.contains("--verbose"), "{raw}");
    assert!(raw.contains("<prompt redacted: 21 chars>"), "{raw}");
    assert!(!raw.contains("Sensitive prompt body"), "{raw}");
}

#[test]
fn an_explicit_max_survives_an_inherited_effort_and_the_compatibility_retry() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(
        sandbox.host(Some(&json!({ "CLAUDE_CODE_EFFORT_LEVEL": "high" }))),
        0.0,
    );
    let specs = Arc::new(Mutex::new(Vec::new()));
    let descriptor = serde_json::to_value(&verified()[0]).unwrap();
    let events = run_claude(
        &runtime,
        request(
            &sandbox,
            &json!({ "modelDescriptor": descriptor, "route": claude_route("sonnet", Some("max")) }),
        ),
        mock_launcher(&specs, |args| {
            if args.iter().any(|arg| arg == "stream-json") {
                json!({ "status": "failed", "exitCode": 1, "stderr": "stream-json requires --verbose" })
            } else {
                json!({ "stdout": "Done" })
            }
        }),
    );
    assert_eq!(outcome(&events), &json!(["response", "Done"]));
    let specs = specs.lock().unwrap();
    assert_eq!(specs.len(), 2);
    for spec in specs.iter() {
        assert_eq!(value_after(&spec.args, "--effort"), Some("max"));
        assert_eq!(
            spec.env
                .as_ref()
                .and_then(|env| env.get("CLAUDE_CODE_EFFORT_LEVEL")),
            Some("max")
        );
    }
}

// The reference refuses such a run. A level the tool does not offer is now left out or
// lowered, so that switching models never ends a run with an error.
#[test]
fn a_level_the_model_does_not_offer_is_left_out_of_the_run() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    // The model of the request's route, so that the description is found.
    let mut descriptor = serde_json::to_value(&verified()[2]).unwrap();
    descriptor["supportedReasoningLevels"] = json!([]);
    descriptor["reasoningControl"] = json!({ "kind": "unsupported" });
    let request = request(&sandbox, &json!({ "modelDescriptor": descriptor }));
    assert_eq!(request.route.reasoning.as_deref(), Some("high"));
    let args = runtime.build_claude_code_args(&request).unwrap();
    assert!(!args.iter().any(|arg| arg == "--effort"), "{args:?}");
    let specs = Arc::new(Mutex::new(Vec::new()));
    let events = run_claude(
        &runtime,
        request,
        mock_launcher(&specs, |_| json!({ "stdout": "" })),
    );
    let specs = specs.lock().unwrap();
    assert!(!specs.is_empty(), "{events:?}");
    for spec in specs.iter() {
        assert!(!spec.args.iter().any(|arg| arg == "--effort"));
        assert_eq!(
            spec.env
                .as_ref()
                .and_then(|env| env.get("CLAUDE_CODE_EFFORT_LEVEL")),
            None
        );
    }
}

/// A stand-in process that reports its result only once `release` is set.
struct Held {
    result: CommandResult,
    release: Latch,
}

impl ClaudeProcess for Held {
    fn wait(&self) -> CommandResult {
        self.release.wait();
        self.result.clone()
    }

    fn stopped(&self) -> Latch {
        self.release.clone()
    }

    fn cancel(&self) {
        self.release.set();
    }
}

fn effort_levels(model: &ProviderModel) -> Vec<&str> {
    model
        .supported_reasoning_levels
        .as_ref()
        .unwrap()
        .iter()
        .map(|level| level.id.as_str())
        .collect()
}

fn sonnet_max_request(sandbox: &Sandbox, descriptor: &ProviderModel) -> ProviderChatRequest {
    request(
        sandbox,
        &json!({
            "modelDescriptor": serde_json::to_value(descriptor).unwrap(),
            "route": claude_route("sonnet", Some("max")),
        }),
    )
}

#[test]
fn a_late_claude_effort_rejection_cannot_amend_replacement_model_metadata() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let descriptor = verified().remove(0);
    let replacement = descriptor.clone();
    runtime.reset_for_tests(Some(vec![replacement.clone()]));
    let events = run_claude(
        &runtime,
        sonnet_max_request(&sandbox, &descriptor),
        mock_launcher(
            &Arc::new(Mutex::new(Vec::new())),
            |_| json!({ "status": "failed", "exitCode": 2, "userMessage": "Invalid effort max" }),
        ),
    );
    assert_eq!(outcome(&events)[0], "error");
    assert_eq!(runtime.discover_models().models[0], replacement);
    assert!(effort_levels(&replacement).contains(&"max"));
}

/// Runs `sonnet` at `max` until Claude Code rejects the effort on standard error, calling
/// `meanwhile` while the run waits for that answer.
fn reject_max_after(
    sandbox: &Sandbox,
    runtime: &AnthropicRuntime,
    descriptor: &ProviderModel,
    meanwhile: impl FnOnce(),
) -> Vec<Value> {
    let release = Latch::new();
    let held = release.clone();
    let launcher: ClaudeLauncher = Arc::new(move |_spec, _handlers| {
        Ok(Box::new(Held {
            result: result_with(json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "Invalid effort max",
                "userMessage": "Invalid effort max",
            })),
            release: held.clone(),
        }) as Box<dyn ClaudeProcess>)
    });
    let recorder = Arc::new(Recorder::default());
    runtime.run_claude_code_with_runner(
        sonnet_max_request(sandbox, descriptor),
        Arc::clone(&recorder) as SharedRunHandlers,
        Some(launcher),
        Some("claude".to_string()),
    );
    meanwhile();
    release.set();
    recorder.finished()
}

#[test]
fn an_effort_rejection_after_the_list_was_replaced_leaves_the_replacement_alone() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let descriptor = verified().remove(0);
    runtime.reset_for_tests(Some(vec![descriptor.clone()]));
    let replacement = descriptor.clone();
    let events = reject_max_after(&sandbox, &runtime, &descriptor, || {
        runtime.reset_for_tests(Some(vec![replacement.clone()]));
    });
    assert!(
        outcome(&events)[1]
            .as_str()
            .unwrap()
            .contains("did not retry at a lower level")
    );
    assert_eq!(runtime.discover_models().models[0], replacement);
}

#[test]
fn an_effort_rejection_amends_the_model_the_run_was_started_with() {
    // The reference amends the active list when the descriptor is the very model in it; here a
    // descriptor equal to the route's model when the run starts stands for that model.
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let models = verified();
    runtime.reset_for_tests(Some(models.clone()));
    reject_max_after(&sandbox, &runtime, &models[0], || {});
    let listed = runtime.discover_models().models;
    assert_eq!(
        effort_levels(&listed[0]),
        ["low", "medium", "high", "xhigh"]
    );
    assert_eq!(
        listed[0].description.as_deref(),
        Some("sonnet - max disabled after Claude Code rejection this session")
    );
    assert_eq!(listed[1], models[1]);
    assert_eq!(listed[2], models[2]);
}

#[test]
fn amending_one_model_leaves_a_run_on_another_able_to_amend_its_own() {
    // The reference replaces only the model it amends; the others stay the same objects, so a
    // rejection for one of them still counts.
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let models = verified();
    runtime.reset_for_tests(Some(models.clone()));
    let opus = models[1].clone();
    let release = Latch::new();
    let held = release.clone();
    let launcher: ClaudeLauncher = Arc::new(move |_spec, _handlers| {
        Ok(Box::new(Held {
            result: result_with(json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "Invalid effort max",
            })),
            release: held.clone(),
        }) as Box<dyn ClaudeProcess>)
    });
    let recorder = Arc::new(Recorder::default());
    runtime.run_claude_code_with_runner(
        request(
            &sandbox,
            &json!({
                "modelDescriptor": serde_json::to_value(&opus).unwrap(),
                "route": claude_route("opus", Some("max")),
            }),
        ),
        Arc::clone(&recorder) as SharedRunHandlers,
        Some(launcher),
        Some("claude".to_string()),
    );
    // Sonnet's rejection lands first; opus is untouched by it.
    reject_max_after(&sandbox, &runtime, &models[0], || {});
    release.set();
    recorder.finished();
    let listed = runtime.discover_models().models;
    assert_eq!(
        effort_levels(&listed[0]),
        ["low", "medium", "high", "xhigh"]
    );
    assert_eq!(
        effort_levels(&listed[1]),
        ["low", "medium", "high", "xhigh"]
    );
    assert_eq!(listed[2], models[2]);
}

/// Publishes the verified effort list for Anthropic, as a refresh would.
struct Publisher;

impl ProviderRuntime for Publisher {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Anthropic
    }
    fn label(&self) -> String {
        "Anthropic/Claude".into()
    }
    fn backend_kind(&self) -> ProviderBackendKind {
        ProviderBackendKind::ClaudeCodeAuth
    }
    fn route_available(&self) -> bool {
        true
    }
    fn route_status(&self) -> String {
        "test".into()
    }
    fn launch_available(&self) -> bool {
        true
    }
    fn discover_models(&self) -> ProviderModelDiscoveryResult {
        serde_json::from_value(json!({
            "status": "ready",
            "providerId": "anthropic",
            "backendKind": "claude-code-auth",
            "models": serde_json::to_value(verified()).unwrap(),
        }))
        .unwrap()
    }
    fn refresh_models(
        &self,
        _options: &RefreshModelsOptions,
        _cancel: &CancelToken,
    ) -> Option<Result<ProviderModelDiscoveryResult, String>> {
        Some(Ok(self.discover_models()))
    }
}

#[test]
fn an_effort_rejection_amends_the_catalog_copy_only_while_it_is_unchanged() {
    use ubume_core::models::model_catalog::{CatalogContext, ModelCatalog};
    let sandbox = Sandbox::new();
    let clock = Arc::new(ManualClock::new(1_000.0));
    let catalog = ModelCatalog::new(clock.clone());
    let publish = || {
        let mut context = CatalogContext::new(&sandbox.project());
        context.force_refresh = Some(true);
        catalog.refresh(Arc::new(Publisher), &sandbox.host(None), &context);
    };
    let catalog_model = |id: &str| {
        catalog
            .get(ProviderId::Anthropic)
            .unwrap()
            .find_model(id)
            .unwrap()
            .0
            .clone()
    };
    let mut options = AnthropicRuntimeOptions::new(sandbox.host(None));
    options.clock = Some(clock.clone());
    options.catalog = Some(catalog.clone());
    let runtime = AnthropicRuntime::new(options);
    runtime.reset_for_tests(Some(verified()));
    publish();

    // The descriptor is the catalog's copy, which carries the catalog's own fields, so only the
    // catalog's copy is the descriptor; the active list is left alone.
    let descriptor = catalog_model("sonnet");
    reject_max_after(&sandbox, &runtime, &descriptor, || {});
    let amended = catalog_model("sonnet");
    assert_eq!(effort_levels(&amended), ["low", "medium", "high", "xhigh"]);
    assert_eq!(
        amended.description.as_deref(),
        Some("sonnet - max disabled after Claude Code rejection this session")
    );
    assert_eq!(catalog_model("opus"), {
        let mut opus = verified().remove(1);
        opus.provider_id = Some(ProviderId::Anthropic);
        opus.verified_at = Some(1_000.0);
        opus
    });
    assert_eq!(runtime.discover_models().models, verified());

    // A refresh while the run waits replaces the catalog's copy, which is then left alone.
    publish();
    let descriptor = catalog_model("sonnet");
    reject_max_after(&sandbox, &runtime, &descriptor, publish);
    assert_eq!(
        effort_levels(&catalog_model("sonnet")),
        ["low", "medium", "high", "xhigh", "max"]
    );
}

// ── The reference's tests: validation and models together ────────────────────────────────

#[test]
fn validation_stores_what_later_runs_use_and_auth_alone_verifies_no_effort() {
    let sandbox = Sandbox::new();
    let (runtime, _) = validate(
        &sandbox,
        json!({}),
        mock_runner(
            &calls(),
            where_and_auth("C:\\bin\\claude.exe\n", logged_in(json!({}))),
        ),
    );
    let request = request(
        &sandbox,
        &json!({ "route": claude_route("claude-sonnet-4-20250514", Some("medium")), "prompt": "Hello" }),
    );
    // Signing in alone describes no model, and Claude Code judges a level itself: the pick goes
    // as it is. The reference sends none.
    let args = runtime.build_claude_code_args(&request).unwrap();
    assert_eq!(value_after(&args, "--effort"), Some("medium"), "{args:?}");
    let mut plain = request.clone();
    plain.route.reasoning = None;
    let args = runtime.build_claude_code_args(&plain).unwrap();
    assert!(args.iter().any(|arg| arg == "-p"));
    assert!(args.iter().any(|arg| arg == "claude-sonnet-4-20250514"));
    assert!(!args.iter().any(|arg| arg == "--effort"));
    assert_eq!(runtime.resolved_claude_executable(), "C:\\bin\\claude.exe");
}

const MODEL_LIST: &str = r#"{"models":[{"value":"claude-sonnet-4-6","label":"Sonnet 4.6","family":"sonnet","canonicalId":"claude-sonnet-4-6","effortLevels":["low","medium","high","max"],"defaultEffort":"high"},{"value":"claude-opus-4-8","label":"Opus 4.8","family":"opus","canonicalId":"claude-opus-4-8","effortLevels":["low","medium","high","xhigh","max"],"defaultEffort":"xhigh"},{"value":"claude-haiku-4-5","label":"Haiku 4.5","family":"haiku","canonicalId":"claude-haiku-4-5","effortLevels":["low","medium","high"],"defaultEffort":"medium"}]}"#;

fn model_list_runner(calls: &Calls) -> ClaudeCommandRunner {
    mock_runner(calls, |executable, args| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match (executable, args.as_slice()) {
            ("where.exe", _) => json!({ "exitCode": 0, "stdout": "C:\\bin\\claude.exe\n" }),
            (_, ["auth", ..]) => logged_in(json!({})),
            (_, ["--help", ..]) => {
                json!({ "exitCode": 0, "stdout": "Commands:\n  model list --json\n" })
            }
            (_, ["model", "--help", ..]) => {
                json!({ "exitCode": 0, "stdout": "model list --json\n" })
            }
            (_, ["model", "list", "--json", ..]) => json!({ "exitCode": 0, "stdout": MODEL_LIST }),
            _ => json!({ "exitCode": 0 }),
        }
    })
}

#[test]
fn discovered_models_come_from_claude_codes_model_list() {
    let sandbox = Sandbox::new();
    let (runtime, _) = validate(&sandbox, json!({}), model_list_runner(&calls()));
    let result = runtime.discover_models();
    assert_eq!(serde_json::to_value(&result).unwrap()["status"], "ready");
    assert_eq!(result.models.len(), 3);
    for (id, label) in [
        ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
        ("claude-opus-4-8", "Claude Opus 4.8"),
        ("claude-haiku-4-5", "Claude Haiku 4.5"),
    ] {
        let model = result
            .models
            .iter()
            .find(|model| model.model_id == id)
            .unwrap();
        assert_eq!(
            model.source.map(|source| source.id()),
            Some("claude-code-command")
        );
        assert_eq!(model.label, label);
    }
    assert!(
        !result
            .models
            .iter()
            .any(|model| model.label.contains("Opus 4.7"))
    );
}

#[test]
fn capability_discovery_uses_the_settings_model_list_when_the_cli_has_none() {
    use ubume_core::provider_runtime::claude_code_discovery::{
        DiscoverClaudeCodeOptions, discover_claude_code_capabilities,
    };
    let sandbox = Sandbox::new();
    let settings = format!("{}/settings.json", sandbox.root);
    std::fs::write(
        &settings,
        r#"{"availableModels":["sonnet"],"effortLevel":"max"}"#,
    )
    .unwrap();
    let runner = mock_runner(&calls(), |executable, args| {
        if executable == "where.exe" {
            return json!({ "exitCode": 0, "stdout": "C:\\bin\\claude.exe\n" });
        }
        if args.first().map(String::as_str) == Some("auth") {
            return logged_in(json!({}));
        }
        if args.iter().any(|arg| arg == "--help") {
            return json!({ "exitCode": 0, "stdout": "no model json command here" });
        }
        json!({ "exitCode": 0, "stdout": "" })
    });
    let run = move |spec: CommandSpec| runner(spec);
    let discovery = discover_claude_code_capabilities(
        &DiscoverClaudeCodeOptions {
            cwd: sandbox.project(),
            run_command: Some(&run),
            configured_path: None,
            settings_path: Tri::Value(settings),
            timeout_ms: None,
            metadata_paths: Some(Vec::new()),
            managed_settings_path: Some(format!("{}/managed.json", sandbox.root)),
        },
        &sandbox.host(None),
        &ManualClock::new(0.0),
    )
    .unwrap();
    assert_eq!(discovery.model_source.id(), "settings");
    assert_eq!(discovery.models.len(), 1);
    assert_eq!(discovery.models[0].value, "sonnet");
    assert_eq!(discovery.models[0].source.id(), "settings");
    assert_eq!(
        discovery
            .settings
            .as_ref()
            .and_then(|settings| settings.effort_level.as_deref()),
        Some("max")
    );
}

#[test]
fn discovered_models_are_the_fallback_when_the_version_check_fails() {
    let sandbox = Sandbox::new();
    let (runtime, _) = validate(
        &sandbox,
        json!({}),
        mock_runner(&calls(), |executable, args| {
            if executable == "where.exe" {
                return json!({ "exitCode": 0, "stdout": "C:\\bin\\claude.exe\n" });
            }
            match args.first().map(String::as_str) {
                Some("--version") => json!({ "exitCode": 1, "stdout": "" }),
                Some("auth") => logged_in(json!({})),
                _ => json!({ "exitCode": 0 }),
            }
        }),
    );
    let result = runtime.discover_models();
    assert!(!result.models.is_empty());
    for model in &result.models {
        assert_eq!(
            model.source.map(|source| source.id()),
            Some("fallback"),
            "{}",
            model.model_id
        );
    }
}

#[test]
fn a_refresh_returns_claude_models_with_claude_labels() {
    // The reference asks the installed Claude Code; here the machine has none, so every
    // command fails to start, and the result must still be well formed.
    let sandbox = Sandbox::new();
    let mut options = AnthropicRuntimeOptions::new(sandbox.host(None));
    options.clock = Some(Arc::new(ManualClock::new(0.0)));
    options.discovery_paths = ClaudeDiscoveryPaths {
        metadata_paths: Some(Vec::new()),
        managed_settings_path: Some(format!("{}/managed.json", sandbox.root)),
    };
    options.command_runner = Some(mock_runner(
        &calls(),
        |_, _| json!({ "status": "spawn_error", "exitCode": null, "errorCode": "ENOENT" }),
    ));
    let runtime = AnthropicRuntime::new(options);
    let result = runtime
        .refresh_models(
            &RefreshModelsOptions {
                cwd: sandbox.project(),
                local_config: Tri::Absent,
                local_backend: None,
                provider_config: None,
                force_refresh: None,
            },
            &CancelToken::new(),
        )
        .unwrap()
        .unwrap();
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["status"], "ready");
    assert_eq!(value["providerId"], "anthropic");
    assert!(!result.models.is_empty());
    let version = regex::Regex::new(r"(?i)version unknown|\d+(?:\.\d+)?").unwrap();
    for model in &result.models {
        assert!(!model.model_id.starts_with("gpt-"));
        let source = model.source.map(|source| source.id()).unwrap_or_default();
        assert!(
            [
                "claude-code-command",
                "claude-code-package",
                "claude-code-cache",
                "claude-code-config",
                "settings",
                "config",
                "fallback",
            ]
            .contains(&source),
            "{source}"
        );
        assert!(model.label.starts_with("Claude "), "{}", model.label);
        assert!(version.is_match(&model.label), "{}", model.label);
    }
}

// ── The reference's tests: the stream-json helpers it re-exports ─────────────────────────

#[test]
fn stream_json_deltas_follow_the_reference() {
    use ubume_core::provider_runtime::anthropic::{StreamJsonDelta, try_parse_stream_json_delta};
    let line = |value: Value| ubume_json::stringify(&value);
    assert_eq!(
        try_parse_stream_json_delta(&line(json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "Hello there" }] },
        }))),
        StreamJsonDelta::Text("Hello there".into())
    );
    assert_eq!(
        try_parse_stream_json_delta(&line(json!({ "type": "system", "data": {} }))),
        StreamJsonDelta::Nothing
    );
    assert_eq!(
        try_parse_stream_json_delta(&line(json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "tool1" }] },
        }))),
        StreamJsonDelta::Nothing
    );
    for malformed in [
        "{not valid json}",
        "plain text line",
        "{bad json}",
        "some plain text",
        r#"{"type":"assistant""#,
    ] {
        assert_eq!(
            try_parse_stream_json_delta(malformed),
            StreamJsonDelta::Invalid,
            "{malformed}"
        );
    }
    for blank in ["", "   ", "\n"] {
        assert_eq!(
            try_parse_stream_json_delta(blank),
            StreamJsonDelta::Nothing,
            "{blank:?}"
        );
    }
    assert_eq!(
        try_parse_stream_json_delta(&line(json!({
            "type": "assistant",
            "message": { "content": [
                { "type": "text", "text": "Hello" },
                { "type": "text", "text": " world" },
            ] },
        }))),
        StreamJsonDelta::Text("Hello world".into())
    );
}

#[test]
fn the_tool_transcript_captures_the_command_full_result_and_failure() {
    use ubume_core::provider_runtime::anthropic::ClaudeToolParser;
    #[derive(Default)]
    struct Activities(Mutex<Vec<Value>>);
    impl RunHandlers for Activities {
        fn event(&self, event: ProviderEvent) {
            if let ProviderEvent::ToolActivity(activity) = event {
                self.0.lock().unwrap().push(recorded_tool(activity));
            }
        }

        fn tool_approval(
            &self,
            _request: ToolApprovalRequest,
            _withdrawn: &CancelToken,
        ) -> ToolApprovalResult {
            ToolApprovalResult::Decision(ubume_core::providers::types::ToolApprovalDecision::Deny)
        }
    }
    let activities = Arc::new(Activities::default());
    let mut parser = ClaudeToolParser::new(
        Arc::clone(&activities) as SharedRunHandlers,
        Arc::new(ManualClock::new(0.0)),
    );
    parser.parse_line("not json");
    parser.parse_line(&ubume_json::stringify(&json!({
        "type": "assistant",
        "message": { "content": [
            { "type": "tool_use", "id": "call-1", "name": "Bash", "input": { "command": "cat example.ts" } },
        ] },
    })));
    parser.parse_line(&ubume_json::stringify(&json!({
        "type": "user",
        "message": { "content": [{
            "type": "tool_result",
            "tool_use_id": "call-1",
            "content": [{ "text": "line one" }, { "text": "line two" }],
            "is_error": true,
        }] },
    })));
    let activities = activities.0.lock().unwrap();
    assert_eq!(activities.len(), 2);
    assert_eq!(activities[0]["status"], "running");
    assert_eq!(activities[1]["command"], "cat example.ts");
    assert_eq!(activities[1]["status"], "failed");
    assert_eq!(activities[1]["output"], "line one\nline two");
}

/// Runs one chat request for a model that can write `limit` tokens, at `level`; the body sent
/// and the run's outcome.
fn chat_call(level: Option<&str>, limit: u64, reply: Value) -> (Value, Value) {
    let server = LoopbackServer::start(move |_| LoopbackResponse::json(200, &reply));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let mut request = api_request(&sandbox, server.url(), None);
    let mut descriptor = verified().remove(2);
    descriptor.reasoning_control = Some(
        serde_json::from_value(json!({
            "kind": "levels", "default": "", "transport": "parameter",
            "levels": [{ "id": "low", "label": "Low", "description": null }],
        }))
        .unwrap(),
    );
    descriptor.raw = ubume_json::Tri::Value(ubume_json::json!({ "max_tokens": limit }));
    request.model_descriptor = Some(descriptor);
    request.route.reasoning = level.map(str::to_string);
    let recorder = Arc::new(Recorder::default());
    runtime.run(request, Arc::clone(&recorder) as SharedRunHandlers);
    let events = recorder.finished();
    let body = serde_json::from_slice(&server.requests()[0].body).unwrap();
    (body, outcome(&events).clone())
}

#[test]
fn a_chat_answer_gets_the_models_output_limit_up_to_a_cap() {
    let reply = json!({ "content": [{ "type": "text", "text": "ok" }] });
    for (limit, sent) in [(128_000, 16_000), (4096, 4096)] {
        let (body, _) = chat_call(None, limit, reply.clone());
        assert_eq!(body["max_tokens"], sent);
        assert_eq!(body.get("output_config"), None);
        assert_eq!(body.get("thinking"), None);
    }
    let (body, _) = chat_call(Some("low"), 128_000, reply.clone());
    assert_eq!(body["output_config"], json!({ "effort": "low" }));
    // A level the model does not offer becomes the next lower one.
    let (body, _) = chat_call(Some("max"), 128_000, reply);
    assert_eq!(body["output_config"], json!({ "effort": "low" }));
}

#[test]
fn an_answer_lost_to_the_output_limit_is_named_as_such() {
    let reply = json!({ "stop_reason": "max_tokens", "content": [
        { "type": "thinking", "thinking": "", "signature": "s" },
    ] });
    let (_, outcome) = chat_call(Some("low"), 128_000, reply);
    assert_eq!(outcome[0], "error");
    assert!(
        outcome[1].as_str().unwrap().contains("output limit"),
        "{outcome}"
    );
}

/// A descriptor of `verified()` offering only `levels`, with the API's word on thinking.
fn offering(levels: &[&str], adaptive: Option<bool>) -> ProviderModel {
    let mut descriptor = verified().remove(0);
    let options: Vec<Value> = levels
        .iter()
        .map(|level| json!({ "id": level, "label": level, "description": null }))
        .collect();
    descriptor.supported_reasoning_levels =
        Some(serde_json::from_value(Value::Array(options.clone())).unwrap());
    descriptor.reasoning_control = Some(
        serde_json::from_value(json!({
            "kind": "levels", "default": "", "transport": "parameter", "levels": options,
        }))
        .unwrap(),
    );
    if let Some(adaptive) = adaptive {
        descriptor.raw = ubume_json::Tri::Value(ubume_json::json!({
            "capabilities": { "thinking": { "types": { "adaptive": { "supported": adaptive } } } },
        }));
    }
    descriptor
}

fn chat_body(level: Option<&str>, descriptor: ProviderModel) -> Value {
    let reply = json!({ "content": [{ "type": "text", "text": "ok" }] });
    let server = LoopbackServer::start(move |_| LoopbackResponse::json(200, &reply));
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let mut request = api_request(&sandbox, server.url(), None);
    request.model_descriptor = Some(descriptor);
    request.route.reasoning = level.map(str::to_string);
    let recorder = Arc::new(Recorder::default());
    runtime.run(request, Arc::clone(&recorder) as SharedRunHandlers);
    recorder.finished();
    serde_json::from_slice(&server.requests()[0].body).unwrap()
}

#[test]
fn a_chat_level_switches_adaptive_thinking_on_where_the_model_has_it() {
    let sent = chat_body(Some("low"), offering(&["low"], Some(true)));
    assert_eq!(sent["thinking"], json!({ "type": "adaptive" }));
    assert_eq!(sent["output_config"], json!({ "effort": "low" }));
    // Not at Default, and not on a model the API does not call adaptive.
    for (level, adaptive) in [
        (None, Some(true)),
        (Some("low"), Some(false)),
        (Some("low"), None),
    ] {
        let sent = chat_body(level, offering(&["low"], adaptive));
        assert_eq!(sent.get("thinking"), None, "{level:?} {adaptive:?}");
    }
}

#[test]
fn a_claude_code_run_is_told_the_lowered_level() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let request = sonnet_max_request(&sandbox, &offering(&["low", "high"], None));
    let specs = Arc::new(Mutex::new(Vec::new()));
    run_claude(
        &runtime,
        request,
        mock_launcher(&specs, |_| json!({ "stdout": "" })),
    );
    let specs = specs.lock().unwrap();
    assert!(!specs.is_empty());
    for spec in specs.iter() {
        assert_eq!(value_after(&spec.args, "--effort"), Some("high"));
        let env = spec.env.as_ref();
        assert_eq!(
            env.and_then(|env| env.get("CLAUDE_CODE_EFFORT_LEVEL")),
            Some("high")
        );
    }
}

#[test]
fn a_refused_level_is_the_one_that_was_sent() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let descriptor = offering(&["low", "high"], None);
    runtime.reset_for_tests(Some(vec![descriptor.clone()]));
    let request = sonnet_max_request(&sandbox, &descriptor);
    let events = run_claude(
        &runtime,
        request,
        mock_launcher(&Arc::new(Mutex::new(Vec::new())), |_| {
            json!({
                "status": "failed",
                "exitCode": 2,
                "stderr": "Invalid effort high",
                "userMessage": "Invalid effort high",
            })
        }),
    );
    let error = outcome(&events)[1].as_str().unwrap().to_string();
    assert!(error.contains("rejected effort \"high\""), "{error}");
    assert_eq!(effort_levels(&runtime.discover_models().models[0]), ["low"]);
}

#[test]
fn a_picked_level_beats_the_one_in_claude_codes_settings() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let picked = request(
        &sandbox,
        &json!({ "route": {
            "providerId": "anthropic", "modelId": "claude-sonnet-4-20250514",
            "backendKind": "claude-code-auth", "reasoning": "high",
        }}),
    );
    let unpicked = request(
        &sandbox,
        &json!({ "route": {
            "providerId": "anthropic", "modelId": "claude-sonnet-4-20250514",
            "backendKind": "claude-code-auth",
        }}),
    );
    let settings_of = |args: Vec<String>| {
        let at = args.iter().position(|arg| arg == "--settings")?;
        // In front of the `--` that ends the options.
        let end = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        assert!(at + 1 < end, "{args:?}");
        Some(args[at + 1].clone())
    };
    let command_lines = |request: &ProviderChatRequest| {
        [
            runtime.build_claude_code_args(request).unwrap(),
            runtime.build_claude_code_plain_text_args(request).unwrap(),
        ]
        .map(&settings_of)
    };
    assert_eq!(command_lines(&picked), [None, None]);
    let env = r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"low"}}"#;
    let forced = Some(r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"high"}}"#.to_string());
    for file in [
        format!("{}/home/.claude/settings.json", sandbox.root),
        format!("{}/.claude/settings.json", sandbox.project()),
        format!("{}/.claude/settings.local.json", sandbox.project()),
    ] {
        std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
        std::fs::write(&file, env).unwrap();
        assert_eq!(
            command_lines(&picked),
            [forced.clone(), forced.clone()],
            "{file}"
        );
        assert_eq!(command_lines(&unpicked), [None, None], "{file}");
        std::fs::remove_file(&file).unwrap();
    }
}

#[test]
fn a_windows_batch_claude_is_not_handed_json_and_says_that_its_settings_win() {
    let sandbox = Sandbox::new();
    let runtime = sandbox.runtime(sandbox.host(None), 0.0);
    let started = |effort: &str, forced: &str, executable: &str, platform| {
        let file = format!("{}/.claude/settings.json", sandbox.project());
        std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
        let env = json!({ "env": { "CLAUDE_CODE_EFFORT_LEVEL": forced } });
        std::fs::write(&file, ubume_json::stringify(&env)).unwrap();
        let request = request(
            &sandbox,
            &json!({ "route": {
                "providerId": "anthropic", "modelId": "claude-opus-5-6",
                "backendKind": "claude-code-auth", "reasoning": effort,
            }}),
        );
        let recorder = Arc::new(Recorder::default());
        let handlers = Arc::clone(&recorder) as SharedRunHandlers;
        let args = runtime
            .claude_code_launch_args(&request, false, executable, platform, &handlers)
            .expect("arguments");
        (args, recorder.log.lock().unwrap().clone())
    };
    let (args, said) = started("high", "medium", "C:\\tools\\claude.cmd", Platform::Win32);
    assert!(!args.iter().any(|arg| arg == "--settings"), "{args:?}");
    assert!(args.windows(2).any(|pair| pair == ["--effort", "high"]));
    let said = format!("{said:?}");
    assert!(
        said.contains(
            "Claude Code's settings fix the reasoning level at medium, and Ubume cannot change that for claude.cmd. The High you picked does not apply."
        ),
        "{said}"
    );
    // The same level, or nothing picked: nothing to say.
    for (effort, forced) in [("high", "high"), ("", "medium")] {
        let (_, said) = started(effort, forced, "claude.cmd", Platform::Win32);
        assert!(said.is_empty(), "{said:?}");
    }
    let (args, said) = started("high", "medium", "claude.exe", Platform::Win32);
    assert!(args.iter().any(|arg| arg == "--settings"), "{args:?}");
    assert!(said.is_empty(), "{said:?}");
}
