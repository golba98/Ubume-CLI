//! Reading Claude Code's stream-json output against the reference: goldens from
//! `parity/core/claude_stream.ts` (whole streams in chopped chunks with hostile input, single
//! lines, the tool transcript parser) and the reference's own tests (`claudeStream.test.ts`
//! and the stream cases of `anthropic.test.ts`).

use std::sync::{Arc, Mutex};

use serde::Deserialize;
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::provider_runtime::claude_stream::{
    ClaudeApprovals, ClaudeStreamParser, ClaudeStreamParserOptions, ClaudeToolParser,
    StreamJsonDelta, try_parse_stream_json_delta,
};
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

/// Every number as a double, so JSON integers and doubles compare by value.
fn numbers_as_doubles(value: &Value) -> Value {
    match value {
        Value::Number(number) => number
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_doubles).collect()),
        Value::Object(record) => Value::Object(
            record
                .iter()
                .map(|(key, value)| (key.clone(), numbers_as_doubles(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

type Log = Arc<Mutex<Vec<Value>>>;

/// The activity as the reference reports it: no golden knows the row details.
fn recorded_tool(mut activity: ubume_core::session::types::RunToolActivity) -> Value {
    *activity.details = Default::default();
    serde_json::to_value(&activity).unwrap()
}

/// Records progress, deltas and tool activity in the reference's shape.
struct Recorder {
    log: Log,
}

impl RunHandlers for Recorder {
    fn event(&self, event: ProviderEvent) {
        let entry = match event {
            ProviderEvent::Progress(update) => json!(["progress", {
                "id": update.id, "source": update.source.id(), "text": update.text
            }]),
            ProviderEvent::AssistantDelta(text) => json!(["delta", text]),
            ProviderEvent::ToolActivity(activity) => {
                json!(["tool", recorded_tool(activity)])
            }
            other => json!(["other", format!("{other:?}")]),
        };
        self.log.lock().unwrap().push(entry);
    }

    fn tool_approval(
        &self,
        _request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        ToolApprovalResult::Decision(ubume_core::providers::types::ToolApprovalDecision::Deny)
    }
}

fn recorder() -> (Arc<Recorder>, Log) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    (
        Arc::new(Recorder {
            log: Arc::clone(&log),
        }),
        log,
    )
}

fn clock(now: f64) -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(now))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamCase {
    chunks: Vec<String>,
    approvals: Option<String>,
    host_handled: Option<Vec<String>>,
    with_control: bool,
    flush: bool,
    events: Vec<Value>,
    records: u64,
    error: Option<String>,
    failure: Option<String>,
    session_id: Option<String>,
    productive: bool,
    final_text: String,
}

#[derive(Deserialize)]
struct DeltaCase {
    line: String,
    result: Value,
}

#[derive(Deserialize)]
struct ToolCase {
    lines: Vec<String>,
    events: Vec<Value>,
}

fn options(
    log: &Log,
    approvals: Option<&str>,
    host_handled: Option<Vec<String>>,
    with_control: bool,
) -> ClaudeStreamParserOptions {
    let control_log = Arc::clone(log);
    let result_log = Arc::clone(log);
    ClaudeStreamParserOptions {
        approvals: approvals.and_then(ClaudeApprovals::from_id),
        on_control: with_control.then(|| {
            Box::new(move |record: &ubume_json::Object| {
                control_log.lock().unwrap().push(json!([
                    "control",
                    record.get("type"),
                    record.get("request_id")
                ]));
                record.get("request_id").and_then(Value::as_str) == Some("handled")
            }) as ubume_core::provider_runtime::claude_stream::OnControl
        }),
        on_result: with_control.then(|| {
            Box::new(move || result_log.lock().unwrap().push(json!(["result"])))
                as Box<dyn FnMut() + Send>
        }),
        host_handled_tools: host_handled.unwrap_or_default(),
    }
}

#[test]
fn stream_parsing_matches_the_reference_goldens() {
    let golden: Value = load_golden("core", "claude_stream.json");
    let now = golden["now"].as_f64().unwrap();
    let mut report = Report::default();

    let streams: Vec<StreamCase> = serde_json::from_value(golden["streams"].clone()).unwrap();
    for (index, case) in streams.iter().enumerate() {
        let (handlers, log) = recorder();
        let mut parser = ClaudeStreamParser::new(
            handlers,
            clock(now),
            options(
                &log,
                case.approvals.as_deref(),
                case.host_handled.clone(),
                case.with_control,
            ),
        );
        for chunk in &case.chunks {
            parser.push(chunk);
        }
        if case.flush {
            parser.flush();
        }
        let events: Vec<Value> = log.lock().unwrap().iter().map(numbers_as_doubles).collect();
        let want: Vec<Value> = case.events.iter().map(numbers_as_doubles).collect();
        report.check(|| format!("stream {index} events"), events, want);
        report.check(
            || format!("stream {index} records"),
            parser.records(),
            case.records,
        );
        report.check(
            || format!("stream {index} error"),
            parser.error().map(str::to_string),
            case.error.clone(),
        );
        report.check(
            || format!("stream {index} failure"),
            parser.failure(),
            case.failure.clone(),
        );
        report.check(
            || format!("stream {index} session"),
            parser.session_id().map(str::to_string),
            case.session_id.clone(),
        );
        report.check(
            || format!("stream {index} productive"),
            parser.productive(),
            case.productive,
        );
        report.check(
            || format!("stream {index} final text"),
            parser.final_text(),
            case.final_text.clone(),
        );
    }

    let deltas: Vec<DeltaCase> = serde_json::from_value(golden["deltas"].clone()).unwrap();
    for (index, case) in deltas.iter().enumerate() {
        let got = match try_parse_stream_json_delta(&case.line) {
            StreamJsonDelta::Text(text) => Value::String(text),
            StreamJsonDelta::Nothing => Value::Null,
            StreamJsonDelta::Invalid => Value::Bool(false),
        };
        report.check(
            || format!("delta {index}: {:?}", case.line),
            got,
            case.result.clone(),
        );
    }

    let tools: Vec<ToolCase> = serde_json::from_value(golden["tools"].clone()).unwrap();
    for (index, case) in tools.iter().enumerate() {
        let (handlers, log) = recorder();
        let mut parser = ClaudeToolParser::new(handlers, clock(now));
        for line in &case.lines {
            parser.parse_line(line);
        }
        let events: Vec<Value> = log.lock().unwrap().iter().map(numbers_as_doubles).collect();
        let want: Vec<Value> = case.events.iter().map(numbers_as_doubles).collect();
        report.check(|| format!("tools {index}"), events, want);
    }
    report.finish("claude_stream");
}

// ── The reference's tests ────────────────────────────────────────────────────────────────

fn parse(lines: &[Value], approvals: Option<&str>) -> (ClaudeStreamParser, Log) {
    let (handlers, log) = recorder();
    let mut parser = ClaudeStreamParser::new(
        handlers,
        clock(1_000.0),
        options(&log, approvals, None, false),
    );
    for line in lines {
        parser.push(&format!("{}\n", ubume_json::stringify(line)));
    }
    parser.flush();
    (parser, log)
}

fn progress_texts(log: &Log) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|entry| entry[0] == "progress")
        .map(|entry| entry[1]["text"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_max_tokens_stop_explains_the_continuation() {
    let (_, log) = parse(
        &[
            json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "msg_1"}}}),
            json!({"type": "stream_event", "event": {"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 128000}}}),
        ],
        None,
    );
    let entries = log.lock().unwrap().clone();
    assert_eq!(entries[0][1]["id"], "claude-max-tokens-msg_1");
    assert_eq!(
        entries[0][1]["text"],
        "Claude reached its output limit (128,000 tokens) before finishing this step; Claude Code continues automatically."
    );
}

#[test]
fn api_retries_are_reported_with_status_reason_attempt_and_delay() {
    let (_, log) = parse(
        &[json!({
            "type": "system", "subtype": "api_retry", "attempt": 2, "max_retries": 10,
            "retry_delay_ms": 2000, "error_status": 529, "error": "overloaded"
        })],
        None,
    );
    assert_eq!(
        progress_texts(&log),
        vec![
            "Claude API request failed (HTTP 529): overloaded. Claude Code is retrying (attempt 2 of 10) in 2s."
        ]
    );
}

#[test]
fn withheld_thinking_shows_a_placeholder_that_real_thinking_replaces() {
    let (_, log) = parse(
        &[
            json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "msg_2"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": ""}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Planning"}}}),
        ],
        None,
    );
    let entries = log.lock().unwrap().clone();
    assert_eq!(
        entries.len(),
        2,
        "an empty delta does not blank the placeholder"
    );
    assert_eq!(entries[0][1]["id"], "claude-thinking-msg_2-0");
    assert_eq!(entries[0][1]["source"], "reasoning");
    assert_eq!(
        entries[0][1]["text"],
        "Thinking… (Claude has not shared its reasoning)"
    );
    assert_eq!(entries[1][1]["id"], "claude-thinking-msg_2-0");
    assert_eq!(entries[1][1]["text"], "Planning");
}

#[test]
fn large_tool_input_reports_preparation_progress() {
    let partial = format!(
        "{{\"file_path\":\"/work/site/index.html\",\"content\":\"{}",
        "x".repeat(8 * 1024)
    );
    let (_, log) = parse(
        &[
            json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "msg_3"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "name": "Write"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": partial}}}),
        ],
        None,
    );
    let entries = log.lock().unwrap().clone();
    assert_eq!(entries[0][1]["id"], "claude-tool-input-msg_3-0");
    assert_eq!(entries[0][1]["source"], "stdout");
    assert_eq!(
        entries[0][1]["text"],
        "Claude is preparing Write index.html (8 KB of input so far)…"
    );
}

#[test]
fn host_handled_denials_are_not_reported() {
    let lines = [json!({
        "type": "result", "subtype": "success", "result": "Plan",
        "permission_denials": [{"tool_name": "ExitPlanMode"}]
    })];
    let (handlers, log) = recorder();
    let mut parser = ClaudeStreamParser::new(
        handlers,
        clock(0.0),
        options(
            &log,
            Some("interactive"),
            Some(vec!["ExitPlanMode".into()]),
            false,
        ),
    );
    parser.push(&format!("{}\n", ubume_json::stringify(&lines[0])));
    assert!(progress_texts(&log).is_empty());
    assert_eq!(parser.final_text(), "Plan");
    let (_, log) = parse(&lines, Some("interactive"));
    assert_eq!(
        progress_texts(&log),
        vec![
            "1 tool request was denied (by you or by Claude's permission policy). Review its response before continuing."
        ]
    );
    let (_, log) = parse(
        &[
            json!({"type": "result", "permission_denials": [{"tool_name": "Bash"}, {"tool_name": "Write"}]}),
        ],
        None,
    );
    assert_eq!(
        progress_texts(&log),
        vec![
            "2 tool requests were denied because no approval prompt is available in this run. Review its response before continuing."
        ]
    );
}

#[test]
fn snapshots_after_partial_messages_emit_only_the_missing_text() {
    let (parser, log) = parse(
        &[
            json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}}),
            json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "text", "text": "Hello"}]}}),
            json!({"type": "result", "subtype": "success", "result": "Hello!"}),
        ],
        None,
    );
    let deltas: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|entry| entry[0] == "delta")
        .map(|entry| entry[1].clone())
        .collect();
    assert_eq!(deltas, vec![json!("Hel"), json!("lo")]);
    assert_eq!(parser.final_text(), "Hello!");
    assert_eq!(parser.failure(), None);
}

#[test]
fn a_stream_that_ends_without_a_result_is_a_failure() {
    let (parser, _) = parse(
        &[json!({"type": "system", "subtype": "init", "session_id": "s"})],
        None,
    );
    assert_eq!(
        parser.failure().as_deref(),
        Some("Claude closed before a final result was received.")
    );
    assert_eq!(parser.session_id(), Some("s"));
}

// From `anthropic.test.ts`.

#[test]
fn try_parse_stream_json_delta_follows_the_reference() {
    let assistant =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello!"}]}}"#;
    assert_eq!(
        try_parse_stream_json_delta(assistant),
        StreamJsonDelta::Text("Hello!".into())
    );
    for line in [
        r#"{"type":"system","subtype":"init"}"#,
        r#"{"type":"result","result":"done"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t"}]}}"#,
        r#"{"type":"assistant","message":{"content":[]}}"#,
    ] {
        assert_eq!(
            try_parse_stream_json_delta(line),
            StreamJsonDelta::Nothing,
            "{line}"
        );
    }
    for line in [
        "not json at all",
        "{broken",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hel"#,
    ] {
        assert_eq!(
            try_parse_stream_json_delta(line),
            StreamJsonDelta::Invalid,
            "{line}"
        );
    }
    assert_eq!(
        try_parse_stream_json_delta(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello"},{"type":"text","text":", world"}]}}"#
        ),
        StreamJsonDelta::Text("Hello, world".into())
    );
}

#[test]
fn malformed_stream_json_lines_do_not_crash() {
    for line in ["", "   ", "{", "}", "[", "null", "true", "\u{0}"] {
        let _ = try_parse_stream_json_delta(line);
    }
}

#[test]
fn the_tool_transcript_captures_commands_full_results_and_failures() {
    let (handlers, log) = recorder();
    let mut parser = ClaudeToolParser::new(handlers, clock(5_000.0));
    let long_output = format!("{}\nsecond line", "x".repeat(250));
    parser.parse_line(&ubume_json::stringify(
        &json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "npm test"}},
            {"type": "tool_use", "id": "t2", "name": "Write", "input": {"file_path": "a.txt"}}
        ]}}),
    ));
    parser.parse_line(&ubume_json::stringify(
        &json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": long_output},
            {"type": "tool_result", "tool_use_id": "t2", "is_error": true,
             "content": [{"type": "text", "text": "The user denied this action in Ubume."}]}
        ]}}),
    ));
    let entries = log.lock().unwrap().clone();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0][1]["command"], "npm test");
    assert_eq!(entries[0][1]["status"], "running");
    assert_eq!(entries[0][1]["authorization"], "requested");
    assert_eq!(entries[1][1]["command"], "Write {\"file_path\":\"a.txt\"}");
    assert_eq!(entries[2][1]["status"], "completed");
    assert_eq!(entries[2][1]["output"], long_output);
    assert_eq!(entries[2][1]["summary"], "x".repeat(200));
    assert_eq!(entries[3][1]["status"], "failed");
    assert_eq!(entries[3][1]["summary"], "Denied by you in Ubume");
    assert_eq!(entries[3][1]["completedAt"], 5_000.0);
}
