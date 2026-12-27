//! Replays the plain-transcript reader against the reference
//! (`parity/core/codex_wire_transcript.ts`): the line classifiers, whole-transcript cleaning,
//! the chunked stdout sanitizer, and the streaming parser fed chunks cut anywhere with its
//! timers driven by a manual clock. Also ports the reference's own tests.

use std::time::Duration;

use serde::Deserialize;
use ubume_core::ManualClock;
use ubume_core::providers::codex_transcript::{
    CodexTranscriptStreamParser, StdoutSanitizer, TranscriptEvent, is_noise_line, is_stderr_noise,
    sanitize_codex_transcript, strip_ansi, strip_non_printable_controls,
};
use ubume_core::session::types::{RunToolActivity, ToolStatus};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    line: String,
    strip_ansi: String,
    strip_controls: String,
    noise: bool,
    stderr_noise: bool,
}

#[derive(Deserialize)]
struct Transcript {
    raw: String,
    clean: String,
}

#[derive(Deserialize)]
struct SanitizerStream {
    chunks: Vec<String>,
    outputs: Vec<String>,
    flush: String,
}

#[derive(Deserialize)]
struct Op {
    op: String,
    text: Option<String>,
    ms: Option<u64>,
}

#[derive(Deserialize)]
struct Recorded {
    op: usize,
    kind: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    start: f64,
    ops: Vec<Op>,
    events: Vec<Recorded>,
    pending_timers: usize,
}

#[derive(Deserialize)]
struct Golden {
    lines: Vec<Line>,
    transcripts: Vec<Transcript>,
    sanitizer: Vec<SanitizerStream>,
    runs: Vec<Run>,
}

fn expected(recorded: &Recorded) -> (usize, TranscriptEvent) {
    let event = match recorded.kind.as_str() {
        "thinking" => TranscriptEvent::ThinkingLine(recorded.value.as_str().unwrap().into()),
        "assistant" => TranscriptEvent::AssistantDelta(recorded.value.as_str().unwrap().into()),
        "tool" => TranscriptEvent::ToolActivity(
            serde_json::from_value::<RunToolActivity>(recorded.value.clone()).unwrap(),
        ),
        other => panic!("unknown kind {other}"),
    };
    (recorded.op, event)
}

#[test]
fn transcript_reading_matches_the_reference() {
    let golden: Golden = load_golden("core", "codex_wire_transcript.json");
    let mut report = Report::default();

    for case in &golden.lines {
        let what = || format!("line {:?}", case.line);
        report.check(what, strip_ansi(&case.line), case.strip_ansi.clone());
        report.check(
            what,
            strip_non_printable_controls(&case.line),
            case.strip_controls.clone(),
        );
        report.check(what, is_noise_line(&case.line), case.noise);
        report.check(what, is_stderr_noise(&case.line), case.stderr_noise);
    }

    for case in &golden.transcripts {
        report.check(
            || format!("transcript {:?}", case.raw),
            sanitize_codex_transcript(&case.raw),
            case.clean.clone(),
        );
    }

    for (index, stream) in golden.sanitizer.iter().enumerate() {
        let mut sanitizer = StdoutSanitizer::new();
        let outputs: Vec<String> = stream
            .chunks
            .iter()
            .map(|chunk| sanitizer.process(chunk))
            .collect();
        report.check(
            || format!("sanitizer {index}: {:?}", stream.chunks),
            (outputs, sanitizer.flush()),
            (stream.outputs.clone(), stream.flush.clone()),
        );
    }

    for (index, run) in golden.runs.iter().enumerate() {
        let clock = ManualClock::new(run.start);
        let mut parser = CodexTranscriptStreamParser::new();
        let mut events = Vec::new();
        for (position, op) in run.ops.iter().enumerate() {
            // No golden knows the row details.
            let mut emit = |mut event| {
                if let TranscriptEvent::ToolActivity(activity) = &mut event {
                    *activity.details = Default::default();
                }
                events.push((position, event));
            };
            match op.op.as_str() {
                "feed" => parser.feed(op.text.as_deref().unwrap(), &clock, &mut emit),
                "advance" => {
                    clock.advance(Duration::from_millis(op.ms.unwrap()));
                    parser.poll(&clock, &mut emit);
                }
                _ => parser.flush(&clock, &mut emit),
            }
        }
        let want: Vec<_> = run.events.iter().map(expected).collect();
        let feeds: Vec<_> = run.ops.iter().map(|op| (&op.op, &op.text, op.ms)).collect();
        report.check(|| format!("run {index}: {feeds:?}"), &events, &want);
        report.check(
            || format!("run {index}: pending timers"),
            usize::from(parser.next_deadline().is_some()),
            run.pending_timers.min(1),
        );
    }

    report.finish("codex transcripts");
}

// ─── The reference's own tests ───────────────────────────────────────────────────────────

struct Recorder {
    thinking: Vec<String>,
    assistant: Vec<String>,
    tools: Vec<RunToolActivity>,
}

impl Recorder {
    fn new() -> Recorder {
        Recorder {
            thinking: Vec::new(),
            assistant: Vec::new(),
            tools: Vec::new(),
        }
    }

    fn take(&mut self) -> impl FnMut(TranscriptEvent) + '_ {
        move |event| match event {
            TranscriptEvent::ThinkingLine(line) => self.thinking.push(line),
            TranscriptEvent::AssistantDelta(chunk) => self.assistant.push(chunk),
            // No golden knows the row details.
            TranscriptEvent::ToolActivity(mut activity) => {
                *activity.details = Default::default();
                self.tools.push(activity);
            }
        }
    }
}

fn feed_all(chunks: &[&str]) -> Recorder {
    let clock = ManualClock::new(0.0);
    let mut parser = CodexTranscriptStreamParser::new();
    let mut recorder = Recorder::new();
    for chunk in chunks {
        parser.feed(chunk, &clock, &mut recorder.take());
    }
    parser.flush(&clock, &mut recorder.take());
    recorder
}

#[test]
fn extracts_the_assistant_reply_from_noisy_codex_transcript_output() {
    let raw = [
        "Reading additional input from stdin...",
        "OpenAI Codex v0.118.0 (research preview)",
        "--------",
        "workdir: C:\\Development\\1-JavaScript\\13-Custom CLI",
        "model: gpt-5.4",
        "provider: openai",
        "approval: never",
        "sandbox: read-only",
        "reasoning effort: xhigh",
        "reasoning summaries: none",
        "session id: 019d4984-90c0-7402-80c9-3d55a8e0373f",
        "--------",
        "user",
        "Hello",
        "codex",
        "Hello. What do you need help with?",
        "tokens used",
        "1,390",
        "Hello. What do you need help with?",
    ]
    .join("\n");
    assert_eq!(
        sanitize_codex_transcript(&raw),
        "Hello. What do you need help with?"
    );
}

#[test]
fn falls_back_to_filtered_plain_output_when_no_labeled_assistant_block_exists() {
    let raw = [
        "\u{1b}[32mOpenAI Codex v0.118.0\u{1b}[0m",
        "--------",
        "workdir: C:\\repo",
        "",
        "First useful line",
        "Second useful line",
    ]
    .join("\n");
    assert_eq!(
        sanitize_codex_transcript(&raw),
        "First useful line\nSecond useful line"
    );
}

#[test]
fn filters_echoed_clarification_policy_prompt_lines_from_finalized_transcripts() {
    let raw = [
        "default to best-effort continuation instead of stopping for clarification.",
        "if a detail is missing but non-critical, make the most reasonable assumption and state it briefly.",
        "if multiple paths are possible, choose one sensible path and continue.",
        "only ask a blocking follow-up question if proceeding would likely use the wrong file, wrong command, destructive behavior, or produce fundamentally incorrect output.",
        "if you are truly blocked on one critical missing fact, end the response with exactly one line in this format: [QUESTION]: <your question>",
        "",
        "Implemented the fix and assumed src/app.tsx was the target entrypoint.",
    ]
    .join("\n");
    assert_eq!(
        sanitize_codex_transcript(&raw),
        "Implemented the fix and assumed src/app.tsx was the target entrypoint."
    );
}

#[test]
fn returns_a_readable_fallback_when_only_noise_is_present() {
    let raw = [
        "Reading additional input from stdin...",
        "OpenAI Codex v0.118.0",
        "--------",
        "model: gpt-5.4",
        "provider: openai",
    ]
    .join("\n");
    assert!(
        sanitize_codex_transcript(&raw)
            .to_lowercase()
            .contains("no assistant response text was detected")
    );
}

#[test]
fn streams_thinking_lines_separately_from_assistant_deltas() {
    let recorder = feed_all(&[&[
        "OpenAI Codex v0.118.0",
        "Checking src/app.tsx",
        "Task:",
        "Refactor the CLI",
        "",
        "assistant",
        "First line",
        "Second line",
    ]
    .join("\n")]);
    assert_eq!(recorder.thinking, ["Checking src/app.tsx"]);
    assert_eq!(recorder.assistant, ["First line", "\nSecond line"]);
}

#[test]
fn emits_fenced_code_blocks_atomically_when_streaming() {
    let recorder = feed_all(&["assistant\n```ts\n", "const value = 1;\n", "```\n"]);
    assert_eq!(recorder.assistant, ["```ts\nconst value = 1;\n```"]);
}

#[test]
fn emits_tool_activity_separately_from_assistant_prose_while_streaming() {
    let recorder = feed_all(&[&[
        "assistant",
        "$ rg --files",
        "src/app.tsx",
        "src/ui/BottomComposer.tsx",
        "",
        "I found the relevant files.",
    ]
    .join("\n")]);
    assert_eq!(recorder.assistant, ["I found the relevant files."]);
    assert_eq!(recorder.tools.len(), 2);
    assert_eq!(recorder.tools[0].command, "rg --files");
    assert_eq!(recorder.tools[0].status, ToolStatus::Running);
    assert_eq!(recorder.tools[1].command, "rg --files");
    assert_eq!(recorder.tools[1].status, ToolStatus::Completed);
    assert_eq!(
        recorder.tools[1].summary.value().map(String::as_str),
        Some("Found 2 files")
    );
}

#[test]
fn removes_tool_execution_stdout_from_the_finalized_assistant_transcript() {
    let raw = [
        "assistant",
        "$ rg --files",
        "src/app.tsx",
        "src/ui/BottomComposer.tsx",
        "",
        "I found the relevant files and updated the composer.",
    ]
    .join("\n");
    assert_eq!(
        sanitize_codex_transcript(&raw),
        "I found the relevant files and updated the composer."
    );
}

#[test]
fn emits_partial_lines_after_timeout_when_no_newline_arrives() {
    let clock = ManualClock::new(0.0);
    let mut parser = CodexTranscriptStreamParser::new();
    let mut recorder = Recorder::new();
    parser.feed("assistant\n", &clock, &mut recorder.take());
    parser.feed("Hello wor", &clock, &mut recorder.take());
    assert!(recorder.assistant.is_empty());
    assert_eq!(parser.next_deadline(), Some(100.0));

    clock.advance(Duration::from_millis(150));
    parser.poll(&clock, &mut recorder.take());
    assert_eq!(recorder.assistant, ["Hello wor"]);

    parser.flush(&clock, &mut recorder.take());
    assert_eq!(recorder.assistant.len(), 1);
}

#[test]
fn does_not_duplicate_content_when_partial_is_followed_by_complete_line() {
    let clock = ManualClock::new(0.0);
    let mut parser = CodexTranscriptStreamParser::new();
    let mut recorder = Recorder::new();
    parser.feed("assistant\n", &clock, &mut recorder.take());
    parser.feed("Start of line", &clock, &mut recorder.take());
    clock.advance(Duration::from_millis(150));
    parser.poll(&clock, &mut recorder.take());
    assert_eq!(recorder.assistant, ["Start of line"]);

    parser.feed(" and the rest\n", &clock, &mut recorder.take());
    assert!(!recorder.assistant.is_empty());
    parser.flush(&clock, &mut recorder.take());
}

#[test]
fn code_fence_with_prose_before_and_after_emits_prose_immediately_and_fence_atomically() {
    let recorder = feed_all(&["assistant\nHere is the code:\n```ts\nconst x = 1;\n```\nDone.\n"]);
    assert_eq!(
        recorder.assistant,
        ["Here is the code:", "\n```ts\nconst x = 1;\n```", "\nDone."]
    );
}

#[test]
fn code_fence_safety_timeout_emits_buffered_content_after_3_seconds() {
    let clock = ManualClock::new(0.0);
    let mut parser = CodexTranscriptStreamParser::new();
    let mut recorder = Recorder::new();
    parser.feed(
        "assistant\n```ts\nconst x = 1;\n",
        &clock,
        &mut recorder.take(),
    );
    assert!(recorder.assistant.is_empty());
    parser.flush(&clock, &mut recorder.take());
    assert_eq!(recorder.assistant, ["```ts\nconst x = 1;"]);

    // And the timer itself, which the reference test leaves to flush.
    let mut parser = CodexTranscriptStreamParser::new();
    let mut recorder = Recorder::new();
    parser.feed(
        "assistant\n```ts\nconst x = 1;\n",
        &clock,
        &mut recorder.take(),
    );
    clock.advance(Duration::from_millis(2999));
    parser.poll(&clock, &mut recorder.take());
    assert!(recorder.assistant.is_empty());
    clock.advance(Duration::from_millis(1));
    parser.poll(&clock, &mut recorder.take());
    assert_eq!(recorder.assistant, ["```ts\nconst x = 1;"]);
}

#[test]
fn auto_promotes_long_prose_lines_from_preamble_to_assistant_section() {
    let recorder = feed_all(&[
        "I have analyzed the codebase and here is a comprehensive summary of all the changes that need to be made to fix this issue.",
    ]);
    assert!(recorder.thinking.is_empty());
    assert_eq!(recorder.assistant.len(), 1);
    assert!(recorder.assistant[0].contains("analyzed the codebase"));
}

#[test]
fn does_not_auto_promote_short_status_lines_from_preamble() {
    let recorder = feed_all(&["Checking src/app.tsx\n"]);
    assert_eq!(recorder.thinking.len(), 1);
    assert!(recorder.assistant.is_empty());
}

#[test]
fn strips_control_characters_from_streamed_and_finalized_assistant_text() {
    let recorder = feed_all(&["assistant\nHello\u{7} world\u{1}\n"]);
    assert_eq!(recorder.assistant, ["Hello world"]);
    assert_eq!(strip_non_printable_controls("A\u{0}B\u{1f}C"), "ABC");
    assert_eq!(sanitize_codex_transcript("assistant\nDone\u{7}\n"), "Done");
}
