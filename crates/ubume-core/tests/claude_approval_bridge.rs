//! The reference's `claudeApprovalBridge.test.ts`: a fake `claude` speaks the stream-json
//! control protocol and really performs approved Write and Bash actions in a workspace whose
//! path contains spaces, through the real child-process runner, the standard-input protocol
//! and the parser.
#![cfg(unix)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ubume_core::cancel::CancelToken;
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::external_sessions::types::ExternalSessionSource;
use ubume_core::host::Host;
use ubume_core::latch::Latch;
use ubume_core::provider_runtime::anthropic::{
    AnthropicRuntime, AnthropicRuntimeOptions, ClaudeDiscoveryPaths,
};
use ubume_core::provider_runtime::native_continuation::native_continuation;
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, SharedRunHandlers, ToolApprovalDecision, ToolApprovalKind,
    ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::session::types::RunToolActivity;
use ubume_core::workspace::conversation_store::NativeSessionReference;
use ubume_json::{Value, json};
use ubume_testkit::{FAKE_STDIO_READER, FakeExecutable};

const FAKE_CLAUDE: &str = r#"
const fs = require("node:fs");
const path = require("node:path");
const cp = require("node:child_process");
log({ event: "argv", argv: process.argv.slice(2) });
const waiting = new Map();
let started = false;
process.stdin.on("end", () => { log({ event: "stdin-end" }); process.exit(0); });
const request = (id, tool, input) =>
  send({ type: "control_request", request_id: id,
    request: { subtype: "can_use_tool", tool_name: tool, input, tool_use_id: "tu-" + id } });
const ask = (id, tool, input) => new Promise((resolve) => { waiting.set(id, resolve); request(id, tool, input); });
const perform = (tool, input) => {
  if (tool === "Write") {
    fs.mkdirSync(path.dirname(input.file_path), { recursive: true });
    fs.writeFileSync(input.file_path, input.content);
    return { ok: true, text: "File created successfully at: " + input.file_path };
  }
  if (tool === "Bash") {
    const r = cp.spawnSync("/bin/sh", ["-c", input.command], { cwd: process.cwd(), encoding: "utf8" });
    return { ok: r.status === 0, text: JSON.stringify({ stdout: r.stdout, stderr: r.stderr, status: r.status }) };
  }
  return { ok: true, text: fs.readdirSync(process.cwd()).sort().join("\n") };
};
const step = async (s, i) => {
  const id = s.id || "req-" + i;
  send({ type: "assistant", message: { id: "m-" + id, content: [{ type: "tool_use", id: "tu-" + id, name: s.tool, input: s.input }] } });
  let outcome = { behavior: "allow" };
  if (!s.autoAllowed) {
    if (s.duplicate) request(id, s.tool, s.input);
    outcome = await ask(id, s.tool, s.input);
  }
  const done = outcome.behavior === "allow"
    ? perform(s.tool, outcome.updatedInput || s.input)
    : { ok: false, text: outcome.message };
  log({ event: "tool", id, tool: s.tool, ok: done.ok, text: done.text });
  send({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "tu-" + id, content: done.text, is_error: !done.ok }] } });
};
const run = async () => {
  send({ type: "system", subtype: "init", session_id: "fake-session" });
  if (scenario.mode === "hang") { request("hang-1", "Write", { file_path: "never.txt", content: "" }); return; }
  if (scenario.mode === "exit-pending") {
    request("exit-1", "Write", { file_path: "never.txt", content: "" });
    setTimeout(() => process.exit(3), 100);
    return;
  }
  if (scenario.mode === "concurrent") await Promise.all(scenario.steps.map(step));
  else for (const [i, s] of scenario.steps.entries()) await step(s, i);
  send({ type: "assistant", message: { id: "final", content: [{ type: "text", text: scenario.final }] } });
  send({ type: "result", subtype: "success", is_error: false, result: scenario.final, session_id: "fake-session", permission_denials: [] });
};
onLine((message) => {
  if (message.type === "user" && !started) {
    started = true;
    log({ event: "prompt", content: message.message.content });
    void run();
  } else if (message.type === "control_response") {
    log({ event: "response", response: message.response });
    const resolve = waiting.get(message.response.request_id);
    if (resolve) { waiting.delete(message.response.request_id); resolve(message.response.response); }
  }
});
"#;

/// The reference's per-test folders: a root whose name contains spaces, and a workspace two
/// levels below it whose names contain spaces too.
struct Bridge {
    _root: tempfile::TempDir,
    root: String,
    workspace: String,
}

impl Bridge {
    fn new() -> Bridge {
        let root = tempfile::Builder::new()
            .prefix("ubume claude bridge ")
            .tempdir()
            .unwrap();
        let path = root.path().canonicalize().unwrap().display().to_string();
        let workspace = format!("{path}/23-Ubume Minecraft tester/2-Claude");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(format!("{path}/home")).unwrap();
        Bridge {
            _root: root,
            root: path,
            workspace,
        }
    }

    /// The machine as the run sees it: an isolated home, and the real search path so that
    /// Node can run the fake tool.
    fn runtime(&self) -> AnthropicRuntime {
        let mut env = Env::new(Platform::current());
        env.set("HOME", &format!("{}/home", self.root));
        env.set("PATH", &std::env::var("PATH").unwrap_or_default());
        let host = Host::new(
            Platform::current(),
            env,
            &format!("{}/home", self.root),
            &self.workspace,
        );
        let mut options = AnthropicRuntimeOptions::new(host);
        options.clock = Some(Arc::new(ManualClock::new(0.0)));
        options.discovery_paths = ClaudeDiscoveryPaths {
            metadata_paths: Some(Vec::new()),
            managed_settings_path: Some(format!("{}/managed-settings.json", self.root)),
        };
        AnthropicRuntime::new(options)
    }

    /// The reference's `claudeRequest(overrides)`.
    fn request(&self, overrides: Value) -> ProviderChatRequest {
        let mut runtime = ubume_json::to_value(&resolve_runtime_config(
            &default_runtime_config(),
            Platform::current(),
        ))
        .unwrap();
        runtime["mode"] = json!("auto-edit");
        let mut request = json!({
            "prompt": "Build the Minecraft clone",
            "workspaceRoot": self.workspace,
            "runtime": runtime,
            "route": { "providerId": "anthropic", "modelId": "haiku", "backendKind": "claude-code-auth" },
            "approvalSurface": "interactive",
        });
        for (key, value) in overrides.as_object().unwrap() {
            if value.is_null() {
                request.as_object_mut().unwrap().shift_remove(key);
            } else if key == "mode" {
                request["runtime"]["mode"] = value.clone();
            } else {
                request[key.as_str()] = value.clone();
            }
        }
        serde_json::from_value(request).unwrap()
    }
}

type Decide = dyn Fn(&ToolApprovalRequest, &CancelToken) -> ToolApprovalDecision + Send + Sync;

/// What a run reported, as the reference's `RunOutcome` collects it.
#[derive(Default)]
struct Outcome {
    response: Option<String>,
    error: Option<String>,
    tools: Vec<RunToolActivity>,
    progress: Vec<String>,
    sessions: Vec<NativeSessionReference>,
    asked: Vec<ToolApprovalRequest>,
    withdrawn: Vec<CancelToken>,
}

struct Handlers {
    outcome: Mutex<Outcome>,
    decide: Box<Decide>,
    stopped: Mutex<Option<Latch>>,
    ended: Latch,
}

impl RunHandlers for Handlers {
    fn event(&self, event: ProviderEvent) {
        let mut outcome = self.outcome.lock().unwrap();
        match event {
            ProviderEvent::Response(text) => {
                outcome.response = Some(text);
                self.ended.set();
            }
            ProviderEvent::Error { message, .. } => {
                outcome.error = Some(message);
                self.ended.set();
            }
            ProviderEvent::RunControl(control) => {
                *self.stopped.lock().unwrap() = Some(control.stopped);
            }
            ProviderEvent::Progress(update) => outcome.progress.push(update.text),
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
            outcome.asked.push(request.clone());
            outcome.withdrawn.push(withdrawn.clone());
        }
        ToolApprovalResult::Decision((self.decide)(&request, withdrawn))
    }
}

/// Runs the fake tool with `scenario`, answering every approval with `decide`, until the run
/// reports its outcome (or `on_start` cancels it) and has released everything it held.
fn run_fake(
    bridge: &Bridge,
    scenario: Value,
    decide: impl Fn(&ToolApprovalRequest, &CancelToken) -> ToolApprovalDecision + Send + Sync + 'static,
    request: ProviderChatRequest,
    on_start: impl FnOnce(CancelToken),
) -> (FakeExecutable, Outcome) {
    let fake = FakeExecutable::new(
        "claude",
        &format!("{FAKE_STDIO_READER}\n{FAKE_CLAUDE}"),
        &scenario,
    );
    let handlers = Arc::new(Handlers {
        outcome: Mutex::new(Outcome::default()),
        decide: Box::new(decide),
        stopped: Mutex::new(None),
        ended: Latch::new(),
    });
    let cancel = bridge.runtime().run_claude_code_with_runner(
        request,
        Arc::clone(&handlers) as SharedRunHandlers,
        None,
        Some(fake.path().display().to_string()),
    );
    let cancelled = Latch::new();
    let noticed = cancelled.clone();
    cancel.on_cancel(move || noticed.set());
    on_start(cancel);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !handlers.ended.is_set() && !cancelled.is_set() {
        assert!(
            std::time::Instant::now() < deadline,
            "the run reported no outcome"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let stopped = handlers.stopped.lock().unwrap().clone();
    if let Some(stopped) = stopped {
        assert!(
            stopped.wait_timeout(Duration::from_secs(10)),
            "the run never released what it held"
        );
    }
    let outcome = std::mem::take(&mut *handlers.outcome.lock().unwrap());
    (fake, outcome)
}

fn logged(fake: &FakeExecutable, event: &str) -> Vec<Value> {
    fake.read_log()
        .into_iter()
        .filter(|entry| entry["event"] == event)
        .collect()
}

fn argv(fake: &FakeExecutable) -> Vec<String> {
    logged(fake, "argv")[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().to_string())
        .collect()
}

fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == flag)?;
    args.get(index + 1).map(String::as_str)
}

/// Blocks like the reference's never-settling promise: until the prompt is withdrawn.
fn never_answer(withdrawn: &CancelToken) -> ToolApprovalDecision {
    let gone = Latch::new();
    let set = gone.clone();
    withdrawn.on_cancel(move || set.set());
    gone.wait_timeout(Duration::from_secs(20));
    ToolApprovalDecision::Deny
}

fn exists(path: impl AsRef<Path>) -> bool {
    path.as_ref().exists()
}

#[test]
fn the_original_failure_completes_through_ubume_approvals() {
    let bridge = Bridge::new();
    let index = format!("{}/index.html", bridge.workspace);
    let decisions = Mutex::new(vec![
        ToolApprovalDecision::AllowOnce,   // Write index.html
        ToolApprovalDecision::AllowForRun, // mkdir -p src && touch src/main.ts
        // the second identical mkdir is reused without asking
        ToolApprovalDecision::AllowOnce, // build || echo | cat
        ToolApprovalDecision::Deny,      // Write secrets.txt
    ]);
    let (fake, outcome) = run_fake(
        &bridge,
        json!({
            "final": "Game scaffolded.",
            "steps": [
                { "tool": "Read", "input": { "path": "." }, "autoAllowed": true },
                { "tool": "Write", "input": { "file_path": index, "content": "<!doctype html><title>MC</title>" } },
                { "tool": "Bash", "input": { "command": "mkdir -p src && touch src/main.ts && pwd" } },
                { "tool": "Bash", "input": { "command": "mkdir -p src && touch src/main.ts && pwd" } },
                { "tool": "Bash", "input": { "command": "npm run build 2>/dev/null || echo \"build && failed\" | cat" } },
                { "tool": "Write", "input": { "file_path": format!("{}/secrets.txt", bridge.workspace), "content": "x" } },
            ],
        }),
        move |_, _| {
            let mut decisions = decisions.lock().unwrap();
            if decisions.is_empty() {
                ToolApprovalDecision::Deny
            } else {
                decisions.remove(0)
            }
        },
        bridge.request(json!({})),
        |_| {},
    );

    assert_eq!(outcome.error, None);
    assert_eq!(outcome.response.as_deref(), Some("Game scaffolded."));
    assert!(
        std::fs::read_to_string(&index)
            .unwrap()
            .contains("<title>MC</title>")
    );
    assert!(exists(format!("{}/src/main.ts", bridge.workspace)));
    assert!(!exists(format!("{}/secrets.txt", bridge.workspace)));

    // Exactly four prompts: the repeated identical command reused the run-scoped approval.
    let asked: Vec<String> = outcome
        .asked
        .iter()
        .map(|approval| {
            approval
                .command
                .clone()
                .unwrap_or_else(|| approval.paths[0].clone())
        })
        .collect();
    assert_eq!(
        asked,
        [
            "index.html",
            "mkdir -p src && touch src/main.ts && pwd",
            "npm run build 2>/dev/null || echo \"build && failed\" | cat",
            "secrets.txt",
        ]
    );
    assert_eq!(outcome.asked[0].kind, Some(ToolApprovalKind::File));
    assert_eq!(outcome.asked[0].provider.as_deref(), Some("Claude Code"));
    assert_eq!(
        outcome.asked[0].workspace.as_deref(),
        Some(bridge.workspace.as_str())
    );
    assert_eq!(outcome.asked[1].kind, Some(ToolApprovalKind::Command));

    // Real execution in a path with spaces: stdout, stderr and exit status are preserved.
    let tools = logged(&fake, "tool");
    let mkdir: Value = ubume_json::parse(tools[2]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        mkdir,
        json!({ "stdout": format!("{}\n", bridge.workspace), "stderr": "", "status": 0 })
    );
    let pipeline: Value = ubume_json::parse(tools[4]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pipeline["stdout"], "build && failed\n");
    assert_eq!(pipeline["status"], 0);
    assert_eq!(tools[5]["tool"], "Write");
    assert_eq!(tools[5]["ok"], false);

    // The denial reached Claude as a denial and is labeled as the user's choice.
    let denied = outcome
        .tools
        .iter()
        .find(|tool| tool.id == "tu-req-5" && tool.status.id() == "failed")
        .unwrap();
    assert_eq!(
        serde_json::to_value(&denied.summary).unwrap(),
        "Denied by you in Ubume"
    );

    // Protocol shape: prompt on stdin (not argv), host prompts over stdio, mapped mode.
    let args = argv(&fake);
    assert!(args.iter().any(|arg| arg == "--input-format"));
    assert_eq!(after(&args, "--permission-prompt-tool"), Some("stdio"));
    assert_eq!(after(&args, "--permission-mode"), Some("auto"));
    assert!(!args.iter().any(|arg| arg == "--permission-prompts"));
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions")
    );
    assert!(!args.iter().any(|arg| arg == "Build the Minecraft clone"));
    assert_eq!(
        logged(&fake, "prompt")[0]["content"],
        "Build the Minecraft clone"
    );
    assert_eq!(logged(&fake, "stdin-end").len(), 1);
    assert_eq!(outcome.sessions[0].session_id, "fake-session");
    assert!(
        outcome.progress[0].contains("Claude Code permissions: auto"),
        "{}",
        outcome.progress[0]
    );
}

#[test]
fn concurrent_requests_are_answered_in_order_never_overlapping_and_duplicates_once() {
    let bridge = Bridge::new();
    let open = Arc::new(Mutex::new((0usize, 0usize)));
    let counted = Arc::clone(&open);
    let (fake, outcome) = run_fake(
        &bridge,
        json!({
            "mode": "concurrent",
            "final": "done",
            "steps": [
                { "id": "a", "tool": "Write", "input": { "file_path": "a.txt", "content": "a" }, "duplicate": true },
                { "id": "b", "tool": "Write", "input": { "file_path": "b.txt", "content": "b" } },
            ],
        }),
        move |_, _| {
            {
                let mut open = counted.lock().unwrap();
                open.0 += 1;
                open.1 = open.1.max(open.0);
            }
            std::thread::sleep(Duration::from_millis(30));
            counted.lock().unwrap().0 -= 1;
            ToolApprovalDecision::AllowOnce
        },
        bridge.request(json!({})),
        |_| {},
    );
    assert_eq!(outcome.response.as_deref(), Some("done"));
    assert_eq!(open.lock().unwrap().1, 1);
    let paths: Vec<&str> = outcome
        .asked
        .iter()
        .map(|approval| approval.paths[0].as_str())
        .collect();
    assert_eq!(paths, ["a.txt", "b.txt"]);
    let responses: Vec<Value> = logged(&fake, "response")
        .iter()
        .map(|entry| entry["response"]["request_id"].clone())
        .collect();
    assert_eq!(responses, [json!("a"), json!("b")]);
    assert!(exists(format!("{}/a.txt", bridge.workspace)));
    assert!(exists(format!("{}/b.txt", bridge.workspace)));
}

#[test]
fn cancelling_while_an_approval_is_pending_withdraws_it_and_stops_the_provider() {
    let bridge = Bridge::new();
    let run: Arc<Mutex<Option<CancelToken>>> = Arc::new(Mutex::new(None));
    let cancel_run = Arc::clone(&run);
    let (fake, outcome) = run_fake(
        &bridge,
        json!({ "mode": "hang" }),
        move |_, withdrawn| {
            if let Some(run) = cancel_run.lock().unwrap().clone() {
                run.cancel();
            }
            never_answer(withdrawn)
        },
        bridge.request(json!({})),
        |cancel| *run.lock().unwrap() = Some(cancel),
    );
    assert_eq!(outcome.withdrawn.len(), 1);
    assert!(outcome.withdrawn[0].is_cancelled());
    assert_eq!(outcome.response, None);
    assert!(logged(&fake, "response").is_empty());
    assert!(!exists(format!("{}/never.txt", bridge.workspace)));
}

#[test]
fn a_provider_exit_while_an_approval_is_pending_withdraws_the_prompt_and_reports_failure() {
    let bridge = Bridge::new();
    let (_fake, outcome) = run_fake(
        &bridge,
        json!({ "mode": "exit-pending" }),
        |_, withdrawn| never_answer(withdrawn),
        bridge.request(json!({})),
        |_| {},
    );
    assert_eq!(outcome.withdrawn.len(), 1);
    assert!(outcome.withdrawn[0].is_cancelled());
    assert!(outcome.error.is_some());
    assert_eq!(outcome.response, None);
}

#[test]
fn headless_runs_keep_print_mode_with_the_prompt_in_argv_and_never_ask_the_host() {
    let bridge = Bridge::new();
    let args = bridge
        .runtime()
        .build_claude_code_args(&bridge.request(json!({ "approvalSurface": null })))
        .unwrap();
    assert!(!args.iter().any(|arg| arg == "--input-format"));
    assert!(!args.iter().any(|arg| arg == "--permission-prompt-tool"));
    assert_eq!(
        args.last().map(String::as_str),
        Some("Build the Minecraft clone")
    );
    assert_eq!(after(&args, "--permission-mode"), Some("auto"));
}

#[test]
fn plan_intent_and_read_only_mode_reach_claude_as_plan_and_dont_ask() {
    let bridge = Bridge::new();
    let runtime = bridge.runtime();
    let mode = |overrides: Value| {
        let args = runtime
            .build_claude_code_args(&bridge.request(overrides))
            .unwrap();
        after(&args, "--permission-mode").map(str::to_string)
    };
    assert_eq!(
        mode(json!({ "runIntent": "plan" })).as_deref(),
        Some("plan")
    );
    assert_eq!(
        mode(json!({ "mode": "suggest" })).as_deref(),
        Some("dontAsk")
    );
    assert_eq!(
        mode(json!({ "mode": "full-auto" })).as_deref(),
        Some("auto")
    );
}

#[test]
fn a_plan_run_answers_exit_plan_mode_itself_and_claude_stays_in_plan_mode() {
    let bridge = Bridge::new();
    let plan = "# Plan\n\n## Steps\n1. Create index.html\n2. Add the game loop";
    let (fake, outcome) = run_fake(
        &bridge,
        json!({
            "final": "Plan presented.",
            "steps": [
                { "id": "ls", "tool": "Bash", "input": { "command": "ls" } },
                { "id": "exit", "tool": "ExitPlanMode", "input": { "plan": plan } },
            ],
        }),
        |_, _| ToolApprovalDecision::AllowOnce,
        bridge.request(json!({ "runIntent": "plan" })),
        |_| {},
    );
    // Claude's own policy still decides other tools: Bash reached Ubume's overlay.
    let tools: Vec<&str> = outcome
        .asked
        .iter()
        .map(|approval| approval.tool.as_str())
        .collect();
    assert_eq!(tools, ["Bash"]);
    // ExitPlanMode never became a second approval prompt, and was denied to Claude.
    let exit = logged(&fake, "response")
        .into_iter()
        .find(|entry| entry["response"]["request_id"] == "exit")
        .unwrap();
    assert_eq!(exit["response"]["response"]["behavior"], "deny");
    assert!(
        exit["response"]["response"]["message"]
            .as_str()
            .unwrap()
            .contains("Ubume captured this plan")
    );
    // The native plan is what Ubume reviews.
    assert_eq!(outcome.response.as_deref(), Some(plan));
    assert!(
        outcome
            .progress
            .iter()
            .any(|text| text.contains("kept Claude in plan mode"))
    );
    assert_eq!(after(&argv(&fake), "--permission-mode"), Some("plan"));
    // The approved execution can resume the planning session: its hash covers the stored plan.
    let execution = bridge.request(json!({
        "runIntent": "approved-execution",
        "conversationHistory": [
            { "role": "user", "content": "Build the Minecraft clone" },
            { "role": "assistant", "content": plan },
        ],
        "nativeSessions": serde_json::to_value(&outcome.sessions).unwrap(),
    }));
    assert_eq!(
        native_continuation(&execution, ExternalSessionSource::Claude)
            .map(|session| session.session_id),
        Some("fake-session".to_string())
    );
}

#[test]
fn outside_plan_runs_exit_plan_mode_stays_an_ordinary_approval() {
    let bridge = Bridge::new();
    let (_fake, outcome) = run_fake(
        &bridge,
        json!({ "final": "done", "steps": [{ "id": "exit", "tool": "ExitPlanMode", "input": { "plan": "p" } }] }),
        |_, _| ToolApprovalDecision::Deny,
        bridge.request(json!({})),
        |_| {},
    );
    let tools: Vec<&str> = outcome
        .asked
        .iter()
        .map(|approval| approval.tool.as_str())
        .collect();
    assert_eq!(tools, ["ExitPlanMode"]);
    assert_eq!(outcome.response.as_deref(), Some("done"));
}
