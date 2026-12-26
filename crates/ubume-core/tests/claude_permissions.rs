//! Claude Code's permission integration against the reference: goldens from
//! `parity/core/claude_permissions.ts` (permission modes, control messages, approval prompts,
//! denial labels and response lines) and the reference's own tests
//! (`claudePermissions.test.ts`). Prompts run on the approval queue's threads, so bridge tests
//! wait for the state they expect instead of yielding to an event loop.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::claude_code_discovery::{
    claude_help_supports_host_approvals, parse_claude_permission_modes_from_help,
};
use ubume_core::provider_runtime::claude_permissions::{
    CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE, CLAUDE_PLAN_CAPTURED_MESSAGE, CLAUDE_USER_DENIED_MESSAGE,
    ClaudeApprovalBridge, ClaudeApprovalBridgeOptions, ClaudeCanUseToolRequest,
    ClaudeControlMessage, ClaudePermissionMode, classify_claude_tool_denial,
    claude_control_response, is_outside_workspace, parse_claude_control_message,
    resolve_claude_permission_mode, to_tool_approval_request,
};
use ubume_core::provider_runtime::types::RunIntent;
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, SharedRunHandlers, ToolApprovalDecision, ToolApprovalKind,
    ToolApprovalRequest, ToolApprovalResult, ToolApprovalSelection,
};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden};

fn host() -> Host {
    Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/home/user",
        "/",
    )
}

fn object(value: Value) -> Object {
    value.as_object().cloned().expect("an object")
}

/// The reference's shape of a parsed control message.
fn message_json(message: &ClaudeControlMessage) -> Value {
    match message {
        ClaudeControlMessage::Cancel { request_id } => {
            json!({"kind": "cancel", "requestId": request_id})
        }
        ClaudeControlMessage::OtherRequest {
            request_id,
            subtype,
        } => json!({"kind": "other-request", "requestId": request_id, "subtype": subtype}),
        ClaudeControlMessage::CanUseTool(request) => {
            json!({"kind": "can-use-tool", "request": request_json(request)})
        }
    }
}

fn request_json(request: &ClaudeCanUseToolRequest) -> Value {
    let mut record = Object::new();
    record.insert("requestId".into(), json!(request.request_id));
    record.insert("toolName".into(), json!(request.tool_name));
    record.insert("input".into(), Value::Object(request.input.clone()));
    if let Some(id) = &request.tool_use_id {
        record.insert("toolUseId".into(), json!(id));
    }
    if let Some(reason) = &request.decision_reason {
        record.insert("decisionReason".into(), json!(reason));
    }
    if let Some(path) = &request.blocked_path {
        record.insert("blockedPath".into(), json!(path));
    }
    Value::Object(record)
}

fn request_from_json(value: &Value) -> ClaudeCanUseToolRequest {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    ClaudeCanUseToolRequest {
        request_id: text("requestId").unwrap_or_default(),
        tool_name: text("toolName").unwrap_or_default(),
        input: object(value["input"].clone()),
        tool_use_id: text("toolUseId"),
        decision_reason: text("decisionReason"),
        blocked_path: text("blockedPath"),
    }
}

#[derive(Deserialize)]
struct ModeCase {
    mode: String,
    intent: Option<RunIntent>,
    supported: Option<Vec<String>>,
    result: ModeResult,
}

#[derive(Deserialize)]
struct ModeResult {
    mode: String,
    requested: String,
}

/// The same layout the parity script makes: a workspace whose name has spaces, a folder
/// outside it and a symbolic link that escapes it.
fn workspace_layout(root: &Path) -> (String, String) {
    let workspace = root.join("project").join("2 Claude workspace");
    let outside = root.join("project").join("outside");
    std::fs::create_dir_all(workspace.join("src").join("game")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, workspace.join("escape")).unwrap();
    (
        workspace.display().to_string(),
        outside.display().to_string(),
    )
}

#[cfg(unix)]
#[test]
fn permissions_match_the_reference_goldens() {
    let golden: Value = load_golden("core", "claude_permissions.json");
    let mut report = Report::default();

    report.check(
        || "user denied message".into(),
        CLAUDE_USER_DENIED_MESSAGE,
        golden["constants"]["denied"].as_str().unwrap(),
    );
    report.check(
        || "plan captured message".into(),
        CLAUDE_PLAN_CAPTURED_MESSAGE,
        golden["constants"]["plan"].as_str().unwrap(),
    );
    report.check(
        || "unavailable message".into(),
        CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE,
        golden["constants"]["unavailable"].as_str().unwrap(),
    );

    let modes: Vec<ModeCase> = serde_json::from_value(golden["modes"].clone()).unwrap();
    for (index, case) in modes.iter().enumerate() {
        let result =
            resolve_claude_permission_mode(&case.mode, case.intent, case.supported.as_deref());
        report.check(
            || format!("mode {index} {:?} {:?}", case.mode, case.supported),
            (result.mode.id(), result.requested.id()),
            (case.result.mode.as_str(), case.result.requested.as_str()),
        );
    }

    for (index, case) in golden["control"].as_array().unwrap().iter().enumerate() {
        let record = object(case["record"].clone());
        let got = parse_claude_control_message(&record)
            .as_ref()
            .map_or(Value::Null, message_json);
        report.check(
            || format!("control {index}: {record:?}"),
            got,
            case["message"].clone(),
        );
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().display().to_string();
    let (workspace, _) = workspace_layout(Path::new(&root));
    let fill = |value: &Value| -> Value {
        ubume_json::parse(&ubume_json::stringify(value).replace("<root>", &root)).unwrap()
    };
    let mask = |value: Value| -> Value {
        ubume_json::parse(&ubume_json::stringify(&value).replace(&root, "<root>")).unwrap()
    };
    let host = host();
    for (index, case) in golden["requests"].as_array().unwrap().iter().enumerate() {
        let request = request_from_json(&fill(&case["request"]));
        let (approval, error) = match to_tool_approval_request(&request, &workspace, &host) {
            Ok(approval) => (mask(serde_json::to_value(&approval).unwrap()), Value::Null),
            Err(error) => (Value::Null, Value::String(error)),
        };
        report.check(
            || format!("request {index} approval: {:?}", case["request"]),
            approval,
            case["approval"].clone(),
        );
        report.check(
            || format!("request {index} error"),
            error,
            case["error"].clone(),
        );
    }

    for (index, case) in golden["denials"].as_array().unwrap().iter().enumerate() {
        let output = case["output"].as_str().unwrap();
        report.check(
            || format!("denial {index}: {output:?}"),
            classify_claude_tool_denial(output).map(str::to_string),
            case["label"].as_str().map(str::to_string),
        );
    }

    for case in golden["responses"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        report.check(
            || format!("response {id:?}"),
            claude_control_response(id, object(case["response"].clone())),
            case["line"].as_str().unwrap().to_string(),
        );
    }
    report.finish("claude_permissions");
}

// ── The reference's tests ────────────────────────────────────────────────────────────────

const HELP: &str = r#"  --permission-mode <mode>              Permission mode to use for the session
                                        (choices: "acceptEdits", "auto",
                                        "bypassPermissions", "manual",
                                        "dontAsk", "plan")
  --permission-prompts <target>         Who answers permission prompts with
                                        --print: "host" (the SDK host or
                                        --permission-prompt-tool) or "none"
  --input-format <format>               Input format (only works with --print):
  -p, --print                           Print response and exit"#;

fn can_use(tool_name: &str, input: Value) -> ClaudeCanUseToolRequest {
    ClaudeCanUseToolRequest {
        request_id: "req-1".into(),
        tool_name: tool_name.into(),
        input: object(input),
        tool_use_id: None,
        decision_reason: None,
        blocked_path: None,
    }
}

fn control_record(request_id: &str, tool_name: &str, input: Value) -> Object {
    object(json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "input": input,
            "tool_use_id": format!("tu-{request_id}"),
        },
    }))
}

fn mode(mode: &str, intent: Option<RunIntent>) -> ClaudePermissionMode {
    resolve_claude_permission_mode(mode, intent, None).mode
}

#[test]
fn app_modes_map_to_claude_native_permission_modes_and_never_to_bypass() {
    use ClaudePermissionMode::{Auto, Default, DontAsk, Plan};
    assert_eq!(mode("suggest", Some(RunIntent::Normal)), DontAsk);
    assert_eq!(mode("auto-edit", Some(RunIntent::Normal)), Auto);
    assert_eq!(mode("auto-edit", Some(RunIntent::ApprovedExecution)), Auto);
    assert_eq!(mode("full-auto", Some(RunIntent::Normal)), Auto);
    assert_eq!(mode("full-auto", Some(RunIntent::Plan)), Plan);
    assert_eq!(mode("auto-edit", Some(RunIntent::Plan)), Plan);
    assert_eq!(mode("unknown", None), Default);
    for name in ["suggest", "auto-edit", "full-auto", "anything"] {
        for intent in [
            RunIntent::Normal,
            RunIntent::Plan,
            RunIntent::ApprovedExecution,
        ] {
            assert_ne!(mode(name, Some(intent)).id(), "bypassPermissions");
        }
    }
}

#[test]
fn an_older_cli_without_the_requested_mode_falls_back_without_broadening() {
    let supported = |list: &[&str]| {
        list.iter()
            .map(|item| (*item).to_string())
            .collect::<Vec<_>>()
    };
    let result = resolve_claude_permission_mode(
        "full-auto",
        Some(RunIntent::Normal),
        Some(&supported(&["default", "plan"])),
    );
    assert_eq!(
        (result.mode.id(), result.requested.id()),
        ("default", "auto")
    );
    let result = resolve_claude_permission_mode(
        "auto-edit",
        Some(RunIntent::Normal),
        Some(&supported(&["acceptEdits", "default", "plan"])),
    );
    assert_eq!(
        (result.mode.id(), result.requested.id()),
        ("acceptEdits", "auto")
    );
    assert_eq!(mode("auto-edit", Some(RunIntent::Normal)).id(), "auto");
}

#[test]
fn claude_2_1_choices_without_default_fall_back_to_manual() {
    let choices: Vec<String> = [
        "acceptEdits",
        "auto",
        "bypassPermissions",
        "manual",
        "dontAsk",
        "plan",
    ]
    .iter()
    .map(|item| (*item).to_string())
    .collect();
    let resolve =
        |mode: &str, intent| resolve_claude_permission_mode(mode, Some(intent), Some(&choices));
    let unknown = resolve("unknown", RunIntent::Normal);
    assert_eq!(
        (unknown.mode.id(), unknown.requested.id()),
        ("manual", "default")
    );
    assert_eq!(resolve("auto-edit", RunIntent::Normal).mode.id(), "auto");
    assert_eq!(resolve("suggest", RunIntent::Normal).mode.id(), "dontAsk");
    assert_eq!(resolve("full-auto", RunIntent::Plan).mode.id(), "plan");
}

#[test]
fn discovery_parses_the_permission_mode_choices_and_host_approval_support() {
    assert_eq!(
        parse_claude_permission_modes_from_help(HELP),
        Some(
            [
                "acceptEdits",
                "auto",
                "bypassPermissions",
                "manual",
                "dontAsk",
                "plan"
            ]
            .iter()
            .map(|item| (*item).to_string())
            .collect()
        )
    );
    assert!(claude_help_supports_host_approvals(HELP));
    assert!(!claude_help_supports_host_approvals(
        "  -p, --print  Print response"
    ));
    assert_eq!(
        parse_claude_permission_modes_from_help("  -p, --print"),
        None
    );
}

#[test]
fn control_messages_are_recognized_and_ordinary_stream_records_are_not() {
    assert_eq!(
        parse_claude_control_message(&object(json!({"type": "assistant", "message": {}}))),
        None
    );
    assert_eq!(
        parse_claude_control_message(&control_record("r", "Write", json!({"file_path": "a"})))
            .as_ref()
            .map(message_json),
        Some(json!({
            "kind": "can-use-tool",
            "request": {"requestId": "r", "toolName": "Write", "input": {"file_path": "a"}, "toolUseId": "tu-r"}
        }))
    );
    assert_eq!(
        parse_claude_control_message(&object(
            json!({"type": "control_cancel_request", "request_id": "r"})
        )),
        Some(ClaudeControlMessage::Cancel {
            request_id: "r".into()
        })
    );
    assert_eq!(
        parse_claude_control_message(&object(json!({
            "type": "control_request", "request_id": "x", "request": {"subtype": "mcp_message"}
        }))),
        Some(ClaudeControlMessage::OtherRequest {
            request_id: "x".into(),
            subtype: "mcp_message".into()
        })
    );
}

fn temp_workspace() -> (tempfile::TempDir, String, String) {
    let temp = tempfile::Builder::new()
        .prefix("ubume claude perms ")
        .tempdir()
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (workspace, outside) = workspace_layout(&root);
    (temp, workspace, outside)
}

#[test]
fn a_write_into_a_workspace_whose_path_has_spaces_is_a_file_edit() {
    let (_temp, workspace, _) = temp_workspace();
    let host = host();
    let approval = to_tool_approval_request(
        &can_use(
            "Write",
            json!({"file_path": format!("{workspace}/index.html"), "content": "<html>"}),
        ),
        &workspace,
        &host,
    )
    .unwrap();
    assert_eq!(approval.tool, "Write");
    assert_eq!(approval.kind, Some(ToolApprovalKind::File));
    assert_eq!(approval.provider.as_deref(), Some("Claude Code"));
    assert_eq!(approval.workspace.as_deref(), Some(workspace.as_str()));
    assert_eq!(approval.paths, vec!["index.html".to_string()]);
    assert_eq!(approval.allow_for_run, Some(true));
    assert_eq!(approval.outside_workspace, None);
    assert_eq!(approval.command, None);
    let nested = to_tool_approval_request(
        &can_use(
            "Write",
            json!({"file_path": "src/game/world.ts", "content": ""}),
        ),
        &workspace,
        &host,
    )
    .unwrap();
    assert_eq!(nested.paths, vec!["src/game/world.ts".to_string()]);
    let edit = to_tool_approval_request(
        &can_use("Edit", json!({"file_path": "a.ts"})),
        &workspace,
        &host,
    )
    .unwrap();
    assert_eq!(edit.kind, Some(ToolApprovalKind::File));
}

#[cfg(unix)]
#[test]
fn traversal_and_symlinks_that_leave_the_workspace_are_flagged_and_never_cacheable() {
    let (_temp, workspace, outside) = temp_workspace();
    let host = host();
    for file_path in [
        "../outside/x.txt".to_string(),
        format!("{outside}/x.txt"),
        "escape/x.txt".to_string(),
        format!("{workspace}/escape/new/deep.txt"),
    ] {
        let approval = to_tool_approval_request(
            &can_use("Write", json!({"file_path": file_path})),
            &workspace,
            &host,
        )
        .unwrap();
        assert_eq!(approval.outside_workspace, Some(true), "{file_path}");
        assert_eq!(approval.allow_for_run, Some(false), "{file_path}");
    }
    assert!(!is_outside_workspace(
        "./src/../index.html",
        &workspace,
        &host
    ));
    assert!(!is_outside_workspace(
        &format!("{workspace}/not-yet/made.txt"),
        &workspace,
        &host
    ));
}

#[test]
fn compound_and_quoted_shell_commands_are_shown_verbatim() {
    let (_temp, workspace, _) = temp_workspace();
    let host = host();
    for command in [
        format!("cd \"{workspace}\" && pwd"),
        "npm run build || echo failed".to_string(),
        "git status | head -5".to_string(),
        "echo \"a && b || c | d\"".to_string(),
    ] {
        let approval = to_tool_approval_request(
            &can_use("Bash", json!({"command": command, "description": "Run it"})),
            &workspace,
            &host,
        )
        .unwrap();
        assert_eq!(approval.kind, Some(ToolApprovalKind::Command));
        assert_eq!(approval.command.as_deref(), Some(command.as_str()));
        assert_eq!(approval.description.as_deref(), Some("Run it"));
    }
    let signature = |tool: &str, input: Value| {
        to_tool_approval_request(&can_use(tool, input), &workspace, &host)
            .unwrap()
            .signature
    };
    // Signatures are exact: a different command, even only in quoting or one byte, never
    // matches; key order and white space between keys do not matter.
    assert_ne!(
        signature("Bash", json!({"command": "echo a && b"})),
        signature("Bash", json!({"command": "echo \"a && b\""}))
    );
    assert_ne!(
        signature("Bash", json!({"command": "echo a"})),
        signature("Bash", json!({"command": "echo b"}))
    );
    assert_ne!(
        signature("Bash", json!({"command": "echo a"})),
        signature("Bash", json!({"command": "echo  a"}))
    );
    assert_eq!(
        signature("Write", json!({"file_path": "a", "content": "x"})),
        signature("Write", json!({"content": "x", "file_path": "a"}))
    );
    let spaced = object(ubume_json::parse(r#"{ "file_path" : "a" ,  "content":"x" }"#).unwrap());
    assert_eq!(
        to_tool_approval_request(&can_use("Write", Value::Object(spaced)), &workspace, &host)
            .unwrap()
            .signature,
        signature("Write", json!({"file_path": "a", "content": "x"}))
    );
}

#[test]
fn claude_escalation_reason_is_carried_into_the_prompt() {
    let mut request = can_use("Bash", json!({"command": "rm -rf build"}));
    request.decision_reason = Some("Matched ask rule".into());
    let approval = to_tool_approval_request(&request, "/workspace", &host()).unwrap();
    assert_eq!(approval.reason.as_deref(), Some("Matched ask rule"));
}

// ── The approval bridge ──────────────────────────────────────────────────────────────────

/// Waits up to five seconds for `done`.
fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Gives the queue's threads time to act on something that must not happen.
fn settle() {
    std::thread::sleep(Duration::from_millis(50));
}

type Shown = (ToolApprovalRequest, CancelToken, Sender<ToolApprovalResult>);

/// Handlers whose prompt waits until the test answers it.
struct Gate {
    shown: Mutex<Sender<Shown>>,
    open: Mutex<(usize, usize)>,
}

impl RunHandlers for Gate {
    fn event(&self, _event: ProviderEvent) {}

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        {
            let mut open = self.open.lock().unwrap();
            open.0 += 1;
            open.1 = open.1.max(open.0);
        }
        let (reply, answer) = mpsc::channel();
        let _ = self
            .shown
            .lock()
            .unwrap()
            .send((request, withdrawn.clone(), reply));
        let result = answer
            .recv()
            .unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
        self.open.lock().unwrap().0 -= 1;
        result
    }
}

struct Harness {
    bridge: ClaudeApprovalBridge,
    writes: Arc<Mutex<Vec<Value>>>,
    waiting: Arc<Mutex<Vec<bool>>>,
    gate: Option<Arc<Gate>>,
    shown: Option<Receiver<Shown>>,
}

impl Harness {
    fn new(with_handler: bool, workspace: &str) -> Harness {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let waiting = Arc::new(Mutex::new(Vec::new()));
        let (gate, shown) = if with_handler {
            let (sender, receiver) = mpsc::channel();
            (
                Some(Arc::new(Gate {
                    shown: Mutex::new(sender),
                    open: Mutex::new((0, 0)),
                })),
                Some(receiver),
            )
        } else {
            (None, None)
        };
        let written = Arc::clone(&writes);
        let waited = Arc::clone(&waiting);
        let bridge = ClaudeApprovalBridge::new(ClaudeApprovalBridgeOptions {
            workspace_root: workspace.to_string(),
            host: host(),
            handlers: gate
                .as_ref()
                .map(|gate| Arc::clone(gate) as SharedRunHandlers),
            write: Arc::new(move |line: &str| {
                written
                    .lock()
                    .unwrap()
                    .push(ubume_json::parse(line).unwrap()["response"].clone());
                true
            }),
            on_awaiting_user: Some(Box::new(move |value| waited.lock().unwrap().push(value))),
            on_decision: None,
            run_intent: None,
            on_plan_captured: None,
        });
        Harness {
            bridge,
            writes,
            waiting,
            gate,
            shown,
        }
    }

    fn next(&self) -> Shown {
        self.shown
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .expect("a prompt is shown")
    }

    fn writes(&self) -> Vec<Value> {
        self.writes.lock().unwrap().clone()
    }
}

fn decision(decision: ToolApprovalDecision) -> ToolApprovalResult {
    ToolApprovalResult::Decision(decision)
}

#[test]
fn allow_once_answers_with_the_original_input_and_deny_returns_the_denial() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    let input = json!({"file_path": format!("{workspace}/index.html"), "content": "<html>"});
    h.bridge
        .handle(&control_record("a", "Write", input.clone()));
    h.bridge
        .handle(&control_record("b", "Write", input.clone()));
    h.next()
        .2
        .send(decision(ToolApprovalDecision::AllowOnce))
        .unwrap();
    h.next()
        .2
        .send(decision(ToolApprovalDecision::Deny))
        .unwrap();
    wait_until(|| h.writes().len() == 2 && h.waiting.lock().unwrap().len() == 4);
    assert_eq!(
        h.writes(),
        vec![
            json!({"subtype": "success", "request_id": "a", "response": {"behavior": "allow", "updatedInput": input}}),
            json!({"subtype": "success", "request_id": "b", "response": {"behavior": "deny", "message": CLAUDE_USER_DENIED_MESSAGE}}),
        ]
    );
    assert_eq!(*h.waiting.lock().unwrap(), vec![true, false, true, false]);
}

#[test]
fn allow_for_run_reuses_only_the_identical_action() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    let mut asked = Vec::new();
    h.bridge.handle(&control_record(
        "1",
        "Bash",
        json!({"command": "npm run build && npm test"}),
    ));
    let (request, _, reply) = h.next();
    asked.push(request.command.clone().unwrap());
    reply
        .send(decision(ToolApprovalDecision::AllowForRun))
        .unwrap();
    wait_until(|| h.writes().len() == 1);
    // Byte-identical input is reused without asking.
    h.bridge.handle(&control_record(
        "2",
        "Bash",
        json!({"command": "npm run build && npm test"}),
    ));
    wait_until(|| h.writes().len() == 2);
    // One byte, white space or a different key order of different content all ask again.
    for (id, input) in [
        ("3", json!({"command": "npm run build && rm -rf /"})),
        ("4", json!({"command": "npm run build && npm tesT"})),
        ("5", json!({"command": "npm run build  && npm test"})),
        (
            "6",
            json!({"command": "npm run build && npm test", "description": "x"}),
        ),
    ] {
        h.bridge.handle(&control_record(id, "Bash", input));
        let (request, _, reply) = h.next();
        asked.push(request.command.clone().unwrap());
        reply
            .send(decision(ToolApprovalDecision::AllowOnce))
            .unwrap();
        wait_until(|| h.writes().len() == id.parse::<usize>().unwrap());
    }
    assert_eq!(
        asked,
        vec![
            "npm run build && npm test",
            "npm run build && rm -rf /",
            "npm run build && npm tesT",
            "npm run build  && npm test",
            "npm run build && npm test",
        ]
    );
    // Key order alone is the same action.
    let h = Harness::new(true, &workspace);
    h.bridge.handle(&control_record(
        "1",
        "Write",
        json!({"file_path": "a", "content": "x"}),
    ));
    h.next()
        .2
        .send(decision(ToolApprovalDecision::AllowForRun))
        .unwrap();
    wait_until(|| h.writes().len() == 1);
    h.bridge.handle(&control_record(
        "2",
        "Write",
        json!({"content": "x", "file_path": "a"}),
    ));
    wait_until(|| h.writes().len() == 2);
    assert!(
        h.writes()
            .iter()
            .all(|write| write["response"]["behavior"] == "allow")
    );
}

#[cfg(unix)]
#[test]
fn allow_for_run_on_an_outside_workspace_path_is_not_remembered() {
    let (_temp, workspace, outside) = temp_workspace();
    let h = Harness::new(true, &workspace);
    let input = json!({"file_path": format!("{outside}/x.txt"), "content": ""});
    h.bridge
        .handle(&control_record("1", "Write", input.clone()));
    h.next()
        .2
        .send(decision(ToolApprovalDecision::AllowForRun))
        .unwrap();
    wait_until(|| h.writes().len() == 1);
    h.bridge.handle(&control_record("2", "Write", input));
    h.next()
        .2
        .send(decision(ToolApprovalDecision::AllowOnce))
        .unwrap();
    wait_until(|| h.writes().len() == 2);
}

#[test]
fn concurrent_requests_are_asked_one_at_a_time_and_duplicates_are_ignored() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    h.bridge
        .handle(&control_record("1", "Write", json!({"file_path": "a.txt"})));
    h.bridge
        .handle(&control_record("1", "Write", json!({"file_path": "a.txt"})));
    h.bridge.handle(&control_record(
        "2",
        "Bash",
        json!({"command": "ls && pwd"}),
    ));
    let (first, _, reply) = h.next();
    settle();
    assert_eq!(h.bridge.pending(), 2);
    assert!(h.shown.as_ref().unwrap().try_recv().is_err());
    reply
        .send(decision(ToolApprovalDecision::AllowOnce))
        .unwrap();
    let (second, _, reply) = h.next();
    assert_eq!(
        (first.tool.as_str(), second.tool.as_str()),
        ("Write", "Bash")
    );
    reply.send(decision(ToolApprovalDecision::Deny)).unwrap();
    wait_until(|| h.writes().len() == 2);
    let summary: Vec<(String, String)> = h
        .writes()
        .iter()
        .map(|write| {
            (
                write["request_id"].as_str().unwrap().to_string(),
                write["response"]["behavior"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![("1".into(), "allow".into()), ("2".into(), "deny".into())]
    );
    assert_eq!(h.gate.as_ref().unwrap().open.lock().unwrap().1, 1);
    wait_until(|| h.bridge.pending() == 0);
}

#[test]
fn dispose_withdraws_the_visible_prompt_and_writes_nothing() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    h.bridge
        .handle(&control_record("1", "Write", json!({"file_path": "a.txt"})));
    h.bridge
        .handle(&control_record("2", "Write", json!({"file_path": "b.txt"})));
    let (_, withdrawn, _reply) = h.next();
    h.bridge.dispose();
    wait_until(|| withdrawn.is_cancelled());
    settle();
    assert!(h.shown.as_ref().unwrap().try_recv().is_err());
    assert!(h.writes().is_empty());
    assert_eq!(h.bridge.pending(), 0);
    assert_eq!(h.waiting.lock().unwrap().last(), Some(&false));
    // Late records after disposal are swallowed, not answered.
    assert!(
        h.bridge
            .handle(&control_record("3", "Write", json!({"file_path": "c.txt"})))
    );
    settle();
    assert!(h.writes().is_empty());
}

#[test]
fn a_provider_cancel_withdraws_the_matching_request_without_answering() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    h.bridge.handle(&control_record(
        "1",
        "Bash",
        json!({"command": "sleep 100"}),
    ));
    h.bridge.handle(&control_record(
        "2",
        "Bash",
        json!({"command": "echo queued"}),
    ));
    let (first, withdrawn, _first_reply) = h.next();
    h.bridge.handle(&object(
        json!({"type": "control_cancel_request", "request_id": "1"}),
    ));
    wait_until(|| withdrawn.is_cancelled());
    let (second, _, reply) = h.next();
    assert_eq!(
        (first.command.as_deref(), second.command.as_deref()),
        (Some("sleep 100"), Some("echo queued"))
    );
    reply
        .send(decision(ToolApprovalDecision::AllowOnce))
        .unwrap();
    wait_until(|| !h.writes().is_empty());
    settle();
    let ids: Vec<Value> = h
        .writes()
        .iter()
        .map(|write| write["request_id"].clone())
        .collect();
    assert_eq!(ids, vec![json!("2")]);
}

#[test]
fn without_an_approval_handler_every_escalation_is_denied_with_an_accurate_reason() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(false, &workspace);
    h.bridge
        .handle(&control_record("1", "Write", json!({"file_path": "a.txt"})));
    wait_until(|| !h.writes().is_empty());
    assert_eq!(
        h.writes()[0]["response"],
        json!({"behavior": "deny", "message": CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE})
    );
}

#[test]
fn unsupported_control_requests_get_an_error_response() {
    let (_temp, workspace, _) = temp_workspace();
    let h = Harness::new(true, &workspace);
    h.bridge.handle(&object(json!({
        "type": "control_request", "request_id": "m", "request": {"subtype": "mcp_message"}
    })));
    let writes = h.writes();
    assert_eq!(writes[0]["subtype"], "error");
    assert_eq!(writes[0]["request_id"], "m");
    assert_eq!(
        writes[0]["error"],
        "Unsupported control request: mcp_message"
    );
}

#[test]
fn permission_outcomes_are_labeled_apart_from_ordinary_failures() {
    assert_eq!(
        classify_claude_tool_denial(CLAUDE_USER_DENIED_MESSAGE),
        Some("Denied by you in Ubume")
    );
    assert_eq!(
        classify_claude_tool_denial(
            "no approval surface in this session; permission request denied automatically"
        ),
        Some("Denied: no approval prompt available in this run")
    );
    assert_eq!(
        classify_claude_tool_denial(
            "Permission to use Bash with command rm -rf / has been denied."
        ),
        Some("Blocked by Claude's permission policy")
    );
    assert_eq!(
        classify_claude_tool_denial("Exit code 1\nnpm ERR! missing script: build"),
        None
    );
    assert_eq!(
        classify_claude_tool_denial("EACCES: permission denied, open '/etc/passwd'"),
        None
    );
}

/// Handlers that answer every prompt at once with a selection nobody offered.
struct UnknownAnswer;

impl RunHandlers for UnknownAnswer {
    fn event(&self, _event: ProviderEvent) {}

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Selection(ToolApprovalSelection {
            request_id: "someone-else".into(),
            action_id: Some("unknown".into()),
        })
    }
}

#[test]
fn unknown_decisions_and_malformed_shell_requests_cannot_produce_an_allow() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let written = Arc::clone(&writes);
    let bridge = ClaudeApprovalBridge::new(ClaudeApprovalBridgeOptions {
        workspace_root: "/workspace".into(),
        host: host(),
        handlers: Some(Arc::new(UnknownAnswer)),
        write: Arc::new(move |line: &str| {
            written
                .lock()
                .unwrap()
                .push(ubume_json::parse(line).unwrap()["response"]["response"].clone());
            true
        }),
        on_awaiting_user: None,
        on_decision: None,
        run_intent: None,
        on_plan_captured: None,
    });
    for (id, input) in [
        ("unknown", json!({"command": "printf test"})),
        ("malformed", json!({"command": 42})),
    ] {
        bridge.handle(&object(json!({
            "type": "control_request", "request_id": id,
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": input},
        })));
    }
    wait_until(|| writes.lock().unwrap().len() == 2);
    let behaviors: Vec<Value> = writes
        .lock()
        .unwrap()
        .iter()
        .map(|response| response["behavior"].clone())
        .collect();
    assert_eq!(behaviors, vec![json!("deny"), json!("deny")]);
    bridge.dispose();
}

#[test]
fn a_plan_run_keeps_claude_in_plan_mode_and_captures_the_plan() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let plans = Arc::new(Mutex::new(Vec::new()));
    let (written, planned) = (Arc::clone(&writes), Arc::clone(&plans));
    let bridge = ClaudeApprovalBridge::new(ClaudeApprovalBridgeOptions {
        workspace_root: "/workspace".into(),
        host: host(),
        handlers: None,
        write: Arc::new(move |line: &str| {
            written
                .lock()
                .unwrap()
                .push(ubume_json::parse(line).unwrap());
            true
        }),
        on_awaiting_user: None,
        on_decision: None,
        run_intent: Some(RunIntent::Plan),
        on_plan_captured: Some(Box::new(move |plan: &str| {
            planned.lock().unwrap().push(plan.to_string())
        })),
    });
    for (id, plan) in [
        ("1", json!("  1. Do it  ")),
        ("2", json!("   ")),
        ("3", json!(7)),
    ] {
        bridge.handle(&control_record(id, "ExitPlanMode", json!({"plan": plan})));
    }
    assert_eq!(*plans.lock().unwrap(), vec!["  1. Do it  ".to_string()]);
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 3);
    for write in writes.iter() {
        assert_eq!(
            write["response"]["response"],
            json!({"behavior": "deny", "message": CLAUDE_PLAN_CAPTURED_MESSAGE})
        );
    }
}
