//! The texts the Local Harness shows: failures, recovery advice and diagnostics.

use ubume_json::Value;
use ubume_text::js;

use super::config::{LOCAL_STREAM_IDLE_TIMEOUT_MS, local_config, sanitized_endpoint};
use crate::provider_runtime::types::ProviderChatRequest;

/// The most reasoning characters (UTF-16 units) kept on screen for one reasoning block.
pub const MAX_DISPLAY_REASONING_CHARS: usize = 32_768;

/// The line put in front of reasoning that was cut to [`MAX_DISPLAY_REASONING_CHARS`].
pub const REASONING_TRUNCATED_PREFIX: &str = "… Earlier reasoning omitted for memory safety.\n";

/// The message of a cancelled local run.
pub const ABORT_MESSAGE: &str = "Local request cancelled.";

/// Why a harness call did not produce its result: cancelled by the user, or failed with a
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessError {
    /// The text shown for the failure.
    pub message: String,
    /// Set when the run was cancelled (the reference's `AbortError`); callers that cancelled
    /// ignore such a failure.
    pub aborted: bool,
}

impl HarnessError {
    /// A failure with `message`.
    pub fn new(message: impl Into<String>) -> HarnessError {
        HarnessError {
            message: message.into(),
            aborted: false,
        }
    }
}

impl std::fmt::Display for HarnessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// The cancellation failure callers recognise.
pub fn abort_error() -> HarnessError {
    HarnessError {
        message: ABORT_MESSAGE.to_string(),
        aborted: true,
    }
}

/// Recovery advice for a turn the harness stopped at its memory limit.
pub fn harness_memory_limit_message() -> String {
    "Local Harness hit a RAM safety limit (1 GiB process RAM or 768 MiB Node heap). The turn was stopped to protect your system. The partial response remains visible; your next prompt will start a fresh Harness session.".to_string()
}

/// The text of nested content blocks: `text` and `output_text` blocks, and blocks holding
/// further content. Anything malformed or not text is skipped.
pub fn text_from_content(value: &Value) -> String {
    let Some(blocks) = value.as_array() else {
        return String::new();
    };
    let mut text = String::new();
    for block in blocks {
        let Some(record) = block.as_object() else {
            continue;
        };
        let kind = record.get("type").and_then(Value::as_str);
        if matches!(kind, Some("text" | "output_text"))
            && let Some(part) = record.get("text").and_then(Value::as_str)
        {
            text.push_str(part);
            continue;
        }
        if let Some(content) = record.get("content")
            && content.is_array()
        {
            text.push_str(&text_from_content(content));
        }
    }
    text
}

/// A token count for diagnostics: rounded, never negative, with thousands separated.
pub fn format_tokens(value: f64) -> String {
    let rounded = js::round(value);
    // `Math.max(0, NaN)` is NaN, so only a number at or below zero becomes zero.
    let clamped = if rounded.is_nan() || rounded > 0.0 {
        rounded
    } else {
        0.0
    };
    js::to_locale_string_en_us(clamped)
}

/// Replaces each of the active connection's secrets in diagnostic output with `[redacted]`,
/// then trims it.
pub fn redact_stderr(stderr: &str, secrets: &[String]) -> String {
    let mut text = stderr.to_string();
    for secret in secrets {
        text = if secret.is_empty() {
            // `split("")` then `join`: the marker goes between every character.
            text.chars()
                .map(String::from)
                .collect::<Vec<_>>()
                .join("[redacted]")
        } else {
            text.split(secret.as_str())
                .collect::<Vec<_>>()
                .join("[redacted]")
        };
    }
    js::trim(&text).to_string()
}

/// The local server, model and endpoint lines of a diagnostic, with credentials removed from
/// the address.
pub fn describe_local_route(request: &ProviderChatRequest) -> Vec<String> {
    let backend = request
        .resolved_local_agent_config
        .as_ref()
        .map(|resolved| resolved.local_backend.id())
        .or_else(|| request.route.local_backend.map(|backend| backend.id()))
        .unwrap_or("local");
    let endpoint = request
        .resolved_local_agent_config
        .as_ref()
        .map(|resolved| resolved.base_url.as_str())
        .or_else(|| local_config(request).and_then(|local| local.base_url.as_deref()))
        .unwrap_or("");
    vec![
        format!("Backend: {backend}"),
        format!("Model: {}", request.route.model_id),
        format!("Endpoint: {}", sanitized_endpoint(endpoint)),
    ]
}

/// A model request failure with the route and recovery advice: an idle timeout points at an
/// overloaded server, anything else at streaming and tool-calling support. `code` is the
/// harness's failure code, whatever kind of value it is.
pub fn format_model_request_failure(
    message: &str,
    code: Option<&Value>,
    request: &ProviderChatRequest,
) -> String {
    let timeout = code.and_then(Value::as_str) == Some("TIMEOUT");
    let advice = if timeout {
        format!(
            "The Local server sent no output for {} minutes. This usually means it is overloaded: system RAM is exhausted so model weights page from disk, or a very large uncached prompt (context compaction, restored history) is still being processed. Check the server's memory use; for llama.cpp, a smaller --cache-ram or --parallel 1 reduces RAM pressure.",
            js::number_to_string(LOCAL_STREAM_IDLE_TIMEOUT_MS as f64 / 60_000.0)
        )
    } else {
        "Verify that the server supports OpenAI-compatible streaming and native tool/function calling, and that the model's chat template has tool support enabled.".to_string()
    };
    let mut lines = vec![
        format!("Local agent request failed: {message}"),
        String::new(),
    ];
    lines.extend(describe_local_route(request));
    lines.push(String::new());
    lines.push(advice);
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_are_rounded_grouped_and_never_negative() {
        assert_eq!(format_tokens(1_234_567.4), "1,234,567");
        assert_eq!(format_tokens(-5.0), "0");
        assert_eq!(format_tokens(2.5), "3");
        assert_eq!(format_tokens(f64::NAN), "NaN");
    }

    #[test]
    fn every_secret_is_redacted_and_the_result_trimmed() {
        assert_eq!(
            redact_stderr(
                "  key-123456 failed key-123456\n",
                &["key-123456".to_string()]
            ),
            "[redacted] failed [redacted]"
        );
        assert_eq!(redact_stderr("ab", &[String::new()]), "a[redacted]b");
    }
}
