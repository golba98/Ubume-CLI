//! Filters and formats what a headless run writes to its streams.
//!
//! The stream contract is:
//! - **stdout** carries only assistant text, sanitized so control sequences from the provider
//!   cannot reach the caller's terminal or a file it is redirected to.
//! - **stderr** carries one `[ubume exec] <kind>: <message>` line per diagnostic, with
//!   continuation lines indented by two spaces.
//!
//! Provider tools sometimes leak protocol frames or operating-system noise into the text
//! channels. The predicates here drop those so they never become part of an answer.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js;
use ubume_text::normalize_line_breaks;
use ubume_text::sanitize::{SanitizeOptions, sanitize_terminal_output_with};

use crate::config::runtime_types::ResolvedRuntimeConfig;
use crate::headless::command_result::OutputStream;
use crate::providers::types::BackendProvider;
use crate::session::types::RunToolActivity;

/// Strips terminal control sequences, normalizes line breaks and trims surrounding
/// whitespace.
pub fn format_diagnostic_text(value: &str) -> String {
    let sanitized = ubume_text::sanitize::sanitize_terminal_output(value);
    js::trim(&normalize_line_breaks(&sanitized)).to_string()
}

/// Sanitizes assistant text for stdout, expanding tabs to two spaces.
pub fn sanitize_assistant_text(value: &str) -> String {
    sanitize_terminal_output_with(
        value,
        SanitizeOptions {
            preserve_tabs: false,
            tab_size: 2,
        },
    )
}

/// The `[ubume exec] kind: message` line [`write_diagnostic`] writes, with its line feed;
/// `None` when the message is empty after sanitizing.
pub fn diagnostic_line(kind: &str, message: &str) -> Option<String> {
    let safe_message = format_diagnostic_text(message);
    if safe_message.is_empty() {
        return None;
    }
    Some(format!(
        "[ubume exec] {kind}: {}\n",
        safe_message.replace('\n', "\n  ")
    ))
}

/// Writes one `[ubume exec] kind: message` diagnostic to stderr. Messages that are empty after
/// sanitizing are skipped, so blank provider progress never prints a bare prefix.
pub fn write_diagnostic(stderr: &OutputStream, kind: &str, message: &str) {
    if let Some(line) = diagnostic_line(kind, message) {
        stderr.write(&line);
    }
}

/// The Windows `taskkill` confirmation. JavaScript's `.` stops at any line terminator.
static TERMINATION_NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^SUCCESS: The process with PID [0-9]+ [^\n\r\u{2028}\u{2029}]* has been terminated\.$",
    )
    .expect("a valid termination pattern")
});

/// The event types of Codex's JSON lines.
static CODEX_EVENT_TYPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:thread|turn|item)\.").expect("a valid event pattern"));

/// Whether `line` is the Windows `taskkill` confirmation printed when a provider's process
/// tree is torn down.
pub fn is_process_termination_noise(line: &str) -> bool {
    TERMINATION_NOISE.is_match(js::trim(line))
}

/// A raw Codex JSON-lines event (`thread.*`, `turn.*`, `item.*`) that leaked into the text
/// channel.
fn is_structured_codex_event_line(line: &str) -> bool {
    let trimmed = js::trim(line);
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return false;
    }
    match ubume_json::parse(trimmed) {
        Ok(parsed) => parsed
            .get("type")
            .and_then(|kind| kind.as_str())
            .is_some_and(|kind| CODEX_EVENT_TYPE.is_match(kind)),
        Err(_) => false,
    }
}

/// True when every non-blank line of an assistant chunk is protocol or teardown noise. Mixed
/// chunks pass through unchanged: dropping part of a chunk could corrupt real output that
/// merely looks like JSON.
pub fn should_suppress_assistant_chunk(chunk: &str) -> bool {
    let normalized = normalize_line_breaks(chunk);
    let lines: Vec<&str> = normalized
        .split('\n')
        .map(js::trim)
        .filter(|line| !line.is_empty())
        .collect();
    !lines.is_empty()
        && lines
            .iter()
            .all(|line| is_structured_codex_event_line(line) || is_process_termination_noise(line))
}

/// `status: command`, with the tool's summary on the next line unless it is teardown noise.
pub fn format_tool_activity(activity: &RunToolActivity) -> String {
    let header = format!("{}: {}", activity.status, activity.command);
    match activity.summary.value().map(|summary| js::trim(summary)) {
        Some(summary) if !summary.is_empty() && !is_process_termination_noise(summary) => {
            format!("{header}\n{summary}")
        }
        _ => header,
    }
}

/// The single startup diagnostic line, which states the effective workspace, provider, model
/// and policy.
///
/// The Antigravity CLI backend owns its own permissions and buffers its responses, so it gets
/// a reduced line instead of a list of local policy settings that do not apply to it.
pub fn format_runtime_startup(
    runtime: &ResolvedRuntimeConfig,
    workspace_root: &str,
    provider: &dyn BackendProvider,
    backend_kind: Option<&str>,
) -> String {
    format_runtime_startup_for(
        runtime,
        workspace_root,
        &provider.label(),
        provider.id(),
        backend_kind,
    )
}

/// [`format_runtime_startup`] for a provider given by its label and id.
pub fn format_runtime_startup_for(
    runtime: &ResolvedRuntimeConfig,
    workspace_root: &str,
    provider_label: &str,
    provider_id: &str,
    backend_kind: Option<&str>,
) -> String {
    if let Some(kind @ "antigravity-cli-auth") = backend_kind {
        return [
            format!("workspace {workspace_root}"),
            format!("provider Google ({kind})"),
            format!("requested model {}", runtime.model),
            "responses buffered; permissions managed by Antigravity CLI".to_string(),
        ]
        .join("; ");
    }
    let enabled = |flag: bool| if flag { "enabled" } else { "disabled" };
    [
        format!("workspace {workspace_root}"),
        format!("provider {provider_label} ({provider_id})"),
        format!("model {}", runtime.model),
        format!("mode {}", runtime.mode),
        format!("planMode {}", enabled(runtime.plan_mode)),
        format!("sandbox {}", runtime.policy.sandbox_mode),
        format!("approval {}", runtime.policy.approval_policy),
        format!("network {}", enabled(runtime.policy.network_access)),
    ]
    .join("; ")
}
