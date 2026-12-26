//! What each provider's tool calls fill in for their rows: the kind of action, what it acted
//! on, the exit code and the changed lines.

use std::sync::Arc;

use ubume_core::clock::{Clock, ManualClock};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::antigravity_stream::AntigravityStreamParser;
use ubume_core::provider_runtime::claude_stream::ClaudeToolParser;
use ubume_core::provider_runtime::mistral_vibe::{VibeStreamOptions, VibeStreamParser};
use ubume_core::provider_runtime::vibe_acp::{VibeAcpMode, VibeAcpTurn, VibeAcpTurnOptions};
use ubume_core::providers::codex_json_stream::{
    CodexJsonEvent, CodexJsonStreamParser, is_file_change_row,
};
use ubume_core::providers::codex_transcript::{CodexTranscriptStreamParser, TranscriptEvent};
use ubume_core::providers::types::{ProviderEvent, RecordingHandlers, SharedRunHandlers};
use ubume_core::session::tool_details::{ChangeLineKind, ToolChange, ToolKind};
use ubume_core::session::types::{RunToolActivity, ToolAuthorization, ToolStatus};
use ubume_json::{Value, json};

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(1000.0))
}

fn tools(handlers: &RecordingHandlers) -> Vec<RunToolActivity> {
    handlers
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolActivity(activity) => Some(activity),
            _ => None,
        })
        .collect()
}

fn row(activity: &RunToolActivity) -> (Option<ToolKind>, Option<&str>) {
    (activity.details.kind, activity.details.target.as_deref())
}

/// A change as `kind path +added -removed` and its lines.
fn drawn(change: &ToolChange) -> String {
    let count = |count: Option<u64>| count.map_or("?".into(), |count| count.to_string());
    let mut text = format!(
        "{} {} +{} -{}",
        change.kind,
        change.path,
        count(change.added),
        count(change.removed)
    );
    for line in &change.lines {
        let mark = match line.kind {
            ChangeLineKind::Added => '+',
            ChangeLineKind::Removed => '-',
            ChangeLineKind::Context => ' ',
        };
        let number = line.number.map_or("?".into(), |number| number.to_string());
        text.push_str(&format!("|{number}{mark}{}", line.text));
    }
    text
}

fn changes(activity: &RunToolActivity) -> Vec<String> {
    activity.details.changes.iter().map(drawn).collect()
}

// ─── Claude ──────────────────────────────────────────────────────────────────

/// The reports of one Claude call: the request and, with a result, its end.
fn claude(name: &str, input: Value, result: Option<(bool, &str)>) -> Vec<RunToolActivity> {
    let handlers = RecordingHandlers::new();
    let mut parser = ClaudeToolParser::new(handlers.clone() as SharedRunHandlers, clock());
    parser.handle(&json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t", "name": name, "input": input}
    ]}}));
    if let Some((failed, output)) = result {
        parser.handle(&json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t", "is_error": failed, "content": output}
        ]}}));
    }
    tools(&handlers)
}

#[test]
fn claude_tools_name_their_kind_and_target() {
    use ToolKind::*;
    let cases = [
        ("Bash", json!({"command": "npm test"}), Command, None),
        ("PowerShell", json!({"command": "dir"}), Command, None),
        (
            "Read",
            json!({"file_path": "/w/a.rs"}),
            Read,
            Some("/w/a.rs"),
        ),
        (
            "NotebookRead",
            json!({"notebook_path": "n.ipynb"}),
            Read,
            Some("n.ipynb"),
        ),
        (
            "Write",
            json!({"file_path": "a", "content": ""}),
            Write,
            Some("a"),
        ),
        ("Edit", json!({"file_path": "a"}), Edit, Some("a")),
        ("MultiEdit", json!({"file_path": "a"}), Edit, Some("a")),
        (
            "NotebookEdit",
            json!({"notebook_path": "n"}),
            Edit,
            Some("n"),
        ),
        ("LS", json!({"path": "src"}), List, Some("src")),
        (
            "Glob",
            json!({"pattern": "**/*.rs"}),
            Search,
            Some("**/*.rs"),
        ),
        (
            "Grep",
            json!({"pattern": "fn", "path": "src"}),
            Search,
            Some("fn in src"),
        ),
        (
            "WebFetch",
            json!({"url": "https://a.test"}),
            Fetch,
            Some("https://a.test"),
        ),
        (
            "WebSearch",
            json!({"query": "rust"}),
            WebSearch,
            Some("rust"),
        ),
        (
            "Task",
            json!({"description": "look\nabout"}),
            Agent,
            Some("look about"),
        ),
        ("Agent", json!({"description": "look"}), Agent, Some("look")),
        (
            "AskUserQuestion",
            json!({"questions": [{"question": "Which one?"}]}),
            Question,
            Some("Which one?"),
        ),
        ("TodoWrite", json!({"todos": []}), Tool, Some("TodoWrite")),
        (
            "ExitPlanMode",
            json!({"plan": "p"}),
            Tool,
            Some("ExitPlanMode"),
        ),
        (
            "mcp__github__get_issue",
            json!({"n": 1}),
            Tool,
            Some("github: get_issue"),
        ),
        // Without the argument that matters the row names the tool.
        ("Read", json!({}), Tool, Some("Read")),
        ("Read", json!({"file_path": 7}), Tool, Some("Read")),
        ("Bash", json!({"command": ["ls"]}), Tool, Some("Bash")),
        ("Grep", json!("text"), Tool, Some("Grep")),
    ];
    for (name, input, kind, target) in cases {
        let reports = claude(name, input.clone(), Some((false, "done")));
        for report in &reports {
            assert_eq!(row(report), (Some(kind), target), "{name} {input}");
        }
        assert_eq!(reports.len(), 2);
    }
}

#[test]
fn claude_edits_show_their_lines_only_once_they_succeeded() {
    let input = json!({"file_path": "a.py", "old_string": "a\nb\n", "new_string": "a\nB\n"});
    let reports = claude("Edit", input.clone(), Some((false, "ok")));
    assert!(reports[0].details.changes.is_empty());
    assert_eq!(changes(&reports[1]), ["edit a.py +1 -1|? a|?-b|?+B"]);
    for output in [
        "String to replace not found",
        "The user doesn't want to proceed",
    ] {
        let reports = claude("Edit", input.clone(), Some((true, output)));
        assert!(reports[1].details.changes.is_empty());
    }

    let many = json!({"file_path": "a", "edits": [
        {"old_string": "x", "new_string": ""},
        {"old_string": "y", "new_string": "z\nw"},
        {"old_string": 1, "new_string": "no"},
    ]});
    let reports = claude("MultiEdit", many, Some((false, "ok")));
    assert_eq!(changes(&reports[1]), ["edit a +2 -2|?-x|?-y|?+z|?+w"]);

    let all = json!({"file_path": "a", "old_string": "x", "new_string": "y", "replace_all": true});
    let reports = claude("Edit", all, Some((false, "ok")));
    assert_eq!(changes(&reports[1]), ["edit a +? -?"]);

    // A write may have replaced a file, so nothing is said to have been removed or kept.
    let write = json!({"file_path": "n", "content": "one\ntwo\n"});
    let reports = claude("Write", write, Some((false, "ok")));
    assert_eq!(changes(&reports[1]), ["write n +2 -?|1+one|2+two"]);

    let cell = json!({"notebook_path": "n", "new_source": "x", "edit_mode": "insert"});
    let reports = claude("NotebookEdit", cell, Some((false, "ok")));
    assert_eq!(changes(&reports[1]), ["edit n +1 -0|?+x"]);
    let cell = json!({"notebook_path": "n", "new_source": "x"});
    let reports = claude("NotebookEdit", cell, Some((false, "ok")));
    assert_eq!(changes(&reports[1]), ["edit n +? -?"]);
}

#[test]
fn claude_takes_an_exit_code_from_a_failed_bash_result_and_nowhere_else() {
    let code = |name: &str, failed: bool, output: &str| {
        let reports = claude(name, json!({"command": "x"}), Some((failed, output)));
        reports[1].details.exit_code
    };
    assert_eq!(code("Bash", true, "Exit code 2\nboom"), Some(2));
    assert_eq!(code("Bash", true, "Exit code 127"), Some(127));
    assert_eq!(code("Bash", true, "boom\nExit code 2"), None);
    assert_eq!(code("Bash", true, "Exit code two"), None);
    assert_eq!(code("Bash", true, "Exit code 99999999999999999999"), None);
    assert_eq!(code("Bash", false, "Exit code 2"), None);
    assert_eq!(code("Read", true, "Exit code 2"), None);
}

#[test]
fn claude_inputs_that_are_huge_or_damaged_stay_within_limits() {
    let big = "line\n".repeat(200_000);
    let reports = claude(
        "Edit",
        json!({"file_path": "a", "old_string": big, "new_string": "x"}),
        Some((false, "ok")),
    );
    assert_eq!(changes(&reports[1]), ["edit a +? -?"]);

    let edits: Vec<Value> = (0..10_000)
        .map(|n| json!({"old_string": "a".repeat(100), "new_string": format!("{n}\u{1b}[2J")}))
        .collect();
    let reports = claude(
        "MultiEdit",
        json!({"file_path": "a", "edits": edits}),
        Some((false, "ok")),
    );
    assert_eq!(reports[1].details.changes.len(), 1);
    assert!(reports[1].details.changes[0].lines.len() <= 12);

    let reports = claude("Read", json!({"file_path": "p".repeat(100_000)}), None);
    assert_eq!(reports[0].details.target.as_ref().unwrap().len(), 500);
    let reports = claude("x\u{0}\n".repeat(100_000).as_str(), Value::Null, None);
    assert!(reports[0].details.target.as_ref().unwrap().len() <= 500);
    for input in [
        json!({"file_path": "p".repeat(100_000), "content": "x"}),
        json!({"file_path": "", "content": "x"}),
        json!({"content": "x"}),
        json!({"file_path": "a", "content": null}),
    ] {
        let reports = claude("Write", input, Some((false, "ok")));
        assert!(reports[1].details.changes.is_empty());
    }
}

// ─── Codex ───────────────────────────────────────────────────────────────────

fn codex(items: &[(&str, Value)]) -> Vec<CodexJsonEvent> {
    let mut parser = CodexJsonStreamParser::new();
    let clock = ManualClock::new(1000.0);
    let mut events = Vec::new();
    for (phase, item) in items {
        let line = ubume_json::stringify(&json!({"type": format!("item.{phase}"), "item": item}));
        // An item without its list is an error of its own, which the run reports.
        let _ = parser.feed_line(&line, &clock, &mut |event| events.push(event));
    }
    events
}

fn codex_tools(items: &[(&str, Value)]) -> Vec<RunToolActivity> {
    codex(items)
        .into_iter()
        .filter_map(|event| match event {
            CodexJsonEvent::ToolActivity(activity) => Some(activity),
            _ => None,
        })
        .collect()
}

#[test]
fn codex_items_name_their_kind_target_and_exit_code() {
    let reports = codex_tools(&[
        (
            "started",
            json!({"id": "c", "type": "command_execution", "command": "ls", "status": "in_progress"}),
        ),
        (
            "completed",
            json!({"id": "c", "type": "command_execution", "command": "ls", "status": "failed", "exit_code": 2}),
        ),
        (
            "completed",
            json!({"id": "m", "type": "mcp_tool_call", "server": "docs", "tool": "find", "status": "completed"}),
        ),
        (
            "completed",
            json!({"id": "n", "type": "mcp_tool_call", "status": "completed"}),
        ),
        (
            "started",
            json!({"id": "w", "type": "web_search", "query": ""}),
        ),
        (
            "completed",
            json!({"id": "w", "type": "web_search", "query": "rust async"}),
        ),
        (
            "completed",
            json!({"id": "d", "type": "command_execution", "command": "ls", "status": "completed", "exit_code": "0"}),
        ),
    ]);
    let rows: Vec<_> = reports
        .iter()
        .map(|report| (row(report), report.details.exit_code))
        .collect();
    use ToolKind::*;
    assert_eq!(
        rows,
        [
            ((Some(Command), None), None),
            ((Some(Command), None), Some(2)),
            ((Some(Tool), Some("docs: find")), None),
            ((Some(Tool), Some("MCP tool")), None),
            ((Some(Tool), Some("web search")), None),
            ((Some(WebSearch), Some("rust async")), None),
            ((Some(Command), None), None),
        ]
    );
}

#[test]
fn codex_file_changes_are_rows_and_stay_progress_updates() {
    let item = |status: &str, changes: Value| json!({"id": "f", "type": "file_change", "status": status, "changes": changes});
    let one = json!([{"path": "src/a.rs", "kind": "update"}]);
    let events = codex(&[
        ("started", item("in_progress", one.clone())),
        ("completed", item("completed", one.clone())),
    ]);
    assert!(events.iter().any(|event| matches!(
        event,
        CodexJsonEvent::Progress(update) if update.text == "Updated src/a.rs"
    )));
    let reports = codex_tools(&[
        ("started", item("in_progress", one.clone())),
        ("completed", item("completed", one.clone())),
    ]);
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(is_file_change_row));
    assert_eq!(reports[0].status, ToolStatus::Running);
    assert!(reports[0].details.changes.is_empty());
    assert_eq!(reports[1].status, ToolStatus::Completed);
    assert_eq!(reports[1].id, "f");
    assert_eq!(reports[1].command, "Updated src/a.rs");
    assert_eq!(row(&reports[1]), (Some(ToolKind::Edit), Some("src/a.rs")));
    assert_eq!(changes(&reports[1]), ["edit src/a.rs +? -?"]);

    let failed = codex_tools(&[("completed", item("failed", one))]);
    assert_eq!(failed[0].status, ToolStatus::Failed);
    assert!(failed[0].details.changes.is_empty());

    let several = json!([
        {"path": "n", "kind": "add"},
        {"path": "o", "kind": "delete"},
    ]);
    let reports = codex_tools(&[("completed", item("completed", several))]);
    assert_eq!(reports[0].command, "Applied 2 file changes");
    assert_eq!(row(&reports[0]), (Some(ToolKind::Edit), Some("2 files")));
    assert_eq!(changes(&reports[0]), ["create n +? -?", "delete o +? -?"]);

    let added: Vec<Value> = (0..100)
        .map(|n| json!({"path": format!("{n}"), "kind": "add"}))
        .collect();
    let reports = codex_tools(&[("completed", item("completed", Value::Array(added)))]);
    assert_eq!(
        row(&reports[0]),
        (Some(ToolKind::Create), Some("100 files"))
    );
    assert_eq!(reports[0].details.changes.len(), 20);

    for damaged in [
        json!([]),
        json!("text"),
        json!([1, null, {}]),
        json!([{"path": 7, "kind": "add"}, {"path": ""}]),
        json!({"length": 1, "0": {"path": "x"}}),
        Value::Null,
    ] {
        assert!(codex_tools(&[("completed", item("completed", damaged))]).is_empty());
    }
}

#[test]
fn a_command_that_looks_like_a_file_change_is_not_taken_for_one() {
    let reports = codex_tools(&[(
        "completed",
        json!({"id": "c", "type": "command_execution", "command": "Updated x", "status": "completed"}),
    )]);
    assert!(!is_file_change_row(&reports[0]));
    let reports = claude("Edit", json!({"file_path": "a"}), Some((false, "ok")));
    assert!(!is_file_change_row(&reports[1]));
}

#[test]
fn codex_transcript_tools_are_commands() {
    let clock = ManualClock::new(0.0);
    let mut stream = CodexTranscriptStreamParser::new();
    let mut reports = Vec::new();
    let mut emit = |event| {
        if let TranscriptEvent::ToolActivity(activity) = event {
            reports.push(activity);
        }
    };
    stream.feed("assistant\n$ ls -la\nfile\n\n", &clock, &mut emit);
    assert_eq!(reports.len(), 2);
    for report in reports {
        assert_eq!(row(&report), (Some(ToolKind::Command), None));
        assert_eq!(report.details.exit_code, None);
    }
}

// ─── Antigravity ─────────────────────────────────────────────────────────────

fn antigravity(steps: &[(&str, &str, Value)]) -> Vec<RunToolActivity> {
    let handlers = RecordingHandlers::new();
    let mut parser = AntigravityStreamParser::new(handlers.clone(), clock());
    for (state, name, parameters) in steps {
        let line = ubume_json::stringify(&json!({"event": "step_update", "step_update": {
            "conversation_id": "c", "step_index": 1, "step_type": "tool", "state": state,
            "tool_name": name, "tool_info": {"parameters": parameters, "output": "out"},
        }}));
        parser.push(&format!("{line}\n"));
    }
    tools(&handlers)
}

#[test]
fn antigravity_tools_name_their_kind_and_target() {
    use ToolKind::*;
    let cases = [
        (
            "run_command",
            json!({"CommandLine": "npm test"}),
            Command,
            None,
        ),
        (
            "view_file",
            json!({"AbsolutePath": "/w/a"}),
            Read,
            Some("/w/a"),
        ),
        (
            "view_file_outline",
            json!({"AbsolutePath": "a"}),
            Read,
            Some("a"),
        ),
        (
            "view_code_item",
            json!({"AbsolutePath": "a"}),
            Read,
            Some("a"),
        ),
        (
            "write_to_file",
            json!({"TargetFile": "a"}),
            Write,
            Some("a"),
        ),
        ("write", json!({"path": "a.txt"}), Write, Some("a.txt")),
        (
            "replace_file_content",
            json!({"TargetFile": "a"}),
            Edit,
            Some("a"),
        ),
        (
            "multi_replace_file_content",
            json!({"TargetFile": "a"}),
            Edit,
            Some("a"),
        ),
        ("edit", json!({"AbsolutePath": "a"}), Edit, Some("a")),
        (
            "list_dir",
            json!({"DirectoryPath": "src"}),
            List,
            Some("src"),
        ),
        (
            "grep_search",
            json!({"Query": "fn", "SearchPath": "src"}),
            Search,
            Some("fn in src"),
        ),
        (
            "find_by_name",
            json!({"Pattern": "*.rs"}),
            Search,
            Some("*.rs"),
        ),
        (
            "codebase_search",
            json!({"Query": "where"}),
            Search,
            Some("where"),
        ),
        (
            "read_url_content",
            json!({"Url": "https://a.test"}),
            Fetch,
            Some("https://a.test"),
        ),
        (
            "search_web",
            json!({"query": "rust"}),
            WebSearch,
            Some("rust"),
        ),
        (
            "browser_subagent",
            json!({"Task": "open it"}),
            Agent,
            Some("open it"),
        ),
        (
            "call_mcp_tool",
            json!({"ServerName": "docs", "ToolName": "find"}),
            Tool,
            Some("docs: find"),
        ),
        (
            "command_status",
            json!({"Id": "1"}),
            Tool,
            Some("command_status"),
        ),
        ("view_file", json!({}), Tool, Some("view_file")),
        (
            "view_file",
            json!({"AbsolutePath": {"a": 1}}),
            Tool,
            Some("view_file"),
        ),
        (
            "run_command",
            json!({"CommandLine": 1}),
            Tool,
            Some("run_command"),
        ),
    ];
    for (name, parameters, kind, target) in cases {
        let reports = antigravity(&[("DONE", name, parameters.clone())]);
        assert_eq!(reports.len(), 2);
        for report in &reports {
            assert_eq!(row(report), (Some(kind), target), "{name} {parameters}");
            assert_eq!(report.details.exit_code, None);
            assert!(report.details.changes.is_empty());
        }
    }
}

#[test]
fn antigravity_parameters_that_come_late_still_fill_the_row() {
    let reports = antigravity(&[
        ("ACTIVE", "run_command", json!({})),
        ("DONE", "run_command", json!({"CommandLine": "npm test"})),
    ]);
    // The command keeps its first value, so the line is the target.
    assert_eq!(reports[1].command, "run_command {}");
    assert_eq!(
        row(&reports[1]),
        (Some(ToolKind::Command), Some("npm test"))
    );
    let reports = antigravity(&[
        ("ACTIVE", "view_file", json!({"AbsolutePath": "a"})),
        ("DONE", "view_file", json!({})),
    ]);
    assert_eq!(row(&reports[1]), (Some(ToolKind::Read), Some("a")));
}

// ─── Vibe without the protocol ───────────────────────────────────────────────

fn vibe(lines: &[Value]) -> Vec<RunToolActivity> {
    let handlers = RecordingHandlers::new();
    let mut parser = VibeStreamParser::new(
        handlers.clone() as SharedRunHandlers,
        VibeStreamOptions::default(),
        clock(),
    );
    for line in lines {
        parser.push(&format!("{}\n", ubume_json::stringify(line)));
    }
    tools(&handlers)
}

#[test]
fn vibe_tool_calls_name_their_kind_and_target() {
    use ToolKind::*;
    let cases = [
        (
            "bash",
            r#"{"command":"npm test"}"#,
            Command,
            Some("npm test"),
        ),
        (
            "read_file",
            r#"{"path":"README.md"}"#,
            Read,
            Some("README.md"),
        ),
        ("read", r#"{"file_path":"a"}"#, Read, Some("a")),
        (
            "write_file",
            r#"{"path":"a","content":"x"}"#,
            Write,
            Some("a"),
        ),
        ("write", r#"{"path":"a"}"#, Write, Some("a")),
        ("search_replace", r#"{"file_path":"a"}"#, Edit, Some("a")),
        ("edit", r#"{"file_path":"a"}"#, Edit, Some("a")),
        ("list_dir", r#"{"path":"src"}"#, List, Some("src")),
        ("ls", r#"{"path":"src"}"#, List, Some("src")),
        (
            "grep",
            r#"{"pattern":"fn","path":"src"}"#,
            Search,
            Some("fn in src"),
        ),
        ("glob", r#"{"pattern":"*.rs"}"#, Search, Some("*.rs")),
        (
            "web_fetch",
            r#"{"url":"https://a.test"}"#,
            Fetch,
            Some("https://a.test"),
        ),
        ("web_search", r#"{"query":"rust"}"#, WebSearch, Some("rust")),
        ("task", r#"{"task":"look"}"#, Agent, Some("look")),
        (
            "ask_user_question",
            r#"{"questions":[{"question":"Which?"}]}"#,
            Question,
            Some("Which?"),
        ),
        ("vibe.todo", r#"{"todos":[]}"#, Tool, Some("vibe.todo")),
        ("docs_find", "{}", Tool, Some("docs_find")),
        ("read_file", r#"{"path":"a"#, Tool, Some("read_file")),
        ("bash", "[1]", Tool, Some("bash")),
    ];
    for (name, arguments, kind, target) in cases {
        let reports = vibe(&[
            json!({"role": "assistant", "tool_calls": [
                {"id": "1", "function": {"name": name, "arguments": arguments}}
            ]}),
            json!({"role": "tool", "tool_call_id": "1", "content": "done"}),
        ]);
        assert_eq!(reports.len(), 2);
        for report in &reports {
            assert_eq!(row(report), (Some(kind), target), "{name} {arguments}");
        }
    }
}

#[test]
fn vibe_history_entries_name_their_kind_and_target() {
    use ToolKind::*;
    let cases = [
        (
            json!({"kind": "shell", "command": "npm test"}),
            "t",
            Command,
            None,
        ),
        (
            json!({"kind": "read_file", "input": {"path": "a"}}),
            "Reading a",
            Read,
            Some("a"),
        ),
        (
            json!({"kind": "todo"}),
            "Update todos",
            Tool,
            Some("Update todos"),
        ),
        (json!({"kind": 3}), "Run tool", Tool, Some("Run tool")),
    ];
    for (detail, title, kind, target) in cases {
        let reports = vibe(&[json!({"type": "effect", "id": "e", "title": title,
            "detail": detail, "state": {"status": "completed"}})]);
        assert_eq!(reports.len(), 2);
        for report in &reports {
            assert_eq!(row(report), (Some(kind), target), "{detail}");
        }
    }
}

// ─── Vibe over the protocol ──────────────────────────────────────────────────

/// The reports of one prompt turn in which Vibe sends `updates`.
fn acp(updates: &[Value]) -> Vec<RunToolActivity> {
    let handlers = RecordingHandlers::new();
    let turn = VibeAcpTurn::new(VibeAcpTurnOptions {
        workspace_root: "/ws".into(),
        mode: VibeAcpMode::AcceptEdits,
        fresh_prompt: "p".into(),
        resume_prompt: "p".into(),
        resume_session_id: None,
        handlers: handlers.clone() as SharedRunHandlers,
        approvals: None,
        on_awaiting_user: None,
        write: Arc::new(|_| true),
        on_turn_end: Box::new(|_| {}),
        on_failure: Box::new(|_| {}),
        clock: clock(),
        host: Host::new(Platform::Linux, Env::new(Platform::Linux), "/home/u", "/"),
    });
    let send = |message: Value| {
        turn.push(&format!("{}\n", ubume_json::stringify(&message)));
        turn.run_microtasks();
    };
    let session = json!({"sessionId": "s", "modes": {"currentModeId": "accept-edits"}});
    for (id, result) in [(1, json!({})), (2, session)] {
        send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    for update in updates {
        send(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": "s", "update": update}}));
    }
    tools(&handlers)
}

fn call(kind: &str, extra: Value) -> Value {
    let mut update = json!({"sessionUpdate": "tool_call", "toolCallId": "c",
        "title": "Do it", "kind": kind, "status": "completed"});
    for (key, value) in extra.as_object().unwrap() {
        update[key] = value.clone();
    }
    update
}

#[test]
fn acp_tool_calls_name_their_kind_and_target() {
    use ToolKind::*;
    let cases = [
        (
            "execute",
            json!({"rawInput": {"command": "ls"}}),
            Command,
            None,
        ),
        (
            "read",
            json!({"locations": [{"path": "/ws/a"}]}),
            Read,
            Some("/ws/a"),
        ),
        ("edit", json!({"rawInput": {"path": "a"}}), Edit, Some("a")),
        (
            "delete",
            json!({"rawInput": {"file_path": "a"}}),
            Delete,
            Some("a"),
        ),
        (
            "search",
            json!({"rawInput": {"pattern": "fn", "path": "src"}}),
            Search,
            Some("fn in src"),
        ),
        (
            "fetch",
            json!({"rawInput": {"url": "https://a.test"}}),
            Fetch,
            Some("https://a.test"),
        ),
        (
            "fetch",
            json!({"rawInput": {"query": "rust"}}),
            WebSearch,
            Some("rust"),
        ),
        (
            "other",
            json!({"rawInput": {"command": "ls"}}),
            Command,
            None,
        ),
        ("other", json!({}), Tool, Some("Do it")),
        ("think", json!({"title": "  "}), Tool, Some("Vibe tool")),
        ("read", json!({"rawInput": "text"}), Tool, Some("Do it")),
    ];
    for (kind_name, extra, kind, target) in cases {
        let reports = acp(&[call(kind_name, extra.clone())]);
        assert_eq!(reports.len(), 1);
        assert_eq!(
            row(&reports[0]),
            (Some(kind), target),
            "{kind_name} {extra}"
        );
    }
}

#[test]
fn acp_diffs_become_changes_once_the_call_completed() {
    let diff = |old: Value, new: &str| json!({"type": "diff", "path": "a", "oldText": old, "newText": new});
    let edit = call(
        "edit",
        json!({"status": "pending", "content": [diff(json!("x\n"), "y\n")]}),
    );
    let done =
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed"});
    let reports = acp(&[edit.clone(), done]);
    assert!(reports[0].details.changes.is_empty());
    assert_eq!(changes(&reports[1]), ["edit a +1 -1|?-x|?+y"]);

    let failed =
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "failed"});
    assert!(acp(&[edit, failed])[1].details.changes.is_empty());

    let reports = acp(&[call(
        "edit",
        json!({"content": [diff(Value::Null, "one\n")]}),
    )]);
    assert_eq!(changes(&reports[0]), ["create a +1 -0|1+one"]);
    assert_eq!(reports[0].details.kind, Some(ToolKind::Create));
    assert_eq!(reports[0].output.as_deref(), Some(""));

    for damaged in [
        json!([{"type": "diff"}]),
        json!([{"type": "diff", "path": 1, "newText": "x"}]),
        json!([{"type": "diff", "path": "a", "newText": 1}]),
        json!([{"type": "diff", "path": "a", "oldText": 1, "newText": "x"}]),
        json!([{"type": "diff", "path": "", "newText": "x"}, 7, null]),
        json!("diff"),
    ] {
        let reports = acp(&[call("edit", json!({"content": damaged}))]);
        assert!(reports[0].details.changes.is_empty(), "{damaged}");
    }

    let large = "line\n".repeat(100_000);
    let reports = acp(&[call("edit", json!({"content": [diff(json!(large), "y")]}))]);
    assert_eq!(changes(&reports[0]), ["edit a +? -?"]);
}

#[test]
fn codex_paths_over_the_limit_are_left_out_and_the_command_is_shortened() {
    let long = "é".repeat(5000);
    let item = |changes: Value| json!({"id": "f", "type": "file_change", "status": "completed", "changes": changes});
    let reports = codex_tools(&[("completed", item(json!([{"path": long, "kind": "update"}])))]);
    assert!(reports[0].details.changes.is_empty());
    assert!(reports[0].command.len() <= 4096);
    assert!(reports[0].command.starts_with("Updated é"));
    assert!(is_file_change_row(&reports[0]));

    let mixed = json!([{"path": long, "kind": "add"}, {"path": "a", "kind": "add"}]);
    let reports = codex_tools(&[("completed", item(mixed))]);
    assert_eq!(changes(&reports[0]), ["create a +? -?"]);

    // The progress line stays as the reference has it.
    let events = codex(&[("completed", item(json!([{"path": long, "kind": "update"}])))]);
    assert!(events.iter().any(|event| matches!(
        event,
        CodexJsonEvent::Progress(update) if update.text == format!("Updated {long}")
    )));
}

#[test]
fn a_file_change_row_whose_run_was_stopped_is_still_one() {
    let mut reports = codex_tools(&[(
        "started",
        json!({"id": "f", "type": "file_change", "changes": [{"path": "a", "kind": "update"}]}),
    )]);
    reports[0].authorization = Some(ToolAuthorization::Cancelled);
    assert!(is_file_change_row(&reports[0]));
    reports[0].authorization = Some(ToolAuthorization::Requested);
    assert!(!is_file_change_row(&reports[0]));
}

#[test]
fn a_file_change_without_a_status_is_running_and_keeps_its_start() {
    let mut parser = CodexJsonStreamParser::new();
    let clock = ManualClock::new(1000.0);
    let mut reports = Vec::new();
    for phase in ["started", "completed"] {
        let item =
            json!({"id": "f", "type": "file_change", "changes": [{"path": "a", "kind": "update"}]});
        let line = ubume_json::stringify(&json!({"type": format!("item.{phase}"), "item": item}));
        let _ = parser.feed_line(&line, &clock, &mut |event| {
            if let CodexJsonEvent::ToolActivity(activity) = event {
                reports.push(activity);
            }
        });
        clock.advance(std::time::Duration::from_secs(5));
    }
    assert_eq!(reports[0].status, ToolStatus::Running);
    assert_eq!(reports[1].status, ToolStatus::Completed);
    assert_eq!(
        (reports[0].started_at, reports[1].started_at),
        (1000.0, 1000.0)
    );
    assert_eq!(reports[1].completed_at, ubume_json::Tri::Value(6000.0));
}

#[test]
fn another_providers_row_that_only_looks_similar_is_no_file_change_row() {
    let mut reports = codex_tools(&[(
        "completed",
        json!({"id": "f", "type": "file_change", "changes": [{"path": "x", "kind": "update"}]}),
    )]);
    let row = reports.remove(0);
    assert!(is_file_change_row(&row));
    let with_output = RunToolActivity {
        output: Some("done".to_string()),
        ..row.clone()
    };
    assert!(!is_file_change_row(&with_output));
    let with_authorization = RunToolActivity {
        authorization: Some(ToolAuthorization::Requested),
        ..row
    };
    assert!(!is_file_change_row(&with_authorization));
}
