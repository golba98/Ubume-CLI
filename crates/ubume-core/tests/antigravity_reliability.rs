//! The reference's reliability checks of the Google runtime, from the provider suites shared
//! by every runtime: the Antigravity cases of `streamReliability.test.ts` (incremental text,
//! terminal statuses, tool failures, recovery from a missing saved conversation once the
//! first process has stopped, and the unlimited task deadline), the Google request of
//! `providerRequests.test.ts`, and the Google cases of `providerExecution.test.ts`, whose
//! fake agent (the reference's own script) runs for real: a long run with large fragmented
//! tool output, cancellation after a completed tool, a failure followed by a good run,
//! malformed output from a stalled child and a configured task deadline.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::clock::{Clock, ManualClock, SystemClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::external_sessions::types::ExternalSessionSource;
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::process::command_runner::{
    CommandResult, CommandSpec, CommandStatus, CommandStreamHandlers,
};
use ubume_core::provider_runtime::antigravity::{
    AgyLauncher, AgyProcess, AgyRunOptions, parse_agy_models_output, run_antigravity_with_runner,
};
use ubume_core::provider_runtime::antigravity_stream::AntigravityStreamParser;
use ubume_core::provider_runtime::native_continuation::completed_native_session;
use ubume_core::provider_runtime::types::{ProviderChatRequest, ProviderModel, ProviderRoute};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_core::session::types::{RunToolActivity, ToolStatus};
use ubume_json::{Tri, Value, json};

const LIMIT: Duration = Duration::from_secs(10);

fn line(record: Value) -> String {
    format!("{}\n", ubume_json::to_string(&record).unwrap())
}

fn tools(handlers: &RecordingHandlers) -> Vec<RunToolActivity> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolActivity(tool) => Some(tool),
            _ => None,
        })
        .collect()
}

fn host() -> Host {
    let platform = Platform::current();
    Host::new(
        platform,
        Env::from_pairs(platform, [("PATH", "")]),
        "/home/agy",
        "/tmp",
    )
}

/// The reference suite's request: a Claude Code route on `haiku`, here moved to Google.
fn fixture_request(route: Value) -> ProviderChatRequest {
    ProviderChatRequest {
        model_descriptor: None,
        prompt: "fixture".to_string(),
        prompt_policy: None,
        claude_command_path: None,
        antigravity_command_path: None,
        image_attachments: None,
        route: serde_json::from_value::<ProviderRoute>(route).unwrap(),
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::current()),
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

fn haiku_route(provider: &str) -> Value {
    json!({ "providerId": provider, "modelId": "haiku", "backendKind": "claude-code-auth" })
}

/// A finished command with the reliability suite's defaults.
fn finished(
    stdout: &str,
    stderr: &str,
    status: CommandStatus,
    exit_code: Option<i64>,
) -> CommandResult {
    let mut result = CommandResult::completed();
    result.status = status;
    result.exit_code = exit_code;
    result.signal = None;
    result.stdout = stdout.to_string();
    result.stderr = stderr.to_string();
    result.started_at = 0.0;
    result.ended_at = 1.0;
    result.duration_ms = 1.0;
    result.user_message = "Command completed.".to_string();
    result
}

/// A command whose result is known at once and whose process tree stops when `stopped` is
/// set (at once when it is `None`).
struct Scripted {
    result: CommandResult,
    stopped: Latch,
}

impl AgyProcess for Scripted {
    fn wait(&self) -> Result<CommandResult, String> {
        Ok(self.result.clone())
    }

    fn stopped(&self) -> Option<Latch> {
        Some(self.stopped.clone())
    }

    fn cancel(&self) {}
}

fn options(launcher: AgyLauncher, executable: &str, models: Vec<ProviderModel>) -> AgyRunOptions {
    AgyRunOptions {
        launcher,
        executable: executable.to_string(),
        platform: Platform::current(),
        models,
        host: host(),
        clock: Arc::new(SystemClock),
        timers: None,
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what} never happened");
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait_for_outcome(handlers: &RecordingHandlers) {
    wait_until("the run's outcome", || {
        !handlers.responses().is_empty() || !handlers.errors().is_empty()
    });
}

// ─── streamReliability.test.ts ────────────────────────────────────────────────

#[test]
fn agy_streams_incremental_text_including_identical_consecutive_fragments_and_done_suffixes() {
    let handlers = RecordingHandlers::new();
    let mut parser = AntigravityStreamParser::new(handlers.clone(), Arc::new(SystemClock));
    for (state, delta) in [("ACTIVE", "ha"), ("ACTIVE", "ha"), ("DONE", "!")] {
        parser.push(&line(json!({
            "event": "step_update",
            "step_update": {
                "conversation_id": "g1",
                "step_index": 1,
                "state": state,
                "step_type": "agent_response",
                "text_delta": delta,
            },
        })));
    }
    parser.push(
        &ubume_json::to_string(&json!({
            "event": "result",
            "result": { "conversation_id": "g1", "status": "SUCCESS", "response": "haha!" },
        }))
        .unwrap(),
    );
    parser.flush();
    assert_eq!(handlers.assistant_text(), "haha!");
    assert_eq!(parser.final_text(), "haha!");
    assert_eq!(parser.session_id(), Some("g1"));
}

#[test]
fn agy_terminal_statuses_other_than_success_are_not_a_successful_response() {
    for status in [
        "ERROR",
        "WAITING",
        "INTERRUPTED",
        "CANCELED",
        "RUNNING",
        "INVALID",
    ] {
        let mut parser =
            AntigravityStreamParser::new(RecordingHandlers::new(), Arc::new(SystemClock));
        parser.push(
            &ubume_json::to_string(&json!({
                "event": "result",
                "result": { "status": status, "error": format!("fixture {status}") },
            }))
            .unwrap(),
        );
        parser.flush();
        let failure = parser.failure().unwrap_or_default();
        assert!(failure.contains(status), "{status}: {failure:?}");
    }
}

#[test]
fn agy_reports_incomplete_structured_streams_and_native_tool_failures() {
    let handlers = RecordingHandlers::new();
    let clock = Arc::new(ManualClock::new(1_765_000_000_000.0));
    let mut parser = AntigravityStreamParser::new(handlers.clone(), clock);
    parser.push(&line(json!({
        "event": "step_update",
        "step_update": {
            "step_type": "tool",
            "step_index": 3,
            "state": "DONE",
            "duration_seconds": 0.567,
            "tool_name": "run_command",
            "tool_info": {
                "parameters": { "CommandLine": "fixture command" },
                "output": "denied",
                "error": { "type": "permission" },
            },
        },
    })));
    let tools = tools(&handlers);
    let statuses: Vec<ToolStatus> = tools.iter().map(|tool| tool.status).collect();
    assert_eq!(statuses, [ToolStatus::Running, ToolStatus::Failed]);
    let Tri::Value(completed_at) = tools[1].completed_at else {
        panic!("the failed tool has a completion time");
    };
    assert_eq!(completed_at - tools[1].started_at, 567.0);
    assert!(
        parser
            .failure()
            .is_some_and(|failure| failure.contains("before a final result"))
    );
}

#[test]
fn google_missing_native_session_retries_once_after_teardown_with_the_saved_dialogue() {
    let base = fixture_request(haiku_route("anthropic"));
    let reference = completed_native_session(
        &base,
        ExternalSessionSource::Antigravity,
        "missing-session",
        "prior answer",
    );
    let mut next = fixture_request(haiku_route("google"));
    next.prompt = "next prompt".to_string();
    next.conversation_history = Some(
        serde_json::from_value(json!([
            { "role": "user", "content": "fixture" },
            { "role": "assistant", "content": "prior answer" },
        ]))
        .unwrap(),
    );
    next.native_sessions = Some(vec![reference]);

    let first_stopped = Latch::new();
    let specs: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let launcher: AgyLauncher = {
        let specs = Arc::clone(&specs);
        let first_stopped = first_stopped.clone();
        Arc::new(move |spec: CommandSpec, _streams| {
            let mut specs = specs.lock().unwrap();
            specs.push(spec.args);
            let process = if specs.len() == 1 {
                Scripted {
                    result: finished(
                        "",
                        "Session missing-session not found",
                        CommandStatus::Failed,
                        Some(1),
                    ),
                    stopped: first_stopped.clone(),
                }
            } else {
                let stopped = Latch::new();
                stopped.set();
                Scripted {
                    result: finished(
                        r#"{"event":"result","result":{"status":"SUCCESS","response":"recovered"}}"#,
                        "",
                        CommandStatus::Completed,
                        Some(0),
                    ),
                    stopped,
                }
            };
            Ok(Box::new(process) as Box<dyn AgyProcess>)
        })
    };
    let handlers = RecordingHandlers::new();
    let models = parse_agy_models_output("haiku  Haiku");
    run_antigravity_with_runner(next, handlers.clone(), options(launcher, "fixture", models))
        .unwrap();

    thread::sleep(Duration::from_millis(50));
    {
        let specs = specs.lock().unwrap();
        assert_eq!(
            specs.len(),
            1,
            "no retry before the first process has stopped"
        );
        assert!(specs[0].iter().any(|arg| arg == "--conversation"));
    }
    first_stopped.set();
    wait_for_outcome(&handlers);
    assert_eq!(handlers.responses(), ["recovered"]);
    let stopped = handlers.stopped().expect("a run control");
    assert!(stopped.wait_timeout(LIMIT), "the run never stopped");
    let specs = specs.lock().unwrap();
    assert_eq!(specs.len(), 2);
    assert!(!specs[1].iter().any(|arg| arg == "missing-session"));
    assert!(specs[1].last().unwrap().contains("prior answer"));
}

#[test]
fn google_never_passes_a_short_command_deadline_to_an_unlimited_agent_task() {
    let limits: Arc<Mutex<Vec<Option<f64>>>> = Arc::default();
    let launcher: AgyLauncher = {
        let limits = Arc::clone(&limits);
        Arc::new(
            move |spec: CommandSpec, mut streams: CommandStreamHandlers| {
                limits.lock().unwrap().push(spec.timeout_ms);
                let output = json!({
                    "event": "result",
                    "result": { "status": "SUCCESS", "response": "long task completed" },
                });
                if let Some(on_stdout) = streams.on_stdout.as_mut() {
                    on_stdout(&ubume_json::to_string(&output).unwrap());
                }
                let stopped = Latch::new();
                stopped.set();
                let mut result = finished("", "", CommandStatus::Completed, Some(0));
                result.duration_ms = 700_000.0;
                Ok(Box::new(Scripted { result, stopped }) as Box<dyn AgyProcess>)
            },
        )
    };
    let handlers = RecordingHandlers::new();
    let models = parse_agy_models_output("haiku  Haiku");
    run_antigravity_with_runner(
        fixture_request(haiku_route("google")),
        handlers.clone(),
        options(launcher, "fixture", models),
    )
    .unwrap();
    wait_for_outcome(&handlers);
    let stopped = handlers.stopped().expect("a run control");
    assert!(stopped.wait_timeout(LIMIT), "the run never stopped");
    assert_eq!(*limits.lock().unwrap(), [Some(0.0)]);
    assert!(handlers.errors().is_empty(), "{:?}", handlers.errors());
    assert_eq!(handlers.responses(), ["long task completed"]);
}

// ─── providerRequests.test.ts ─────────────────────────────────────────────────

#[test]
fn google_request_executes_agy_with_exact_model_and_prompt_arguments() {
    let model = parse_agy_models_output("gemini-3.5-flash-high\tGemini 3.5 Flash (High)").remove(0);
    let captured: Arc<Mutex<Option<CommandSpec>>> = Arc::default();
    let launcher: AgyLauncher = {
        let captured = Arc::clone(&captured);
        Arc::new(move |spec: CommandSpec, _streams| {
            *captured.lock().unwrap() = Some(spec);
            let mut result = finished(
                "Antigravity response",
                "",
                CommandStatus::Completed,
                Some(0),
            );
            result.ended_at = 0.0;
            result.duration_ms = 0.0;
            result.user_message = "done".to_string();
            let stopped = Latch::new();
            stopped.set();
            Ok(Box::new(Scripted { result, stopped }) as Box<dyn AgyProcess>)
        })
    };
    let mut request = fixture_request(json!({
        "providerId": "google",
        "modelId": model.model_id,
        "backendKind": "antigravity-cli-auth",
    }));
    request.prompt = "hello from test".to_string();
    request.model_descriptor = Some(model);
    let handlers = RecordingHandlers::new();
    run_antigravity_with_runner(
        request,
        handlers.clone(),
        options(launcher, "agy", Vec::new()),
    )
    .unwrap();
    wait_for_outcome(&handlers);
    assert_eq!(handlers.responses(), ["Antigravity response"]);
    let spec = captured.lock().unwrap().clone().expect("agy was started");
    assert_eq!(spec.executable, "agy");
    assert_eq!(
        spec.args,
        [
            "--model",
            "gemini-3.5-flash-high",
            "--mode",
            "auto",
            "--output-format",
            "stream-json",
            "--print-timeout",
            "0",
            "-p",
            "hello from test",
        ]
    );
}

// ─── providerExecution.test.ts (Google) ───────────────────────────────────────

#[cfg(unix)]
mod fake_agent {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use ubume_core::cancel::CancelToken;
    use ubume_core::providers::types::{
        ProviderEventKind, RunHandlers, ToolApprovalRequest, ToolApprovalResult,
    };

    use ubume_core::provider_launcher::types::ProviderWorkspaceOverride;
    use ubume_core::provider_runtime::antigravity::agy_process_launcher;
    use ubume_core::workspace::ownership::acquire_ownership;
    use ubume_testkit::{FakeExecutable, IsolatedEnv};

    use super::*;

    /// The reference's fake agent, which runs real local commands and speaks each provider's
    /// own protocol; only its Google branches run here.
    const AGENT: &str = r#"
const fs = require('node:fs'), cp = require('node:child_process');
const args = process.argv.slice(2), provider = scenario.provider;
if (args.includes('--help')) { console.log('Usage: exec --config --model --conversation --print'); process.exit(0); }
if (args.includes('--version')) { console.log('fixture 1.0.0'); process.exit(0); }
if (args.includes('--auto-approve') || args.includes('--dangerously-skip-permissions')) throw Error('Permission bypass');
const output = async text => { if (!process.stdout.write(text)) await new Promise(r => process.stdout.once('drain',r)); };
const send = async record => { const text=JSON.stringify(record)+'\n'; for(let i=0;i<text.length;i+=4093) await output(text.slice(i,i+4093)); };
async function main() {
  let prompt = args.at(-1);
  if (provider==='mistral'||provider==='openai'||provider==='codex') { prompt=''; for await(const chunk of process.stdin) prompt+=chunk; }
  const cd=args.indexOf('--cd'); if(cd>=0)process.chdir(args[cd+1]);
  log({args,cwd:process.cwd(),prompt});
  if (prompt.includes('failure')) { console.error('Fixture authentication expired'); process.exitCode=1;return; }
  if (prompt.includes('protocol')) { await output('{invalid-json}\n');setInterval(()=>{},1000);return; }
  const sid=provider+'-session';
  if (provider==='anthropic') await send({type:'system',subtype:'init',session_id:sid});
  else if(provider==='google') await send({event:'init',conversation_id:sid,init:{cwd:process.cwd()}});
  else if(provider==='openai'||provider==='codex') await send({type:'thread.started',thread_id:sid});
  for(let i=0;i<3;i++) {
    const id='tool-'+i, command='create fixture-'+i+'.txt';
    if(provider==='anthropic')await send({type:'assistant',message:{content:[{type:'tool_use',id,name:'Bash',input:{command}}]}});
    else if(provider==='google')await send({event:'step_update',step_update:{step_index:i,state:'ACTIVE',step_type:'tool',tool_name:'run_command',tool_info:{parameters:{CommandLine:command}}}});
    else if(provider==='openai'||provider==='codex')await send({type:'item.started',item:{id,type:'command_execution',command,status:'in_progress'}});
    cp.execFileSync(process.execPath,['-e','require("node:fs").writeFileSync('+JSON.stringify('fixture-'+i+'.txt')+',"ok")']);
    const output='large tool output 雪 '.repeat(12000);
    if(provider==='anthropic')await send({type:'user',message:{content:[{type:'tool_result',tool_use_id:id,content:output}]}});
    else if(provider==='google')await send({event:'step_update',step_update:{step_index:i,state:'DONE',step_type:'tool',tool_name:'run_command',tool_info:{parameters:{CommandLine:command},output}}});
    else if(provider==='mistral')await send({type:'effect',id,session_id:sid,generation_status:'completed',title:command,state:{status:'completed',output_text:output,duration_ms:5}});
    else await send({type:'item.completed',item:{id,type:'command_execution',command,status:'completed',aggregated_output:output,exit_code:0}});
    if(prompt.includes('cancel')||prompt.includes('timeout')){setInterval(()=>{},1000);return;}
  }
  // A completed tool does not finish the request. Continue after a quiet interval.
  await new Promise(r=>setTimeout(r,80));
  const answer='DONE:'+provider+':雪';
  if(provider==='anthropic') { await send({type:'assistant',message:{id:'final',content:[{type:'text',text:answer}]}});await output(JSON.stringify({type:'result',subtype:'success',result:answer,session_id:sid})); }
  else if(provider==='google') { await send({event:'step_update',step_update:{step_index:10,state:'DONE',step_type:'agent_response',text_delta:answer}});await output(JSON.stringify({event:'result',result:{status:'SUCCESS',response:answer,conversation_id:sid}})); }
  else if(provider==='mistral')await output(JSON.stringify({type:'message',id:'final',session_id:sid,generation_status:'completed',role:'assistant',content:[{type:'text',text:answer}]}));
  else {await send({type:'item.completed',item:{id:'final',type:'agent_message',text:answer}});await send({type:'turn.completed',usage:{input_tokens:5,output_tokens:5}});}
}
main().catch(error=>{console.error(error);process.exitCode=1});
"#;

    /// The fixture driver's handlers: everything is recorded, the outcome settles the run, and
    /// in cancel mode the first completed tool cancels it.
    struct DriverHandlers {
        inner: Arc<RecordingHandlers>,
        cancel_on_completed_tool: bool,
        token: Mutex<Option<CancelToken>>,
        cancel_requested: AtomicBool,
        settled: Latch,
    }

    impl DriverHandlers {
        fn cancel(&self) {
            self.cancel_requested.store(true, Ordering::SeqCst);
            if let Some(token) = self.token.lock().unwrap().as_ref() {
                token.cancel();
            }
        }

        fn arm(&self, token: CancelToken) {
            let requested = self.cancel_requested.load(Ordering::SeqCst);
            *self.token.lock().unwrap() = Some(token.clone());
            if requested {
                token.cancel();
            }
        }
    }

    impl RunHandlers for DriverHandlers {
        fn event(&self, event: ProviderEvent) {
            let completed_tool = matches!(
                &event,
                ProviderEvent::ToolActivity(tool) if tool.status == ToolStatus::Completed
            );
            let outcome = matches!(
                event,
                ProviderEvent::Response(_) | ProviderEvent::Error { .. }
            );
            self.inner.event(event);
            if self.cancel_on_completed_tool && completed_tool {
                self.cancel();
                self.settled.set();
            }
            if outcome {
                self.settled.set();
            }
        }

        fn handles(&self, kind: ProviderEventKind) -> bool {
            self.inner.handles(kind)
        }

        fn tool_approval(
            &self,
            request: ToolApprovalRequest,
            withdrawn: &CancelToken,
        ) -> ToolApprovalResult {
            self.inner.tool_approval(request, withdrawn)
        }
    }

    /// What the reference's driver prints about one fixture run.
    struct Driven {
        response: Option<String>,
        error: Option<String>,
        canceled: bool,
        deltas: String,
        completed_tools: usize,
        calls: Vec<Value>,
    }

    /// Runs the fake agent once through the Google adapter in `workspace`, holding the
    /// workspace's execution lease as the reference's driver does, and waits for the run's
    /// process to stop before releasing it.
    fn run_fixture(sandbox: &IsolatedEnv, workspace: &Path, mode: &str) -> Driven {
        fs::create_dir_all(workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let workspace_text = workspace.to_string_lossy().into_owned();
        let fake = FakeExecutable::new("agent", AGENT, &json!({ "provider": "google" }));
        let platform = Platform::current();
        let host = Host::new(
            platform,
            Env::from_pairs(platform, sandbox.vars()),
            &sandbox.home().to_string_lossy(),
            &workspace_text,
        );
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let mut lease = acquire_ownership(&host, &workspace_text, "execution", clock.as_ref())
            .unwrap_or_else(|_| panic!("the execution lease of {workspace_text} is free"));

        let mut request = fixture_request(json!({
            "providerId": "google",
            "modelId": "fixture",
            "backendKind": "antigravity-cli-auth",
        }));
        request.prompt = format!("{mode}:google");
        request.workspace_root = workspace_text.clone();
        if mode == "timeout" {
            request.provider_config = Some(ProviderWorkspaceOverride {
                execution_timeout_ms: Some(200.0),
                ..ProviderWorkspaceOverride::default()
            });
        }
        let recorded = RecordingHandlers::new();
        let handlers = Arc::new(DriverHandlers {
            inner: recorded.clone(),
            cancel_on_completed_tool: mode == "cancel",
            token: Mutex::new(None),
            cancel_requested: AtomicBool::new(false),
            settled: Latch::new(),
        });
        let token = run_antigravity_with_runner(
            request,
            handlers.clone(),
            AgyRunOptions {
                launcher: agy_process_launcher(host.clone()),
                executable: fake.path().to_string_lossy().into_owned(),
                platform,
                models: parse_agy_models_output("fixture  Fixture"),
                host: host.clone(),
                clock,
                timers: None,
            },
        )
        .unwrap();
        handlers.arm(token.clone());
        assert!(
            handlers.settled.wait_timeout(LIMIT),
            "{mode}: the run never settled"
        );
        let stopped = recorded.stopped().expect("a run control");
        assert!(
            stopped.wait_timeout(LIMIT),
            "{mode}: the run's process never stopped"
        );
        token.cancel();
        lease.release().unwrap();

        let error = recorded.events().into_iter().find_map(|event| match event {
            ProviderEvent::Error {
                message,
                raw_output,
                ..
            } => Some(match raw_output.filter(|detail| !detail.is_empty()) {
                Some(detail) => format!("{message}\n{detail}"),
                None => message,
            }),
            _ => None,
        });
        let canceled = handlers.cancel_requested.load(Ordering::SeqCst);
        Driven {
            response: recorded.responses().into_iter().next(),
            error,
            canceled,
            deltas: recorded.assistant_text(),
            completed_tools: tools(&recorded)
                .iter()
                .filter(|tool| tool.status == ToolStatus::Completed)
                .count(),
            calls: fake.read_log(),
        }
    }

    fn assert_stress(driven: &Driven, workspace: &Path) {
        assert_eq!(
            driven.response.as_deref(),
            Some("DONE:google:雪"),
            "{:?}",
            driven.error
        );
        assert_eq!(Some(driven.deltas.as_str()), driven.response.as_deref());
        assert_eq!(driven.completed_tools, 3);
        for index in 0..3 {
            let file = workspace.join(format!("fixture-{index}.txt"));
            assert_eq!(fs::read_to_string(file).unwrap(), "ok");
        }
        let workspace = workspace.canonicalize().unwrap();
        assert_eq!(driven.calls[0]["cwd"], json!(workspace.to_string_lossy()));
        assert_eq!(driven.calls[0]["prompt"], json!("stress:google"));
    }

    #[test]
    fn google_multi_file_commands_repeated_tools_large_fragmented_output_and_delayed_final_response()
     {
        let sandbox = IsolatedEnv::new();
        let workspace = sandbox.root().join("google-stress");
        let driven = run_fixture(&sandbox, &workspace, "stress");
        assert_stress(&driven, &workspace);
    }

    #[test]
    fn google_cancellation_after_a_completed_tool_drains_the_owned_process() {
        let sandbox = IsolatedEnv::new();
        let driven = run_fixture(&sandbox, &sandbox.root().join("google-cancel"), "cancel");
        assert!(driven.canceled);
        assert_eq!(driven.response, None);
    }

    #[test]
    fn google_explicit_authentication_failure_allows_a_subsequent_successful_task() {
        let sandbox = IsolatedEnv::new();
        let failed = run_fixture(&sandbox, &sandbox.root().join("google-failure"), "failure");
        let error = failed.error.expect("the failure is reported");
        assert!(error.to_lowercase().contains("authenticat"), "{error}");
        let workspace = sandbox.root().join("google-stress");
        let recovered = run_fixture(&sandbox, &workspace, "stress");
        assert_stress(&recovered, &workspace);
    }

    #[test]
    fn google_malformed_protocol_output_cancels_a_stalled_child_and_releases_ownership() {
        let sandbox = IsolatedEnv::new();
        let driven = run_fixture(
            &sandbox,
            &sandbox.root().join("google-protocol"),
            "protocol",
        );
        let error = driven.error.expect("the malformed output is reported");
        assert!(error.contains("malformed JSON"), "{error}");
    }

    #[test]
    fn google_an_explicitly_configured_task_deadline_still_terminates_stalled_execution() {
        let sandbox = IsolatedEnv::new();
        let driven = run_fixture(&sandbox, &sandbox.root().join("google-timeout"), "timeout");
        let error = driven.error.expect("the deadline is reported");
        assert!(error.contains("configured deadline"), "{error}");
    }

    /// The reference runs four providers side by side, one per workspace; the other providers'
    /// runtimes are separate packages, so this runs four Google runs side by side instead, one
    /// of them cancelled.
    #[test]
    fn four_concurrent_google_runs_keep_their_workspaces_and_one_cancellation_stays_its_own() {
        let sandbox = Arc::new(IsolatedEnv::new());
        let modes = ["stress", "cancel", "stress", "stress"];
        let runs: Vec<_> = modes
            .iter()
            .enumerate()
            .map(|(index, mode)| {
                let sandbox = Arc::clone(&sandbox);
                let mode = mode.to_string();
                thread::spawn(move || {
                    let workspace = sandbox.root().join(format!("google-{index}-{mode}"));
                    let driven = run_fixture(&sandbox, &workspace, &mode);
                    (workspace, driven)
                })
            })
            .collect();
        let outcomes: Vec<_> = runs.into_iter().map(|run| run.join().unwrap()).collect();
        assert!(outcomes[1].1.canceled);
        assert_eq!(outcomes[1].1.response, None);
        for index in [0, 2, 3] {
            let (workspace, driven) = &outcomes[index];
            assert_stress(driven, workspace);
        }
    }
}
