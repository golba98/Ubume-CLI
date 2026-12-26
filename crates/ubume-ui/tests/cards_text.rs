//! Replays the text-helper goldens dumped from the reference by `parity/ui/cards_text.ts`:
//! the output pipeline, progress-block bodies, command normalization and labels, visible run
//! activity, thinking coalescing and the cache-key helpers.

use serde::Deserialize;
use serde_json::Value;
use ubume_core::session::types::{RunEvent, RunProgressBlock, RunToolActivity};
use ubume_core::workspace::types::RunFileActivity;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::output_pipeline::{normalize_output, sanitize_output};
use ubume_ui::timeline::measure::caches::{row_cache_key, text_cache_token};
use ubume_ui::timeline::progress_entries::format_progress_block_body_lines;
use ubume_ui::timeline::run_activity_view::{
    ThinkingEvent, coalesce_consecutive_thinking, format_run_activity_stats,
    get_friendly_action_label, get_visible_raw_output_lines, normalize_command,
    select_visible_run_activity, should_show_raw_output_fallback, tool_activity_label,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PipelineCase {
    raw: String,
    sanitized: String,
    normalized: String,
    normalized_sanitized: String,
}

#[derive(Deserialize)]
struct ProgressCase {
    text: String,
    width: usize,
    lines: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandCase {
    command: String,
    normalized: String,
    label: Option<String>,
    raw_label: Option<String>,
}

#[derive(Deserialize)]
struct LabelCase {
    command: String,
    label: Option<String>,
}

#[derive(Deserialize)]
struct ToolLabelCase {
    tool: RunToolActivity,
    command: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCase {
    run: Value,
    visible: Vec<RunFileActivity>,
    hidden_count: usize,
    stats: Option<String>,
    raw_fallback: bool,
    raw_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum StreamEvent {
    #[serde(rename_all = "camelCase")]
    Thinking {
        stream_seq: u64,
        block: RunProgressBlock,
    },
    #[serde(rename_all = "camelCase")]
    Action { stream_seq: u64, tool: Value },
}

impl ThinkingEvent for StreamEvent {
    fn thinking_block(&self) -> Option<&RunProgressBlock> {
        match self {
            StreamEvent::Thinking { block, .. } => Some(block),
            StreamEvent::Action { .. } => None,
        }
    }

    fn with_thinking_block(&self, block: RunProgressBlock) -> StreamEvent {
        match self {
            StreamEvent::Thinking { stream_seq, .. } => StreamEvent::Thinking {
                stream_seq: *stream_seq,
                block,
            },
            other => other.clone(),
        }
    }
}

#[derive(Deserialize)]
struct CoalesceCase {
    events: Vec<StreamEvent>,
    result: Vec<StreamEvent>,
}

#[derive(Deserialize)]
struct TokenCase {
    value: Option<String>,
    token: String,
}

#[derive(Deserialize)]
struct KeyCase {
    parts: Vec<Value>,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    run_runtime: Value,
    pipeline: Vec<PipelineCase>,
    progress: Vec<ProgressCase>,
    normalized: Vec<CommandCase>,
    labels: Vec<LabelCase>,
    tool_labels: Vec<ToolLabelCase>,
    runs: Vec<RunCase>,
    coalesce: Vec<CoalesceCase>,
    tokens: Vec<TokenCase>,
    keys: Vec<KeyCase>,
}

/// A run from the golden with the shared runtime put back.
fn run_event(run: &Value, runtime: &Value) -> RunEvent {
    let mut run = run.clone();
    if let Some(object) = run.as_object_mut() {
        object.insert("runtime".into(), runtime.clone());
    }
    serde_json::from_value(run).expect("run event")
}

#[test]
fn text_helpers_match_the_reference() {
    let golden: Golden = load_golden("ui", "cards_text.json");
    let mut report = Report::default();

    for case in &golden.pipeline {
        report.check(
            || format!("sanitize {:?}", case.raw),
            sanitize_output(&case.raw),
            case.sanitized.clone(),
        );
        report.check(
            || format!("normalize {:?}", case.raw),
            normalize_output(&case.raw),
            case.normalized.clone(),
        );
        report.check(
            || format!("normalize sanitized {:?}", case.raw),
            normalize_output(&case.sanitized),
            case.normalized_sanitized.clone(),
        );
    }

    for case in &golden.progress {
        report.check(
            || format!("progress {:?} at {}", case.text, case.width),
            format_progress_block_body_lines(&case.text, case.width),
            case.lines.clone(),
        );
    }

    for case in &golden.normalized {
        let normalized = normalize_command(&case.command);
        report.check(
            || format!("normalize command {:?}", case.command),
            normalized.as_str(),
            case.normalized.as_str(),
        );
        report.check(
            || format!("label of normalized {:?}", case.command),
            get_friendly_action_label(&normalized),
            case.label.as_deref(),
        );
        report.check(
            || format!("label of raw {:?}", case.command),
            get_friendly_action_label(&case.command),
            case.raw_label.as_deref(),
        );
    }

    for case in &golden.labels {
        report.check(
            || format!("label {:?}", case.command),
            get_friendly_action_label(&case.command),
            case.label.as_deref(),
        );
    }

    for case in &golden.tool_labels {
        report.check(
            || format!("tool label {:?}", case.tool),
            tool_activity_label(&case.tool, &case.command),
            case.label.clone(),
        );
    }

    for case in &golden.runs {
        let run = run_event(&case.run, &golden.run_runtime);
        let visible = select_visible_run_activity(&run);
        report.check(
            || format!("visible activity of {:?}", case.run),
            (visible.visible.to_vec(), visible.hidden_count),
            (case.visible.clone(), case.hidden_count),
        );
        report.check(
            || format!("stats of {:?}", case.run),
            format_run_activity_stats(&run),
            case.stats.clone(),
        );
        report.check(
            || "raw fallback".into(),
            should_show_raw_output_fallback(&run),
            case.raw_fallback,
        );
        report.check(
            || "raw lines".into(),
            get_visible_raw_output_lines(&run),
            case.raw_lines.clone(),
        );
    }

    for case in &golden.coalesce {
        report.check(
            || format!("coalesce {:?}", case.events),
            coalesce_consecutive_thinking(&case.events),
            case.result.clone(),
        );
    }

    for case in &golden.tokens {
        report.check(
            || format!("token {:?}", case.value),
            text_cache_token(case.value.as_deref().unwrap_or("")),
            case.token.clone(),
        );
    }

    for case in &golden.keys {
        report.check(
            || format!("key {:?}", case.parts),
            row_cache_key(&case.parts),
            case.key.clone(),
        );
    }

    report.finish("cards_text");
}

fn thinking(seq: u64, id: &str, text: &str, updated_at: f64, active: bool) -> StreamEvent {
    let block = serde_json::json!({
        "id": id, "text": text, "sequence": 1, "createdAt": 1, "updatedAt": updated_at,
        "status": if active { "active" } else { "completed" },
    });
    StreamEvent::Thinking {
        stream_seq: seq,
        block: serde_json::from_value(block).expect("block"),
    }
}

fn action(seq: u64, id: &str) -> StreamEvent {
    StreamEvent::Action {
        stream_seq: seq,
        tool: serde_json::json!({ "id": id }),
    }
}

fn block_of(event: &StreamEvent) -> &RunProgressBlock {
    event.thinking_block().expect("a thinking event")
}

#[test]
fn merges_a_run_of_consecutive_thinking_events_into_the_first_one() {
    let events = [
        thinking(1, "a", "first thought", 10.0, false),
        thinking(2, "b", "second thought", 20.0, false),
        thinking(3, "c", "third thought", 15.0, false),
    ];
    let result = coalesce_consecutive_thinking(&events);
    assert_eq!(result.len(), 1);
    let StreamEvent::Thinking { stream_seq, block } = &result[0] else {
        panic!("expected a thinking event");
    };
    assert_eq!(*stream_seq, 1);
    assert_eq!(block.id, "a");
    assert_eq!(
        block.text,
        "first thought\n\nsecond thought\n\nthird thought"
    );
    assert_eq!(block.updated_at, 20.0);
    assert_eq!(block.status.id(), "completed");
}

#[test]
fn thoughts_separated_by_an_action_stay_separate_blocks() {
    let events = [
        thinking(1, "a", "before tool", 1.0, false),
        thinking(2, "b", "still before", 2.0, false),
        action(3, "t1"),
        thinking(4, "c", "after tool", 3.0, false),
    ];
    let result = coalesce_consecutive_thinking(&events);
    let kinds: Vec<bool> = result
        .iter()
        .map(|event| event.thinking_block().is_some())
        .collect();
    assert_eq!(kinds, [true, false, true]);
    assert_eq!(block_of(&result[0]).text, "before tool\n\nstill before");
    assert_eq!(block_of(&result[2]).text, "after tool");
}

#[test]
fn takes_the_last_members_status_so_a_live_tail_keeps_streaming_affordances() {
    let events = [
        thinking(1, "a", "done part", 1.0, false),
        thinking(2, "b", "live part", 2.0, true),
    ];
    let result = coalesce_consecutive_thinking(&events);
    assert_eq!(block_of(&result[0]).status.id(), "active");
}

#[test]
fn passes_through_single_thinking_events_and_non_thinking_lists_untouched() {
    let single = [thinking(1, "a", "only", 1.0, false)];
    assert_eq!(coalesce_consecutive_thinking(&single), single);
    let actions = [action(1, "t1"), action(2, "t2")];
    assert_eq!(coalesce_consecutive_thinking(&actions), actions);
    assert!(coalesce_consecutive_thinking::<StreamEvent>(&[]).is_empty());
}

#[test]
fn drops_blank_member_texts_from_the_joined_body() {
    let events = [
        thinking(1, "a", "real thought", 1.0, false),
        thinking(2, "b", "   ", 2.0, false),
        thinking(3, "c", "another", 3.0, false),
    ];
    let result = coalesce_consecutive_thinking(&events);
    assert_eq!(block_of(&result[0]).text, "real thought\n\nanother");
}

#[test]
fn authorization_labels_distinguish_request_consent_execution_denial_and_cancellation() {
    let tool = |authorization: &str, status: &str| -> RunToolActivity {
        serde_json::from_value(serde_json::json!({
            "id": "a", "command": "printf test", "status": status, "startedAt": 0,
            "authorization": authorization,
        }))
        .expect("tool")
    };
    for (authorization, label) in [
        ("requested", "Tool requested"),
        ("pending", "Awaiting permission"),
        ("approved", "Approved; waiting for provider"),
        ("executing", "Executing tool"),
        ("denied", "Permission denied"),
        ("cancelled", "Cancelled"),
    ] {
        assert!(
            tool_activity_label(&tool(authorization, "running"), "printf test").contains(label)
        );
    }
    assert!(
        !tool_activity_label(&tool("approved", "completed"), "printf test").contains("waiting")
    );
}

#[test]
fn normalize_command_strips_powershell_cmd_and_bash_wrappers() {
    let cases = [
        (
            r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command 'Get-ChildItem -Force | Select-Object Name,Mode,Length'"#,
            "Get-ChildItem -Force | Select-Object Name,Mode,Length",
        ),
        (
            r#""C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -Command "Get-Content package.json""#,
            "Get-Content package.json",
        ),
        ("pwsh.exe -Command 'git status'", "git status"),
        (r#"pwsh -Command "npm install""#, "npm install"),
        ("powershell.exe -Command 'dir'", "dir"),
        (
            r#"powershell -Command "Get-Content readme.md""#,
            "Get-Content readme.md",
        ),
        (r#"cmd.exe /c "dir /b""#, "dir /b"),
        (r#"cmd /C "npm test""#, "npm test"),
        ("bash -lc 'bun install'", "bun install"),
        (r#"bash -lc "git diff""#, "git diff"),
        ("git status", "git status"),
        ("bun test", "bun test"),
        ("python -m pytest", "python -m pytest"),
        ("tsc --noEmit", "tsc --noEmit"),
        (
            r"pwsh.exe -Command 'Get-Content C:\Users\Example\Project\README.md'",
            "Get-Content README.md",
        ),
        (
            "Get-Content C:/Users/Example/Project/src/App.tsx",
            "Get-Content src/App.tsx",
        ),
        ("pwsh.exe -command 'ls'", "ls"),
        ("pwsh.exe -COMMAND 'ls'", "ls"),
        (
            r#"pwsh.exe -Command 'Get-ChildItem | Where-Object { $_.Name -match \"requirements\" }'"#,
            r#"Get-ChildItem | Where-Object { $_.Name -match "requirements" }"#,
        ),
        (r#"grep -r \"TODO\" ./src"#, r#"grep -r "TODO" ./src"#),
        (
            r#"cmd.exe /c "grep \"error\" log.txt""#,
            r#"grep "error" log.txt"#,
        ),
        ("filesystem:read_file", "filesystem:read_file"),
        ("github:create_issue", "github:create_issue"),
        (
            "web search: TypeScript union types",
            "web search: TypeScript union types",
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(normalize_command(raw), expected, "{raw}");
    }
}

#[test]
fn friendly_action_labels_name_common_commands() {
    let cases = [
        (
            "Get-ChildItem -Force | Select-Object Name,Mode,Length",
            Some("List files"),
        ),
        ("Get-ChildItem", Some("List files")),
        ("dir /b", Some("List files")),
        ("ls -la", Some("List files")),
        ("rg --files", Some("List files")),
        ("Get-Content package.json", Some("Read file")),
        ("cat src/index.ts", Some("Read file")),
        ("git status", Some("Check git status")),
        ("git status --short", Some("Check git status")),
        ("git diff", Some("Inspect changes")),
        ("git diff HEAD~1", Some("Inspect changes")),
        ("bun install", Some("Install dependencies")),
        ("npm install", Some("Install dependencies")),
        ("npm install --save-dev", Some("Install dependencies")),
        ("bun test", Some("Run tests")),
        ("npm test", Some("Run tests")),
        ("tsc --noEmit", Some("Run typecheck")),
        ("bun run typecheck", Some("Run typecheck")),
        ("python -m pytest", None),
        ("echo hello", None),
        ("node scripts/build.js", None),
        ("filesystem:read_file", None),
        ("github:list_issues", None),
        ("web search: TypeScript generics tutorial", None),
    ];
    for (command, expected) in cases {
        assert_eq!(get_friendly_action_label(command), expected, "{command}");
    }
}

/// A run event like the reference tests build: running, with `activity` and its summary.
fn make_run(status: &str, activity: Value, touched_file_count: Option<u64>) -> RunEvent {
    let golden: Value = load_golden("ui", "cards_text.json");
    let entries: Vec<RunFileActivity> = serde_json::from_value(activity.clone()).expect("activity");
    let distinct: std::collections::HashSet<&str> =
        entries.iter().map(|entry| entry.path.as_str()).collect();
    let summary = ubume_core::workspace::workspace_activity::summarize_run_activity(&entries);
    let mut run = serde_json::json!({
        "id": 1, "type": "run", "createdAt": 1, "startedAt": 1, "durationMs": null,
        "backendId": "codex-subprocess", "backendLabel": "Codex CLI",
        "prompt": "Build something", "progressEntries": [], "status": status,
        "summary": "Running", "truncatedOutput": false, "toolActivities": [],
        "activity": activity,
        "touchedFileCount": touched_file_count.unwrap_or(distinct.len() as u64),
        "errorMessage": null, "turnId": 1,
    });
    if let (Some(object), Some(summary)) = (run.as_object_mut(), summary) {
        object.insert(
            "activitySummary".into(),
            serde_json::to_value(summary).expect("summary"),
        );
    }
    run_event(&run, &golden["runRuntime"])
}

#[test]
fn does_not_surface_raw_output_fallback_while_a_run_is_active() {
    let run = make_run(
        "running",
        serde_json::json!([{ "path": "src/app.tsx", "operation": "modified", "detectedAt": 1 }]),
        None,
    );
    assert!(!should_show_raw_output_fallback(&run));
    assert!(get_visible_raw_output_lines(&run).is_empty());
}

#[test]
fn keeps_raw_output_hidden_even_when_no_structured_activity_exists_yet() {
    let run = make_run("running", serde_json::json!([]), None);
    assert!(!should_show_raw_output_fallback(&run));
    assert!(get_visible_raw_output_lines(&run).is_empty());
}

#[test]
fn keeps_only_the_compact_recent_activity_for_completed_runs() {
    let activity: Vec<Value> = (0..6)
        .map(|index| {
            serde_json::json!({
                "path": format!("src/file-{index}.ts"), "operation": "modified", "detectedAt": index,
            })
        })
        .collect();
    let run = make_run("completed", Value::Array(activity), None);
    let selected = select_visible_run_activity(&run);
    assert_eq!(selected.visible.len(), 4);
    assert_eq!(selected.hidden_count, 2);
    assert_eq!(selected.visible[0].path, "src/file-2.ts");
}

#[test]
fn formats_touched_file_stats_for_the_run_card_header() {
    let run = make_run(
        "running",
        serde_json::json!([
            { "path": "README.md", "operation": "created", "detectedAt": 1 },
            { "path": "src/app.tsx", "operation": "modified", "detectedAt": 2 },
            { "path": "old.txt", "operation": "deleted", "detectedAt": 3 },
        ]),
        Some(3),
    );
    assert_eq!(
        format_run_activity_stats(&run).as_deref(),
        Some("3 files touched  +1  ~1  -1")
    );
}
