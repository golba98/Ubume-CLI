//! Tests of the harness runtime against stand-in transports, children and browsers: event
//! projection, output-window recovery, durable completion, the memory guard, shutdown and
//! the tool, approval and browser bridge.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ubume_json::{Object, Tri, Value, json};

use super::child::{ChildExit, HarnessChild, Signal};
use super::transport::{HarnessTransport, ReplyCallback, RequestOptions};
use super::{ChildSlot, LocalHarnessProcess, LocalHarnessRunner};
use crate::cancel::CancelToken;
use crate::clock::ManualClock;
use crate::computer_use::browser::{BrowserApprovalState, BrowserBackend};
use crate::computer_use::types::{ComputerUsePolicy, ComputerUseRequest};
use crate::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use crate::config::runtime_types::{ResolvedApprovalPolicy, ResolvedSandboxMode};
use crate::env::{Env, Platform};
use crate::host::Host;
use crate::provider_runtime::local_harness::messages::{HarnessError, abort_error};
use crate::provider_runtime::local_harness::notifications::{HarnessRunState, RunOutcome};
use crate::provider_runtime::types::{ProviderChatRequest, RunIntent};
use crate::providers::tool_approval::{tool_approval_actions, tool_approval_request_id};
use crate::providers::types::{
    ProviderEvent, ProviderEventKind, RunHandlers, SharedRunHandlers, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult, ToolApprovalSelection,
};
use crate::session::tool_details::ToolKind;
use crate::session::types::{RunToolActivity, ToolStatus};
use crate::workspace::conversation_store::LocalHarnessSessionMetadata;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// A request for `model` in `workspace`, with the reference test's local settings.
fn request(model: &str, workspace: &str) -> ProviderChatRequest {
    let runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .unwrap();
    let mut value = json!({
        "prompt": "inspect the workspace",
        "route": { "providerId": "local", "modelId": model, "backendKind": "local-openai-compatible" },
        "workspaceRoot": workspace,
        "runtime": runtime,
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

type Approver = Box<dyn Fn(&ToolApprovalRequest) -> ToolApprovalDecision + Send + Sync>;

/// Handlers that keep every report; they answer approvals only when given an approver.
#[derive(Default)]
struct TestHandlers {
    events: Mutex<Vec<ProviderEvent>>,
    approvals: Mutex<Vec<ToolApprovalRequest>>,
    approver: Option<Approver>,
}

impl RunHandlers for TestHandlers {
    fn event(&self, event: ProviderEvent) {
        self.events.lock().unwrap().push(event);
    }

    fn handles(&self, kind: ProviderEventKind) -> bool {
        kind != ProviderEventKind::ToolApproval || self.approver.is_some()
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        self.approvals.lock().unwrap().push(request.clone());
        let decision = self
            .approver
            .as_ref()
            .map_or(ToolApprovalDecision::Deny, |approver| approver(&request));
        // As the interface answers: for the request it was given, by its identity.
        let mut shown = request;
        let request_id = tool_approval_request_id(&mut shown);
        let chosen = tool_approval_actions(&shown)
            .into_iter()
            .find(|action| action.decision == decision);
        ToolApprovalResult::Selection(ToolApprovalSelection {
            request_id,
            action_id: chosen.map(|action| action.id),
        })
    }
}

impl TestHandlers {
    fn events(&self) -> Vec<ProviderEvent> {
        self.events.lock().unwrap().clone()
    }

    fn deltas(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::AssistantDelta(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    fn progress(&self) -> Vec<(String, String)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::Progress(update) => Some((update.id, update.text)),
                _ => None,
            })
            .collect()
    }

    fn progress_texts(&self) -> Vec<String> {
        self.progress().into_iter().map(|(_, text)| text).collect()
    }

    fn progress_ids(&self) -> Vec<String> {
        self.progress().into_iter().map(|(id, _)| id).collect()
    }

    fn tools(&self) -> Vec<(String, String, String)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::ToolActivity(activity) => Some((
                    activity.id,
                    activity.status.id().to_string(),
                    activity.command,
                )),
                _ => None,
            })
            .collect()
    }

    fn usage(&self) -> Vec<(u64, bool)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::ContextUsage(usage) => {
                    Some((usage.context_tokens, usage.compacted == Some(true)))
                }
                _ => None,
            })
            .collect()
    }

    fn sessions(&self) -> Vec<(String, Option<LocalHarnessSessionMetadata>)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::LocalHarnessSession {
                    session,
                    session_id,
                } => Some((session_id, session)),
                _ => None,
            })
            .collect()
    }

    fn final_answers(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::FinalAnswerObserved(text) => Some(text),
                _ => None,
            })
            .collect()
    }
}

/// A transport that records requests and answers each on a thread of its own, except the
/// methods it was told to hold, which wait for [`FakeTransport::release`].
#[derive(Default)]
struct FakeTransport {
    requests: Mutex<Vec<(String, Value)>>,
    hold: Mutex<Vec<String>>,
    held: Mutex<Vec<(String, ReplyCallback)>>,
    replies: Mutex<Vec<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl FakeTransport {
    fn holding(methods: &[&str]) -> Arc<FakeTransport> {
        let transport = FakeTransport::default();
        *transport.hold.lock().unwrap() = methods.iter().map(|method| method.to_string()).collect();
        Arc::new(transport)
    }

    fn answer(method: &str) -> Value {
        if method == "session/flush" {
            json!({ "durable": true })
        } else {
            json!({})
        }
    }

    fn reply_later(&self, callback: ReplyCallback, reply: Value) {
        let handle = thread::spawn(move || callback(Ok(reply)));
        self.replies.lock().unwrap().push(handle);
    }

    /// Answers the held request for `method` with `reply`.
    fn release(&self, method: &str, reply: Value) {
        let callback = {
            let mut held = self.held.lock().unwrap();
            let index = held.iter().position(|(name, _)| name == method).unwrap();
            held.remove(index).1
        };
        self.reply_later(callback, reply);
    }

    /// Waits until every answer sent so far has been handled.
    fn settle(&self) {
        loop {
            let handles: Vec<_> = self.replies.lock().unwrap().drain(..).collect();
            if handles.is_empty() {
                return;
            }
            for handle in handles {
                handle.join().unwrap();
            }
        }
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }

    fn methods(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|(method, _)| method)
            .collect()
    }
}

impl HarnessTransport for FakeTransport {
    fn request(
        &self,
        method: &str,
        params: Value,
        _options: RequestOptions,
        on_reply: ReplyCallback,
    ) {
        self.requests
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        if self.hold.lock().unwrap().iter().any(|held| held == method) {
            self.held
                .lock()
                .unwrap()
                .push((method.to_string(), on_reply));
        } else {
            self.reply_later(on_reply, FakeTransport::answer(method));
        }
    }

    fn notify(&self, _method: &str, _params: Value) {}

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// A child that never really ran, recording the signals sent to it.
struct FakeChild {
    pid: Option<u32>,
    exit: Option<ChildExit>,
    kills: Mutex<Vec<Signal>>,
}

impl FakeChild {
    fn new(pid: Option<u32>, exit: Option<ChildExit>) -> Arc<FakeChild> {
        Arc::new(FakeChild {
            pid,
            exit,
            kills: Mutex::new(Vec::new()),
        })
    }

    fn kills(&self) -> Vec<Signal> {
        self.kills.lock().unwrap().clone()
    }
}

impl HarnessChild for FakeChild {
    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn exit_status(&self) -> Option<ChildExit> {
        self.exit.clone()
    }

    fn kill(&self, signal: Signal) {
        self.kills.lock().unwrap().push(signal);
    }

    fn wait_exit(&self, _limit: Duration) -> bool {
        true
    }

    fn wait(&self) {}
}

/// A browser whose targets keep the identity the test gives them.
struct FakeBrowser {
    identity: Mutex<String>,
    executions: AtomicUsize,
}

impl BrowserBackend for FakeBrowser {
    fn execute(
        &self,
        _request: &ComputerUseRequest,
        _policy: &ComputerUsePolicy,
        _cancel: &CancelToken,
    ) -> Value {
        self.executions.fetch_add(1, Ordering::SeqCst);
        json!({ "ok": true, "value": { "summary": "done" } })
    }

    fn approval_state(
        &self,
        _session_id: &str,
        _args: &Object,
        _typing: bool,
        _cancel: &CancelToken,
    ) -> Result<BrowserApprovalState, String> {
        Ok(BrowserApprovalState {
            description: "Email field".to_string(),
            identity: Some(Value::from(self.identity.lock().unwrap().as_str())),
        })
    }

    fn close_session(&self, _session_id: &str) {}

    fn shutdown(&self) {}

    fn terminate(&self) {}

    fn has_session(&self, _session_id: &str) -> bool {
        false
    }
}

/// A runtime with a stand-in browser, an active run in `session-1`, and optionally a
/// stand-in transport.
struct Fixture {
    process: LocalHarnessProcess,
    handlers: Arc<TestHandlers>,
    outcome: Arc<RunOutcome>,
    browser: Arc<FakeBrowser>,
    transport: Option<Arc<FakeTransport>>,
    workspace: tempfile::TempDir,
    clock: Arc<ManualClock>,
}

fn test_process(browser: Arc<FakeBrowser>, workspace: &str) -> LocalHarnessProcess {
    let clock = Arc::new(ManualClock::new(1_700_000_000_000.0));
    test_process_at(browser, workspace, clock)
}

fn test_process_at(
    browser: Arc<FakeBrowser>,
    workspace: &str,
    clock: Arc<ManualClock>,
) -> LocalHarnessProcess {
    let env = Env::from_pairs(Platform::current(), std::iter::empty::<(String, String)>());
    let host = Host::new(Platform::current(), env, workspace, workspace);
    LocalHarnessProcess::with_parts(
        host,
        clock,
        Box::new(move |_| Arc::clone(&browser) as Arc<dyn BrowserBackend>),
    )
}

fn browser() -> Arc<FakeBrowser> {
    Arc::new(FakeBrowser {
        identity: Mutex::new("original-target".to_string()),
        executions: AtomicUsize::new(0),
    })
}

fn metadata() -> LocalHarnessSessionMetadata {
    LocalHarnessSessionMetadata {
        version: 1,
        session_id: "session-1".to_string(),
        harness_version: "0.1.2-rc.1".to_string(),
        route_fingerprint: "route".to_string(),
        through_message_count: 0,
        transcript_hash: "hash".to_string(),
        updated_at: String::new(),
    }
}

impl Fixture {
    fn new(approver: Option<Approver>) -> Fixture {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().to_string_lossy().into_owned();
        let browser = browser();
        let clock = Arc::new(ManualClock::new(1_700_000_000_000.0));
        let process = test_process_at(Arc::clone(&browser), &root, Arc::clone(&clock));
        let handlers = Arc::new(TestHandlers {
            approver,
            ..TestHandlers::default()
        });
        let shared: SharedRunHandlers = handlers.clone();
        let outcome = process.inner.with(|ctx| {
            ctx.state.run_counter = 1;
            let mut state =
                HarnessRunState::new(1, "session-1", shared, request("Qwen", &root), metadata());
            state.running_seen = true;
            let outcome = Arc::clone(&state.outcome);
            ctx.state.active = Some(state);
            outcome
        });
        Fixture {
            process,
            handlers,
            outcome,
            browser,
            transport: None,
            workspace,
            clock,
        }
    }

    fn with_transport(mut self, transport: Arc<FakeTransport>) -> Fixture {
        let shared = Arc::clone(&transport) as Arc<dyn HarnessTransport>;
        self.process
            .inner
            .with(|ctx| ctx.state.transport = Some(shared));
        self.transport = Some(transport);
        self
    }

    fn notify(&self, method: &str, params: Value) {
        let params = params.as_object().cloned().unwrap_or_default();
        self.process
            .inner
            .with(|ctx| ctx.on_notification(method, &params, None));
    }

    fn event(&self, seq: Option<u64>, kind: &str, data: Value) {
        let mut event = json!({ "type": kind, "data": data });
        if let Some(seq) = seq {
            event["seq"] = json!(seq);
        }
        self.notify(
            "session.event",
            json!({ "sessionId": "session-1", "event": event }),
        );
    }

    fn status(&self, status: &str) {
        self.notify(
            "session.status",
            json!({ "sessionId": "session-1", "status": status }),
        );
    }

    fn bridge(&self, method: &str, params: Value) -> Value {
        let params = params.as_object().cloned().unwrap_or_default();
        self.process
            .inner
            .on_bridge_request(method, &params, None)
            .unwrap()
    }

    fn with_active<T>(&self, f: impl FnOnce(&mut HarnessRunState) -> T) -> T {
        self.process
            .inner
            .with(|ctx| f(ctx.state.active.as_mut().unwrap()))
    }

    /// Waits for every answer in flight and every queued report.
    fn sync(&self) {
        if let Some(transport) = &self.transport {
            transport.settle();
        }
        self.process.inner.deliver_blocking();
    }

    fn error(&self) -> Option<String> {
        self.sync();
        match self.outcome.result() {
            Some(Err(error)) => Some(error.message),
            _ => None,
        }
    }

    fn answer(&self) -> Option<String> {
        self.sync();
        match self.outcome.result() {
            Some(Ok(text)) => Some(text),
            _ => None,
        }
    }

    fn transport(&self) -> &FakeTransport {
        self.transport.as_deref().unwrap()
    }
}

fn reasoning_only_turn(fixture: &Fixture, output_tokens: u64) {
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "reasoning-delta", "index": 0, "text": "We have a massive request…" } }),
    );
    fixture.event(
        Some(2),
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 8_570, "outputTokens": output_tokens } } }),
    );
    fixture.event(
        Some(3),
        "assistant/chunk",
        json!({ "chunk": {
            "type": "finish",
            "reason": { "kind": "max-tokens" },
            "replayState": { "response": { "stopReason": "length" } },
        } }),
    );
    fixture.event(
        Some(4),
        "assistant/message",
        json!({ "message": { "role": "assistant", "content": [{ "type": "reasoning", "text": "We have a massive request…" }] } }),
    );
    fixture.event(
        Some(5),
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "max-tokens" } }),
    );
}

fn prompt_text(params: &Value) -> String {
    ubume_json::stringify(&params["contentBlocks"])
}

#[test]
fn an_explicitly_tool_incompatible_model_fails_before_startup() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().to_string_lossy().into_owned();
    let process = test_process(browser(), &root);
    let mut value = ubume_json::to_value(&request("plain-chat-model", &root)).unwrap();
    value["localConfig"]["interactionMode"] = json!("agent");
    value["localConfig"]["models"]["plain-chat-model"]["supportsToolCalls"] = json!(false);
    let error = process
        .run(
            serde_json::from_value(value).unwrap(),
            Arc::new(TestHandlers::default()),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("without tool/function-calling support"),
        "{}",
        error.message
    );
}

#[test]
fn unsloth_never_falls_back_to_the_default_endpoint() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().to_string_lossy().into_owned();
    let process = test_process(browser(), &root);
    let mut value = ubume_json::to_value(&request("Ornith-32B", &root)).unwrap();
    value["route"]["localBackend"] = json!("unsloth");
    value["localConfig"] = json!({ "currentModel": "Ornith-32B", "localBackend": "unsloth" });
    let error = process
        .run(
            serde_json::from_value(value).unwrap(),
            Arc::new(TestHandlers::default()),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        error
            .message
            .contains("selected Unsloth connection was not resolved"),
        "{}",
        error.message
    );
}

#[test]
fn an_acknowledged_shutdown_returns_without_waiting_out_its_grace_period() {
    let workspace = tempfile::tempdir().unwrap();
    let process = test_process(browser(), &workspace.path().to_string_lossy());
    let transport = Arc::new(FakeTransport::default());
    let child = FakeChild::new(
        Some(123),
        Some(ChildExit {
            code: Some(0),
            signal: None,
        }),
    );
    let shared = Arc::clone(&transport) as Arc<dyn HarnessTransport>;
    let owned = Arc::clone(&child) as Arc<dyn HarnessChild>;
    process.inner.with(|ctx| {
        ctx.state.child = Some(ChildSlot {
            id: 1,
            child: owned,
        });
        ctx.state.transport = Some(shared);
    });
    let started = Instant::now();
    process.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(transport.methods(), ["shutdown"]);
    assert!(transport.closed.load(Ordering::SeqCst));
    assert!(child.kills().is_empty());
}

#[test]
fn forced_cleanup_terminates_an_owned_child() {
    let workspace = tempfile::tempdir().unwrap();
    let process = test_process(browser(), &workspace.path().to_string_lossy());
    let child = FakeChild::new(None, None);
    let owned = Arc::clone(&child) as Arc<dyn HarnessChild>;
    process.inner.with(|ctx| {
        ctx.state.child = Some(ChildSlot {
            id: 1,
            child: owned,
        })
    });
    process.terminate();
    assert_eq!(child.kills(), [Signal::Term]);
    assert!(process.inner.with(|ctx| ctx.state.child.is_none()));
}

#[test]
fn the_memory_guard_stops_the_turn_invalidates_its_session_and_releases_the_child() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    let child = FakeChild::new(None, None);
    let owned = Arc::clone(&child) as Arc<dyn HarnessChild>;
    fixture.process.inner.with(|ctx| {
        ctx.state.child_counter = 1;
        ctx.state.child = Some(ChildSlot {
            id: 1,
            child: owned,
        });
    });
    fixture
        .process
        .inner
        .with(|ctx| ctx.check_memory(1, Some(GIB - 1.0)));
    assert_eq!(fixture.error(), None);
    fixture
        .process
        .inner
        .with(|ctx| ctx.check_memory(1, Some(GIB)));
    let error = fixture.error().unwrap();
    assert!(error.contains("1 GiB process RAM"), "{error}");
    assert_eq!(
        fixture.handlers.sessions(),
        [("session-1".to_string(), None)]
    );
    assert_eq!(child.kills(), [Signal::Term]);
    assert!(fixture.process.inner.with(|ctx| ctx.state.child.is_none()));
}

#[test]
fn context_occupancy_includes_disjoint_cached_input_tokens() {
    let fixture = Fixture::new(None);
    fixture.event(
        None,
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": {
            "inputTokens": 100, "cacheReadTokens": 9000, "cacheWriteTokens": 1000, "outputTokens": 200,
        } } }),
    );
    fixture.sync();
    assert_eq!(
        fixture.handlers.usage().last().map(|usage| usage.0),
        Some(10_300)
    );
}

#[test]
fn reasoning_only_exhaustion_is_continued_and_stops_after_two_windows_without_progress() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    reasoning_only_turn(&fixture, 4_096);
    fixture.status("idle");
    assert_eq!(
        fixture.error(),
        None,
        "the first exhaustion must not fail the run"
    );
    let requests = fixture.transport().requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "session/prompt");
    assert!(
        prompt_text(&requests[0].1)
            .to_lowercase()
            .contains("ran out of output budget")
    );
    assert!(
        fixture
            .handlers
            .progress_texts()
            .iter()
            .any(|text| text.to_lowercase().contains("continuing automatically"))
    );

    fixture.status("running");
    reasoning_only_turn(&fixture, 4_096);
    fixture.status("idle");
    assert_eq!(
        fixture.transport().requests().len(),
        1,
        "the stalled second window must not send another prompt"
    );
    let error = fixture.error().unwrap();
    assert!(
        error
            .to_lowercase()
            .contains("two output windows made no visible progress"),
        "{error}"
    );
    assert!(error.contains("max_output_tokens"), "{error}");
}

#[test]
fn reasoning_without_an_answer_below_the_cap_is_reported_distinctly() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "reasoning-delta", "index": 0, "text": "hmm" } }),
    );
    fixture.event(
        Some(2),
        "assistant/chunk",
        json!({ "chunk": { "type": "finish", "reason": { "kind": "stop" } } }),
    );
    fixture.event(
        Some(3),
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "completed" } }),
    );
    fixture.status("idle");
    let error = fixture.error().unwrap();
    assert!(error.contains("produced reasoning only"), "{error}");
    assert!(!error.contains("output budget"), "{error}");
}

#[test]
fn a_failed_compaction_is_reported_and_does_not_mark_the_context_compacted() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 50_000, "outputTokens": 3_000 } } }),
    );
    fixture.notify(
        "session.event",
        json!({ "sessionId": "session-1", "event": { "seq": 2, "type": "compaction/start" } }),
    );
    fixture.event(
        Some(3),
        "compaction/end",
        json!({ "error": "pi-ai stream idle timeout after 300000ms" }),
    );
    fixture.sync();
    let compacted: Vec<bool> = fixture
        .handlers
        .usage()
        .into_iter()
        .map(|usage| usage.1)
        .collect();
    assert_eq!(compacted, [false]);
    assert_eq!(
        fixture.handlers.progress_ids().last().map(String::as_str),
        Some("local-harness-compaction")
    );
    let last = fixture.handlers.progress_texts().pop().unwrap();
    let pattern = regex::Regex::new(
        r"(?i)could not compact.*pi-ai stream idle timeout after 300000ms.*continuing with the full context",
    )
    .unwrap();
    assert!(pattern.is_match(&last), "{last}");
}

#[test]
fn a_successful_compaction_marks_the_context_compacted() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 50_000, "outputTokens": 3_000 } } }),
    );
    fixture.notify(
        "session.event",
        json!({ "sessionId": "session-1", "event": { "seq": 2, "type": "compaction/end" } }),
    );
    fixture.sync();
    let compacted: Vec<bool> = fixture
        .handlers
        .usage()
        .into_iter()
        .map(|usage| usage.1)
        .collect();
    assert_eq!(compacted, [false, true]);
    assert_eq!(
        fixture.handlers.progress_texts().pop().as_deref(),
        Some("Local Harness compacted the conversation context.")
    );
}

#[test]
fn model_retries_are_visible_as_progress() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "llm/retry",
        json!({
            "retry": 2,
            "maxRetries": 5,
            "delayMs": 989,
            "failure": { "message": "503 Service Unavailable", "code": "SERVER" },
        }),
    );
    fixture.sync();
    assert_eq!(fixture.handlers.progress_ids(), ["local-harness-retry"]);
    let text = &fixture.handlers.progress_texts()[0];
    assert!(
        text.contains("503 Service Unavailable") && text.contains("retrying 2/5"),
        "{text}"
    );
}

#[test]
fn a_stream_idle_timeout_explains_a_stalled_server_instead_of_blaming_tool_support() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "turn/end",
        json!({ "turn": 1, "reason": {
            "kind": "error",
            "error": { "message": "pi-ai stream idle timeout after 300000ms", "code": "TIMEOUT" },
        } }),
    );
    fixture.status("idle");
    let error = fixture.error().unwrap();
    assert!(
        error.starts_with("Local agent request failed: pi-ai stream idle timeout after 300000ms"),
        "{error}"
    );
    assert!(error.contains("Model: Qwen"), "{error}");
    assert!(
        error.to_lowercase().contains("no output for 5 minutes"),
        "{error}"
    );
    assert!(
        error.contains("RAM") && error.contains("--cache-ram"),
        "{error}"
    );
    assert!(!error.to_lowercase().contains("chat template"), "{error}");
}

#[test]
fn other_model_errors_keep_the_streaming_and_tool_calling_hint() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "turn/end",
        json!({ "turn": 1, "reason": {
            "kind": "error",
            "error": { "message": "400: bad request", "code": "BAD_REQUEST" },
        } }),
    );
    fixture.status("idle");
    let error = fixture.error().unwrap();
    assert!(error.to_lowercase().contains("chat template"), "{error}");
    assert!(!error.contains("--cache-ram"), "{error}");
}

#[test]
fn output_text_parts_of_a_final_message_become_the_answer() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "assistant/message",
        json!({ "message": { "role": "assistant", "content": [
            { "type": "reasoning", "text": "thinking" },
            { "type": "output_text", "text": "the answer" },
        ] } }),
    );
    fixture.sync();
    assert_eq!(fixture.handlers.deltas(), ["the answer"]);
}

#[test]
fn a_turn_end_records_stop_reasons_that_are_not_errors() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "aborted" } }),
    );
    assert_eq!(
        fixture
            .with_active(|state| state.stop_reason.clone())
            .as_deref(),
        Some("aborted")
    );
}

#[test]
fn a_truncated_answer_continues_without_completing_the_run() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "text-delta", "text": "partial answer" } }),
    );
    fixture.event(
        Some(2),
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 100, "outputTokens": 4_096 } } }),
    );
    fixture.event(
        Some(3),
        "turn/end",
        json!({ "turn": 1, "reason": { "kind": "max-tokens" } }),
    );
    fixture.status("idle");
    assert_eq!(fixture.answer(), None);
    let requests = fixture.transport().requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "session/prompt");
    assert!(prompt_text(&requests[0].1).contains("exactly where the previous response stopped"));
    assert!(
        fixture
            .handlers
            .progress_ids()
            .iter()
            .any(|id| id == "local-harness-output-recovery")
    );
    let texts = fixture.handlers.progress_texts();
    assert!(texts.iter().any(|text| text.contains("window 2")));
    assert!(
        texts
            .iter()
            .all(|text| !text.to_lowercase().contains("response truncated"))
    );
}

fn activities(fixture: &Fixture) -> Vec<RunToolActivity> {
    fixture.sync();
    let events = fixture.handlers.events().into_iter();
    events
        .filter_map(|event| match event {
            ProviderEvent::ToolActivity(activity) => Some(activity),
            _ => None,
        })
        .collect()
}

#[test]
fn an_approved_command_is_one_row_with_the_time_it_ran() {
    let fixture = Fixture::new(Some(Box::new(|_: &ToolApprovalRequest| {
        ToolApprovalDecision::AllowOnce
    })));
    fixture.event(
        Some(1),
        "tool/call",
        json!({ "callId": "call-1", "name": "bash", "arguments": "{\"command\":\"make\"}" }),
    );
    fixture.clock.advance(Duration::from_secs(1));
    fixture.bridge(
        "tool/policy",
        json!({ "sessionId": "session-1", "callId": "call-1", "tool": "bash", "arguments": { "command": "make" } }),
    );
    // The person takes a while, which is not the command's time.
    fixture.clock.advance(Duration::from_secs(60));
    fixture.bridge(
        "approval/request",
        json!({ "sessionId": "session-1", "callId": "call-1", "tool": "bash" }),
    );
    fixture.clock.advance(Duration::from_secs(2));
    fixture.event(
        Some(2),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-1" }, "content": [{ "type": "text", "text": "built" }] } }),
    );
    let rows = activities(&fixture);
    let asked = fixture.handlers.approvals.lock().unwrap()[0].clone();
    for row in &rows {
        assert_eq!(asked.tool_use_id.as_deref(), Some(row.id.as_str()));
    }
    let done = rows.last().unwrap();
    assert_eq!(done.status, ToolStatus::Completed);
    let Tri::Value(ended) = done.completed_at else {
        panic!("not ended");
    };
    assert_eq!(ended - done.started_at, 2_000.0);
}

#[test]
fn a_command_that_needs_no_approval_takes_the_time_from_call_to_result() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "tool/call",
        json!({ "callId": "call-1", "name": "read", "arguments": "{\"file_path\":\"a.txt\"}" }),
    );
    fixture.clock.advance(Duration::from_millis(1_500));
    fixture.event(
        Some(2),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-1" }, "content": [{ "type": "text", "text": "a" }] } }),
    );
    let done = activities(&fixture).pop().unwrap();
    let Tri::Value(ended) = done.completed_at else {
        panic!("not ended");
    };
    assert_eq!(ended - done.started_at, 1_500.0);
}

#[test]
fn details_come_from_the_runtime_and_not_from_what_a_tool_printed() {
    let fixture = Fixture::new(None);
    // Arguments and output that look like details are only text.
    let fake = r#"{"details":{"kind":"read","exitCode":0}}"#;
    fixture.event(
        Some(1),
        "tool/call",
        json!({
            "callId": "call-1",
            "name": "bash",
            "arguments": "{\"command\":\"cat x\",\"details\":{\"kind\":\"read\"}}",
            "details": { "kind": "command" },
        }),
    );
    fixture.event(
        Some(2),
        "tool/result",
        json!({
            "message": {
                "source": { "callId": "call-1" },
                "content": [{ "type": "text", "text": fake, "details": { "exitCode": 0 } }],
                "details": { "exitCode": 0 },
            },
            "details": { "exitCode": 3, "outputTail": "boom" },
        }),
    );
    fixture.event(
        Some(3),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-2" }, "content": [{ "type": "text", "text": fake }] } }),
    );
    let rows = activities(&fixture);
    assert_eq!(rows[0].details.kind, Some(ToolKind::Command));
    assert_eq!(rows[1].details.exit_code, Some(3));
    assert_eq!(rows[1].details.output_tail.as_deref(), Some("boom"));
    assert!(rows[2].details.is_empty());
}

#[test]
fn details_that_are_damaged_or_too_large_are_left_out() {
    let fixture = Fixture::new(None);
    let change = json!({
        "path": "a",
        "kind": "edit",
        "lines": vec![json!({ "kind": "added", "text": "x" }); 100],
    });
    let result = |details: Value| {
        json!({
            "message": { "source": { "callId": "c" }, "content": [] },
            "details": details,
        })
    };
    fixture.event(
        Some(1),
        "tool/result",
        result(json!({ "changes": vec![change; 100], "outputTail": "line\n".repeat(100) })),
    );
    fixture.event(Some(2), "tool/result", result(json!("nonsense")));
    let rows = activities(&fixture);
    let details = &rows[0].details;
    assert_eq!(details.changes.len(), 20);
    assert_eq!(details.changes[0].lines.len(), 12);
    assert_eq!(details.output_tail.as_deref().unwrap().lines().count(), 8);
    assert!(rows[1].details.is_empty());
}

#[test]
fn a_browser_approval_belongs_to_the_row_of_its_call() {
    let fixture = Fixture::new(Some(Box::new(|_: &ToolApprovalRequest| {
        ToolApprovalDecision::AllowOnce
    })));
    let call = json!({
        "sessionId": "session-1",
        "callId": "browser-1",
        "tool": "browser_click",
        "arguments": { "element": "e1" },
    });
    assert_eq!(fixture.bridge("tool/policy", call.clone())["kind"], "ask");
    fixture.bridge("approval/request", call);
    let asked = fixture.handlers.approvals.lock().unwrap()[0].clone();
    assert_eq!(asked.tool_use_id.as_deref(), Some("local-tool-browser-1"));
}

impl Fixture {
    /// An entry of the run's own log, or of a subagent's, which the harness then names.
    fn event_of(&self, child: Option<&str>, kind: &str, data: Value) {
        let event = json!({ "type": kind, "data": data });
        let mut params = json!({ "sessionId": "session-1", "event": event });
        if let Some(child) = child {
            params["childSessionId"] = json!(child);
        }
        self.notify("session.event", params);
    }

    fn call(&self, child: Option<&str>, id: &str, name: &str, arguments: Value) {
        let arguments = ubume_json::stringify(&arguments);
        let data = json!({
            "callId": id,
            "name": name,
            "arguments": arguments,
            "details": { "kind": "tool" },
        });
        self.event_of(child, "tool/call", data);
    }

    fn result_of(&self, child: Option<&str>, id: &str, text: &str, details: Value) {
        let content = json!([{ "type": "text", "text": text }]);
        let message = json!({ "source": { "callId": id }, "content": content });
        let data = json!({ "message": message, "details": details });
        self.event_of(child, "tool/result", data);
    }

    /// Asks for the policy and then for the person, as the harness does for a command.
    fn question(child: Option<&str>, id: &str, command: &str) -> Value {
        let mut question = json!({
            "sessionId": "session-1",
            "callId": id,
            "tool": "bash",
            "arguments": { "command": command },
        });
        if let Some(child) = child {
            question["childSessionId"] = json!(child);
        }
        question
    }
}

#[test]
fn a_call_id_used_again_gets_a_row_of_its_own() {
    let fixture = Fixture::new(Some(Box::new(|_: &ToolApprovalRequest| {
        ToolApprovalDecision::AllowOnce
    })));
    fixture.call(None, "call_0", "edit", json!({ "file_path": "a.rs" }));
    let changes = json!([{ "path": "a.rs", "kind": "edit", "added": 3, "removed": 1 }]);
    fixture.result_of(None, "call_0", "edited", json!({ "changes": changes }));
    for (number, command) in [(2, "ls"), (3, "pwd")] {
        fixture.call(None, "call_0", "bash", json!({ "command": command }));
        let question = Fixture::question(None, "call_0", command);
        fixture.bridge("tool/policy", question.clone());
        fixture.bridge("approval/request", question);
        fixture.result_of(None, "call_0", "out", json!({ "exitCode": 7 }));
        let asked = fixture.handlers.approvals.lock().unwrap().pop().unwrap();
        assert_eq!(
            asked.tool_use_id,
            Some(format!("local-tool-call_0#{number}"))
        );
    }
    let rows = activities(&fixture);
    let shown: Vec<(&str, &str, Option<i64>, usize)> = rows
        .iter()
        .filter(|row| row.status != ToolStatus::Running)
        .map(|row| {
            let details = &row.details;
            let changes = details.changes.len();
            (
                row.id.as_str(),
                row.command.as_str(),
                details.exit_code,
                changes,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("local-tool-call_0", "edit a.rs", None, 1),
            ("local-tool-call_0#2", "ls", Some(7), 0),
            ("local-tool-call_0#3", "pwd", Some(7), 0),
        ]
    );
}

#[test]
fn a_subagents_call_does_not_take_over_its_parents_row() {
    let fixture = Fixture::new(None);
    fixture.call(None, "call_0", "subagent", json!({}));
    fixture.clock.advance(Duration::from_secs(1));
    fixture.call(Some("child"), "call_0", "bash", json!({ "command": "ls" }));
    fixture.clock.advance(Duration::from_secs(2));
    fixture.result_of(Some("child"), "call_0", "files", json!({ "exitCode": 0 }));
    fixture.clock.advance(Duration::from_secs(4));
    fixture.result_of(None, "call_0", "done", json!(null));
    let rows = activities(&fixture);
    let shown: Vec<_> = rows
        .into_iter()
        .filter(|row| row.status != ToolStatus::Running)
        .map(|row| {
            let Tri::Value(ended) = row.completed_at else {
                panic!("not ended");
            };
            (
                row.id,
                row.command,
                row.output.unwrap(),
                ended - row.started_at,
            )
        })
        .collect();
    let row = |id: &str, command: &str, output: &str, time| {
        (
            id.to_string(),
            command.to_string(),
            output.to_string(),
            time,
        )
    };
    assert_eq!(
        shown,
        [
            row("local-tool-child/call_0", "ls", "files", 2_000.0),
            row("local-tool-call_0", "subagent", "done", 7_000.0),
        ]
    );
}

#[test]
fn two_subagents_with_the_same_call_id_are_each_asked_about_their_own_command() {
    let fixture = Fixture::new(Some(Box::new(|asked: &ToolApprovalRequest| {
        if asked.command.as_deref() == Some("make a") {
            ToolApprovalDecision::AllowOnce
        } else {
            ToolApprovalDecision::Deny
        }
    })));
    let calls = [("a", "make a"), ("b", "make b")];
    for (child, command) in calls {
        fixture.call(Some(child), "call_0", "bash", json!({ "command": command }));
        let question = Fixture::question(Some(child), "call_0", command);
        assert_eq!(fixture.bridge("tool/policy", question)["kind"], "ask");
    }
    let outcomes: Vec<Value> = calls
        .iter()
        .map(|(child, command)| {
            let question = Fixture::question(Some(child), "call_0", command);
            fixture.bridge("approval/request", question)["outcome"].clone()
        })
        .collect();
    assert_eq!(outcomes, ["allowed-once", "rejected"]);
    let asked = fixture.handlers.approvals.lock().unwrap();
    let asked: Vec<_> = asked
        .iter()
        .map(|asked| (asked.tool_use_id.clone(), asked.command.clone()))
        .collect();
    let of = |row: &str, command: &str| (Some(row.to_string()), Some(command.to_string()));
    assert_eq!(
        asked,
        [
            of("local-tool-a/call_0", "make a"),
            of("local-tool-b/call_0", "make b"),
        ]
    );
}

#[test]
fn a_browser_call_does_not_answer_for_a_later_command_or_serve_a_subagent() {
    let fixture = Fixture::new(Some(Box::new(|_: &ToolApprovalRequest| {
        ToolApprovalDecision::Deny
    })));
    let click = json!({
        "sessionId": "session-1",
        "callId": "call_0",
        "tool": "browser_click",
        "arguments": { "element": "e1" },
    });
    assert_eq!(fixture.bridge("tool/policy", click.clone())["kind"], "ask");
    fixture.bridge("approval/request", click.clone());
    let question = Fixture::question(None, "call_0", "make");
    fixture.bridge("tool/policy", question.clone());
    fixture.bridge("approval/request", question);
    let asked = fixture.handlers.approvals.lock().unwrap().pop().unwrap();
    assert_eq!(asked.command.as_deref(), Some("make"));
    let mut theirs = click;
    theirs["childSessionId"] = json!("child");
    assert_eq!(fixture.bridge("tool/policy", theirs)["kind"], "deny");
}

#[test]
fn tool_activity_counts_as_progress_and_stays_in_the_same_run() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    fixture.event(
        Some(1),
        "tool/call",
        json!({ "callId": "call-1", "name": "bash", "arguments": "{\"command\":\"git status\"}" }),
    );
    fixture.event(
        Some(2),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-1" }, "content": [{ "type": "text", "text": "clean" }] } }),
    );
    fixture.event(
        Some(3),
        "turn/end",
        json!({ "reason": { "kind": "max-tokens" } }),
    );
    fixture.status("idle");
    fixture.sync();
    let requests = fixture.transport().requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1["sessionId"], "session-1");
    let statuses: Vec<String> = fixture
        .handlers
        .tools()
        .into_iter()
        .map(|tool| tool.1)
        .collect();
    assert_eq!(statuses, ["running", "completed"]);
    assert_eq!(
        fixture.with_active(|state| state.consecutive_no_progress_windows),
        0
    );
}

#[test]
fn a_cancelled_rollover_neither_sends_another_prompt_nor_finishes() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    fixture.with_active(|state| state.cancelled = true);
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "text-delta", "text": "partial" } }),
    );
    fixture.event(
        Some(2),
        "turn/end",
        json!({ "reason": { "kind": "max-tokens" } }),
    );
    fixture
        .process
        .inner
        .with(|ctx| ctx.fail_active(abort_error()));
    fixture.status("idle");
    fixture.sync();
    assert!(fixture.transport().requests().is_empty());
    assert_eq!(fixture.answer(), None);
    assert!(fixture.handlers.final_answers().is_empty());
}

#[test]
fn completion_waits_for_durable_storage_before_publishing_the_watermark() {
    let fixture = Fixture::new(None).with_transport(FakeTransport::holding(&["session/flush"]));
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "text-delta", "text": "saved reply" } }),
    );
    fixture.event(
        Some(2),
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    );
    fixture.status("idle");
    fixture.sync();
    assert_eq!(fixture.transport().methods(), ["session/flush"]);
    assert_eq!(fixture.answer(), None);
    assert!(
        fixture
            .handlers
            .sessions()
            .iter()
            .all(|(_, session)| session.is_none())
    );
    fixture
        .transport()
        .release("session/flush", json!({ "durable": true }));
    assert_eq!(fixture.answer().as_deref(), Some("saved reply"));
    let watermarks: Vec<u64> = fixture
        .handlers
        .sessions()
        .into_iter()
        .filter_map(|(_, session)| session.map(|session| session.through_message_count))
        .collect();
    assert_eq!(watermarks, [2]);
}

#[test]
fn a_flush_that_is_not_durable_fails_the_run() {
    let fixture = Fixture::new(None).with_transport(FakeTransport::holding(&["session/flush"]));
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "chunk": { "type": "text-delta", "text": "reply" } }),
    );
    fixture.event(
        Some(2),
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    );
    fixture.status("idle");
    fixture.sync();
    fixture
        .transport()
        .release("session/flush", json!({ "durable": false }));
    assert_eq!(
        fixture.error().as_deref(),
        Some(
            "Local chat checkpoint could not be saved: Local Harness did not acknowledge durable session storage."
        )
    );
}

#[test]
fn productive_output_windows_add_up_to_one_final_response() {
    let fixture = Fixture::new(None).with_transport(Arc::new(FakeTransport::default()));
    for (index, text) in ["part one ", "part two "].into_iter().enumerate() {
        let base = index as u64 * 3;
        fixture.status("running");
        fixture.event(
            Some(base + 1),
            "assistant/chunk",
            json!({ "chunk": { "type": "text-delta", "text": text } }),
        );
        fixture.event(
            Some(base + 2),
            "assistant/chunk",
            json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 100, "outputTokens": 4_096 } } }),
        );
        fixture.event(
            Some(base + 3),
            "turn/end",
            json!({ "reason": { "kind": "max-tokens" } }),
        );
        fixture.status("idle");
    }
    fixture.status("running");
    fixture.event(
        Some(7),
        "assistant/message",
        json!({ "message": { "role": "assistant", "content": [{ "type": "output_text", "text": "done" }] } }),
    );
    fixture.event(
        Some(8),
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    );
    fixture.status("idle");
    assert_eq!(fixture.answer().as_deref(), Some("part one part two done"));
    let methods = fixture.transport().methods();
    assert_eq!(
        methods
            .iter()
            .filter(|method| *method == "session/prompt")
            .count(),
        2
    );
    assert_eq!(
        methods
            .iter()
            .filter(|method| *method == "session/flush")
            .count(),
        1
    );
    assert_eq!(
        fixture.handlers.deltas(),
        ["part one ", "part two ", "done"]
    );
    assert_eq!(fixture.handlers.final_answers(), ["part one part two done"]);
    let finals: Vec<LocalHarnessSessionMetadata> = fixture
        .handlers
        .sessions()
        .into_iter()
        .filter_map(|(_, session)| session)
        .collect();
    assert_eq!(finals.len(), 1);
    assert_eq!(finals[0].through_message_count, 2);
    assert!(
        regex::Regex::new("^[a-f0-9]{64}$")
            .unwrap()
            .is_match(&finals[0].transcript_hash)
    );
    let continuing: Vec<String> = fixture
        .handlers
        .progress_texts()
        .into_iter()
        .filter(|text| text.to_lowercase().contains("continuing automatically"))
        .collect();
    assert_eq!(
        continuing,
        [
            "Output window reached; continuing automatically (window 2).",
            "Output window reached; continuing automatically (window 3).",
        ]
    );
}

#[test]
fn assistant_reasoning_usage_and_tool_events_stream_without_replaying_the_final_text() {
    let fixture = Fixture::new(None);
    fixture.event(
        Some(1),
        "assistant/chunk",
        json!({ "step": 1, "chunk": { "type": "reasoning-delta", "index": 0, "text": "think" } }),
    );
    fixture.event(
        Some(2),
        "assistant/chunk",
        json!({ "step": 1, "chunk": { "type": "reasoning-delta", "index": 0, "text": "ing" } }),
    );
    fixture.event(
        Some(3),
        "assistant/chunk",
        json!({ "chunk": { "type": "text-delta", "text": "hello" } }),
    );
    fixture.event(
        Some(4),
        "assistant/chunk",
        json!({ "chunk": { "type": "usage", "usage": { "inputTokens": 10, "outputTokens": 2 } } }),
    );
    fixture.event(
        Some(5),
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "hello" }] } }),
    );
    fixture.event(
        Some(5),
        "tool/call",
        json!({ "callId": "call-1", "name": "bash", "arguments": "{\"command\":\"git status\"}" }),
    );
    fixture.event(
        Some(6),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-1" }, "content": [{ "type": "text", "text": "clean" }] } }),
    );
    fixture.event(
        Some(7),
        "tool/call",
        json!({ "callId": "call-2", "name": "edit", "arguments": "{\"path\":\"src/app.tsx\"}" }),
    );
    fixture.event(
        Some(8),
        "tool/result",
        json!({ "message": { "source": { "callId": "call-2" }, "content": [{ "type": "text", "text": "edited" }] } }),
    );
    fixture.sync();
    assert_eq!(fixture.handlers.deltas(), ["hello"]);
    assert_eq!(fixture.handlers.progress_texts(), ["think", "thinking"]);
    assert_eq!(
        fixture.handlers.progress_ids(),
        [
            "local-reasoning-session-1-1-0",
            "local-reasoning-session-1-1-0"
        ]
    );
    let usage: Vec<u64> = fixture
        .handlers
        .usage()
        .into_iter()
        .map(|usage| usage.0)
        .collect();
    assert_eq!(usage, [12]);
    let tools = fixture.handlers.tools();
    let statuses: Vec<&str> = tools.iter().map(|tool| tool.1.as_str()).collect();
    assert_eq!(statuses, ["running", "completed", "running", "completed"]);
    assert_eq!(tools[0].2, "git status");
}

#[test]
fn long_reasoning_and_finished_tool_arguments_stay_bounded() {
    let fixture = Fixture::new(None);
    for _ in 0..12 {
        fixture.event(
            None,
            "assistant/chunk",
            json!({ "step": 1, "chunk": { "type": "reasoning-delta", "index": 0, "text": "x".repeat(8_000) } }),
        );
    }
    fixture.sync();
    let display = fixture.handlers.progress_texts().pop().unwrap();
    assert!(display.contains("Earlier reasoning omitted"));
    assert!(display.chars().count() < 33_000);
    assert_eq!(display.matches("Earlier reasoning omitted").count(), 1);
    fixture.event(
        None,
        "tool/call",
        json!({ "callId": "call-1", "name": "bash", "arguments": "{\"command\":\"git status\"}" }),
    );
    fixture.event(
        None,
        "tool/result",
        json!({ "message": { "source": { "callId": "call-1" }, "content": [{ "type": "text", "text": "clean" }] } }),
    );
    assert!(
        !fixture.with_active(|state| state.tool_arguments.keys().any(|key| key.call == "call-1"))
    );
}

#[test]
fn browser_permission_binds_one_action_to_its_approved_target() {
    let decision = Arc::new(Mutex::new(ToolApprovalDecision::Deny));
    let answer = Arc::clone(&decision);
    let fixture = Fixture::new(Some(Box::new(move |approval: &ToolApprovalRequest| {
        assert_eq!(approval.allow_for_run, Some(false));
        assert!(
            !approval
                .description
                .as_deref()
                .unwrap_or("")
                .contains("secret-value")
        );
        *answer.lock().unwrap()
    })));
    let call = json!({
        "sessionId": "session-1",
        "callId": "browser-1",
        "tool": "browser_type",
        "arguments": { "element": "e1", "text": "secret-value" },
    });
    let code = |reply: Value| reply["error"]["code"].as_str().unwrap_or("").to_string();
    assert_eq!(fixture.bridge("tool/policy", call.clone())["kind"], "ask");
    assert_eq!(
        fixture.bridge("approval/request", call.clone())["outcome"],
        "rejected"
    );
    assert_eq!(
        code(fixture.bridge("browser/execute", call.clone())),
        "BROWSER_PERMISSION_DENIED"
    );

    *decision.lock().unwrap() = ToolApprovalDecision::AllowOnce;
    fixture.bridge("tool/policy", call.clone());
    fixture.bridge("approval/request", call.clone());
    let mut altered = call.clone();
    altered["arguments"] = json!({ "element": "e1", "text": "altered" });
    assert_eq!(
        code(fixture.bridge("browser/execute", altered)),
        "BROWSER_PERMISSION_DENIED"
    );

    fixture.bridge("tool/policy", call.clone());
    fixture.bridge("approval/request", call.clone());
    *fixture.browser.identity.lock().unwrap() = "replaced-target".to_string();
    assert_eq!(
        code(fixture.bridge("browser/execute", call.clone())),
        "BROWSER_PERMISSION_DENIED"
    );

    fixture.bridge("tool/policy", call.clone());
    fixture.bridge("approval/request", call.clone());
    assert_eq!(fixture.bridge("browser/execute", call.clone())["ok"], true);
    assert_eq!(
        code(fixture.bridge("browser/execute", call.clone())),
        "BROWSER_PERMISSION_DENIED"
    );
    assert_eq!(fixture.browser.executions.load(Ordering::SeqCst), 1);

    fixture.with_active(|state| {
        state.request.runtime.policy.sandbox_mode = ResolvedSandboxMode::ReadOnly;
    });
    assert_eq!(fixture.bridge("tool/policy", call.clone())["kind"], "deny");
    let mut inspect = call.clone();
    inspect["tool"] = json!("browser_inspect");
    inspect["arguments"] = json!({});
    assert_eq!(fixture.bridge("tool/policy", inspect)["kind"], "allow");

    fixture.with_active(|state| {
        state.request.runtime.policy.sandbox_mode = ResolvedSandboxMode::WorkspaceWrite;
        state.request.runtime.policy.approval_policy = ResolvedApprovalPolicy::Never;
    });
    assert_eq!(fixture.bridge("tool/policy", call.clone())["kind"], "allow");
    assert_eq!(fixture.bridge("browser/execute", call.clone())["ok"], true);
    assert_eq!(fixture.browser.executions.load(Ordering::SeqCst), 2);
    let mut malformed = call;
    malformed["arguments"] = json!({ "text": 42 });
    assert_eq!(fixture.bridge("tool/policy", malformed)["kind"], "deny");
}

#[test]
fn approved_plan_execution_asks_for_mutating_tools_instead_of_denying_them() {
    let fixture = Fixture::new(None);
    fixture.with_active(|state| state.request.run_intent = Some(RunIntent::ApprovedExecution));
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "1", "tool": "edit", "arguments": { "path": "src/app.tsx" } }),
        ),
        json!({ "kind": "ask", "reason": "Allow edit src/app.tsx?" })
    );
}

#[test]
fn mutating_tools_use_ubume_approval_and_dangerous_commands_fail_closed() {
    let fixture = Fixture::new(Some(Box::new(|_: &ToolApprovalRequest| {
        ToolApprovalDecision::AllowOnce
    })));
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "1", "tool": "bash", "arguments": { "command": "git status" } }),
        ),
        json!({ "kind": "ask", "reason": "Allow git status?" })
    );
    assert_eq!(
        fixture.bridge(
            "approval/request",
            json!({ "sessionId": "session-1", "callId": "1", "tool": "bash" }),
        ),
        json!({ "outcome": "allowed-once" })
    );
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "2", "tool": "bash", "arguments": { "command": "rm -rf ." } }),
        ),
        json!({ "kind": "deny", "reason": "Shell command blocked as dangerous." })
    );
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "3", "tool": "bash", "arguments": { "command": "gh pr create --fill" } }),
        ),
        json!({ "kind": "ask", "reason": "Allow gh pr create --fill?" })
    );
}

#[test]
fn unknown_or_mismatched_call_ids_cannot_request_approval() {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let fixture = Fixture::new(Some(Box::new(move |_: &ToolApprovalRequest| {
        counter.fetch_add(1, Ordering::SeqCst);
        ToolApprovalDecision::AllowOnce
    })));
    assert_eq!(
        fixture.bridge(
            "approval/request",
            json!({ "sessionId": "session-1", "callId": "missing", "tool": "bash" }),
        ),
        json!({ "outcome": "rejected" })
    );
    fixture.bridge(
        "tool/policy",
        json!({ "sessionId": "session-1", "callId": "known", "tool": "bash", "arguments": { "command": "printf test" } }),
    );
    assert_eq!(
        fixture.bridge(
            "approval/request",
            json!({ "sessionId": "session-1", "callId": "known", "tool": "write" }),
        ),
        json!({ "outcome": "rejected" })
    );
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn a_cancelled_tool_request_never_receives_a_late_approval() {
    let (asked_sender, asked) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let asked_sender = Mutex::new(asked_sender);
    let fixture = Arc::new(Fixture::new(Some(Box::new(
        move |_: &ToolApprovalRequest| {
            let _ = asked_sender.lock().unwrap().send(());
            let _ = released.lock().unwrap().recv();
            ToolApprovalDecision::AllowOnce
        },
    ))));
    fixture.bridge(
        "tool/policy",
        json!({ "sessionId": "session-1", "callId": "known", "tool": "bash", "arguments": { "command": "printf test" } }),
    );
    let pending = {
        let fixture = Arc::clone(&fixture);
        thread::spawn(move || {
            fixture.bridge(
                "approval/request",
                json!({ "sessionId": "session-1", "callId": "known", "tool": "bash" }),
            )
        })
    };
    asked.recv().unwrap();
    fixture.with_active(|state| state.settled = true);
    release.send(()).unwrap();
    assert_eq!(pending.join().unwrap(), json!({ "outcome": "cancelled" }));
}

#[test]
fn session_scratch_paths_pass_the_workspace_guard() {
    let fixture = Fixture::new(None);
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "1", "tool": "write", "arguments": { "path": ".ubume/scratch/session-1/_probe.html" } }),
        ),
        json!({ "kind": "ask", "reason": "Allow write .ubume/scratch/session-1/_probe.html?" })
    );
    assert_eq!(
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "2", "tool": "bash", "arguments": { "command": "node .ubume/scratch/session-1/_cdp.js" } }),
        ),
        json!({ "kind": "ask", "reason": "Allow node .ubume/scratch/session-1/_cdp.js?" })
    );
}

#[test]
fn the_scratch_folder_is_created_only_when_a_tool_targets_it() {
    let fixture = Fixture::new(None);
    let root = fixture.workspace.path();
    fixture.bridge(
        "tool/policy",
        json!({ "sessionId": "session-1", "callId": "1", "tool": "write", "arguments": { "path": "index.html" } }),
    );
    assert!(!root.join(".ubume").exists());
    fixture.bridge(
        "tool/policy",
        json!({ "sessionId": "session-1", "callId": "2", "tool": "write", "arguments": { "path": ".ubume/scratch/session-1/_probe.html" } }),
    );
    assert!(root.join(".ubume/scratch/session-1").is_dir());
    assert!(root.join(".ubume/scratch/.gitignore").exists());
}

#[test]
fn bridge_requests_no_active_run_owns_are_refused() {
    let fixture = Fixture::new(None);
    let other = json!({ "sessionId": "other", "callId": "1", "tool": "bash", "arguments": {} });
    assert_eq!(
        fixture.bridge("tool/policy", other.clone()),
        json!({ "kind": "deny", "reason": "No active Ubume Local run owns this tool call." })
    );
    assert_eq!(
        fixture.bridge("approval/request", other.clone()),
        json!({ "outcome": "rejected" })
    );
    assert_eq!(
        fixture.bridge("browser/execute", other)["error"]["code"],
        "BROWSER_PERMISSION_DENIED"
    );
    let params = json!({ "sessionId": "session-1" });
    let unknown =
        fixture
            .process
            .inner
            .on_bridge_request("other/method", params.as_object().unwrap(), None);
    assert_eq!(
        unknown,
        Err("Unknown Local Harness bridge request: other/method".to_string())
    );
}

#[test]
fn a_replaced_child_cannot_answer_for_its_successor() {
    let fixture = Fixture::new(None);
    let child = FakeChild::new(None, None);
    let owned = Arc::clone(&child) as Arc<dyn HarnessChild>;
    fixture.process.inner.with(|ctx| {
        ctx.state.child_counter = 2;
        ctx.state.child = Some(ChildSlot {
            id: 2,
            child: owned,
        });
    });
    let params =
        json!({ "sessionId": "session-1", "callId": "1", "tool": "read", "arguments": {} });
    let stale = fixture
        .process
        .inner
        .on_bridge_request("tool/policy", params.as_object().unwrap(), Some(1))
        .unwrap();
    assert_eq!(stale["kind"], "deny");
    let current = fixture
        .process
        .inner
        .on_bridge_request("tool/policy", params.as_object().unwrap(), Some(2))
        .unwrap();
    assert_eq!(current["kind"], "allow");
    let text = json!({ "sessionId": "session-1", "event": { "type": "assistant/chunk", "data": { "chunk": { "type": "text-delta", "text": "old" } } } });
    fixture
        .process
        .inner
        .with(|ctx| ctx.on_notification("session.event", text.as_object().unwrap(), Some(1)));
    fixture.sync();
    assert!(fixture.handlers.deltas().is_empty());
}

#[test]
fn a_failed_run_settles_once_and_withdraws_nothing_twice() {
    let fixture = Fixture::new(None);
    fixture
        .process
        .inner
        .with(|ctx| ctx.fail_active(HarnessError::new("first")));
    fixture
        .process
        .inner
        .with(|ctx| ctx.fail_active(HarnessError::new("second")));
    assert_eq!(fixture.error().as_deref(), Some("first"));
    assert_eq!(
        fixture.handlers.sessions(),
        [("session-1".to_string(), None)]
    );
    fixture.process.wait_for_cleanup();
}

#[test]
fn the_approval_prompt_never_shows_the_arguments_digest_and_the_grant_binds_it() {
    let shown = Arc::new(Mutex::new(Vec::<ToolApprovalRequest>::new()));
    let seen = Arc::clone(&shown);
    let fixture = Fixture::new(Some(Box::new(move |approval: &ToolApprovalRequest| {
        seen.lock().unwrap().push(approval.clone());
        ToolApprovalDecision::AllowForRun
    })));
    let digest_a = "a".repeat(64);
    let digest_b = "b".repeat(64);
    let call = |id: &str, digest: &str| {
        json!({
            "sessionId": "session-1",
            "callId": id,
            "tool": "write",
            "arguments": { "path": "src/app.tsx", "_argsDigest": digest },
        })
    };
    assert_eq!(
        fixture.bridge("tool/policy", call("1", &digest_a))["kind"],
        "ask"
    );
    assert_eq!(
        fixture.bridge(
            "approval/request",
            json!({ "sessionId": "session-1", "callId": "1", "tool": "write" })
        ),
        json!({ "outcome": "allowed-once" })
    );
    let prompt = shown.lock().unwrap()[0].clone();
    let description = prompt.description.clone().unwrap();
    assert_eq!(description, r#"{"path":"src/app.tsx"}"#);
    assert!(!description.contains("_argsDigest"));
    assert!(prompt.signature.contains(&digest_a));
    // The remembered grant is the exact action, digest included.
    assert_eq!(
        fixture.bridge("tool/policy", call("2", &digest_a))["kind"],
        "allow"
    );
    assert_eq!(
        fixture.bridge("tool/policy", call("3", &digest_b))["kind"],
        "ask"
    );
}

#[test]
fn tools_off_the_read_only_list_ask_and_paths_outside_the_workspace_are_refused() {
    let fixture = Fixture::new(None);
    let policy = |tool: &str, arguments: Value| {
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "1", "tool": tool, "arguments": arguments }),
        )["kind"]
            .clone()
    };
    assert_eq!(policy("subagent", json!({ "prompt": "hi" })), "ask");
    assert_eq!(
        policy("web_fetch", json!({ "url": "https://example.com" })),
        "ask"
    );
    assert_eq!(policy("read", json!({ "path": "package.json" })), "allow");
    assert_eq!(policy("read", json!({ "path": "/etc/passwd" })), "deny");
    assert_eq!(
        policy("bash", json!({ "cwd": "/etc", "command": "ls" })),
        "deny"
    );
    fixture.with_active(|state| {
        state.request.runtime.policy.approval_policy = ResolvedApprovalPolicy::Untrusted;
    });
    assert_eq!(policy("write", json!({ "path": "a.txt" })), "ask");
    fixture.with_active(|state| state.request.runtime.plan_mode = true);
    assert_eq!(policy("subagent", json!({ "prompt": "hi" })), "deny");
    assert_eq!(policy("bash", json!({ "command": "echo hi" })), "deny");
}

#[test]
fn external_browser_navigation_asks_unless_approvals_are_never() {
    let fixture = Fixture::new(None);
    let policy = |tool: &str, url: &str| {
        fixture.bridge(
            "tool/policy",
            json!({ "sessionId": "session-1", "callId": "nav", "tool": tool, "arguments": { "url": url } }),
        )["kind"]
            .clone()
    };
    assert_eq!(policy("browser_open", "https://example.com/"), "ask");
    assert_eq!(policy("browser_navigate", "https://example.com/"), "ask");
    assert_eq!(policy("browser_open", "http://localhost:3000/"), "allow");
    assert_eq!(policy("browser_open", "ftp://127.0.0.1/"), "ask");
    fixture.with_active(|state| {
        state.request.runtime.policy.approval_policy = ResolvedApprovalPolicy::Never;
    });
    assert_eq!(policy("browser_open", "https://example.com/"), "allow");
}
