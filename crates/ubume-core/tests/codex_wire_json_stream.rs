//! Replays the Codex JSON event parser against the reference
//! (`parity/core/codex_wire_json_stream.ts`): every report in order, each line's result and
//! the final state. Also feeds the same streams as bytes cut at arbitrary positions through a
//! line splitter, to show the result does not depend on where the output was cut, and ports
//! the reference's own tests.

use std::sync::Mutex;
use std::time::Instant;

use serde::Deserialize;
use ubume_core::Clock;
use ubume_core::providers::codex_json_stream::{
    CodexJsonEvent, CodexJsonStreamParser, is_file_change_row,
};
use ubume_core::providers::types::{BackendProgressUpdate, ProviderEvent};
use ubume_core::session::types::{RunProgressSource, RunToolActivity, ToolStatus};
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

/// `Date.now` as the parity script replaces it: each call moves the time forward.
struct TickingClock {
    now: Mutex<f64>,
    tick: f64,
}

impl TickingClock {
    fn new(start: f64, tick: f64) -> TickingClock {
        TickingClock {
            now: Mutex::new(start),
            tick,
        }
    }
}

impl Clock for TickingClock {
    fn now_ms(&self) -> f64 {
        let mut now = self.now.lock().unwrap();
        *now += self.tick;
        *now
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Deserialize, Debug, PartialEq)]
struct LineResult {
    parsed: Option<bool>,
    threw: Option<String>,
}

#[derive(Deserialize)]
struct Recorded {
    line: usize,
    kind: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stream {
    start: f64,
    lines: Vec<String>,
    results: Vec<LineResult>,
    events: Vec<Recorded>,
    final_response: String,
    failure_message: Option<String>,
    structured: bool,
}

#[derive(Deserialize)]
struct Golden {
    tick: f64,
    streams: Vec<Stream>,
}

fn load() -> Golden {
    // Read through `ubume_json`, which drops lone surrogate escapes as the parser does.
    let path = golden_dir("core").join("codex_wire_json_stream.json");
    let text = std::fs::read_to_string(&path).unwrap();
    ubume_json::from_str(&text).unwrap()
}

fn expected(recorded: &Recorded) -> (usize, CodexJsonEvent) {
    let text = || recorded.value.as_str().unwrap().to_string();
    let event = match recorded.kind.as_str() {
        "threadStarted" => CodexJsonEvent::ThreadStarted(text()),
        "assistantDelta" => CodexJsonEvent::AssistantDelta(text()),
        "finalAnswerObserved" => CodexJsonEvent::FinalAnswerObserved(text()),
        "progress" => CodexJsonEvent::Progress(
            serde_json::from_value::<BackendProgressUpdate>(recorded.value.clone()).unwrap(),
        ),
        "toolActivity" => CodexJsonEvent::ToolActivity(
            serde_json::from_value::<RunToolActivity>(recorded.value.clone()).unwrap(),
        ),
        other => panic!("unknown kind {other}"),
    };
    (recorded.line, event)
}

struct Outcome {
    results: Vec<LineResult>,
    events: Vec<(usize, CodexJsonEvent)>,
    final_response: String,
    failure_message: Option<String>,
    structured: bool,
}

fn run(lines: &[String], clock: &TickingClock) -> Outcome {
    let mut parser = CodexJsonStreamParser::new();
    let mut events = Vec::new();
    let mut results = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let before = *clock.now.lock().unwrap();
        let mut file_change = false;
        let result = parser.feed_line(line, clock, &mut |event| match event {
            // The reference has no rows for file changes and knows no row details.
            CodexJsonEvent::ToolActivity(activity) if is_file_change_row(&activity) => {
                file_change = true;
            }
            CodexJsonEvent::ToolActivity(mut activity) => {
                *activity.details = Default::default();
                events.push((index, CodexJsonEvent::ToolActivity(activity)));
            }
            event => events.push((index, event)),
        });
        // So it never read the time for one.
        if file_change {
            *clock.now.lock().unwrap() = before;
        }
        results.push(match result {
            Ok(parsed) => LineResult {
                parsed: Some(parsed),
                threw: None,
            },
            Err(message) => LineResult {
                parsed: None,
                threw: Some(message),
            },
        });
    }
    Outcome {
        results,
        events,
        final_response: parser.final_response().to_string(),
        failure_message: parser.failure_message().map(str::to_string),
        structured: parser.has_structured_events(),
    }
}

fn compare(report: &mut Report, label: &str, stream: &Stream, got: Outcome) {
    report.check(
        || format!("{label}: results for {:?}", stream.lines),
        &got.results,
        &stream.results,
    );
    let want: Vec<_> = stream.events.iter().map(expected).collect();
    report.check(
        || format!("{label}: events for {:?}", stream.lines),
        &got.events,
        &want,
    );
    report.check(
        || format!("{label}: final state for {:?}", stream.lines),
        (&got.final_response, &got.failure_message, got.structured),
        (
            &stream.final_response,
            &stream.failure_message,
            stream.structured,
        ),
    );
}

#[test]
fn event_streams_match_the_reference() {
    let golden = load();
    let mut report = Report::default();
    for (index, stream) in golden.streams.iter().enumerate() {
        let clock = TickingClock::new(stream.start, golden.tick);
        let got = run(&stream.lines, &clock);
        compare(&mut report, &format!("stream {index}"), stream, got);
    }
    report.finish("codex JSON event streams");
}

/// Splits bytes into lines the way a reader of the tool's output must: bytes are held until a
/// line feed arrives, so a character cut between two reads is whole again in its line.
fn lines_from_chunks(chunks: &[&[u8]]) -> Vec<String> {
    let mut pending: Vec<u8> = Vec::new();
    let mut lines = Vec::new();
    for chunk in chunks {
        pending.extend_from_slice(chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            lines.push(String::from_utf8(line[..line.len() - 1].to_vec()).unwrap());
        }
    }
    lines.push(String::from_utf8(pending).unwrap());
    lines
}

#[test]
fn the_result_does_not_depend_on_where_the_output_is_cut() {
    let golden = load();
    let mut report = Report::default();
    let mut seed: u64 = 0x2026_1208;
    let mut next = |bound: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) as usize) % bound.max(1)
    };
    for (index, stream) in golden.streams.iter().enumerate() {
        let bytes = stream.lines.join("\n").into_bytes();
        let mut cuts: Vec<usize> = (0..next(12)).map(|_| next(bytes.len() + 1)).collect();
        cuts.sort_unstable();
        let mut chunks: Vec<&[u8]> = Vec::new();
        let mut from = 0;
        for cut in cuts {
            chunks.push(&bytes[from..cut]);
            from = cut;
        }
        chunks.push(&bytes[from..]);
        let lines = lines_from_chunks(&chunks);
        report.check(|| format!("stream {index}: lines"), &lines, &stream.lines);
        let clock = TickingClock::new(stream.start, golden.tick);
        let got = run(&lines, &clock);
        compare(&mut report, &format!("chunked stream {index}"), stream, got);
    }
    report.finish("codex JSON event streams cut anywhere");
}

#[test]
fn provider_events_carry_everything_but_the_thread_id() {
    assert!(
        CodexJsonEvent::ThreadStarted("t".into())
            .into_provider_event()
            .is_none()
    );
    assert!(matches!(
        CodexJsonEvent::AssistantDelta("a".into()).into_provider_event(),
        Some(ProviderEvent::AssistantDelta(text)) if text == "a"
    ));
    assert!(matches!(
        CodexJsonEvent::FinalAnswerObserved("f".into()).into_provider_event(),
        Some(ProviderEvent::FinalAnswerObserved(text)) if text == "f"
    ));
}

// ─── The reference's own tests ───────────────────────────────────────────────────────────

fn feed(parser: &mut CodexJsonStreamParser, value: Value) -> (bool, Vec<CodexJsonEvent>) {
    let clock = TickingClock::new(0.0, 1.0);
    let mut events = Vec::new();
    let parsed = parser
        .feed_line(&ubume_json::stringify(&value), &clock, &mut |event| {
            events.push(event)
        })
        .unwrap();
    (parsed, events)
}

fn progress(id: &str, source: RunProgressSource, text: &str) -> CodexJsonEvent {
    CodexJsonEvent::Progress(BackendProgressUpdate {
        id: id.into(),
        source,
        text: text.into(),
    })
}

#[test]
fn streams_incremental_agent_message_growth_as_assistant_deltas() {
    let mut parser = CodexJsonStreamParser::new();
    let mut all = Vec::new();
    for value in [
        ubume_json::json!({"type": "item.started", "item": {"id": "msg-1", "type": "agent_message", "text": "Hello"}}),
        ubume_json::json!({"type": "item.updated", "item": {"id": "msg-1", "type": "agent_message", "text": "Hello world"}}),
        ubume_json::json!({"type": "item.completed", "item": {"id": "msg-1", "type": "agent_message", "text": "Hello world!"}}),
        ubume_json::json!({"type": "turn.completed"}),
    ] {
        let (parsed, events) = feed(&mut parser, value);
        assert!(parsed);
        all.extend(events);
    }
    assert_eq!(
        all,
        vec![
            CodexJsonEvent::AssistantDelta("Hello".into()),
            CodexJsonEvent::AssistantDelta(" world".into()),
            CodexJsonEvent::AssistantDelta("!".into()),
            CodexJsonEvent::FinalAnswerObserved("Hello world!".into()),
        ]
    );
    assert_eq!(parser.final_response(), "Hello world!");
}

#[test]
fn surfaces_command_execution_lifecycle_as_tool_activity() {
    let mut parser = CodexJsonStreamParser::new();
    let mut tools = Vec::new();
    for value in [
        ubume_json::json!({"type": "item.started", "item": {"id": "cmd-1", "type": "command_execution", "command": "rg --files", "status": "in_progress", "aggregated_output": ""}}),
        ubume_json::json!({"type": "item.completed", "item": {"id": "cmd-1", "type": "command_execution", "command": "rg --files", "status": "completed", "aggregated_output": "src/app.tsx\nsrc/ui/Timeline.tsx\n", "exit_code": 0}}),
    ] {
        for event in feed(&mut parser, value).1 {
            if let CodexJsonEvent::ToolActivity(activity) = event {
                tools.push(activity);
            }
        }
    }
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].status, ToolStatus::Running);
    assert_eq!(tools[0].command, "rg --files");
    assert_eq!(tools[1].status, ToolStatus::Completed);
    assert!(tools[1].summary.value().unwrap().contains("src/app.tsx"));
}

#[test]
fn emits_progress_updates_for_todo_list_and_reasoning_items() {
    let mut parser = CodexJsonStreamParser::new();
    let mut all = Vec::new();
    all.extend(feed(&mut parser, ubume_json::json!({"type": "item.updated", "item": {"id": "todo-1", "type": "todo_list", "items": [{"text": "Inspect workspace", "completed": true}, {"text": "Write file", "completed": false}]}})).1);
    all.extend(feed(&mut parser, ubume_json::json!({"type": "item.updated", "item": {"id": "reason-1", "type": "reasoning", "text": "Verifying the generated output\n\nChecking edge cases"}})).1);
    assert_eq!(
        all,
        vec![
            progress("todo-1", RunProgressSource::Todo, "Todo 1/2: Write file"),
            progress(
                "reason-1",
                RunProgressSource::Reasoning,
                "Verifying the generated output\n\nChecking edge cases"
            ),
        ]
    );
}

#[test]
fn reuses_the_same_progress_id_when_a_structured_update_grows() {
    let mut parser = CodexJsonStreamParser::new();
    let mut all = Vec::new();
    all.extend(feed(&mut parser, ubume_json::json!({"type": "item.updated", "item": {"id": "reason-7", "type": "reasoning", "text": "Inspecting the config"}})).1);
    all.extend(feed(&mut parser, ubume_json::json!({"type": "item.updated", "item": {"id": "reason-7", "type": "reasoning", "text": "Inspecting the config\n\nComparing runtime defaults"}})).1);
    assert_eq!(
        all,
        vec![
            progress(
                "reason-7",
                RunProgressSource::Reasoning,
                "Inspecting the config"
            ),
            progress(
                "reason-7",
                RunProgressSource::Reasoning,
                "Inspecting the config\n\nComparing runtime defaults"
            ),
        ]
    );
}

#[test]
fn captures_turn_failures_from_structured_events() {
    let mut parser = CodexJsonStreamParser::new();
    feed(
        &mut parser,
        ubume_json::json!({"type": "turn.failed", "error": {"message": "Permission denied"}}),
    );
    assert_eq!(parser.failure_message(), Some("Permission denied"));
}

#[test]
fn returns_false_for_non_json_lines_so_callers_can_fall_back_to_transcript_parsing() {
    let mut parser = CodexJsonStreamParser::new();
    let clock = TickingClock::new(0.0, 1.0);
    assert_eq!(
        parser.feed_line("assistant", &clock, &mut |_| {}),
        Ok(false)
    );
    assert!(!parser.has_structured_events());
}

#[test]
fn nonfatal_error_items_do_not_fail_a_complete_structured_plan() {
    let mut parser = CodexJsonStreamParser::new();
    let plan = "<proposed_plan>\n1. Inspect.\n2. Fix and test.\n</proposed_plan>";
    let mut all = Vec::new();
    for value in [
        ubume_json::json!({"type": "item.completed", "item": {"id": "warning", "type": "error", "message": "Nonfatal warning"}}),
        ubume_json::json!({"type": "item.completed", "item": {"id": "plan", "type": "agent_message", "text": plan}}),
        ubume_json::json!({"type": "turn.completed"}),
    ] {
        all.extend(feed(&mut parser, value).1);
    }
    assert_eq!(parser.failure_message(), None);
    assert_eq!(parser.final_response(), plan);
    let progress_events: Vec<_> = all
        .iter()
        .filter(|event| matches!(event, CodexJsonEvent::Progress(_)))
        .cloned()
        .collect();
    assert_eq!(
        progress_events,
        vec![progress(
            "warning",
            RunProgressSource::Stderr,
            "Nonfatal warning"
        )]
    );
    let finals: Vec<_> = all
        .iter()
        .filter(|event| matches!(event, CodexJsonEvent::FinalAnswerObserved(_)))
        .cloned()
        .collect();
    assert_eq!(
        finals,
        vec![CodexJsonEvent::FinalAnswerObserved(plan.into())]
    );
}

#[test]
fn codex_error_and_turn_failed_remain_fatal_even_when_plan_text_was_streamed() {
    for kind in ["error", "turn.failed"] {
        let mut parser = CodexJsonStreamParser::new();
        feed(
            &mut parser,
            ubume_json::json!({"type": "item.completed", "item": {"id": "plan", "type": "agent_message", "text": "A plan"}}),
        );
        feed(
            &mut parser,
            ubume_json::json!({"type": kind, "message": "Fatal", "error": {"message": "Fatal"}}),
        );
        assert_eq!(parser.failure_message(), Some("Fatal"), "{kind}");
    }
}

#[test]
fn values_of_the_wrong_type_are_shown_as_javascript_strings() {
    let mut parser = CodexJsonStreamParser::new();
    let (_, events) = feed(
        &mut parser,
        ubume_json::json!({"type": "item.completed", "item": {"id": 7, "type": "command_execution", "command": ["a", "b"], "status": "completed", "exit_code": 2}}),
    );
    let CodexJsonEvent::ToolActivity(activity) = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(activity.id, "7");
    assert_eq!(activity.command, "a,b");
    assert_eq!(
        activity.summary.value().map(String::as_str),
        Some("Exit code 2")
    );
}

#[test]
fn a_lone_surrogate_is_dropped_before_trimming() {
    // The reference keeps the unpaired half, so `trim` stops at it and the space after it
    // stays: " low first" behind an invisible character. The port cannot hold the half
    // (DIVERGENCES.md, entry 4) and the space is then trimmed.
    let mut parser = CodexJsonStreamParser::new();
    let clock = TickingClock::new(0.0, 1.0);
    let mut events = Vec::new();
    let line = r#"{"type":"item.completed","item":{"id":"s2","type":"reasoning","text":"\udc00 low first"}}"#;
    parser
        .feed_line(line, &clock, &mut |event| events.push(event))
        .unwrap();
    assert_eq!(
        events,
        vec![progress("s2", RunProgressSource::Reasoning, "low first")]
    );
}
