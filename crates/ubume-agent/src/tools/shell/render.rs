//! How a command's ending is worded for the model. Reference: the `render` and `background`
//! parts of `dsh-tool-bash`; `dsh-tool-pwsh` says the same.

use ubume_core::session::tool_details::output_tail;

use crate::jobs::{JobOutcome, JobStatus};
use crate::sandbox::{SandboxMode, denial_marker, escalation_hint};

/// What was kept of one of a command's outputs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamOutput {
    pub text: String,
    /// Whether the beginning was dropped.
    pub truncated: bool,
    /// The file with the whole output, when there is one.
    pub spill_path: Option<String>,
}

/// A command that ended while its call waited.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunResult {
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub timed_out: bool,
    pub timeout_ms: f64,
    pub stdout: StreamOutput,
    pub stderr: StreamOutput,
    /// The mode that refused the command a file, if one seems to have.
    pub denied: Option<SandboxMode>,
}

/// The notes about a command that did not end by itself.
fn stopped(result: &RunResult) -> Vec<String> {
    let mut notes = Vec::new();
    if result.timed_out {
        let limit = ubume_text::js::number_to_string(result.timeout_ms);
        notes.push(format!("[timed out after {limit}ms]"));
    }
    if let Some(signal) = &result.signal {
        notes.push(format!("[killed by signal: {signal}]"));
    }
    notes
}

/// The last lines a command wrote, and why it was stopped if it was. An exit code is left out:
/// the details have it.
pub(super) fn last_lines(result: &RunResult) -> String {
    let streams = [&result.stdout.text, &result.stderr.text];
    let mut lines: Vec<String> = streams
        .iter()
        .map(|text| text.trim_end().to_string())
        .filter(|text| !text.is_empty())
        .collect();
    lines.extend(stopped(result));
    output_tail(&lines.join("\n"))
}

/// The result of a command, as the model reads it.
pub fn render_result(result: &RunResult) -> String {
    let stream = |output: &StreamOutput| {
        if !output.truncated {
            return output.text.clone();
        }
        let path = output.spill_path.as_deref().unwrap_or("(unavailable)");
        format!("{}\n[output truncated; full output: {path}]", output.text)
    };
    let mut body = stream(&result.stdout);
    let errors = stream(&result.stderr);
    if !errors.is_empty() {
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str("[stderr]\n");
        body.push_str(&errors);
    }
    if body.is_empty() {
        body.push_str("(no output)");
    }
    let mut markers = Vec::new();
    if let Some(mode) = result.denied {
        markers.push(denial_marker(mode));
        markers.push(escalation_hint("command"));
    }
    markers.extend(stopped(result));
    if result.signal.is_none() && result.exit_code != Some(0) {
        let code = result
            .exit_code
            .map_or("null".to_string(), |code| code.to_string());
        markers.push(format!("[exit code: {code}]"));
    }
    if markers.is_empty() {
        return body;
    }
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body + &markers.join("\n")
}

/// What a background command wrote since it was last read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessRead {
    pub delta: String,
    /// Whether something unread was dropped.
    pub lossy: bool,
    pub stdout_spill_path: Option<String>,
    pub stderr_spill_path: Option<String>,
}

impl ProcessRead {
    /// Both outputs as one text, each given as what is new of it.
    pub fn new(stdout: StreamOutput, stderr: StreamOutput) -> ProcessRead {
        let mut delta = stdout.text;
        if !stderr.text.is_empty() {
            if !delta.is_empty() && !delta.ends_with('\n') {
                delta.push('\n');
            }
            delta.push_str("[stderr]\n");
            delta.push_str(&stderr.text);
        }
        ProcessRead {
            delta,
            lossy: stdout.truncated || stderr.truncated,
            stdout_spill_path: stdout.spill_path,
            stderr_spill_path: stderr.spill_path,
        }
    }
}

/// What confinement did to a background command that ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxFacts {
    pub mode: SandboxMode,
    pub denied: bool,
    /// Whether the command never ran.
    pub runner_failed: bool,
}

/// A read of a background command, as the model reads it.
pub fn render_process_read(read: &ProcessRead, sandbox: Option<&SandboxFacts>) -> String {
    let mut notices = Vec::new();
    if read.lossy {
        let paths = [&read.stdout_spill_path, &read.stderr_spill_path];
        let paths: Vec<&str> = paths.iter().filter_map(|path| path.as_deref()).collect();
        let paths = if paths.is_empty() {
            "(unavailable)".to_string()
        } else {
            paths.join(", ")
        };
        notices.push(format!(
            "[some output was dropped from memory; full output: {paths}]"
        ));
    }
    match sandbox {
        Some(facts) if facts.runner_failed => notices.push(format!(
            "[sandbox: the sandbox runner itself failed under {} mode — the command did not run; \
             this is a sandbox problem, not a command failure]",
            facts.mode
        )),
        Some(facts) if facts.denied => {
            notices.push(denial_marker(facts.mode));
            notices.push(escalation_hint("command"));
        }
        _ => {}
    }
    if notices.is_empty() {
        return read.delta.clone();
    }
    let mut text = read.delta.clone();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text + &notices.join("\n")
}

/// The ending of a background command as a job's. A command that fails is still `completed`:
/// its exit code says how it went.
pub fn process_outcome(killed: bool, signal: Option<&str>, exit_code: Option<i64>) -> JobOutcome {
    let (status, detail) = if killed {
        let detail = signal.map_or("killed before exit".to_string(), |signal| {
            format!("signal: {signal}")
        });
        (JobStatus::Killed, detail)
    } else {
        let code = exit_code.unwrap_or(0);
        (JobStatus::Completed, format!("exit code: {code}"))
    };
    JobOutcome {
        status,
        detail: Some(detail),
        output: None,
    }
}
