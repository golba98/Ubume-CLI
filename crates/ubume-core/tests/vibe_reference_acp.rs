//! The reference's own end-to-end cases for Mistral Vibe over the Agent Client Protocol
//! (`vibeAcp.test.ts`): a Node stand-in for `vibe-acp` speaks newline-delimited JSON-RPC and
//! really performs approved shell and file actions in a workspace whose path holds spaces,
//! through the real process runner. Also the three safety rules of the protocol bridge, that no
//! credential reaches a report or a trace, and that a cancelled run leaves no process behind.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::mistral_vibe::{MistralVibeDeps, run_mistral_vibe};
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::provider_runtime::vibe_acp::{
    AcpPermissionOption, AcpToolCall, to_vibe_approval_request, vibe_permission_outcome,
};
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, ToolApprovalDecision, ToolApprovalKind, ToolApprovalRequest,
    ToolApprovalResult, ToolApprovalSelection,
};
use ubume_core::session::types::{RunToolActivity, ToolStatus};
use ubume_core::workspace::conversation_store::NativeSessionReference;
use ubume_json::{Value, json};
use ubume_testkit::{FAKE_STDIO_READER, FakeExecutable};

const LIMIT: Duration = Duration::from_secs(30);

/// The reference's stand-in for `vibe-acp`, after the shared line reader.
const FAKE_ACP: &str = r#"
const fs = require("node:fs");
const path = require("node:path");
const cp = require("node:child_process");
log({ event: "argv", argv: process.argv.slice(2), model: process.env.VIBE_ACTIVE_MODEL || null });
if (scenario.failInit) { process.stderr.write("vibe-acp: config error\n"); process.exit(2); }
const reply = (id, result) => send({ jsonrpc: "2.0", id, result });
const update = (sessionId, body) =>
  send({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update: body } });
const waiting = new Map();
let nextId = 0;
let promptId = null;
let sessionId = "acp-session";
const OPTIONS = [
  { optionId: "allow_once", name: "Allow once", kind: "allow_once" },
  { optionId: "allow_always", name: "Allow for this session", kind: "allow_always" },
  { optionId: "reject_once", name: "Reject", kind: "reject_once" },
];
const MODES = { currentModeId: "ask", availableModes: ["ask", "accept-edits", "smart-approve", "auto-approve"].map((id) => ({ id, name: id })) };
const ask = (method, params, duplicate) => new Promise((resolve) => {
  const id = "agent-" + ++nextId;
  waiting.set(id, resolve);
  send({ jsonrpc: "2.0", id, method, params });
  // A transport-level resend of the same request id must not produce a second prompt.
  if (duplicate) send({ jsonrpc: "2.0", id, method, params });
});
process.stdin.on("end", () => { log({ event: "stdin-end" }); process.exit(0); });
const perform = (s) => {
  if (s.kind === "execute") {
    const r = cp.spawnSync("/bin/sh", ["-c", s.rawInput.command], { cwd: process.cwd(), encoding: "utf8" });
    return { ok: r.status === 0, text: JSON.stringify({ stdout: r.stdout, stderr: r.stderr, status: r.status }) };
  }
  const file = path.resolve(process.cwd(), s.rawInput.path);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, s.rawInput.content);
  return { ok: true, text: "Wrote " + s.rawInput.path };
};
const step = async (s, i) => {
  const id = s.id || "call-" + i;
  update(sessionId, { sessionUpdate: "tool_call", toolCallId: id, title: s.title, kind: s.kind, status: "pending", rawInput: s.rawInput, locations: s.rawInput.path ? [{ path: path.resolve(process.cwd(), s.rawInput.path) }] : [] });
  let allowed = true;
  if (s.ask) {
    const params = { sessionId, toolCall: { toolCallId: id }, options: s.options || OPTIONS };
    const response = await ask("session/request_permission", params, s.duplicate);
    log({ event: "permission", id, outcome: response.result && response.result.outcome });
    const outcome = response.result && response.result.outcome;
    allowed = outcome && outcome.outcome === "selected" && outcome.optionId.startsWith("allow");
  }
  const done = allowed ? perform(s) : { ok: false, text: "User rejected the tool call" };
  log({ event: "tool", id, ok: done.ok, text: done.text });
  update(sessionId, { sessionUpdate: "tool_call_update", toolCallId: id, status: done.ok ? "completed" : "failed", content: [{ type: "content", content: { type: "text", text: done.text } }] });
};
const runTurn = async (id) => {
  if (scenario.mode === "hang") {
    update(sessionId, { sessionUpdate: "tool_call", toolCallId: "h1", title: "Write never.txt", kind: "edit", rawInput: { path: "never.txt", content: "" } });
    const response = await ask("session/request_permission", { sessionId, toolCall: { toolCallId: "h1" }, options: OPTIONS });
    log({ event: "permission", id: "h1", outcome: response.result && response.result.outcome });
    return;
  }
  if (scenario.mode === "exit-pending") {
    update(sessionId, { sessionUpdate: "tool_call", toolCallId: "x1", title: "Write never.txt", kind: "edit", rawInput: { path: "never.txt", content: "" } });
    send({ jsonrpc: "2.0", id: "agent-x", method: "session/request_permission", params: { sessionId, toolCall: { toolCallId: "x1" }, options: OPTIONS } });
    setTimeout(() => process.exit(3), 100);
    return;
  }
  if (scenario.unsupported) {
    const response = await ask("fs/read_text_file", { sessionId, path: "x" });
    log({ event: "unsupported", error: response.error });
  }
  update(sessionId, { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Planning the game." } });
  if (scenario.mode === "concurrent") await Promise.all(scenario.steps.map(step));
  else for (const [i, s] of scenario.steps.entries()) await step(s, i);
  update(sessionId, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: scenario.final } });
  reply(id, { stopReason: "end_turn" });
};
onLine((message) => {
  if (message.method === undefined) {
    const resolve = waiting.get(message.id);
    if (resolve) { waiting.delete(message.id); resolve(message); }
    else log({ event: "response", message });
    return;
  }
  log({ event: "call", method: message.method, params: message.params });
  if (message.method === "initialize") {
    // The real vibe-acp rejects initialize without clientInfo.version.
    const info = message.params.clientInfo;
    if (!info || typeof info.version !== "string")
      return send({ jsonrpc: "2.0", id: message.id, error: { code: -32602, message: "Invalid params" } });
    return reply(message.id, { protocolVersion: 1, agentCapabilities: { loadSession: scenario.loadSession !== false } });
  }
  if (message.method === "session/new") return reply(message.id, { sessionId, modes: MODES });
  if (message.method === "session/load") {
    if (scenario.loadFails)
      return send({ jsonrpc: "2.0", id: message.id, error: { code: -32002, message: "Session not found" } });
    sessionId = message.params.sessionId;
    update(sessionId, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "OLD HISTORY" } });
    return reply(message.id, { modes: MODES });
  }
  if (message.method === "session/set_mode") return reply(message.id, {});
  if (message.method === "session/prompt") { promptId = message.id; void runTurn(message.id); return; }
  if (message.method === "session/cancel") {
    if (promptId !== null) reply(promptId, { stopReason: "cancelled" });
    return;
  }
});
"#;

/// The reference's stand-in for headless `vibe`.
const FAKE_HEADLESS_VIBE: &str = r#"
const chunks = [];
process.stdin.on("data", (chunk) => chunks.push(chunk));
process.stdin.on("end", () => {
  log({ event: "headless", argv: process.argv.slice(2), prompt: Buffer.concat(chunks).toString() });
  process.stdout.write(JSON.stringify({ role: "assistant", content: "headless reply" }) + "\n");
});
"#;

/// A temporary folder holding a workspace whose path has spaces, plus an empty home.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::Builder::new()
            .prefix("ubume vibe acp ")
            .tempdir()
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = root.join("23-Ubume Minecraft tester").join("4-Mistral");
        std::fs::create_dir_all(&workspace).unwrap();
        for folder in ["home", "vibe-home", "data"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        Fixture {
            _dir: dir,
            root,
            workspace,
        }
    }

    fn ws(&self) -> String {
        self.workspace.to_string_lossy().into_owned()
    }

    fn path(&self, folder: &str) -> String {
        self.root.join(folder).to_string_lossy().into_owned()
    }

    /// The surroundings of a run: this machine's search path (the stand-ins are Node
    /// scripts), an empty home and Vibe home, and the stand-in `vibe-acp`.
    fn host(&self, acp: &FakeExecutable, extra: &[(&str, &str)]) -> Host {
        let mut env = Env::new(Platform::current());
        env.set("PATH", &std::env::var("PATH").unwrap_or_default());
        env.set("HOME", &self.path("home"));
        env.set("VIBE_HOME", &self.path("vibe-home"));
        env.set("UBUME_DATA_DIR", &self.path("data"));
        env.set("VIBE_ACP_EXECUTABLE", &acp.path().to_string_lossy());
        for (key, value) in extra {
            env.set(key, value);
        }
        Host::new(Platform::current(), env, &self.path("home"), &self.ws())
    }
}

fn runtime(mode: &str) -> Value {
    let mut runtime = ubume_json::to_value(&resolve_runtime_config(
        &default_runtime_config(),
        Platform::current(),
    ))
    .unwrap();
    runtime["mode"] = json!(mode);
    runtime
}

/// The reference's `vibeRequest`: an interactive turn on Vibe's own model choice.
fn vibe_request(fixture: &Fixture, overrides: Value) -> ProviderChatRequest {
    let mut request = json!({
        "prompt": "Build the Minecraft clone",
        "workspaceRoot": fixture.ws(),
        "runtime": runtime("auto-edit"),
        "route": { "providerId": "mistral", "modelId": "Vibe default", "backendKind": "mistral-vibe-cli-auth" },
        "approvalSurface": "interactive",
    });
    for (key, value) in overrides.as_object().unwrap() {
        if value.is_null() {
            request.as_object_mut().unwrap().remove(key);
        } else {
            request[key] = value.clone();
        }
    }
    serde_json::from_value(request).unwrap()
}

type Decide = Arc<dyn Fn(&ToolApprovalRequest, &CancelToken) -> ToolApprovalResult + Send + Sync>;

#[derive(Default)]
struct RunOutcome {
    response: Option<String>,
    error: Option<String>,
    tools: Vec<RunToolActivity>,
    progress: Vec<String>,
    sessions: Vec<NativeSessionReference>,
    asked: Vec<ToolApprovalRequest>,
    deltas: Vec<String>,
    /// Every report, in its debug form, for the credential checks.
    reports: Vec<String>,
}

struct FakeHandlers {
    decide: Decide,
    outcome: Mutex<RunOutcome>,
    settled: Latch,
    stopped: Mutex<Option<Latch>>,
}

impl RunHandlers for FakeHandlers {
    fn event(&self, event: ProviderEvent) {
        let mut outcome = self.outcome.lock().unwrap();
        outcome.reports.push(format!("{event:?}"));
        match event {
            ProviderEvent::Response(response) => {
                outcome.response = Some(response);
                self.settled.set();
            }
            ProviderEvent::Error { message, .. } => {
                outcome.error = Some(message);
                self.settled.set();
            }
            ProviderEvent::RunControl(control) => {
                *self.stopped.lock().unwrap() = Some(control.stopped);
            }
            ProviderEvent::Progress(update) => outcome.progress.push(update.text),
            ProviderEvent::AssistantDelta(delta) => outcome.deltas.push(delta),
            // No golden knows the row details.
            ProviderEvent::ToolActivity(mut tool) => {
                *tool.details = Default::default();
                outcome.tools.push(tool);
            }
            ProviderEvent::NativeSession(session) => outcome.sessions.push(session),
            _ => {}
        }
    }

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        {
            let mut outcome = self.outcome.lock().unwrap();
            outcome.reports.push(format!("{request:?}"));
            outcome.asked.push(request.clone());
        }
        (self.decide)(&request, withdrawn)
    }
}

/// One run against the stand-ins, as the reference's `runFake`. `on_start` gets the run's
/// cancel token; a run that is cancelled is waited for until it has stopped.
struct Run {
    acp: FakeExecutable,
    headless: FakeExecutable,
    outcome: RunOutcome,
}

fn run_fake(
    fixture: &Fixture,
    scenario: Value,
    decide: Decide,
    request: Option<ProviderChatRequest>,
    extra_env: &[(&str, &str)],
    on_start: Option<&dyn Fn(&CancelToken)>,
) -> Run {
    let acp = FakeExecutable::new(
        "vibe-acp",
        &format!("{FAKE_STDIO_READER}\n{FAKE_ACP}"),
        &scenario,
    );
    let headless = FakeExecutable::new("vibe", FAKE_HEADLESS_VIBE, &json!({}));
    let handlers = Arc::new(FakeHandlers {
        decide,
        outcome: Mutex::new(RunOutcome::default()),
        settled: Latch::new(),
        stopped: Mutex::new(None),
    });
    let executable = headless.path().to_string_lossy().into_owned();
    let deps = MistralVibeDeps {
        resolve_executable: Some(Arc::new(move |_cwd: &str| Ok(Some(executable.clone())))),
        ..MistralVibeDeps::new(fixture.host(&acp, extra_env))
    };
    let request = request.unwrap_or_else(|| vibe_request(fixture, json!({})));
    let cancel = run_mistral_vibe(request, handlers.clone(), deps);
    match on_start {
        Some(on_start) => on_start(&cancel),
        None => assert!(
            handlers.settled.wait_timeout(LIMIT),
            "the run never settled"
        ),
    }
    let stopped = handlers
        .stopped
        .lock()
        .unwrap()
        .clone()
        .expect("run control");
    assert!(stopped.wait_timeout(LIMIT), "the run never stopped");
    let outcome = std::mem::take(&mut *handlers.outcome.lock().unwrap());
    Run {
        acp,
        headless,
        outcome,
    }
}

fn logged(fake: &FakeExecutable, event: &str) -> Vec<Value> {
    fake.read_log()
        .into_iter()
        .filter(|entry| entry["event"] == event)
        .collect()
}

fn decisions(decisions: Vec<ToolApprovalDecision>) -> Decide {
    let queue = Mutex::new(std::collections::VecDeque::from(decisions));
    Arc::new(move |_request, _withdrawn| {
        ToolApprovalResult::Decision(
            queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ToolApprovalDecision::Deny),
        )
    })
}

fn always(decision: ToolApprovalDecision) -> Decide {
    Arc::new(move |_request, _withdrawn| ToolApprovalResult::Decision(decision))
}

/// Holds the prompt open until it is withdrawn, as a person who never answers.
fn never_answer(seen: Arc<Mutex<Option<CancelToken>>>) -> Decide {
    Arc::new(move |_request, withdrawn| {
        *seen.lock().unwrap() = Some(withdrawn.clone());
        let deadline = Instant::now() + LIMIT;
        while !withdrawn.is_cancelled() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
    })
}

fn methods(fake: &FakeExecutable) -> Vec<String> {
    logged(fake, "call")
        .iter()
        .map(|entry| entry["method"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn vibes_shell_and_file_requests_reach_ubumes_approval_prompt_and_run_once_approved() {
    let fixture = Fixture::new();
    let command = "mkdir -p src && node -e \"console.log(1+1)\"";
    let run = run_fake(
        &fixture,
        json!({
            "final": "Game scaffolded.",
            "steps": [
                { "kind": "edit", "title": "Write index.html", "ask": true, "rawInput": { "path": "index.html", "content": "<!doctype html>" } },
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": command } },
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": command } },
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "npm run build 2>/dev/null || echo \"build && failed\" | cat" } },
                { "kind": "edit", "title": "Write secrets.txt", "ask": true, "rawInput": { "path": "secrets.txt", "content": "x" } },
            ],
        }),
        decisions(vec![
            ToolApprovalDecision::AllowOnce, // write index.html
            ToolApprovalDecision::AllowOnce, // mkdir && node
            ToolApprovalDecision::AllowOnce, // the identical command asks again: one-shot stays one-shot
            ToolApprovalDecision::AllowOnce, // build || echo | cat
            ToolApprovalDecision::Deny,      // write secrets.txt
        ]),
        None,
        &[],
        None,
    );
    let outcome = &run.outcome;
    assert_eq!(outcome.error, None);
    assert_eq!(outcome.response.as_deref(), Some("Game scaffolded."));
    assert_eq!(
        std::fs::read_to_string(fixture.workspace.join("index.html")).unwrap(),
        "<!doctype html>"
    );
    assert!(fixture.workspace.join("src").exists());
    assert!(!fixture.workspace.join("secrets.txt").exists());

    // Every native one-shot request asks again; persistent scopes stay unavailable.
    assert_eq!(outcome.asked.len(), 5);
    assert_eq!(outcome.asked[0].provider.as_deref(), Some("Mistral Vibe"));
    assert_eq!(outcome.asked[0].kind, Some(ToolApprovalKind::File));
    assert_eq!(outcome.asked[0].paths, ["index.html"]);
    assert_eq!(outcome.asked[0].allow_for_run, Some(false));
    assert_eq!(outcome.asked[1].kind, Some(ToolApprovalKind::Command));
    assert_eq!(outcome.asked[1].command.as_deref(), Some(command));
    assert_eq!(
        outcome.asked[3].command.as_deref(),
        Some("npm run build 2>/dev/null || echo \"build && failed\" | cat")
    );

    let tools = logged(&run.acp, "tool");
    let ok: Vec<bool> = tools
        .iter()
        .map(|tool| tool["ok"].as_bool().unwrap())
        .collect();
    assert_eq!(ok, [true, true, true, true, false]);
    assert!(
        tools[1]["text"]
            .as_str()
            .unwrap()
            .contains(r#""stdout":"2\n""#)
    );
    // Never a persistent option.
    let outcomes: Vec<Value> = logged(&run.acp, "permission")
        .into_iter()
        .map(|entry| entry["outcome"].clone())
        .collect();
    let allow = json!({ "outcome": "selected", "optionId": "allow_once" });
    let reject = json!({ "outcome": "selected", "optionId": "reject_once" });
    assert_eq!(
        outcomes,
        [allow.clone(), allow.clone(), allow.clone(), allow, reject]
    );

    let calls = logged(&run.acp, "call");
    assert_eq!(
        methods(&run.acp),
        [
            "initialize",
            "session/new",
            "session/set_mode",
            "session/prompt"
        ]
    );
    assert_eq!(calls[2]["params"]["modeId"], "accept-edits");
    assert_eq!(
        calls[3]["params"]["prompt"],
        json!([{ "type": "text", "text": "Build the Minecraft clone" }])
    );
    assert_eq!(logged(&run.acp, "stdin-end").len(), 1);
    let last = outcome.sessions.last().unwrap();
    assert_eq!(last.source.id(), "vibe");
    assert_eq!(last.session_id, "acp-session");
    assert!(
        outcome
            .progress
            .iter()
            .any(|text| text.contains("through vibe-acp"))
    );
    assert!(outcome.progress.contains(&"Planning the game.".to_string()));
    assert_eq!(
        outcome
            .tools
            .iter()
            .filter(|tool| tool.status == ToolStatus::Failed)
            .count(),
        1
    );
}

#[test]
fn concurrent_and_duplicate_permission_requests_are_answered_one_at_a_time() {
    let fixture = Fixture::new();
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let (now, most) = (Arc::clone(&active), Arc::clone(&max_active));
    let run = run_fake(
        &fixture,
        json!({
            "mode": "concurrent",
            "final": "done",
            "steps": [
                { "id": "a", "kind": "execute", "title": "bash", "ask": true, "duplicate": true, "rawInput": { "command": "echo a" } },
                { "id": "b", "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "echo b" } },
            ],
        }),
        Arc::new(move |_request, _withdrawn| {
            let current = now.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(current, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(20));
            now.fetch_sub(1, Ordering::SeqCst);
            ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce)
        }),
        None,
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("done"));
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    let commands: Vec<&str> = run
        .outcome
        .asked
        .iter()
        .map(|request| request.command.as_deref().unwrap())
        .collect();
    assert_eq!(commands, ["echo a", "echo b"]);
}

#[test]
fn cancelling_while_an_approval_is_visible_withdraws_it_and_stops_vibe() {
    let fixture = Fixture::new();
    let seen = Arc::new(Mutex::new(None::<CancelToken>));
    let watched = Arc::clone(&seen);
    let cancel_when_shown = move |cancel: &CancelToken| {
        let deadline = Instant::now() + LIMIT;
        while watched.lock().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        cancel.cancel();
    };
    let run = run_fake(
        &fixture,
        json!({ "mode": "hang" }),
        never_answer(Arc::clone(&seen)),
        None,
        &[],
        Some(&cancel_when_shown),
    );
    let signal = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the approval was shown");
    assert!(signal.is_cancelled());
    assert_eq!(run.outcome.response, None);
    assert!(!fixture.workspace.join("never.txt").exists());
}

#[test]
fn vibe_exiting_while_an_approval_is_visible_withdraws_it_and_reports_the_failure() {
    let fixture = Fixture::new();
    let seen = Arc::new(Mutex::new(None::<CancelToken>));
    let run = run_fake(
        &fixture,
        json!({ "mode": "exit-pending" }),
        never_answer(Arc::clone(&seen)),
        None,
        &[],
        None,
    );
    let signal = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the approval was shown");
    assert!(signal.is_cancelled());
    assert_eq!(
        run.outcome.error.as_deref(),
        Some("Mistral Vibe exited before finishing the turn.")
    );
    assert!(logged(&run.headless, "headless").is_empty());
}

#[test]
fn a_vibe_acp_startup_failure_falls_back_to_headless_vibe_once_before_any_prompt() {
    let fixture = Fixture::new();
    let run = run_fake(
        &fixture,
        json!({ "failInit": true }),
        always(ToolApprovalDecision::AllowOnce),
        None,
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("headless reply"));
    assert!(
        run.outcome
            .progress
            .iter()
            .any(|text| text.contains("vibe-acp could not start"))
    );
    let runs = logged(&run.headless, "headless");
    assert_eq!(runs.len(), 1);
    assert!(
        runs[0]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--agent"))
    );
    assert!(run.outcome.asked.is_empty());
}

#[test]
fn unsupported_agent_requests_get_a_json_rpc_method_not_found_error() {
    let fixture = Fixture::new();
    let run = run_fake(
        &fixture,
        json!({ "unsupported": true, "final": "ok", "steps": [] }),
        always(ToolApprovalDecision::Deny),
        None,
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("ok"));
    assert_eq!(
        logged(&run.acp, "unsupported")[0]["error"]["code"],
        json!(-32601)
    );
}

fn history_hash(history: &Value) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(ubume_json::stringify(history).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn resuming_loads_the_native_session_hides_its_replayed_history_and_sends_only_the_new_prompt() {
    let fixture = Fixture::new();
    let history = json!([
        { "role": "user", "content": "first" },
        { "role": "assistant", "content": "ok" },
    ]);
    let request = vibe_request(
        &fixture,
        json!({
            "prompt": "next",
            "conversationHistory": history,
            "nativeSessions": [{
                "source": "vibe",
                "sessionId": "saved-session",
                "modelId": "Vibe default",
                "throughMessageCount": 2,
                "transcriptHash": history_hash(&history),
            }],
        }),
    );
    let run = run_fake(
        &fixture,
        json!({ "final": "continued", "steps": [] }),
        always(ToolApprovalDecision::Deny),
        Some(request),
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("continued"));
    assert!(!run.outcome.deltas.concat().contains("OLD HISTORY"));
    let calls = logged(&run.acp, "call");
    assert!(methods(&run.acp).contains(&"session/load".to_string()));
    let prompt = calls
        .iter()
        .find(|entry| entry["method"] == "session/prompt")
        .unwrap();
    assert_eq!(prompt["params"]["sessionId"], "saved-session");
    assert_eq!(
        prompt["params"]["prompt"],
        json!([{ "type": "text", "text": "next" }])
    );
}

#[test]
fn headless_plan_and_read_only_runs_stay_on_vibe_p() {
    let fixture = Fixture::new();
    for overrides in [
        json!({ "approvalSurface": null }),
        json!({ "runIntent": "plan" }),
        json!({ "runtime": runtime("suggest") }),
    ] {
        let request = vibe_request(&fixture, overrides);
        let run = run_fake(
            &fixture,
            json!({ "final": "unused", "steps": [] }),
            always(ToolApprovalDecision::Deny),
            Some(request),
            &[],
            None,
        );
        assert_eq!(run.outcome.response.as_deref(), Some("headless reply"));
        assert!(logged(&run.acp, "argv").is_empty());
    }
}

fn tool_call(
    id: &str,
    kind: Option<&str>,
    title: Option<&str>,
    input: Option<Value>,
) -> AcpToolCall {
    AcpToolCall {
        tool_call_id: id.to_string(),
        title: title.map(|title| json!(title)),
        kind: kind.map(|kind| json!(kind)),
        raw_input: input,
        started_at: 0.0,
        ..AcpToolCall::default()
    }
}

fn plain_host(fixture: &Fixture) -> Host {
    Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        &fixture.path("home"),
        &fixture.ws(),
    )
}

#[test]
fn approval_mapping_never_reuses_decisions_without_input_or_outside_the_workspace() {
    let fixture = Fixture::new();
    let host = plain_host(&fixture);
    let ws = fixture.ws();
    let escaping = to_vibe_approval_request(
        &tool_call(
            "t1",
            Some("edit"),
            Some("Write"),
            Some(json!({ "path": "../escape.txt", "content": "x" })),
        ),
        &ws,
        &[],
        &host,
    )
    .unwrap();
    assert_eq!(escaping.outside_workspace, Some(true));
    assert_eq!(escaping.allow_for_run, Some(false));
    assert_eq!(escaping.kind, Some(ToolApprovalKind::File));
    let opaque = to_vibe_approval_request(
        &tool_call("t2", None, Some("mcp tool"), None),
        &ws,
        &[],
        &host,
    )
    .unwrap();
    assert_eq!(opaque.allow_for_run, Some(false));
    assert_eq!(opaque.kind, Some(ToolApprovalKind::Tool));
    assert_eq!(opaque.signature, "vibe:t2");
    // Vibe's real shell title repeats the command; the prompt names the tool once.
    let shell = to_vibe_approval_request(
        &tool_call(
            "t3",
            Some("execute"),
            Some("bash: ls && node -e 1"),
            Some(json!({ "command": "ls && node -e 1" })),
        ),
        &ws,
        &[],
        &host,
    )
    .unwrap();
    assert_eq!(shell.tool, "bash");
    assert_eq!(shell.command.as_deref(), Some("ls && node -e 1"));
    assert_eq!(shell.kind, Some(ToolApprovalKind::Command));
    assert_eq!(shell.description, None);
    assert_eq!(
        vibe_permission_outcome(
            &[AcpPermissionOption {
                option_id: "allow_always".to_string(),
                kind: "allow_always".to_string(),
                name: None,
            }],
            true
        ),
        json!({ "outcome": "cancelled" })
    );
}

#[test]
fn vibe_duplicate_ids_cannot_disguise_a_persistent_scope_as_a_one_shot_action() {
    let fixture = Fixture::new();
    let approval = to_vibe_approval_request(
        &tool_call(
            "a",
            Some("execute"),
            None,
            Some(json!({ "command": "printf test" })),
        ),
        &fixture.ws(),
        &[
            AcpPermissionOption {
                option_id: "collision".to_string(),
                kind: "allow_once".to_string(),
                name: Some("Allow once".to_string()),
            },
            AcpPermissionOption {
                option_id: "collision".to_string(),
                kind: "allow_always".to_string(),
                name: Some("Always allow".to_string()),
            },
        ],
        &plain_host(&fixture),
    )
    .unwrap();
    assert_eq!(approval.actions, Some(Vec::new()));
}

#[test]
fn vibe_dispatches_the_exact_chosen_native_id_among_multiple_permitted_actions() {
    let fixture = Fixture::new();
    let run = run_fake(
        &fixture,
        json!({
            "final": "native choice",
            "steps": [{
                "kind": "execute",
                "title": "bash",
                "ask": true,
                "rawInput": { "command": "printf test" },
                "options": [
                    { "optionId": "allow-first", "kind": "allow_once", "name": "First native scope" },
                    { "optionId": "reject-native", "kind": "reject_once", "name": "Reject" },
                    { "optionId": "allow-second", "kind": "allow_once", "name": "Second native scope" },
                ],
            }],
        }),
        Arc::new(|request, _withdrawn| {
            ToolApprovalResult::Selection(ToolApprovalSelection {
                request_id: request.request_id.clone().unwrap(),
                action_id: Some("allow-second".to_string()),
            })
        }),
        None,
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("native choice"));
    assert_eq!(
        logged(&run.acp, "permission")[0]["outcome"],
        json!({ "outcome": "selected", "optionId": "allow-second" })
    );
}

// ─── The bridge's safety rules ───────────────────────────────────────────────────────────

#[test]
fn a_persistent_option_is_never_selected_whatever_the_answer() {
    let fixture = Fixture::new();
    let only_always = json!([
        { "optionId": "allow_always", "name": "Allow for this session", "kind": "allow_always" },
    ]);
    let answers = Mutex::new(std::collections::VecDeque::from([
        // An answer naming the persistent option's id, which the prompt never offered.
        ToolApprovalResult::Selection(ToolApprovalSelection {
            request_id: String::new(),
            action_id: Some("allow_always".to_string()),
        }),
        // An answer asking to allow the action for the whole run.
        ToolApprovalResult::Decision(ToolApprovalDecision::AllowForRun),
    ]));
    let run = run_fake(
        &fixture,
        json!({
            "final": "done",
            "steps": [
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "echo one > one.txt" } },
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "echo two > two.txt" } },
                { "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "echo three > three.txt" }, "options": only_always },
            ],
        }),
        Arc::new(
            move |request, _withdrawn| match answers.lock().unwrap().pop_front() {
                Some(ToolApprovalResult::Selection(selection)) => {
                    ToolApprovalResult::Selection(ToolApprovalSelection {
                        request_id: request.request_id.clone().unwrap(),
                        ..selection
                    })
                }
                Some(other) => other,
                None => ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce),
            },
        ),
        None,
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("done"));
    // A prompt offering only a persistent scope is never shown: it has no one-shot action.
    assert_eq!(run.outcome.asked.len(), 2);
    for request in &run.outcome.asked {
        let ids: Vec<&str> = request
            .actions
            .iter()
            .flatten()
            .map(|action| action.id.as_str())
            .collect();
        assert_eq!(ids, ["allow_once", "reject_once"]);
    }
    let outcomes: Vec<Value> = logged(&run.acp, "permission")
        .into_iter()
        .map(|entry| entry["outcome"].clone())
        .collect();
    assert_eq!(
        outcomes,
        [
            json!({ "outcome": "selected", "optionId": "reject_once" }),
            json!({ "outcome": "selected", "optionId": "reject_once" }),
            json!({ "outcome": "cancelled" }),
        ]
    );
    for name in ["one.txt", "two.txt", "three.txt"] {
        assert!(!fixture.workspace.join(name).exists());
    }
}

/// The routed configured model of the launch goldens, with its reasoning setting.
fn routed_request(fixture: &Fixture, config: Value) -> ProviderChatRequest {
    vibe_request(
        fixture,
        json!({
            "route": { "providerId": "mistral", "modelId": "dev", "backendKind": "mistral-vibe-cli-auth", "reasoning": "high" },
            "modelDescriptor": {
                "id": "dev",
                "modelId": "dev",
                "label": "Devstral",
                "description": "devstral-2512 via mistral",
                "defaultReasoningLevel": null,
                "supportedReasoningLevels": null,
                "available": true,
                "mistralExecutionClass": "native-vibe",
                "executionVerified": false,
                "source": "config",
                "raw": {
                    "configuration": { "name": "devstral-2512", "alias": "dev", "provider": "mistral" },
                    "name": "devstral-2512",
                    "alias": "dev",
                    "provider": "mistral",
                    "displayName": "Devstral",
                    "thinking": "off",
                    "thinkingLevels": ["off", "high"],
                    "supportsImages": false,
                    "maxContextLength": 256000,
                },
            },
            "providerConfig": config,
        }),
    )
}

/// Every method Ubume may call or notify over the protocol.
const ALLOWED_METHODS: [&str; 6] = [
    "initialize",
    "session/new",
    "session/load",
    "session/set_mode",
    "session/prompt",
    "session/cancel",
];

#[test]
fn the_model_goes_through_the_environment_never_through_session_set_config_option() {
    let fixture = Fixture::new();
    let run = run_fake(
        &fixture,
        json!({ "final": "routed", "steps": [] }),
        always(ToolApprovalDecision::Deny),
        Some(routed_request(&fixture, json!(null))),
        &[],
        None,
    );
    assert_eq!(run.outcome.response.as_deref(), Some("routed"));
    let started = logged(&run.acp, "argv");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["model"], "dev");
    let called = methods(&run.acp);
    assert!(!called.contains(&"session/set_config_option".to_string()));
    for method in &called {
        assert!(
            ALLOWED_METHODS.contains(&method.as_str()),
            "Ubume called {method}"
        );
    }
}

/// Every file under `folder`, relative to it.
fn files_under(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(&current).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(
                    path.strip_prefix(folder)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    found.sort();
    found
}

#[test]
fn no_workspace_trust_decision_is_ever_recorded() {
    let fixture = Fixture::new();
    for request in [
        vibe_request(&fixture, json!({})),
        vibe_request(&fixture, json!({ "runIntent": "plan" })),
    ] {
        let run = run_fake(
            &fixture,
            json!({
                "final": "done",
                "steps": [{ "kind": "edit", "title": "Write a.txt", "ask": true, "rawInput": { "path": "a.txt", "content": "a" } }],
            }),
            always(ToolApprovalDecision::AllowOnce),
            Some(request),
            &[],
            None,
        );
        assert_eq!(run.outcome.error, None);
        for method in methods(&run.acp) {
            assert!(
                ALLOWED_METHODS.contains(&method.as_str()),
                "Ubume called {method}"
            );
        }
    }
    // Neither Vibe's home (where it keeps trusted folders) nor the user's home (where Ubume
    // keeps its own trust list) gained anything.
    assert!(files_under(&fixture.root.join("vibe-home")).is_empty());
    assert!(files_under(&fixture.root.join("home")).is_empty());
}

#[test]
fn no_credential_reaches_a_report_an_approval_prompt_or_a_trace() {
    let fixture = Fixture::new();
    let secrets = ["sk-env-secret", "sk-config-secret"];
    let mut traced = false;
    for (request, scenario) in [
        // Over the protocol, with the key from the workspace settings and a permission prompt.
        (
            routed_request(
                &fixture,
                json!({ "apiKey": "sk-config-secret", "baseUrl": "https://proxy.example/" }),
            ),
            json!({
                "final": "done",
                "steps": [{ "kind": "execute", "title": "bash", "ask": true, "rawInput": { "command": "echo hi" } }],
            }),
        ),
        // Headless, with the key from the environment.
        (
            {
                let mut request = routed_request(&fixture, json!(null));
                request.run_intent = Some(ubume_core::provider_runtime::types::RunIntent::Plan);
                request
            },
            json!({}),
        ),
    ] {
        let run = run_fake(
            &fixture,
            scenario,
            always(ToolApprovalDecision::AllowOnce),
            Some(request),
            &[
                ("MISTRAL_API_KEY", "sk-env-secret"),
                ("UBUME_PROVIDER_TRACE", "1"),
            ],
            None,
        );
        assert_eq!(run.outcome.error, None);
        // The key did reach the child, which needs it...
        let children = logged(&run.acp, "argv").len() + logged(&run.headless, "headless").len();
        assert_eq!(children, 1);
        // ...and nothing Ubume reported or wrote down holds it.
        for report in &run.outcome.reports {
            for secret in secrets {
                assert!(!report.contains(secret), "a credential reached {report}");
            }
        }
        let trace = fixture
            .root
            .join("data")
            .join("debug")
            .join("provider-execution.jsonl");
        if let Ok(text) = std::fs::read_to_string(&trace) {
            traced = true;
            for secret in secrets {
                assert!(!text.contains(secret), "a credential reached the trace");
            }
        }
    }
    assert!(traced, "the execution trace was written");
}

// ─── Cancellation leaves nothing running ─────────────────────────────────────────────────

/// A stand-in that starts a grandchild, and both write a heartbeat every 20 ms until stopped.
const HEARTBEAT: &str = r#"
const fs = require("node:fs");
const cp = require("node:child_process");
const beat = (file) => setInterval(() => fs.appendFileSync(file, "."), 20);
cp.spawn(process.execPath, ["-e", `setInterval(() => require("node:fs").appendFileSync(${JSON.stringify(scenario.grandchild)}, "."), 20)`], { stdio: "ignore" });
beat(scenario.child);
log({ event: "started" });
"#;

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

fn wait_for_beats(files: &[PathBuf]) {
    let deadline = Instant::now() + LIMIT;
    while files.iter().any(|file| size(file) < 3) {
        assert!(Instant::now() < deadline, "the stand-in never started");
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_silent(files: &[PathBuf]) {
    thread::sleep(Duration::from_millis(150));
    let before: Vec<u64> = files.iter().map(|file| size(file)).collect();
    thread::sleep(Duration::from_millis(400));
    let after: Vec<u64> = files.iter().map(|file| size(file)).collect();
    assert_eq!(before, after, "a process outlived the cancelled run");
}

#[test]
fn a_cancelled_run_leaves_no_process_behind() {
    for (name, request_overrides) in [
        ("protocol", json!({})),
        ("headless", json!({ "approvalSurface": null })),
    ] {
        let fixture = Fixture::new();
        let child = fixture.root.join(format!("{name}-child.beat"));
        let grandchild = fixture.root.join(format!("{name}-grandchild.beat"));
        let scenario = json!({
            "child": child.to_string_lossy(),
            "grandchild": grandchild.to_string_lossy(),
        });
        // Both stand-ins hang: the protocol one never answers `initialize`, the headless one
        // never exits.
        let acp = FakeExecutable::new(
            "vibe-acp",
            &format!("{FAKE_STDIO_READER}\n{HEARTBEAT}\nonLine(() => {{}});"),
            &scenario,
        );
        let headless = FakeExecutable::new(
            "vibe",
            &format!("{HEARTBEAT}\nprocess.stdin.resume();"),
            &scenario,
        );
        let handlers = Arc::new(FakeHandlers {
            decide: always(ToolApprovalDecision::Deny),
            outcome: Mutex::new(RunOutcome::default()),
            settled: Latch::new(),
            stopped: Mutex::new(None),
        });
        let executable = headless.path().to_string_lossy().into_owned();
        let deps = MistralVibeDeps {
            resolve_executable: Some(Arc::new(move |_cwd: &str| Ok(Some(executable.clone())))),
            ..MistralVibeDeps::new(fixture.host(&acp, &[]))
        };
        let cancel = run_mistral_vibe(
            vibe_request(&fixture, request_overrides),
            handlers.clone(),
            deps,
        );
        let beats = [child.clone(), grandchild.clone()];
        wait_for_beats(&beats);
        cancel.cancel();
        let stopped = handlers
            .stopped
            .lock()
            .unwrap()
            .clone()
            .expect("run control");
        assert!(stopped.wait_timeout(LIMIT), "{name}: the run never stopped");
        assert_silent(&beats);
        let outcome = handlers.outcome.lock().unwrap();
        assert_eq!(outcome.response, None, "{name}");
        assert_eq!(outcome.error, None, "{name}");
    }
}
