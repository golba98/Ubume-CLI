//! Replays `golden/core/antigravity_runs.json` (`parity/core/antigravity_runs.ts`): whole
//! runs against scripted stand-ins for `agy`, comparing every handler call, each command
//! spec, how often each attempt was cancelled, a refused first command line and whether the
//! run control reported stopped.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, Millis};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers,
};
use ubume_core::process::output_capture::OutputCapture;
use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
use ubume_core::provider_runtime::antigravity::{
    AgyLauncher, AgyProcess, AgyRunOptions, run_antigravity_with_runner,
};
use ubume_core::provider_runtime::execution::ManualTimers;
use ubume_core::provider_runtime::types::{
    ProviderChatRequest, ProviderImageAttachment, ProviderModel, ProviderRoute, RunIntent,
};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_core::workspace::conversation_store::{ConversationMessage, NativeSessionReference};
use ubume_json::{Tri, Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    clock_start: Millis,
    step: Millis,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    models: Vec<ProviderModel>,
    executable: String,
    platform: String,
    request: RequestParts,
    attempts: Vec<AttemptScript>,
    cancel_after: Option<usize>,
    cancel_at_start: bool,
    cancel_at_end: bool,
    events: Vec<Value>,
    specs: Vec<Value>,
    thrown: Option<String>,
    stopped: Option<bool>,
    clock: Millis,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestParts {
    prompt: String,
    route: ProviderRoute,
    runtime: RuntimeParts,
    workspace_root: String,
    #[serde(default)]
    run_intent: Option<String>,
    #[serde(default)]
    conversation_history: Option<Vec<ConversationMessage>>,
    #[serde(default)]
    native_sessions: Option<Vec<NativeSessionReference>>,
    #[serde(default)]
    image_attachments: Option<Vec<ProviderImageAttachment>>,
    #[serde(default)]
    model_descriptor: Option<ProviderModel>,
    #[serde(default)]
    provider_config: Option<ProviderWorkspaceOverride>,
}

#[derive(Deserialize)]
struct RuntimeParts {
    mode: String,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AttemptScript {
    #[serde(default)]
    chunks: Vec<(String, ChunkText)>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    reject: Option<String>,
    #[serde(default)]
    launch_error: Option<String>,
    #[serde(default)]
    stopped: bool,
    #[serde(default)]
    hang: bool,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum ChunkText {
    Text(String),
    Repeat { repeat: String, count: usize },
}

impl ChunkText {
    fn expand(&self) -> String {
        match self {
            ChunkText::Text(text) => text.clone(),
            ChunkText::Repeat { repeat, count } => repeat.repeat(*count),
        }
    }
}

/// `Date.now()` as the parity script replaces it: a step further on every reading.
struct SteppingClock {
    now: Mutex<Millis>,
    step: Millis,
}

impl Clock for SteppingClock {
    fn now_ms(&self) -> Millis {
        let mut now = self.now.lock().unwrap();
        *now += self.step;
        *now
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

/// The result the scripted runner reports, with the reference script's defaults.
fn command_result(fields: &Value) -> CommandResult {
    let text = |key: &str, default: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    };
    let status = CommandStatus::from_id(&text("status", "completed")).unwrap();
    let exit_code = match fields.get("exitCode") {
        Some(Value::Null) => None,
        Some(code) => code.as_i64(),
        None => Some(0),
    };
    let mut result = CommandResult::completed();
    result.status = status;
    result.exit_code = exit_code;
    result.signal = None;
    result.stdout = text("stdout", "");
    result.stderr = text("stderr", "");
    result.started_at = 0.0;
    result.ended_at = 0.0;
    result.duration_ms = fields
        .get("durationMs")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    result.user_message = text("userMessage", "Command completed.");
    result
}

/// One scripted attempt in progress.
struct Scripted {
    result: Mutex<Option<Result<CommandResult, String>>>,
    settled: Latch,
    stopped: Option<Latch>,
    hang: bool,
    reject: Option<String>,
    cancels: Arc<AtomicUsize>,
}

impl Scripted {
    fn settle(&self, result: CommandResult) {
        {
            let mut slot = self.result.lock().unwrap();
            if slot.is_some() {
                return;
            }
            *slot = Some(match &self.reject {
                Some(message) => Err(message.clone()),
                None => Ok(result),
            });
        }
        self.settled.set();
        if let Some(stopped) = &self.stopped {
            stopped.set();
        }
    }
}

struct ScriptedProcess(Arc<Scripted>);

impl AgyProcess for ScriptedProcess {
    fn wait(&self) -> Result<CommandResult, String> {
        self.0.settled.wait();
        self.0.result.lock().unwrap().clone().unwrap()
    }

    fn stopped(&self) -> Option<Latch> {
        self.0.stopped.clone()
    }

    fn cancel(&self) {
        self.0.cancels.fetch_add(1, Ordering::SeqCst);
        if self.0.hang {
            self.0.settle(command_result(&json!({
                "status": "canceled",
                "exitCode": null,
                "userMessage": "Canceled.",
            })));
        }
    }
}

/// What the scripted runner shares with the test.
#[derive(Default)]
struct Script {
    next: AtomicUsize,
    delivered: Mutex<usize>,
    token: Mutex<Option<CancelToken>>,
    go: Latch,
    specs: Mutex<Vec<(Value, Arc<AtomicUsize>)>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

fn launcher(
    script: &Arc<Script>,
    attempts: &[AttemptScript],
    host_env: &Env,
    cancel_after: Option<usize>,
) -> AgyLauncher {
    let script = Arc::clone(script);
    let attempts = attempts.to_vec();
    let host_env = host_env.clone();
    Arc::new(move |spec: CommandSpec, streams: CommandStreamHandlers| {
        let index = script.next.fetch_add(1, Ordering::SeqCst);
        let attempt = attempts
            .get(index)
            .cloned()
            .ok_or_else(|| format!("no attempt {}", index + 1))?;
        let cancels = Arc::new(AtomicUsize::new(0));
        let capture = match spec.capture {
            OutputCapture::Bounded { max_chars } => json!({ "maxChars": max_chars }),
            OutputCapture::Full => Value::Null,
        };
        let entry = json!({
            "executable": spec.executable,
            "args": spec.args,
            "cwd": spec.cwd,
            "env": if spec.env.as_ref() == Some(&host_env) { json!("inherited") } else { json!(format!("{:?}", spec.env)) },
            "timeoutMs": spec.timeout_ms,
            "capture": capture,
        });
        script
            .specs
            .lock()
            .unwrap()
            .push((entry, Arc::clone(&cancels)));
        if let Some(message) = &attempt.launch_error {
            return Err(message.clone());
        }
        let scripted = Arc::new(Scripted {
            result: Mutex::new(None),
            settled: Latch::new(),
            stopped: attempt.stopped.then(Latch::new),
            hang: attempt.hang,
            reject: attempt.reject.clone(),
            cancels,
        });
        let worker = {
            let script = Arc::clone(&script);
            let scripted = Arc::clone(&scripted);
            let mut streams = streams;
            thread::spawn(move || {
                script.go.wait();
                for (stream, text) in &attempt.chunks {
                    if scripted.settled.is_set() {
                        break;
                    }
                    let handler = if stream == "stdout" {
                        streams.on_stdout.as_mut()
                    } else {
                        streams.on_stderr.as_mut()
                    };
                    if let Some(handler) = handler {
                        handler(&text.expand());
                    }
                    let delivered = {
                        let mut delivered = script.delivered.lock().unwrap();
                        *delivered += 1;
                        *delivered
                    };
                    if Some(delivered) == cancel_after {
                        let token = script.token.lock().unwrap().clone();
                        if let Some(token) = token {
                            token.cancel();
                        }
                    }
                }
                if !attempt.hang {
                    let fields = attempt.result.clone().unwrap_or_else(|| json!({}));
                    scripted.settle(command_result(&fields));
                }
            })
        };
        script.threads.lock().unwrap().push(worker);
        Ok(Box::new(ScriptedProcess(scripted)) as Box<dyn AgyProcess>)
    })
}

fn request(parts: &RequestParts) -> ProviderChatRequest {
    let mut runtime = resolve_runtime_config(&default_runtime_config(), Platform::Linux);
    runtime.mode = Mode::from_id(&parts.runtime.mode).unwrap();
    ProviderChatRequest {
        model_descriptor: parts.model_descriptor.clone(),
        prompt: parts.prompt.clone(),
        prompt_policy: None,
        claude_command_path: None,
        antigravity_command_path: None,
        image_attachments: parts.image_attachments.clone(),
        route: parts.route.clone(),
        runtime,
        workspace_root: parts.workspace_root.clone(),
        project_instructions: Tri::Absent,
        local_config: Tri::Absent,
        resolved_local_agent_config: None,
        run_intent: parts.run_intent.as_deref().and_then(RunIntent::from_id),
        approval_surface: None,
        conversation_history: parts.conversation_history.clone(),
        local_context_checkpoint: None,
        local_harness_session: None,
        native_sessions: parts.native_sessions.clone(),
        provider_config: parts.provider_config.clone(),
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

/// Waits until the scripted attempts have finished and, when the reference saw the run
/// stop, until it has; then a little longer, so nothing still in flight is missed.
fn settle(script: &Script, handlers: &RecordingHandlers, expect_stopped: bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let threads: Vec<JoinHandle<()>> = std::mem::take(&mut *script.threads.lock().unwrap());
        if threads.is_empty() {
            break;
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }
    if expect_stopped && let Some(stopped) = handlers.stopped() {
        let left = deadline.saturating_duration_since(Instant::now());
        stopped.wait_timeout(left);
    }
    thread::sleep(Duration::from_millis(60));
}

#[test]
fn agy_runs_match_the_reference() {
    let golden: Golden = load_golden("core", "antigravity_runs.json");
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        let env = Env::from_pairs(
            Platform::Linux,
            [("PATH", "/usr/bin:/bin"), ("HOME", "/home/agy")],
        );
        let host = Host::new(Platform::Linux, env.clone(), "/home/agy", "/tmp");
        // The reference refused these two for their reasoning level. Ubume drops a level
        // the model does not take, says so and starts `agy` with the model's selector.
        let now_runs = match scenario.name.as_str() {
            "unknown reasoning has no selector" => Some((
                "gemini-3.7-flash-high",
                Some("gemini-3.7-flash does not offer Max reasoning, so High is used."),
            )),
            // Nothing is known about this model's reasoning, so there is nothing to say.
            "reasoning on a fixed model has no selector" => Some(("claude-sonnet-4-6", None)),
            _ => None,
        };
        // The recorded scenarios have no attempt for them.
        let attempts = match now_runs {
            Some(_) => vec![
                serde_json::from_value(json!({ "launchError": "no attempt 1" }))
                    .expect("an attempt"),
            ],
            None => scenario.attempts.clone(),
        };
        let script = Arc::new(Script::default());
        let clock = Arc::new(SteppingClock {
            now: Mutex::new(golden.clock_start),
            step: golden.step,
        });
        let handlers = RecordingHandlers::new();
        let platform = if scenario.platform == "win32" {
            Platform::Win32
        } else {
            Platform::Linux
        };
        let options = AgyRunOptions {
            launcher: launcher(&script, &attempts, &env, scenario.cancel_after),
            executable: scenario.executable.clone(),
            platform,
            models: scenario.models.clone(),
            host,
            clock: clock.clone(),
            timers: Some(Arc::new(ManualTimers::new())),
        };
        let started =
            run_antigravity_with_runner(request(&scenario.request), handlers.clone(), options);
        let thrown = match started {
            Ok(token) => {
                *script.token.lock().unwrap() = Some(token.clone());
                if scenario.cancel_at_start {
                    token.cancel();
                }
                None
            }
            Err(message) => Some(message),
        };
        script.go.set();
        settle(&script, &handlers, scenario.stopped == Some(true));
        if scenario.cancel_at_end
            && let Some(token) = script.token.lock().unwrap().clone()
        {
            token.cancel();
            thread::sleep(Duration::from_millis(20));
        }

        let name = &scenario.name;
        let events: Vec<Value> = handlers.events().iter().filter_map(recorded).collect();
        match now_runs {
            // The attempt given above is refused, so the run stops at starting `agy`.
            Some((selector, notice)) => {
                let mut want = vec![
                    json!([
                        "progress",
                        "google-model",
                        "stdout",
                        format!("Using Google / {selector}")
                    ]),
                    json!(["runControl"]),
                    json!([
                        "progress",
                        "agy-permissions",
                        "stdout",
                        "Antigravity permissions: accept-edits. Antigravity cannot send approval prompts to Ubume; actions its policy would ask about are denied."
                    ]),
                    json!(["error", "no attempt 1", null, null]),
                ];
                if let Some(notice) = notice {
                    want.insert(0, json!(["progress", "reasoning-level", "stderr", notice]));
                }
                report.check(|| format!("events of {name}"), events, want);
            }
            None => report.check(
                || format!("events of {name}"),
                events,
                scenario.events.clone(),
            ),
        }
        let specs: Vec<Value> = script
            .specs
            .lock()
            .unwrap()
            .iter()
            .map(|(entry, cancels)| {
                let mut entry = entry.clone();
                entry["cancels"] = json!(cancels.load(Ordering::SeqCst));
                ubume_json::normalize(&mut entry);
                entry
            })
            .collect();
        match now_runs {
            Some((selector, _)) => {
                let args: Vec<&str> = specs[0]["args"]
                    .as_array()
                    .expect("arguments")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                let after = |flag: &str| {
                    args.iter()
                        .position(|arg| *arg == flag)
                        .map(|at| args[at + 1])
                };
                report.check(
                    || format!("command of {name}"),
                    (specs.len(), after("--model"), after("--effort")),
                    (1, Some(selector), None),
                );
            }
            None => report.check(|| format!("specs of {name}"), specs, scenario.specs.clone()),
        }
        report.check(
            || format!("refused command line of {name}"),
            thrown,
            scenario.thrown.clone(),
        );
        let stopped = handlers.stopped().map(|stopped| stopped.is_set());
        let expected_stopped = now_runs.map_or(scenario.stopped, |_| Some(true));
        report.check(|| format!("stopped of {name}"), stopped, expected_stopped);
        report.check(
            || format!("clock readings of {name}"),
            *clock.now.lock().unwrap(),
            scenario.clock,
        );
    }
    report.finish("antigravity_runs");
}
