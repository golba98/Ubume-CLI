//! Saved conversations: their metadata, the messages a provider is given again, and the
//! workbench snapshot stored beside them.

use serde::{Deserialize, Serialize};

use crate::clock::Millis;
use crate::external_sessions::types::ExternalSessionSource;
use crate::provider_launcher::types::LocalBackendId;
use crate::providers::types::GenerationMetadata;
use crate::session::workbench::WorkbenchSnapshot;

crate::string_enum! {
    /// Who wrote a message.
    pub enum ConversationMessageRole {
        User = "user",
        Assistant = "assistant",
    }
}

/// One message of the dialogue a provider is given when a conversation continues.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessage {
    /// What the provider reported about producing this reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_metadata: Option<GenerationMetadata>,
    /// Who wrote the message.
    pub role: ConversationMessageRole,
    /// The text as the transcript shows it.
    pub content: String,
    /// The files changed and commands run during the run that produced this reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_summary: Option<String>,
    /// The text handed to the provider, when it differs from what the transcript shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_content: Option<String>,
    /// The turn the message belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<i64>,
    /// When the message was written, in milliseconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Millis>,
}

/// The rolling summary that stands in for older messages once a local model's context window
/// fills up. It is never shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationContextCheckpoint {
    /// The format version; always 1.
    pub version: u64,
    /// The model the summary was written for.
    pub model_id: String,
    /// The context window the summary was made for, in tokens; `None` when it was not known.
    pub context_length: Option<u64>,
    /// How many messages, counted from the start, the summary covers.
    pub through_message_count: u64,
    /// A hash of the covered messages, so a summary is never applied to a different dialogue.
    pub transcript_hash: String,
    /// The summary text.
    pub summary: String,
    /// How many characters of recent messages are kept beside the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_window_chars: Option<u64>,
    /// How many characters of replies the summary stands in for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_chars_covered: Option<u64>,
    /// When the summary was last written, as an ISO timestamp.
    pub updated_at: String,
}

/// What is needed to continue a local harness session where it stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalHarnessSessionMetadata {
    /// The format version; always 1.
    pub version: u64,
    /// The harness's own name for the session.
    pub session_id: String,
    /// The version of the harness that wrote the session.
    pub harness_version: String,
    /// Identifies the route the session ran on, so it is not continued on another.
    pub route_fingerprint: String,
    /// How many messages, counted from the start, the session has seen.
    pub through_message_count: u64,
    /// A hash of those messages, so a session is never continued with a different dialogue.
    pub transcript_hash: String,
    /// When the session was last written, as an ISO timestamp.
    pub updated_at: String,
}

/// A session held by a native tool that this conversation can be continued in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSessionReference {
    /// The tool holding the session.
    pub source: ExternalSessionSource,
    /// The tool's own name for the session.
    pub session_id: String,
    /// The model the session ran on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// How many messages, counted from the start, the native session has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_message_count: Option<u64>,
    /// A hash of the messages the native session has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_hash: Option<String>,
}

/// The native session a conversation was imported from through `/resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationImportSource {
    /// The tool the session came from.
    pub source: String,
    /// The tool's own name for the session.
    pub session_id: String,
}

/// Where a conversation was stored before it was moved to another workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRelocation {
    /// The storage key of the workspace it was stored under.
    pub workspace_key: String,
    /// Its id there.
    pub conversation_id: String,
}

/// What is recorded about a saved conversation apart from its messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMetadata {
    /// The format version; always 1.
    pub version: u64,
    /// The conversation's id, `chat_` followed by letters, digits and dashes.
    pub id: String,
    /// The title shown in the picker, taken from the first message.
    pub title: String,
    /// An ISO timestamp.
    pub created_at: String,
    /// An ISO timestamp.
    pub updated_at: String,
    /// The provider last used, as its id. Kept as text because older files may name providers
    /// that no longer exist.
    pub provider_id: Option<String>,
    /// The model last used.
    pub model_id: String,
    /// How the provider was reached, as its id. Kept as text for the same reason.
    pub backend_kind: Option<String>,
    /// The reasoning level last used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// The local server last used, for local models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backend: Option<LocalBackendId>,
    /// The summary standing in for older messages with a local model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_context_checkpoint: Option<ConversationContextCheckpoint>,
    /// The local harness session to continue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_harness_session: Option<LocalHarnessSessionMetadata>,
    /// How many messages were saved.
    pub message_count: u64,
    /// The conversation this one was branched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<String>,
    /// The file checkpoint of the parent at which this one was branched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_checkpoint_id: Option<String>,
    /// The native session the conversation was imported from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<ConversationImportSource>,
    /// The workspace folder the conversation belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// The workspace folder the conversation was first saved in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_workspace_root: Option<String>,
    /// Where the conversation was stored before it was moved here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relocated_from: Option<ConversationRelocation>,
    /// When the conversation was last active, as an ISO timestamp. Background snapshot
    /// saves do not change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    /// Sessions of native tools the conversation can be continued in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_sessions: Option<Vec<NativeSessionReference>>,
}

/// A saved conversation in full.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRecord {
    /// Everything recorded about the conversation apart from its messages.
    pub metadata: ConversationMetadata,
    /// The dialogue a provider is given when the conversation continues.
    pub messages: Vec<ConversationMessage>,
    /// The workbench as it was when the conversation was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<WorkbenchSnapshot>,
}

/// A conversation as listed in the picker: its metadata, and where it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationListEntry {
    /// The conversation's metadata.
    #[serde(flatten)]
    pub metadata: ConversationMetadata,
    /// The storage key of the workspace, which is still known when an older conversation
    /// recorded no folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_workspace_key: Option<String>,
}

mod codec;
pub(crate) mod json_error;
mod layout;
mod session;
mod store;

pub use codec::{
    METADATA_KEYS, UNTITLED, is_safe_conversation_id, metadata_key, metadata_value,
    parse_context_checkpoint, parse_local_harness_session, parse_messages, parse_metadata,
    present_metadata_keys, record_message_value, saved_message_value, title_from_messages,
};
pub use session::{ParsedSession, SessionFills, parse_session};
pub use store::{
    ConversationRoute, ConversationStore, ConversationStoreOptions, DiagnosticSink, PreparedLease,
    StoreError, snapshot_revision,
};
