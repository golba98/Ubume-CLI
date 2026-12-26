//! Whether Codex is signed in: probing `codex login status`, and turning the answer into run
//! gating, labels, guidance text and the recognition of authentication failures.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use ubume_json::Value;
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Millis};
use crate::executables::codex_executable::{
    LaunchError, format_codex_launch_error, resolve_codex_executable,
};
use crate::executables::executable_resolver::{CachedExecutableOptions, build_spawn_spec};
use crate::host::Host;
use crate::process::command_runner::{
    CommandSpec, CommandStatus, CommandStreamHandlers, run_command_with_clock,
};
use crate::process::output_capture::OutputCapture;
use crate::process::process_validation::RealFiles;
use crate::provider_runtime::failures::pattern::JsRegex;

crate::string_enum! {
    /// What is known about the Codex sign-in.
    pub enum CodexAuthState {
        Checking = "checking",
        Authenticated = "authenticated",
        Unauthenticated = "unauthenticated",
        Unknown = "unknown",
    }
}

/// The outcome of one sign-in probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAuthProbeResult {
    pub state: CodexAuthState,
    pub checked_at: Millis,
    /// What the probe commands reported, condensed to one line.
    pub raw_summary: String,
    pub recommended_action: String,
}

/// Whether a run may start, and what to tell the user.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunGateDecision {
    pub allow_run: bool,
    /// Why the run was refused.
    pub block_message: Option<String>,
    /// A caution shown while the run is allowed.
    pub warning_message: Option<String>,
}

/// The JSON fields `codex login status --json` may use for the signed-in flag.
const JSON_STATUS_FLAGS: [&str; 4] = [
    "authenticated",
    "is_authenticated",
    "logged_in",
    "signed_in",
];

const UNAUTHENTICATED_PATTERNS: [&str; 13] = [
    "not logged in",
    "not signed in",
    "no active session",
    "login required",
    "sign in required",
    "unauthenticated",
    "authentication required",
    "run `codex login`",
    "run codex login",
    "please login",
    "please log in",
    "session expired",
    "token expired",
];

const EXTRA_AUTH_FAILURE_PHRASES: [&str; 2] = ["invalid token", "invalid grant"];

/// Status codes count only with HTTP context: bare `401`/`403` match line numbers,
/// durations and ids in ordinary output.
static AUTH_FAILURE_STATUS_PATTERNS: LazyLock<[JsRegex; 3]> = LazyLock::new(|| {
    [
        JsRegex::new(r"\b(?:http|status|code|error)\W{0,3}40[13]\b", true),
        JsRegex::new(r"\b40[13]\s+(?:unauthorized|forbidden)\b", true),
        JsRegex::new(r"\b(?:unauthorized|forbidden)\s*\(?40[13]\)?", true),
    ]
});

/// The label shown for a sign-in state.
pub fn get_auth_state_label(state: CodexAuthState) -> &'static str {
    match state {
        CodexAuthState::Authenticated => "Authenticated",
        CodexAuthState::Unauthenticated => "Signed out",
        CodexAuthState::Checking => "Checking",
        CodexAuthState::Unknown => "Unknown",
    }
}

/// How to sign in to Codex by hand; nothing is changed.
pub fn get_login_guidance() -> String {
    [
        "Sign in to the Ubume neural network to continue.",
        "Run this in your terminal:",
        "  codex login",
        "",
        "If you were previously using API-key auth and want ChatGPT subscription auth:",
        "  codex logout",
        "  codex",
    ]
    .join("\n")
}

/// How to sign out of Codex by hand; nothing is changed.
pub fn get_logout_guidance() -> String {
    [
        "You are managing your Ubume sign-out state.",
        "Run this in your terminal:",
        "  codex logout",
        "",
        "After logging out, use /auth status in this UI to refresh state.",
    ]
    .join("\n")
}

/// The message for a finished probe, with recovery steps when signed out or unknown.
pub fn get_auth_status_message(result: &CodexAuthProbeResult) -> String {
    let safe_summary = sanitize_terminal_output(&result.raw_summary);
    match result.state {
        CodexAuthState::Authenticated => [
            "Ubume authentication looks healthy.".to_string(),
            "State: Authenticated".to_string(),
            format!("Summary: {safe_summary}"),
        ]
        .join("\n"),
        CodexAuthState::Unauthenticated => [
            "Ubume is currently signed out.".to_string(),
            "State: Signed out".to_string(),
            format!("Summary: {safe_summary}"),
            "Recovery:".to_string(),
            "  codex login".to_string(),
        ]
        .join("\n"),
        CodexAuthState::Checking => "Authentication check is currently running.".to_string(),
        CodexAuthState::Unknown => [
            "Ubume auth state is unknown. This can happen on unsupported neural versions."
                .to_string(),
            format!("Summary: {safe_summary}"),
            format!(
                "Recommended action: {}",
                sanitize_terminal_output(&result.recommended_action)
            ),
        ]
        .join("\n"),
    }
}

/// Refuses runs while signed out. Unknown and checking states may run, with a warning
/// unless `warn_on_unknown` is `Some(false)`.
pub fn get_run_gate_decision(
    auth_state: CodexAuthState,
    warn_on_unknown: Option<bool>,
) -> RunGateDecision {
    match auth_state {
        CodexAuthState::Unauthenticated => RunGateDecision {
            allow_run: false,
            block_message: Some(
                [
                    "Run blocked: Ubume is signed out.",
                    "Sign in first with your ChatGPT subscription:",
                    "  codex login",
                ]
                .join("\n"),
            ),
            warning_message: None,
        },
        CodexAuthState::Unknown | CodexAuthState::Checking => {
            if warn_on_unknown == Some(false) {
                return RunGateDecision {
                    allow_run: true,
                    ..RunGateDecision::default()
                };
            }
            RunGateDecision {
                allow_run: true,
                block_message: None,
                warning_message: Some(
                    "Auth state is unknown. Run is allowed, but if this fails, use `codex login` and try again."
                        .to_string(),
                ),
            }
        }
        CodexAuthState::Authenticated => RunGateDecision {
            allow_run: true,
            ..RunGateDecision::default()
        },
    }
}

fn infer_auth_state_from_json(raw: &str) -> Option<CodexAuthState> {
    let trimmed = js::trim(raw);
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let Ok(Value::Object(payload)) = ubume_json::parse(trimmed) else {
        return None;
    };
    for key in JSON_STATUS_FLAGS {
        if let Some(Value::Bool(value)) = payload.get(key) {
            return Some(if *value {
                CodexAuthState::Authenticated
            } else {
                CodexAuthState::Unauthenticated
            });
        }
    }
    if let Some(Value::String(status)) = payload.get("status") {
        let lower = status.to_lowercase();
        // "unauthenticated" also contains "auth": signed-out evidence comes first.
        if lower.contains("unauth") || lower.contains("signed_out") {
            return Some(CodexAuthState::Unauthenticated);
        }
        if lower.contains("auth") {
            return Some(CodexAuthState::Authenticated);
        }
    }
    None
}

/// Reads a probe's outcome: a successful exit means signed in, then the JSON status, then
/// signed-out phrases in the output; anything else is unknown.
pub fn infer_auth_state_from_probe(
    exit_code: Option<i64>,
    stdout: &str,
    stderr: &str,
) -> CodexAuthState {
    if exit_code == Some(0) {
        return CodexAuthState::Authenticated;
    }
    if let Some(state) = infer_auth_state_from_json(stdout) {
        return state;
    }
    let output = format!("{stdout}\n{stderr}").to_lowercase();
    if UNAUTHENTICATED_PATTERNS
        .iter()
        .any(|pattern| output.contains(pattern))
    {
        return CodexAuthState::Unauthenticated;
    }
    CodexAuthState::Unknown
}

/// Whether a failure message reports an authentication problem: an explicit phrase, or a
/// 401/403 status with HTTP context. Bare status digits are not enough.
pub fn is_likely_auth_failure(message: &str) -> bool {
    let lower = message.to_lowercase();
    UNAUTHENTICATED_PATTERNS
        .iter()
        .chain(EXTRA_AUTH_FAILURE_PHRASES.iter())
        .any(|phrase| lower.contains(phrase))
        || AUTH_FAILURE_STATUS_PATTERNS
            .iter()
            .any(|pattern| pattern.is_match(message))
}

/// How [`probe_codex_auth_status`] runs.
#[derive(Debug, Clone, Default)]
pub struct CodexAuthProbeOptions {
    /// The configured Codex executable; it is never replaced by a `PATH` lookup.
    pub codex_command_path: Option<String>,
    /// The folder the probe runs in; the host's when absent.
    pub cwd: Option<String>,
    pub signal: Option<CancelToken>,
}

/// What one probe command did.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeCommandResult {
    exit_code: Option<i64>,
    stdout: String,
    stderr: String,
    timed_out: bool,
    error: Option<LaunchError>,
}

impl ProbeCommandResult {
    fn failed(error: LaunchError) -> ProbeCommandResult {
        ProbeCommandResult {
            exit_code: None,
            stdout: String::new(),
            stderr: format_codex_launch_error(&error),
            timed_out: false,
            error: Some(error),
        }
    }
}

fn run_codex_command(
    args: &[String],
    options: &CodexAuthProbeOptions,
    host: &Host,
    clock: &std::sync::Arc<dyn Clock>,
) -> ProbeCommandResult {
    let cwd = options.cwd.clone().unwrap_or_else(|| host.cwd.clone());
    let executable = match resolve_codex_executable(
        CachedExecutableOptions {
            run_command: None,
            cwd: Some(&cwd),
            configured_path: options.codex_command_path.as_deref(),
        },
        host,
        &RealFiles,
    ) {
        Ok(executable) => executable,
        Err(message) => {
            return ProbeCommandResult::failed(LaunchError {
                code: None,
                message,
            });
        }
    };
    if options
        .signal
        .as_ref()
        .is_some_and(CancelToken::is_cancelled)
    {
        return ProbeCommandResult {
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            error: None,
        };
    }
    let spec = match build_spawn_spec(&executable, args, host.platform, host) {
        Ok(spec) => spec,
        Err(message) => {
            return ProbeCommandResult::failed(LaunchError {
                code: None,
                message,
            });
        }
    };
    let runner = match run_command_with_clock(
        CommandSpec {
            executable: spec.executable,
            args: spec.args,
            cwd,
            signal: options.signal.clone(),
            timeout_ms: Some(6000.0),
            capture: OutputCapture::Bounded {
                max_chars: 64.0 * 1024.0,
            },
            ..CommandSpec::default()
        },
        CommandStreamHandlers::default(),
        host,
        std::sync::Arc::clone(clock),
    ) {
        Ok(runner) => runner,
        Err(message) => {
            return ProbeCommandResult::failed(LaunchError {
                code: None,
                message,
            });
        }
    };
    let result = runner.wait();
    runner.stopped().wait();
    let error = (result.status == CommandStatus::SpawnError).then(|| LaunchError {
        code: result.error_code.clone(),
        message: result.debug_message.clone().unwrap_or_default(),
    });
    ProbeCommandResult {
        exit_code: result.exit_code,
        stdout: result.stdout,
        stderr: result.stderr,
        timed_out: result.status == CommandStatus::Timeout,
        error,
    }
}

fn summarize_attempt(args: &[String], result: &ProbeCommandResult) -> String {
    let status = match result.error.as_ref().and_then(|error| error.code.clone()) {
        Some(code) => code,
        None if result.timed_out => "timeout".to_string(),
        None => format!(
            "exit:{}",
            result
                .exit_code
                .map_or_else(|| "null".to_string(), |code| code.to_string())
        ),
    };
    let combined = sanitize_terminal_output(
        &[js::trim(&result.stdout), js::trim(&result.stderr)]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" | "),
    );
    let output = if js::utf16_len(&combined) > 140 {
        format!("{}...", js::slice(&combined, 0, 137))
    } else if combined.is_empty() {
        "no output".to_string()
    } else {
        combined
    };
    format!("[{}] {status} - {output}", args.join(" "))
}

fn is_codex_unavailable_error(error: &LaunchError) -> bool {
    matches!(error.code.as_deref(), Some("ENOENT" | "EACCES" | "EPERM"))
}

/// Asks Codex whether it is signed in: `login status --json`, then `login status`, each
/// limited to six seconds. A missing or blocked executable gives an unknown state with
/// guidance to fix the executable; ambiguous output gives an unknown state too.
pub fn probe_codex_auth_status(
    options: &CodexAuthProbeOptions,
    host: &Host,
    clock: std::sync::Arc<dyn Clock>,
) -> CodexAuthProbeResult {
    let attempts: [&[&str]; 2] = [&["login", "status", "--json"], &["login", "status"]];
    let mut summaries = Vec::new();

    for attempt in attempts {
        let args: Vec<String> = attempt.iter().map(|part| (*part).to_string()).collect();
        if options
            .signal
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            break;
        }
        let result = run_codex_command(&args, options, host, &clock);
        let summary = summarize_attempt(&args, &result);
        summaries.push(summary.clone());

        if let Some(error) = &result.error {
            if is_codex_unavailable_error(error) {
                return CodexAuthProbeResult {
                    state: CodexAuthState::Unknown,
                    checked_at: clock.now_ms(),
                    raw_summary: summary,
                    recommended_action: "Set CODEX_EXECUTABLE to a working Codex command/path, restart Ubume, then run /auth status again.".to_string(),
                };
            }
            continue;
        }

        let inferred =
            infer_auth_state_from_probe(result.exit_code, &result.stdout, &result.stderr);
        if matches!(
            inferred,
            CodexAuthState::Authenticated | CodexAuthState::Unauthenticated
        ) {
            return CodexAuthProbeResult {
                state: inferred,
                checked_at: clock.now_ms(),
                raw_summary: summary,
                recommended_action: if inferred == CodexAuthState::Authenticated {
                    "None".to_string()
                } else {
                    "Run `codex login` and retry.".to_string()
                },
            };
        }
    }

    CodexAuthProbeResult {
        state: CodexAuthState::Unknown,
        checked_at: clock.now_ms(),
        raw_summary: summaries.join(" | "),
        recommended_action: "If runs fail, sign in with `codex login`, then retry `/auth status`."
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_authenticated_from_successful_probe_exit() {
        assert_eq!(
            infer_auth_state_from_probe(Some(0), "", ""),
            CodexAuthState::Authenticated
        );
    }

    #[test]
    fn infers_unauthenticated_from_signed_out_probe_output() {
        assert_eq!(
            infer_auth_state_from_probe(Some(1), "No active session. Please login.", ""),
            CodexAuthState::Unauthenticated
        );
    }

    #[test]
    fn json_signed_out_status_cannot_match_the_authenticated_substring() {
        for status in ["unauthenticated", "UNAUTHENTICATED", "signed_out"] {
            let stdout = format!(r#"{{"status":"{status}"}}"#);
            let state = infer_auth_state_from_probe(Some(1), &stdout, "");
            assert_eq!(state, CodexAuthState::Unauthenticated, "{status}");
            assert!(!get_run_gate_decision(state, None).allow_run, "{status}");
        }
        assert_eq!(
            infer_auth_state_from_probe(Some(1), r#"{"status":"authenticated"}"#, ""),
            CodexAuthState::Authenticated
        );
    }

    #[test]
    fn infers_unknown_from_ambiguous_probe_output() {
        assert_eq!(
            infer_auth_state_from_probe(
                Some(2),
                "Usage: codex login status [OPTIONS]",
                "unexpected argument '--json'"
            ),
            CodexAuthState::Unknown
        );
    }

    #[test]
    fn blocks_runs_when_unauthenticated() {
        let decision = get_run_gate_decision(CodexAuthState::Unauthenticated, None);
        assert!(!decision.allow_run);
        assert!(
            decision
                .block_message
                .unwrap_or_default()
                .to_lowercase()
                .contains("codex login")
        );
    }

    #[test]
    fn warns_but_allows_runs_when_auth_state_is_unknown() {
        let decision = get_run_gate_decision(CodexAuthState::Unknown, None);
        assert!(decision.allow_run);
        assert!(
            decision
                .warning_message
                .unwrap_or_default()
                .to_lowercase()
                .contains("unknown")
        );
    }

    #[test]
    fn allows_unchecked_initial_auth_state_without_a_warning() {
        let decision = get_run_gate_decision(CodexAuthState::Unknown, Some(false));
        assert!(decision.allow_run);
        assert_eq!(decision.warning_message, None);
    }

    #[test]
    fn allows_runs_when_authenticated() {
        let decision = get_run_gate_decision(CodexAuthState::Authenticated, None);
        assert!(decision.allow_run);
        assert_eq!(decision.warning_message, None);
    }

    #[test]
    fn detects_runtime_auth_failure_messages() {
        assert!(is_likely_auth_failure(
            "Unauthorized (401): token expired. Run codex login."
        ));
    }

    #[test]
    fn detects_auth_failures_that_carry_http_context_or_explicit_login_phrases() {
        for message in [
            "HTTP 401 Unauthorized",
            "status: 403 Forbidden",
            "unexpected status 401 Unauthorized: Missing bearer",
            "Not logged in. Run codex login",
            "Your session expired",
        ] {
            assert!(is_likely_auth_failure(message), "{message}");
        }
    }

    #[test]
    fn ignores_401_403_digits_and_generic_denials_in_ordinary_output() {
        for message in [
            "duration_ms: 1403",
            "src/world.js:401:  const h = noise(x, z);",
            "Process exited with code 1",
            "Permission denied",
            "access denied to /tmp/x",
            "stream disconnected before completion",
        ] {
            assert!(!is_likely_auth_failure(message), "{message}");
        }
    }

    #[test]
    fn get_auth_state_label_returns_checking_for_checking_state() {
        assert_eq!(get_auth_state_label(CodexAuthState::Checking), "Checking");
    }

    #[test]
    fn get_auth_state_label_returns_unknown_for_unknown_state() {
        assert_eq!(get_auth_state_label(CodexAuthState::Unknown), "Unknown");
    }
}
