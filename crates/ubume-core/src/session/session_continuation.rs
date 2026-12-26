//! How a resumed conversation continues: in the provider's own saved session, or rebuilt from
//! the saved dialogue. A saved session id is only a candidate; it is never taken as proof that
//! the provider has reconnected.

use crate::external_sessions::types::ExternalSessionSource;
use crate::workspace::conversation_store::ConversationRecord;

crate::string_enum! {
    /// How the next prompt of a resumed conversation reaches the provider.
    pub enum ContinuationMode {
        /// A native session matches the saved dialogue and will be tried first.
        NativeCandidate = "native-candidate",
        /// Context is rebuilt from the saved messages.
        Reconstructed = "reconstructed",
        /// The conversation cannot be continued here.
        ReadOnly = "read-only",
    }
}

/// The native session source that belongs to a provider id.
fn native_source(provider: Option<&str>) -> Option<ExternalSessionSource> {
    match provider? {
        "openai" => Some(ExternalSessionSource::Codex),
        "anthropic" => Some(ExternalSessionSource::Claude),
        "mistral" => Some(ExternalSessionSource::Vibe),
        "google" | "antigravity" => Some(ExternalSessionSource::Antigravity),
        _ => None,
    }
}

/// Decides how `record` continues. A local conversation with a saved harness session, or one
/// whose provider's native session covers exactly the saved messages with the same model and
/// a transcript hash, is a native candidate; any other is reconstructed. With
/// `available` false it is read-only.
pub fn assess_continuation(record: &ConversationRecord, available: bool) -> ContinuationMode {
    if !available {
        return ContinuationMode::ReadOnly;
    }
    let metadata = &record.metadata;
    let provider = metadata.provider_id.as_deref();
    let source = native_source(provider);
    let local_session = provider == Some("local") && metadata.local_harness_session.is_some();
    let native_session = metadata.native_sessions.as_ref().is_some_and(|sessions| {
        sessions.iter().any(|reference| {
            let same_source = Some(reference.source) == source
                || (source == Some(ExternalSessionSource::Antigravity)
                    && reference.source == ExternalSessionSource::Google);
            same_source
                && reference.model_id.as_deref() == Some(metadata.model_id.as_str())
                && reference.through_message_count == Some(record.messages.len() as u64)
                && reference
                    .transcript_hash
                    .as_deref()
                    .is_some_and(|hash| !hash.is_empty())
        })
    });
    if local_session || native_session {
        ContinuationMode::NativeCandidate
    } else {
        ContinuationMode::Reconstructed
    }
}

/// The line shown after a resume saying how the next prompt will continue the conversation.
pub fn describe_continuation(record: &ConversationRecord) -> &'static str {
    if assess_continuation(record, true) == ContinuationMode::NativeCandidate {
        "Saved native context will be validated on the next prompt; incompatible state uses reconstructed conversation context."
    } else {
        "History restored. The next prompt reconstructs context from saved dialogue; native provider state has not been restored."
    }
}
