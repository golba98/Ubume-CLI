//! Replays the pure parts of the command runner against the reference
//! (`parity/core/process_runner.ts`): the user message of a finished run, the display
//! summary, and the bounded output buffer.

use serde::Deserialize;
use ubume_core::process::command_runner::{
    CommandResult, CommandStatus, UserMessageInput, build_user_message, summarize_command_result,
};
use ubume_core::process::output_capture::{OutputCapture, create_output_buffer, omission_marker};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Marker {
    count: u64,
    marker: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageInput {
    executable: String,
    code: Option<String>,
    exit_code: Option<i64>,
    stderr: String,
    signal: Option<String>,
    status: String,
}

#[derive(Deserialize)]
struct Message {
    input: MessageInput,
    output: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SummaryResult {
    status: String,
    exit_code: Option<i64>,
    signal: Option<String>,
    stdout: String,
    stderr: String,
    user_message: String,
}

#[derive(Deserialize)]
struct Summary {
    command: String,
    result: SummaryResult,
    output: String,
}

#[derive(Deserialize)]
struct Step {
    after: usize,
    text: String,
    omitted: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buffer {
    max_chars: Option<f64>,
    chunks: Vec<String>,
    steps: Vec<Step>,
    text: String,
    omitted: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invalid {
    max_chars: String,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Golden {
    markers: Vec<Marker>,
    messages: Vec<Message>,
    summaries: Vec<Summary>,
    buffers: Vec<Buffer>,
    invalid: Vec<Invalid>,
}

fn status(id: &str) -> CommandStatus {
    CommandStatus::from_id(id).unwrap_or_else(|| panic!("unknown status {id}"))
}

#[test]
fn runner_text_matches_the_reference() {
    let golden: Golden = load_golden("core", "process_runner.json");
    let mut report = Report::default();

    for marker in &golden.markers {
        report.check(
            || format!("marker {}", marker.count),
            omission_marker(marker.count),
            marker.marker.clone(),
        );
    }

    for case in &golden.messages {
        let input = &case.input;
        let got = build_user_message(&UserMessageInput {
            executable: &input.executable,
            code: input.code.as_deref(),
            exit_code: input.exit_code,
            stderr: &input.stderr,
            signal: input.signal.as_deref(),
            status: status(&input.status),
        });
        report.check(
            || format!("message {:?} {:?}", input.status, input.stderr),
            got,
            case.output.clone(),
        );
    }

    for case in &golden.summaries {
        let result = CommandResult {
            status: status(&case.result.status),
            exit_code: case.result.exit_code,
            signal: case.result.signal.clone(),
            stdout: case.result.stdout.clone(),
            stderr: case.result.stderr.clone(),
            user_message: case.result.user_message.clone(),
            ..CommandResult::completed()
        };
        report.check(
            || format!("summary {:?} {:?}", case.command, case.result.stdout),
            summarize_command_result(&case.command, &result),
            case.output.clone(),
        );
    }

    for case in &golden.buffers {
        let capture = match case.max_chars {
            Some(max_chars) => OutputCapture::Bounded { max_chars },
            None => OutputCapture::Full,
        };
        let mut buffer = create_output_buffer(capture).expect("a valid budget");
        let mut steps = case.steps.iter().peekable();
        for (index, chunk) in case.chunks.iter().enumerate() {
            buffer.append(chunk);
            while let Some(step) = steps.next_if(|step| step.after == index) {
                report.check(
                    || {
                        format!(
                            "buffer {:?} step {index} of {:?}",
                            case.max_chars, case.chunks
                        )
                    },
                    (buffer.text(), buffer.omitted_chars()),
                    (step.text.clone(), step.omitted),
                );
            }
        }
        report.check(
            || format!("buffer {:?} of {:?}", case.max_chars, case.chunks),
            (buffer.text(), buffer.omitted_chars()),
            (case.text.clone(), case.omitted),
        );
    }

    for case in &golden.invalid {
        let max_chars = match case.max_chars.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            other => other.parse().expect("a number"),
        };
        let got = create_output_buffer(OutputCapture::Bounded { max_chars })
            .err()
            .map(|message| format!("RangeError: {message}"));
        report.check(
            || format!("budget {}", case.max_chars),
            got,
            case.error.clone(),
        );
    }

    report.finish("process_runner");
}
