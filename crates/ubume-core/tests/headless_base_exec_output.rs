//! Replays the output and timing goldens dumped from the reference by
//! `parity/core/headless_base_exec_output.ts`, and ports the reference's own tests
//! (`src/headless/execOutput.test.ts`).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Deserialize;
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::headless::command_result::OutputStream;
use ubume_core::headless::exec_output::{
    format_diagnostic_text, format_runtime_startup_for, format_tool_activity,
    is_process_termination_noise, sanitize_assistant_text, should_suppress_assistant_chunk,
    write_diagnostic,
};
use ubume_core::headless::exec_timing::{HeadlessExecTiming, TimingValue};
use ubume_core::session::types::RunToolActivity;
use ubume_core::{Clock, Millis};
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct TextCase {
    value: String,
    kind: String,
    diagnostic: String,
    assistant: String,
    written: String,
}

#[derive(Deserialize)]
struct ChunkCase {
    chunk: String,
    suppressed: bool,
}

#[derive(Deserialize)]
struct NoiseCase {
    line: String,
    noise: bool,
}

#[derive(Deserialize)]
struct ToolCase {
    activity: String,
    text: String,
}

#[derive(Deserialize)]
struct Provider {
    id: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartupCase {
    runtime: String,
    workspace: String,
    provider: Provider,
    backend_kind: Option<String>,
    text: String,
}

#[derive(Deserialize)]
struct Mark {
    advance: f64,
    phase: String,
    fields: Vec<(String, Value)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimingCase {
    enabled: bool,
    created_at: f64,
    start_time_ms: Option<f64>,
    marks: Vec<Mark>,
    written: String,
    timing_enabled: bool,
}

#[derive(Deserialize)]
struct Golden {
    texts: Vec<TextCase>,
    chunks: Vec<ChunkCase>,
    noise: Vec<NoiseCase>,
    tools: Vec<ToolCase>,
    startups: Vec<StartupCase>,
    timings: Vec<TimingCase>,
}

/// A clock reading exactly what it was set to, fractions included, as the parity script's
/// replaced `Date.now` does.
struct ExactClock(Mutex<Millis>);

impl Clock for ExactClock {
    fn now_ms(&self) -> Millis {
        *self.0.lock().unwrap()
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

fn timing_value(value: &Value) -> TimingValue {
    match value {
        Value::String(text) => TimingValue::Text(text.clone()),
        Value::Bool(flag) => TimingValue::Bool(*flag),
        Value::Null => TimingValue::Null,
        Value::Array(items) => TimingValue::List(
            items
                .iter()
                .map(|item| item.as_str().unwrap().to_string())
                .collect(),
        ),
        Value::Object(tagged) => match &tagged["number"] {
            Value::String(nan) if nan == "NaN" => TimingValue::Number(f64::NAN),
            number => TimingValue::Number(number.as_f64().unwrap()),
        },
        Value::Number(_) => unreachable!("numbers are tagged"),
    }
}

#[test]
fn output_and_timings_match_the_reference() {
    let golden: Golden = load_golden("core", "headless_base_exec_output.json");
    let mut report = Report::default();
    for case in &golden.texts {
        report.check(
            || format!("diagnostic text of {:?}", case.value),
            format_diagnostic_text(&case.value),
            case.diagnostic.clone(),
        );
        report.check(
            || format!("assistant text of {:?}", case.value),
            sanitize_assistant_text(&case.value),
            case.assistant.clone(),
        );
        let (stream, captured) = OutputStream::capture();
        write_diagnostic(&stream, &case.kind, &case.value);
        report.check(
            || format!("diagnostic {:?} {:?}", case.kind, case.value),
            captured.text(),
            case.written.clone(),
        );
    }
    for case in &golden.chunks {
        report.check(
            || format!("suppress {:?}", case.chunk),
            should_suppress_assistant_chunk(&case.chunk),
            case.suppressed,
        );
    }
    for case in &golden.noise {
        report.check(
            || format!("noise {:?}", case.line),
            is_process_termination_noise(&case.line),
            case.noise,
        );
    }
    for case in &golden.tools {
        let activity: RunToolActivity = ubume_json::from_str(&case.activity).unwrap();
        report.check(
            || format!("tool activity {}", case.activity),
            format_tool_activity(&activity),
            case.text.clone(),
        );
    }
    for case in &golden.startups {
        let runtime: ResolvedRuntimeConfig = ubume_json::from_str(&case.runtime).unwrap();
        report.check(
            || format!("startup {} {:?}", case.runtime, case.backend_kind),
            format_runtime_startup_for(
                &runtime,
                &case.workspace,
                &case.provider.label,
                &case.provider.id,
                case.backend_kind.as_deref(),
            ),
            case.text.clone(),
        );
    }
    for (index, case) in golden.timings.iter().enumerate() {
        let clock = Arc::new(ExactClock(Mutex::new(case.created_at)));
        let (stream, captured) = OutputStream::capture();
        let timing =
            HeadlessExecTiming::new(case.enabled, stream, case.start_time_ms, clock.clone());
        let mut now = case.created_at;
        for mark in &case.marks {
            now += mark.advance;
            *clock.0.lock().unwrap() = now;
            let fields: Vec<(&str, TimingValue)> = mark
                .fields
                .iter()
                .map(|(key, value)| (key.as_str(), timing_value(value)))
                .collect();
            timing.mark(&mark.phase, &fields);
        }
        report.check(
            || format!("timing case {index}"),
            (timing.enabled(), captured.text()),
            (case.timing_enabled, case.written.clone()),
        );
    }
    report.finish("headless_base_exec_output");
}

#[test]
fn diagnostics_are_prefixed_sanitised_indented_and_skipped_when_blank() {
    let (stream, captured) = OutputStream::capture();
    write_diagnostic(&stream, "tool", "\x1b[32mline one\r\nline two\x1b[0m");
    write_diagnostic(&stream, "tool", "  \n ");
    assert_eq!(captured.text(), "[ubume exec] tool: line one\n  line two\n");
}

#[test]
fn only_chunks_made_entirely_of_protocol_or_teardown_noise_are_suppressed() {
    let event = r#"{"type":"item.completed","item":{}}"#;
    let kill = "SUCCESS: The process with PID 42 (child process of PID 7) has been terminated.";
    assert!(should_suppress_assistant_chunk(&format!(
        "{event}\n{kill}\n"
    )));
    assert!(!should_suppress_assistant_chunk(&format!(
        "{event}\nreal answer"
    )));
    assert!(!should_suppress_assistant_chunk(r#"{"type":"message"}"#));
    assert!(!should_suppress_assistant_chunk("{not json}"));
    assert!(!should_suppress_assistant_chunk("\n  \n"));
    assert!(is_process_termination_noise(&format!("  {kill}  ")));
}

#[test]
fn tool_activity_shows_its_summary_unless_the_summary_is_teardown_noise() {
    let activity = |summary: Option<&str>| -> RunToolActivity {
        let mut value = ubume_json::json!({
            "id": "1", "command": "ls", "status": "completed", "startedAt": 0,
        });
        if let Some(summary) = summary {
            value["summary"] = Value::String(summary.to_string());
        }
        ubume_json::from_str(&ubume_json::stringify(&value)).unwrap()
    };
    assert_eq!(
        format_tool_activity(&activity(Some(" 3 files "))),
        "completed: ls\n3 files"
    );
    assert_eq!(format_tool_activity(&activity(None)), "completed: ls");
    assert_eq!(
        format_tool_activity(&activity(Some(
            "SUCCESS: The process with PID 1 (x) has been terminated."
        ))),
        "completed: ls"
    );
}
