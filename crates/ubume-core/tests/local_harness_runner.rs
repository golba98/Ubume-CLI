//! The shared harness runner: every local model takes the same harness path, the harness is
//! made only when a run needs it, cancellation reaches the running request or keeps the
//! harness from starting at all, and a harness that cannot start fails with an actionable
//! message.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::local_harness::lazy_runtime::LazyLocalHarness;
use ubume_core::provider_runtime::local_harness::messages::{HarnessError, abort_error};
use ubume_core::provider_runtime::local_harness::runtime::{
    LocalHarnessProcess, LocalHarnessRunner,
};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{RecordingHandlers, SharedRunHandlers};
use ubume_json::json;

fn request(model: &str, workspace: &str) -> ProviderChatRequest {
    let mut value = json!({
        "prompt": "inspect the workspace",
        "route": { "providerId": "local", "modelId": model, "backendKind": "local-openai-compatible" },
        "workspaceRoot": workspace,
        "runtime": ubume_json::to_value(&resolve_runtime_config(&default_runtime_config(), Platform::Linux)).unwrap(),
        "localConfig": {
            "enabled": true,
            "type": "openai-compatible",
            "baseUrl": "http://127.0.0.1:8080/v1",
            "apiKey": "test-key",
            "models": { model: {
                "contextLength": 32_768,
                "maxOutputTokens": 4_096,
                "supportsStreaming": true,
                "supportsToolCalls": true,
            } },
        },
    });
    value["runtime"]["policy"]["sandboxMode"] = json!("workspace-write");
    value["runtime"]["policy"]["approvalPolicy"] = json!("on-request");
    value["runtime"]["policy"]["writableRoots"] = json!([]);
    serde_json::from_value(value).unwrap()
}

/// What a stand-in runner does with a run.
enum Behaviour {
    Answer,
    /// Reports the run's cancel token, then waits until it is cancelled.
    WaitForCancel(Mutex<mpsc::Sender<CancelToken>>),
}

struct FakeRunner {
    behaviour: Behaviour,
    observed: Mutex<Vec<ProviderChatRequest>>,
    shutdowns: Mutex<usize>,
}

impl FakeRunner {
    fn new(behaviour: Behaviour) -> Arc<FakeRunner> {
        Arc::new(FakeRunner {
            behaviour,
            observed: Mutex::new(Vec::new()),
            shutdowns: Mutex::new(0),
        })
    }
}

impl LocalHarnessRunner for FakeRunner {
    fn run(
        &self,
        request: ProviderChatRequest,
        _handlers: SharedRunHandlers,
        cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        self.observed.lock().unwrap().push(request);
        match &self.behaviour {
            Behaviour::Answer => Ok("done".to_string()),
            Behaviour::WaitForCancel(started) => {
                let (sender, receiver) = mpsc::channel();
                cancel.on_cancel(move || {
                    let _ = sender.send(());
                });
                started.lock().unwrap().send(cancel.clone()).unwrap();
                receiver.recv().unwrap();
                Err(HarnessError::new("cancelled"))
            }
        }
    }

    fn shutdown(&self) {
        *self.shutdowns.lock().unwrap() += 1;
    }

    fn terminate(&self) {}
}

fn lazy(runner: &Arc<FakeRunner>, made: &Arc<Mutex<usize>>) -> LazyLocalHarness {
    let runner = Arc::clone(runner);
    let made = Arc::clone(made);
    LazyLocalHarness::new(Box::new(move || {
        *made.lock().unwrap() += 1;
        Arc::clone(&runner) as Arc<dyn LocalHarnessRunner>
    }))
}

#[test]
fn every_local_model_uses_the_generic_harness_path() {
    for model in [
        "Qwen3-Coder",
        "Ornith-32B",
        "Llama-4",
        "Gemma-3",
        "DeepSeek-R1",
        "GLM-5",
        "arbitrary-compatible-model",
    ] {
        let runner = FakeRunner::new(Behaviour::Answer);
        let made = Arc::new(Mutex::new(0));
        let harness = lazy(&runner, &made);
        let answer = harness.run_local_harness(
            request(model, "/work"),
            RecordingHandlers::new(),
            &CancelToken::new(),
        );
        assert_eq!(answer.unwrap(), "done", "{model}");
        let observed = runner.observed.lock().unwrap();
        let providers: Vec<&str> = observed
            .iter()
            .map(|request| request.route.provider_id.id())
            .collect();
        assert_eq!(providers, ["local"], "{model}");
        assert_eq!(observed[0].route.model_id, model);
    }
}

#[test]
fn the_harness_is_made_once_and_only_when_a_run_needs_it() {
    let runner = FakeRunner::new(Behaviour::Answer);
    let made = Arc::new(Mutex::new(0));
    let harness = lazy(&runner, &made);
    harness.shutdown_local_harness();
    assert_eq!(
        harness.close_local_harness_session(Some("session-1")),
        Ok(())
    );
    assert!(!harness.is_local_harness_runtime_requested());
    assert_eq!(*made.lock().unwrap(), 0);
    for _ in 0..2 {
        harness
            .run_local_harness(
                request("Qwen", "/work"),
                RecordingHandlers::new(),
                &CancelToken::new(),
            )
            .unwrap();
    }
    assert_eq!(*made.lock().unwrap(), 1);
    assert!(harness.is_local_harness_runtime_requested());
    harness.shutdown_local_harness();
    assert_eq!(*runner.shutdowns.lock().unwrap(), 1);
}

#[test]
fn cancellation_aborts_the_active_harness_request() {
    let (sender, started) = mpsc::channel();
    let runner = FakeRunner::new(Behaviour::WaitForCancel(Mutex::new(sender)));
    let made = Arc::new(Mutex::new(0));
    let harness = Arc::new(lazy(&runner, &made));
    let cancel = CancelToken::new();
    let work = {
        let harness = Arc::clone(&harness);
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            harness.run_local_harness(request("Qwen", "/work"), RecordingHandlers::new(), &cancel)
        })
    };
    let observed = started.recv_timeout(Duration::from_secs(5)).unwrap();
    cancel.cancel();
    assert!(work.join().unwrap().is_err());
    assert!(observed.is_cancelled());
}

#[test]
fn a_run_cancelled_before_the_harness_starts_never_reaches_it() {
    let runner = FakeRunner::new(Behaviour::Answer);
    let made = Arc::new(Mutex::new(0));
    let harness = lazy(&runner, &made);
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = harness
        .run_local_harness(request("Qwen", "/work"), RecordingHandlers::new(), &cancel)
        .unwrap_err();
    assert_eq!(error, abort_error());
    assert!(runner.observed.lock().unwrap().is_empty());
}

#[test]
fn a_harness_that_cannot_start_fails_with_an_actionable_message() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let missing = root.join("definitely-missing").join("ubume");
    let env = Env::from_pairs(
        Platform::current(),
        [
            ("HOME", text(&root.join("home"))),
            ("USERPROFILE", text(&root.join("home"))),
            ("UBUME_DATA_DIR", text(&root.join("data"))),
            ("CODEXA_DATA_DIR", text(&root.join("legacy-data"))),
            ("UBUME_RELAUNCH_EXECUTABLE", text(&missing)),
        ],
    );
    let host = Host::new(
        Platform::current(),
        env,
        &text(&root.join("home")),
        &text(&workspace),
    );
    let process = LocalHarnessProcess::new(host);
    let handlers = RecordingHandlers::new();
    let error = process
        .run(
            request("Qwen", &text(&workspace)),
            handlers,
            &CancelToken::new(),
        )
        .unwrap_err();
    let pattern =
        regex::Regex::new(r"(?s)Local Harness startup failed.*Qwen.*127\.0\.0\.1:8080").unwrap();
    assert!(pattern.is_match(&error.message), "{}", error.message);
    process.terminate();
}
