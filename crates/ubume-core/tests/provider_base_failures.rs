//! Replays provider failure handling against the reference (`parity/core/provider_base_failures.ts`):
//! failure classification over a generated corpus, API error evidence, unknown-option
//! detection, `Retry-After` delays, recovery text and missing native sessions. Also ports
//! the reference's own failure tests.

use serde::Deserialize;
use ubume_core::process::command_runner::CommandStatus;
use ubume_core::provider_runtime::failures::{
    FailureEvidence, ProviderFailure, ProviderFailureKind, api_request_error,
    classify_provider_failure, is_model_failure, is_unknown_cli_option, model_recovery_message,
    retry_after_delay,
};
use ubume_core::provider_runtime::native_continuation::is_missing_native_session;
use ubume_core::time::Zone;
use ubume_json::Value;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Evidence {
    code: Option<String>,
    status: Option<f64>,
    retry_after_ms: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClassifyCase {
    message: String,
    evidence: Option<Evidence>,
    kind: String,
    retryable: bool,
    retry_after_ms: Option<f64>,
    is_model_failure: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiCase {
    status: u16,
    body: String,
    retry_after_ms: Option<f64>,
    failure: Value,
    message: String,
}

#[derive(Deserialize)]
struct CliCase {
    stderr: String,
    flag: String,
    result: bool,
}

#[derive(Deserialize)]
struct RetryCase {
    value: Option<String>,
    delay: Option<f64>,
}

#[derive(Deserialize)]
struct RecoveryCase {
    model: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MissingCase {
    status: String,
    stderr: String,
    provider_error: Option<String>,
    result: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    now: f64,
    classify: Vec<ClassifyCase>,
    api_errors: Vec<ApiCase>,
    cli_options: Vec<CliCase>,
    retry_after: Vec<RetryCase>,
    recovery: Vec<RecoveryCase>,
    missing: Vec<MissingCase>,
}

const KOLKATA: Zone = Zone::fixed_minutes(330);

#[test]
fn failure_handling_matches_the_reference() {
    let golden: Golden = load_golden("core", "provider_base_failures.json");
    let mut report = Report::default();
    for case in &golden.classify {
        let evidence = case.evidence.as_ref().map(|evidence| FailureEvidence {
            code: evidence.code.clone(),
            status: evidence.status,
            retry_after_ms: evidence.retry_after_ms,
        });
        let failure = classify_provider_failure(&case.message, evidence.as_ref());
        let what = || {
            format!(
                "classify {:?} {:?}",
                case.message,
                case.evidence.as_ref().map(|e| (&e.code, e.status))
            )
        };
        report.check(what, failure.kind.id(), case.kind.as_str());
        report.check(
            || format!("retryable {:?}", case.message),
            failure.retryable,
            case.retryable,
        );
        report.check(
            || format!("retry after {:?}", case.message),
            failure.retry_after_ms,
            case.retry_after_ms,
        );
        report.check(
            || format!("model failure {:?}", case.message),
            is_model_failure(&failure),
            case.is_model_failure,
        );
        report.check(
            || format!("message {:?}", case.message),
            failure.message.as_str(),
            case.message.as_str(),
        );
    }
    for case in &golden.api_errors {
        let error = api_request_error(case.status, &case.body, case.retry_after_ms);
        let want: ProviderFailure = serde_json::from_value(case.failure.clone()).unwrap();
        report.check(
            || format!("api error {} {:?}", case.status, case.body),
            &error.failure,
            &want,
        );
        report.check(
            || format!("api error message {} {:?}", case.status, case.body),
            error.to_string(),
            case.message.clone(),
        );
    }
    for case in &golden.cli_options {
        report.check(
            || format!("unknown option {:?} {:?}", case.stderr, case.flag),
            is_unknown_cli_option(&case.stderr, &case.flag),
            case.result,
        );
    }
    for case in &golden.retry_after {
        report.check(
            || format!("retry after {:?}", case.value),
            retry_after_delay(case.value.as_deref(), golden.now, KOLKATA),
            case.delay,
        );
    }
    for case in &golden.recovery {
        report.check(
            || format!("recovery {:?}", case.model),
            model_recovery_message(&case.model),
            case.text.clone(),
        );
    }
    for case in &golden.missing {
        let status = match case.status.as_str() {
            "completed" => CommandStatus::Completed,
            "failed" => CommandStatus::Failed,
            "spawn_error" => CommandStatus::SpawnError,
            "timeout" => CommandStatus::Timeout,
            _ => CommandStatus::Canceled,
        };
        report.check(
            || {
                format!(
                    "missing session {} {:?} {:?}",
                    case.status, case.stderr, case.provider_error
                )
            },
            is_missing_native_session(status, &case.stderr, case.provider_error.as_deref()),
            case.result,
        );
    }
    report.finish("provider_base_failures");
}

// ─── The reference's own tests (failures.test.ts) ────────────────────────────────────────

#[test]
fn classifies_the_reference_examples() {
    use ProviderFailureKind as K;
    for (message, kind) in [
        ("MODEL_NOT_FOUND: gemini-nonexistent", K::ModelUnavailable),
        (
            "models/retired is not found for API version v1beta",
            K::ModelUnavailable,
        ),
        (
            "Google model withdrawn is unavailable.",
            K::ModelUnavailable,
        ),
        ("Model x was retired", K::ModelUnavailable),
        ("You do not have access to model x", K::ModelUnavailable),
        ("Unsupported model identifier: x", K::ModelConfiguration),
        (
            "Antigravity has no verified selector for x",
            K::ModelConfiguration,
        ),
        ("Authentication expired; sign in", K::Authentication),
        ("Provider request failed (HTTP 401).", K::Authentication),
        ("Provider request failed (HTTP 403).", K::Authentication),
        ("Model x unavailable: rate limit exceeded", K::RateLimit),
        ("Provider request failed (HTTP 429).", K::RateLimit),
        ("Model x unavailable: quota exhausted", K::Quota),
        ("Model x unavailable: network outage", K::Network),
        ("ECONNRESET", K::Network),
        ("Command timed out before it could finish.", K::Network),
        (
            "Model x unavailable: temporary service failure",
            K::Temporary,
        ),
        ("Provider request failed (HTTP 503).", K::Temporary),
        ("Provider request failed (HTTP 404).", K::Unknown),
        ("Endpoint not found", K::Unknown),
    ] {
        let failure = classify_provider_failure(message, None);
        assert_eq!(failure.kind, kind, "{message}");
        assert_eq!(
            is_model_failure(&failure),
            matches!(kind, K::ModelUnavailable | K::ModelConfiguration),
            "{message}"
        );
    }
}

#[test]
fn structured_model_access_denial_differs_from_a_generic_forbidden_response() {
    assert_eq!(
        api_request_error(
            403,
            r#"{"error":{"code":"model_access_denied","message":"Model x unavailable"}}"#,
            None
        )
        .failure
        .kind,
        ProviderFailureKind::ModelUnavailable
    );
    assert_eq!(
        api_request_error(403, "Forbidden", None).failure.kind,
        ProviderFailureKind::Authentication
    );
    assert_eq!(
        api_request_error(404, "<html>Not found</html>", None)
            .failure
            .kind,
        ProviderFailureKind::Unknown
    );
    assert_eq!(
        api_request_error(429, r#"{"error":{"code":"insufficient_quota"}}"#, None)
            .failure
            .kind,
        ProviderFailureKind::Quota
    );
}

#[test]
fn unknown_option_detection_recognizes_common_cli_parsers_and_only_the_named_flag() {
    assert!(is_unknown_cli_option(
        "Error: unknown flag: --mode",
        "--mode"
    ));
    assert!(is_unknown_cli_option(
        "flag provided but not defined: -mode",
        "--mode"
    ));
    assert!(is_unknown_cli_option(
        "error: unknown option '--agent'",
        "--agent"
    ));
    assert!(is_unknown_cli_option(
        "vibe: error: unrecognized arguments: --agent plan",
        "--agent"
    ));
    assert!(is_unknown_cli_option(
        "error: unexpected argument '--agent' found",
        "--agent"
    ));
    assert!(!is_unknown_cli_option(
        "Error: unknown flag: --model",
        "--mode"
    ));
    assert!(!is_unknown_cli_option(
        "tool output mentioned --mode",
        "--mode"
    ));
}
