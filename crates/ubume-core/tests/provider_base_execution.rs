//! The reference's provider execution tests (`execution.test.ts`) on a manual clock with fake
//! runners, plus a check that a settled attempt reports its result and stops its timer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::process::command_runner::{CommandSpec, CommandStreamHandlers, TextHandler};
use ubume_core::process::output_capture::OutputCapture;
use ubume_core::provider_runtime::execution::{
    ExecutionRunner, ManualTimers, ProviderExecution, QUIET_NOTICE,
};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers};
use ubume_json::{Value, json};

fn request(provider_config: Option<Value>) -> ProviderChatRequest {
    let mut request = json!({
        "prompt": "fixture",
        "workspaceRoot": "/tmp",
        "route": { "providerId": "anthropic", "modelId": "haiku", "backendKind": "claude-code-auth" }
    });
    request["runtime"] = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .unwrap();
    if let Some(config) = provider_config {
        request["providerConfig"] = config;
    }
    serde_json::from_value(request).unwrap()
}

fn host() -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/me",
        "/tmp",
    )
}

fn spec() -> CommandSpec {
    CommandSpec {
        executable: "fixture".into(),
        args: Vec::new(),
        cwd: "/tmp".into(),
        env: None,
        timeout_ms: None,
        stdin_data: None,
        keep_stdin_open: false,
        signal: None,
        capture: OutputCapture::Full,
    }
}

/// A started attempt whose result never arrives, like the reference's never-settling promise.
struct Pending {
    result: Latch,
    canceled: Arc<AtomicBool>,
}

impl Pending {
    fn new(canceled: &Arc<AtomicBool>) -> Pending {
        Pending {
            result: Latch::new(),
            canceled: Arc::clone(canceled),
        }
    }

    fn cancel(&self) {
        self.canceled.store(true, Ordering::SeqCst);
    }
}

impl ExecutionRunner for Pending {
    fn wait_result(&self) -> bool {
        self.result.wait();
        true
    }
}

fn warnings(handlers: &RecordingHandlers) -> Vec<String> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::Progress(progress) => Some(progress.text),
            _ => None,
        })
        .collect()
}

#[test]
fn quiet_tasks_survive_both_historical_task_deadlines_and_remain_cancellable() {
    let clock = Arc::new(ManualTimers::new());
    let handlers = RecordingHandlers::new();
    let execution =
        ProviderExecution::with_clock(&request(None), handlers.clone(), &host(), clock.clone());
    let canceled = Arc::new(AtomicBool::new(false));
    let streams: Arc<Mutex<Option<TextHandler>>> = Arc::new(Mutex::new(None));
    let keep = Arc::clone(&streams);
    let runner = execution
        .run(
            spec(),
            CommandStreamHandlers::default(),
            |actual, handlers| {
                assert_eq!(actual.timeout_ms, Some(0.0));
                *keep.lock().unwrap() = handlers.on_stdout;
                Ok(Pending::new(&canceled))
            },
        )
        .unwrap();
    clock.advance(120_001.0);
    assert_eq!(warnings(&handlers), vec![QUIET_NOTICE.to_string()]);
    clock.advance(600_000.0);
    assert!(!canceled.load(Ordering::SeqCst));
    (streams.lock().unwrap().as_mut().unwrap())("still working");
    assert_eq!(clock.pending().len(), 1);
    runner.cancel();
    execution.finish();
    assert!(canceled.load(Ordering::SeqCst));
    assert_eq!(clock.pending().len(), 0);
}

#[test]
fn compatibility_attempts_share_one_optional_task_budget() {
    let clock = Arc::new(ManualTimers::new());
    let execution = ProviderExecution::with_clock(
        &request(Some(json!({ "executionTimeoutMs": 1000 }))),
        RecordingHandlers::new(),
        &host(),
        clock.clone(),
    );
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let canceled = Arc::new(AtomicBool::new(false));
    let launch = || {
        let timeouts = Arc::clone(&timeouts);
        execution
            .run(spec(), CommandStreamHandlers::default(), |spec, _| {
                timeouts.lock().unwrap().push(spec.timeout_ms.unwrap());
                Ok(Pending::new(&canceled))
            })
            .unwrap();
    };
    launch();
    clock.advance(700.0);
    launch();
    clock.advance(500.0);
    launch();
    assert_eq!(*timeouts.lock().unwrap(), vec![1000.0, 300.0, 1.0]);
    execution.finish();
    assert_eq!(clock.pending().len(), 0);
}

#[test]
fn synchronous_launch_failures_dispose_the_inactivity_timer() {
    let clock = Arc::new(ManualTimers::new());
    let execution = ProviderExecution::with_clock(
        &request(None),
        RecordingHandlers::new(),
        &host(),
        clock.clone(),
    );
    let result = execution.run(spec(), CommandStreamHandlers::default(), |_, _| {
        Err::<Pending, _>("spawn failed".to_string())
    });
    assert_eq!(result.err().as_deref(), Some("spawn failed"));
    assert_eq!(clock.pending().len(), 0);
}

#[test]
fn a_pending_user_approval_suspends_the_quiet_provider_notice_until_it_is_answered() {
    let clock = Arc::new(ManualTimers::new());
    let handlers = RecordingHandlers::new();
    let execution =
        ProviderExecution::with_clock(&request(None), handlers.clone(), &host(), clock.clone());
    let canceled = Arc::new(AtomicBool::new(false));
    execution
        .run(spec(), CommandStreamHandlers::default(), |_, _| {
            Ok(Pending::new(&canceled))
        })
        .unwrap();
    execution.awaiting_user(true);
    assert_eq!(clock.pending().len(), 0);
    clock.advance(600_000.0);
    assert!(warnings(&handlers).is_empty());
    execution.awaiting_user(false);
    clock.advance(120_001.0);
    assert_eq!(warnings(&handlers).len(), 1);
    execution.finish();
    assert_eq!(clock.pending().len(), 0);
}

#[test]
fn a_settled_attempt_clears_the_quiet_timer_and_reports_its_result() {
    let clock = Arc::new(ManualTimers::new());
    let handlers = RecordingHandlers::new();
    let execution =
        ProviderExecution::with_clock(&request(None), handlers.clone(), &host(), clock.clone());
    let canceled = Arc::new(AtomicBool::new(false));
    let runner = execution
        .run(spec(), CommandStreamHandlers::default(), |_, _| {
            Ok(Pending::new(&canceled))
        })
        .unwrap();
    assert_eq!(clock.pending().len(), 1);
    runner.result.set();
    let phases = || -> Vec<String> {
        handlers
            .events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::ExecutionDiagnostic(diagnostic) => Some(diagnostic.phase),
                _ => None,
            })
            .collect()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !phases().contains(&"stopped".to_string()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(phases(), ["attempt", "result", "stopped"]);
    assert_eq!(clock.pending().len(), 0);
    for event in handlers.events() {
        if let ProviderEvent::ExecutionDiagnostic(diagnostic) = event {
            assert_eq!(diagnostic.run_id, execution.run_id());
            assert_eq!(diagnostic.provider_id, "anthropic");
        }
    }
}

/// A host whose data folder is `data`, tracing every execution event.
#[cfg(unix)]
fn tracing_host(data: &std::path::Path) -> Host {
    let mut env = Env::new(Platform::Linux);
    env.set("UBUME_DATA_DIR", &data.to_string_lossy());
    env.set("UBUME_PROVIDER_TRACE", "1");
    Host::new(Platform::Linux, env, "/home/me", "/tmp")
}

#[cfg(unix)]
fn trace_one_event(host: &Host) {
    let clock = Arc::new(ManualTimers::new());
    let handlers = RecordingHandlers::new();
    let execution = ProviderExecution::with_clock(&request(None), handlers, host, clock);
    let canceled = Arc::new(AtomicBool::new(false));
    let runner = execution
        .run(spec(), CommandStreamHandlers::default(), |_, _| {
            Ok(Pending::new(&canceled))
        })
        .unwrap();
    runner.cancel();
    execution.finish();
}

#[cfg(unix)]
#[test]
fn the_trace_folder_and_file_are_private_and_a_full_trace_starts_over() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = tracing_host(&data);
    let trace = data.join("debug").join("provider-execution.jsonl");
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    trace_one_event(&host);
    assert_eq!(mode(&data.join("debug")), 0o700);
    assert_eq!(mode(&trace), 0o600);
    let first = std::fs::read_to_string(&trace).unwrap();
    assert!(first.lines().count() >= 1, "{first:?}");

    // Just under the limit, a line is appended.
    let filler = vec![b'x'; 5 * 1024 * 1024 - 1];
    std::fs::write(&trace, &filler).unwrap();
    trace_one_event(&host);
    assert!(std::fs::metadata(&trace).unwrap().len() > filler.len() as u64);

    // At the limit, the file starts over with the new line only.
    std::fs::write(&trace, vec![b'x'; 5 * 1024 * 1024]).unwrap();
    trace_one_event(&host);
    let text = std::fs::read_to_string(&trace).unwrap();
    assert!(
        !text.contains('x') && text.lines().count() >= 1,
        "{} bytes",
        text.len()
    );
}
