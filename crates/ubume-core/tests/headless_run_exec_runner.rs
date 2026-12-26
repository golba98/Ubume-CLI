//! `run_headless_exec` against scripted providers: what goes to stdout and stderr, the exit
//! codes, the cancellation paths and the provider's teardown. The provider is a closure that
//! reports through the handlers it is given, so each test controls the order and timing of
//! every report.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;
use ubume_core::config::launch_args::LaunchArgs;
use ubume_core::config::layered_config::{
    ConfigLayerReport, ConfigLayerStatus, FieldSources, LayeredConfigDiagnostics,
    LayeredConfigResult,
};
use ubume_core::config::runtime_types::{
    ApprovalPolicy, NetworkAccess, Personality, RuntimeConfig, RuntimePolicyConfig, SandboxMode,
    ServiceTier,
};
use ubume_core::config::settings::Mode;
use ubume_core::env::{Env, Platform};
use ubume_core::headless::command_result::{CommandIo, OutputStream};
use ubume_core::headless::exec_runner::{
    HEADLESS_EXEC_PROVIDER_UNAVAILABLE, HEADLESS_EXEC_RUN_FAILED, HeadlessExecDependencies,
    HeadlessExecOptions, HeadlessExecResult, run_headless_exec,
};
use ubume_core::headless::exec_timing::HeadlessExecTiming;
use ubume_core::host::Host;
use ubume_core::http::SystemHttp;
use ubume_core::provider_runtime::registry::ProviderRegistry;
use ubume_core::providers::types::{
    BackendAuthState, BackendProgressUpdate, BackendProvider, BackendRunOptions, ProviderEvent,
    ProviderRunControl, SharedRunHandlers, ToolApprovalDecision, ToolApprovalResult,
};
use ubume_core::session::types::RunProgressSource;
use ubume_core::workspace::project_instructions::{
    ProjectInstructions, ProjectInstructionsLoadResult,
};
use ubume_core::{CancelToken, Latch, SystemClock};

const WORKSPACE: &str = "/Repo";

type RunFn =
    dyn Fn(&str, BackendRunOptions, SharedRunHandlers) -> Option<CancelToken> + Send + Sync;

struct Mock {
    run: Option<Box<RunFn>>,
}

impl BackendProvider for Mock {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Mock Codex".into()
    }
    fn description(&self) -> String {
        "Mock provider".into()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        "Mock".into()
    }
    fn status_message(&self) -> String {
        "Mock".into()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        prompt: &str,
        options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        self.run.as_ref()?(prompt, options, handlers)
    }
}

fn provider(
    run: impl Fn(&str, BackendRunOptions, SharedRunHandlers) -> Option<CancelToken>
    + Send
    + Sync
    + 'static,
) -> Arc<dyn BackendProvider> {
    Arc::new(Mock {
        run: Some(Box::new(run)),
    })
}

fn layered() -> LayeredConfigResult {
    let mut runtime = RuntimeConfig {
        provider: "codex-subprocess".into(),
        model: "gpt-5.4-mini".into(),
        reasoning_level: "medium".into(),
        mode: Mode::FullAuto,
        plan_mode: true,
        ..RuntimeConfig::default()
    };
    runtime.policy = RuntimePolicyConfig {
        approval_policy: ApprovalPolicy::Never,
        sandbox_mode: SandboxMode::DangerFullAccess,
        network_access: NetworkAccess::Enabled,
        writable_roots: vec!["/Repo/extra".into()],
        service_tier: ServiceTier::Fast,
        personality: Personality::Pragmatic,
        ..RuntimePolicyConfig::default()
    };
    LayeredConfigResult {
        runtime,
        diagnostics: LayeredConfigDiagnostics {
            project_root: WORKSPACE.into(),
            project_trusted: true,
            selected_profile: None,
            selected_profile_source: None,
            cli_overrides: Vec::new(),
            layers: vec![ConfigLayerReport {
                label: "test".into(),
                status: ConfigLayerStatus::Loaded,
                path: None,
                reason: None,
            }],
            ignored_entries: Vec::new(),
            field_sources: FieldSources::new("test"),
        },
    }
}

fn registry() -> ProviderRegistry {
    let host = Host::new(
        Platform::Linux,
        Env::from_pairs(Platform::Linux, Vec::<(String, String)>::new()),
        "/home",
        WORKSPACE,
    );
    ProviderRegistry::new(host, Arc::new(SystemHttp), Arc::new(SystemClock))
}

fn dependencies(provider: Arc<dyn BackendProvider>) -> HeadlessExecDependencies {
    HeadlessExecDependencies {
        resolve_layered_config: Some(Box::new(|_, _| layered())),
        get_backend_provider: Some(Box::new(move |_| Arc::clone(&provider))),
        load_project_instructions: Some(Box::new(|_| ProjectInstructionsLoadResult::Missing)),
        ..HeadlessExecDependencies::default()
    }
}

fn options() -> HeadlessExecOptions {
    HeadlessExecOptions {
        prompt: "Prompt".into(),
        launch_args: LaunchArgs {
            initial_prompt: Some("Prompt".into()),
            ..LaunchArgs::default()
        },
        workspace_root: Some(WORKSPACE.into()),
        ..HeadlessExecOptions::default()
    }
}

struct Run {
    result: HeadlessExecResult,
    stdout: String,
    stderr: String,
}

fn run_with(options: &HeadlessExecOptions, deps: &HeadlessExecDependencies) -> Run {
    let (stdout, out) = OutputStream::capture();
    let (stderr, err) = OutputStream::capture();
    let result = run_headless_exec(&registry(), options, &CommandIo { stdout, stderr }, deps)
        .expect("the run is prepared");
    Run {
        result,
        stdout: out.text(),
        stderr: err.text(),
    }
}

fn run(provider: Arc<dyn BackendProvider>) -> Run {
    run_with(&options(), &dependencies(provider))
}

/// The token every scripted provider returns when nothing needs to happen on cancel.
fn idle() -> Option<CancelToken> {
    Some(CancelToken::new())
}

fn activity(command: &str) -> ProviderEvent {
    ProviderEvent::ToolActivity(
        serde_json::from_value(json!({
            "id": "tool-1", "command": command, "status": "running", "startedAt": 0.0
        }))
        .expect("a tool activity"),
    )
}

fn progress(id: &str, source: RunProgressSource, text: &str) -> ProviderEvent {
    ProviderEvent::Progress(BackendProgressUpdate {
        id: id.into(),
        source,
        text: text.into(),
    })
}

#[test]
fn streams_assistant_deltas_to_stdout_and_diagnostics_to_stderr() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(progress(
            "p1",
            RunProgressSource::Reasoning,
            "private raw thought",
        ));
        handlers.event(progress(
            "p1",
            RunProgressSource::Reasoning,
            &"private raw thought".repeat(1000),
        ));
        handlers.event(activity("pwd"));
        handlers.event(ProviderEvent::AssistantDelta("Hello ".into()));
        handlers.event(ProviderEvent::AssistantDelta("world".into()));
        handlers.event(ProviderEvent::Response("Hello world".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(run.stdout, "Hello world");
    let both = format!("{}\n{}", run.stdout, run.stderr);
    for banner in ["██████", "Ubume v", "Workspace:", "Provider:", "Context:"] {
        assert!(!both.contains(banner), "{banner} leaked into the output");
    }
    assert!(run.stderr.contains("startup:"));
    assert!(run.stderr.contains("reasoning: Model is thinking"));
    assert!(!run.stderr.contains("private raw thought"));
    assert_eq!(
        run.stderr.matches("reasoning: Model is thinking").count(),
        1
    );
    assert!(run.stderr.contains("tool: running: pwd"));
}

#[test]
fn emits_final_answer_observed_timing_before_the_response_settles() {
    let (stderr, err) = OutputStream::capture();
    let timing = Arc::new(HeadlessExecTiming::new(
        true,
        stderr.clone(),
        None,
        Arc::new(SystemClock),
    ));
    let mut options = options();
    options.benchmark_diagnostics = Some(timing);
    let deps = dependencies(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta("READY".into()));
        handlers.event(ProviderEvent::FinalAnswerObserved("READY".into()));
        handlers.event(ProviderEvent::Response("READY".into()));
        idle()
    }));
    let (stdout, _) = OutputStream::capture();
    let result = run_headless_exec(&registry(), &options, &CommandIo { stdout, stderr }, &deps)
        .expect("the run is prepared");
    let text = err.text();
    assert_eq!(result.exit_code, 0);
    assert!(text.contains("final_answer_observed"));
    assert!(text.contains("[ubume exec timing]"));
    assert!(text.contains("final_answer_character_count=5"));
}

#[test]
fn timing_is_silent_when_disabled() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert!(!run.stderr.contains("[ubume exec timing]"));
}

#[test]
fn raw_prompt_policy_sends_the_exact_prompt_and_skips_project_instructions() {
    /// The prompt, the prompt policy and whether project instructions were absent.
    type Seen = (String, Option<String>, bool);
    let captured: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let seen = Arc::clone(&captured);
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let mut deps = dependencies(provider(move |prompt, options, handlers| {
        seen.lock().expect("lock").push((
            prompt.to_string(),
            options.prompt_policy.map(|policy| policy.id().to_string()),
            options.project_instructions.is_none(),
        ));
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    deps.load_project_instructions = Some(Box::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        ProjectInstructionsLoadResult::Loaded {
            instructions: ProjectInstructions {
                path: "/Repo/AGENTS.md".into(),
                content: "extra instructions".into(),
            },
        }
    }));
    let mut options = options();
    options.prompt = "Reply with exactly: UBUME_READY".into();
    let run = run_with(&options, &deps);
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(loads.load(Ordering::SeqCst), 0);
    assert_eq!(
        captured.lock().expect("lock")[0],
        (
            "Reply with exactly: UBUME_READY".to_string(),
            Some("raw".to_string()),
            true
        )
    );
}

#[test]
fn wrapped_prompt_policy_loads_project_instructions() {
    let captured: Arc<Mutex<Option<ProjectInstructions>>> = Arc::default();
    let seen = Arc::clone(&captured);
    let mut deps = dependencies(provider(move |_, options, handlers| {
        *seen.lock().expect("lock") = options.project_instructions.clone();
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    deps.load_project_instructions = Some(Box::new(|_| ProjectInstructionsLoadResult::Loaded {
        instructions: ProjectInstructions {
            path: "/Repo/AGENTS.md".into(),
            content: "extra instructions".into(),
        },
    }));
    let mut options = options();
    options.prompt_policy = Some(ubume_core::headless::exec_args::PromptPolicy::Wrapped);
    let run = run_with(&options, &deps);
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(
        captured.lock().expect("lock").clone(),
        Some(ProjectInstructions {
            path: "/Repo/AGENTS.md".into(),
            content: "extra instructions".into(),
        })
    );
}

#[test]
fn equivalent_tool_activity_is_not_repeated_as_progress() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(activity("Get-ChildItem"));
        handlers.event(progress(
            "tool-1",
            RunProgressSource::Tool,
            "Running Get-ChildItem",
        ));
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert!(run.stderr.contains("tool: running: Get-ChildItem"));
    assert!(!run.stderr.contains("tool: Running Get-ChildItem"));
}

#[test]
fn a_file_change_row_is_not_printed() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::ToolActivity(
            serde_json::from_value(json!({
                "id": "f", "command": "Updated x", "status": "completed", "startedAt": 0.0,
                "details": {"kind": "edit"}
            }))
            .expect("a tool activity"),
        ));
        handlers.event(progress("f", RunProgressSource::Tool, "Updated x"));
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    // The progress line is printed as it was before there was a row, and nothing else.
    assert!(run.stderr.contains("tool: Updated x"), "{}", run.stderr);
    assert!(!run.stderr.contains("completed"), "{}", run.stderr);
}

#[test]
fn success_without_deltas_prints_the_final_answer() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("Final answer".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(run.stdout, "Final answer");
}

#[test]
fn structured_fallback_events_stay_out_of_stdout() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta(
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"raw\"}}\n"
                .into(),
        ));
        handlers.event(ProviderEvent::AssistantDelta("Actual answer".into()));
        handlers.event(ProviderEvent::Response("Actual answer".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(run.stdout, "Actual answer");
}

#[test]
fn an_unavailable_provider_exits_non_zero() {
    let mock: Arc<dyn BackendProvider> = Arc::new(Mock { run: None });
    let run = run(mock);
    assert_eq!(run.result.exit_code, HEADLESS_EXEC_PROVIDER_UNAVAILABLE);
    assert!(run.stderr.to_lowercase().contains("unavailable"));
}

#[test]
fn a_provider_error_exits_non_zero() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::error("Provider exploded"));
        idle()
    }));
    assert_eq!(run.result.exit_code, HEADLESS_EXEC_RUN_FAILED);
    assert!(run.stderr.contains("Provider exploded"));
}

#[test]
fn a_missing_file_failure_stays_non_zero_and_visible() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::Error {
            message: "Process exited with code 1".into(),
            raw_output: Some(
                "Get-Content: Cannot find path 'missing.txt' because it does not exist.".into(),
            ),
            failure: None,
        });
        idle()
    }));
    assert_eq!(run.result.exit_code, HEADLESS_EXEC_RUN_FAILED);
    assert!(run.stderr.contains("missing.txt"));
    assert!(run.stderr.contains("does not exist"));
}

#[test]
fn plan_mode_is_forced_off_and_the_rest_of_the_runtime_is_kept() {
    let captured: Arc<Mutex<Vec<BackendRunOptions>>> = Arc::default();
    let seen = Arc::clone(&captured);
    let run = run(provider(move |_, options, handlers| {
        seen.lock().expect("lock").push(options);
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    let captured = captured.lock().expect("lock");
    let runtime = &captured[0].runtime;
    assert!(!runtime.plan_mode);
    assert_eq!(runtime.model, "gpt-5.4-mini");
    assert_eq!(runtime.reasoning_level, "medium");
    assert_eq!(runtime.mode, Mode::FullAuto);
    assert_eq!(runtime.policy.approval_policy.id(), "never");
    assert_eq!(runtime.policy.sandbox_mode.id(), "danger-full-access");
    assert!(runtime.policy.network_access);
    assert_eq!(runtime.policy.writable_roots, ["/Repo/extra"]);
    assert_eq!(runtime.policy.service_tier, ServiceTier::Fast);
    assert_eq!(runtime.policy.personality, Personality::Pragmatic);
}

#[test]
fn the_final_response_supplies_an_unstreamed_suffix_and_waits_for_teardown() {
    let stopped = Arc::new(AtomicUsize::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (stopped_flag, cleaned_flag) = (Arc::clone(&stopped), Arc::clone(&cleaned));
    let run = run(provider(move |_, _, handlers| {
        let latch = Latch::new();
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: latch.clone(),
            steer: None,
        }));
        let flag = Arc::clone(&stopped_flag);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            flag.fetch_add(1, Ordering::SeqCst);
            latch.set();
        });
        handlers.event(ProviderEvent::AssistantDelta("Hello".into()));
        handlers.event(ProviderEvent::Response("Hello world".into()));
        let token = CancelToken::new();
        let cleaned = Arc::clone(&cleaned_flag);
        token.on_cancel(move || {
            cleaned.fetch_add(1, Ordering::SeqCst);
        });
        Some(token)
    }));
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(run.stdout, "Hello world");
    assert_eq!(stopped.load(Ordering::SeqCst), 1);
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}

#[test]
fn an_abort_keeps_the_partial_result_and_ignores_late_provider_reports() {
    let controller = CancelToken::new();
    let stopped = Arc::new(AtomicUsize::new(0));
    let (abort, stopped_flag) = (controller.clone(), Arc::clone(&stopped));
    let mut options = options();
    options.signal = Some(controller);
    let deps = dependencies(provider(move |_, _, handlers| {
        let latch = Latch::new();
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: latch.clone(),
            steer: None,
        }));
        handlers.event(ProviderEvent::AssistantDelta("partial".into()));
        let abort = abort.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            abort.cancel();
        });
        let token = CancelToken::new();
        let (handlers, flag) = (Arc::clone(&handlers), Arc::clone(&stopped_flag));
        token.on_cancel(move || {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(20));
                handlers.event(ProviderEvent::Response("late answer".into()));
                flag.fetch_add(1, Ordering::SeqCst);
                latch.set();
            });
        });
        Some(token)
    }));
    let run = run_with(&options, &deps);
    assert_eq!(run.result.exit_code, 130);
    assert_eq!(run.result.text.as_deref(), Some("partial"));
    assert_eq!(run.stdout, "partial");
    assert_eq!(stopped.load(Ordering::SeqCst), 1);
}

#[test]
fn an_already_cancelled_signal_never_starts_the_provider() {
    let controller = CancelToken::new();
    controller.cancel();
    let started = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&started);
    let mut options = options();
    options.signal = Some(controller);
    let deps = dependencies(provider(move |_, _, _| {
        flag.fetch_add(1, Ordering::SeqCst);
        idle()
    }));
    let run = run_with(&options, &deps);
    assert_eq!(
        run.result,
        HeadlessExecResult {
            exit_code: 130,
            text: Some(String::new()),
            error: Some("Run interrupted.".into()),
        }
    );
    assert_eq!(started.load(Ordering::SeqCst), 0);
    assert_eq!(run.stdout, "");
}

#[test]
fn a_denied_tool_approval_fails_with_exit_3_and_cancels_the_provider_once() {
    let canceled = Arc::new(AtomicUsize::new(0));
    let answer: Arc<Mutex<Option<ToolApprovalResult>>> = Arc::default();
    let helpers: Arc<Mutex<Vec<thread::JoinHandle<()>>>> = Arc::default();
    let (count, recorded, joins) = (
        Arc::clone(&canceled),
        Arc::clone(&answer),
        Arc::clone(&helpers),
    );
    let run = run(provider(move |_, _, handlers| {
        let (handlers, recorded) = (Arc::clone(&handlers), Arc::clone(&recorded));
        let request = serde_json::from_value(json!({
            "tool": "shell", "signature": "t1", "paths": []
        }))
        .expect("an approval request");
        let handle = thread::spawn(move || {
            let result = handlers.tool_approval(request, &CancelToken::new());
            *recorded.lock().expect("lock") = Some(result);
            handlers.event(ProviderEvent::Response("too late".into()));
        });
        joins.lock().expect("lock").push(handle);
        let token = CancelToken::new();
        let count = Arc::clone(&count);
        token.on_cancel(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        Some(token)
    }));
    for handle in helpers.lock().expect("lock").drain(..) {
        handle.join().expect("the helper finishes");
    }
    assert_eq!(run.result.exit_code, 3);
    assert!(
        run.result
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("requires interactive approval")
    );
    assert!(
        run.stderr
            .contains("[ubume exec] approval: This tool requires interactive approval")
    );
    assert_eq!(run.stdout, "", "reports after the run settled are ignored");
    assert_eq!(
        answer.lock().expect("lock").clone(),
        Some(ToolApprovalResult::Decision(ToolApprovalDecision::Deny))
    );
    assert_eq!(canceled.load(Ordering::SeqCst), 1, "cleanup runs once");
}

#[test]
fn provider_errors_combine_the_message_and_the_raw_output() {
    for (message, raw, expected) in [
        ("Exited 1", Some("stderr tail"), "Exited 1\nstderr tail"),
        ("  ", None, "Provider run failed."),
    ] {
        let raw = raw.map(str::to_string);
        let run = run(provider(move |_, _, handlers| {
            handlers.event(ProviderEvent::Error {
                message: message.into(),
                raw_output: raw.clone(),
                failure: None,
            });
            idle()
        }));
        assert_eq!(run.result.exit_code, HEADLESS_EXEC_RUN_FAILED);
        assert_eq!(run.result.error.as_deref(), Some(expected));
    }
}

#[test]
fn a_final_response_that_diverges_from_the_stream_goes_on_a_new_line() {
    let run = run(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::AssistantDelta("Draft".into()));
        handlers.event(ProviderEvent::Response("Final answer".into()));
        idle()
    }));
    assert_eq!(run.result.exit_code, 0);
    assert_eq!(run.result.text.as_deref(), Some("Final answer"));
    assert_eq!(run.stdout, "Draft\nFinal answer");
}

#[test]
fn ignored_config_entries_and_failed_instruction_loads_are_reported_on_stderr() {
    let mut deps = dependencies(provider(|_, _, handlers| {
        handlers.event(ProviderEvent::Response("ok".into()));
        idle()
    }));
    deps.resolve_layered_config = Some(Box::new(|_, _| {
        let mut config = layered();
        config.diagnostics.ignored_entries = vec!["foo (unknown key)".into()];
        config
    }));
    deps.load_project_instructions = Some(Box::new(|_| ProjectInstructionsLoadResult::Error {
        path: "AGENTS.md".into(),
        message: "EACCES".into(),
    }));
    let mut options = options();
    options.prompt_policy = Some(ubume_core::headless::exec_args::PromptPolicy::Wrapped);
    let run = run_with(&options, &deps);
    assert!(
        run.stderr
            .contains("[ubume exec] config: ignored foo (unknown key)")
    );
    assert!(
        run.stderr
            .contains("could not load project instructions at AGENTS.md: EACCES")
    );
    assert_eq!(run.stdout, "ok");
}
