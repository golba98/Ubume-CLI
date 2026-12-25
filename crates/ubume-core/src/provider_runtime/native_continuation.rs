//! When a native tool's own session may continue a conversation, and when a failed resume
//! may be retried in a fresh session.

use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use ubume_json::{Object, Value};

use super::failures::pattern::JsRegex;
use super::failures::{ProviderFailureKind, classify_provider_failure};
use super::types::ProviderChatRequest;
use crate::external_sessions::types::{ExternalSessionSource, is_safe_native_session_id};
use crate::process::command_runner::CommandStatus;
use crate::workspace::conversation_store::{ConversationMessage, NativeSessionReference};

static MISSING_SESSION: LazyLock<JsRegex> = LazyLock::new(|| {
    JsRegex::new(
        r"no conversation found with (?:session )?id|(?:session|conversation)[^\n]{0,100}(?:not found|does not exist|unsupported)|(?:not found|does not exist)[^\n]{0,100}(?:session|conversation)",
        true,
    )
});

/// A hash of the dialogue as the provider was given it: each message's role and submitted
/// text.
fn history_hash<'a>(history: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let entries: Vec<Value> = history
        .map(|(role, content)| {
            let mut entry = Object::new();
            entry.insert("role".into(), Value::String(role.into()));
            entry.insert("content".into(), Value::String(content.into()));
            Value::Object(entry)
        })
        .collect();
    Sha256::digest(ubume_json::stringify(&Value::Array(entries)).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn submitted(message: &ConversationMessage) -> (&str, &str) {
    (
        message.role.id(),
        message
            .submitted_content
            .as_deref()
            .unwrap_or(&message.content),
    )
}

fn request_history(request: &ProviderChatRequest) -> &[ConversationMessage] {
    request.conversation_history.as_deref().unwrap_or(&[])
}

/// Whether a failed resume reported that the native session is missing. Only an explicit
/// missing-session message allows a retry in a fresh session; a message that classifies as
/// any known failure does not. `provider_error` replaces the standard error when given.
pub fn is_missing_native_session(
    status: CommandStatus,
    stderr: &str,
    provider_error: Option<&str>,
) -> bool {
    if status != CommandStatus::Failed && status != CommandStatus::Completed {
        return false;
    }
    let message = provider_error.unwrap_or(stderr);
    if classify_provider_failure(message, None).kind != ProviderFailureKind::Unknown {
        return false;
    }
    MISSING_SESSION.is_match(message)
}

/// The native session that may continue this request: the latest one from `source` (or the
/// Google session for Antigravity) that completed a turn of exactly this dialogue on exactly
/// this model.
pub fn native_continuation(
    request: &ProviderChatRequest,
    source: ExternalSessionSource,
) -> Option<NativeSessionReference> {
    let history = request_history(request);
    let hash = history_hash(history.iter().map(submitted));
    request
        .native_sessions
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .rev()
        .find(|reference| {
            is_safe_native_session_id(&reference.session_id)
                && (reference.source == source
                    || (reference.source == ExternalSessionSource::Google
                        && source == ExternalSessionSource::Antigravity))
                && reference.model_id.as_deref() == Some(request.route.model_id.as_str())
                && reference.through_message_count == Some(history.len() as u64)
                && reference.transcript_hash.as_deref() == Some(hash.as_str())
        })
        .cloned()
}

/// The reference to record after a native session completed this request with `response`:
/// it covers the dialogue so far plus this prompt and its answer.
pub fn completed_native_session(
    request: &ProviderChatRequest,
    source: ExternalSessionSource,
    session_id: &str,
    response: &str,
) -> NativeSessionReference {
    let history = request_history(request);
    let hash = history_hash(
        history
            .iter()
            .map(submitted)
            .chain([("user", request.prompt.as_str()), ("assistant", response)]),
    );
    NativeSessionReference {
        source,
        session_id: session_id.to_string(),
        model_id: Some(request.route.model_id.clone()),
        through_message_count: Some(history.len() as u64 + 2),
        transcript_hash: Some(hash),
    }
}
