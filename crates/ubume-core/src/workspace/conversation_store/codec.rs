//! Reading saved conversation metadata and messages from untyped JSON with the reference's
//! checks, and writing them back with the reference's key order.
//!
//! Every reader works field by field on the parsed JSON, never through a typed
//! deserialization of a whole record, so one odd value costs that value and not the
//! conversation.

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Value};
use ubume_text::js;

use super::{
    ConversationContextCheckpoint, ConversationImportSource, ConversationMessage,
    ConversationMessageRole, ConversationMetadata, ConversationRelocation,
    LocalHarnessSessionMetadata, NativeSessionReference,
};
use crate::external_sessions::types::ExternalSessionSource;
use crate::provider_launcher::types::LocalBackendId;
use crate::providers::types::GenerationMetadata;

/// The title of a conversation that has none yet.
pub const UNTITLED: &str = "Untitled conversation";

static SAFE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^chat_[A-Za-z0-9-]+$").expect("a valid pattern"));
static WORKSPACE_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-f0-9]{16}$").expect("a valid pattern"));

/// Whether `id` can name a conversation folder: `chat_` and letters, digits or dashes.
pub fn is_safe_conversation_id(id: &str) -> bool {
    SAFE_ID.is_match(id)
}

/// `safeString`: text that is not blank, returned as it is.
fn safe_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !js::trim(text).is_empty())
}

/// `Number.isInteger(value) && value >= 0`, as a count. A JavaScript integer too large for
/// 64 bits is not accepted.
fn non_negative_integer(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number.is_finite()
        && number.fract() == 0.0
        && (0.0..18_446_744_073_709_551_616.0).contains(&number))
    .then_some(number as u64)
}

/// `Number.isInteger(value)`, as a signed integer.
fn integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.is_finite()
        && number.fract() == 0.0
        && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&number))
    .then_some(number as i64)
}

/// `String(value)` for a JSON value, `undefined` included.
pub(crate) fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// JavaScript truthiness of a JSON value; an absent value is falsy.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn is_one(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64) == Some(1.0)
}

/// Reads the rolling summary of a local conversation; anything malformed is none.
pub fn parse_context_checkpoint(value: Option<&Value>) -> Option<ConversationContextCheckpoint> {
    let record = value?.as_object()?;
    if !is_one(record.get("version")) {
        return None;
    }
    let model_id = safe_string(record.get("modelId"))?;
    let transcript_hash = safe_string(record.get("transcriptHash"))?;
    let summary = safe_string(record.get("summary"))?;
    let updated_at = safe_string(record.get("updatedAt"))?;
    let context_length = match record.get("contextLength") {
        Some(Value::Null) => None,
        other => Some(non_negative_integer(other).filter(|length| *length > 0)?),
    };
    let through_message_count = non_negative_integer(record.get("throughMessageCount"))?;
    let optional = |key: &str| -> Option<Option<u64>> {
        match record.get(key) {
            None => Some(None),
            other => non_negative_integer(other).map(Some),
        }
    };
    Some(ConversationContextCheckpoint {
        version: 1,
        model_id: model_id.to_string(),
        context_length,
        through_message_count,
        transcript_hash: transcript_hash.to_string(),
        summary: summary.to_string(),
        active_window_chars: optional("activeWindowChars")?,
        response_chars_covered: optional("responseCharsCovered")?,
        updated_at: updated_at.to_string(),
    })
}

/// Reads what is needed to continue a local harness session; anything malformed is none.
pub fn parse_local_harness_session(value: Option<&Value>) -> Option<LocalHarnessSessionMetadata> {
    let record = value?.as_object()?;
    if !is_one(record.get("version")) {
        return None;
    }
    let session_id = safe_string(record.get("sessionId"))?;
    let harness_version = safe_string(record.get("harnessVersion"))?;
    let route_fingerprint = safe_string(record.get("routeFingerprint"))?;
    let transcript_hash = safe_string(record.get("transcriptHash"))?;
    let updated_at = safe_string(record.get("updatedAt"))?;
    let through_message_count = non_negative_integer(record.get("throughMessageCount"))?;
    Some(LocalHarnessSessionMetadata {
        version: 1,
        session_id: session_id.to_string(),
        harness_version: harness_version.to_string(),
        route_fingerprint: route_fingerprint.to_string(),
        through_message_count,
        transcript_hash: transcript_hash.to_string(),
        updated_at: updated_at.to_string(),
    })
}

fn parse_import_source(value: Option<&Value>) -> Option<ConversationImportSource> {
    let record = value?.as_object()?;
    Some(ConversationImportSource {
        source: safe_string(record.get("source"))?.to_string(),
        session_id: safe_string(record.get("sessionId"))?.to_string(),
    })
}

/// A generation report kept with a message: the reference keeps any object whose `modelId`
/// and `rawOutput` are text. One that does not fit the typed report is left out.
fn parse_generation_metadata(value: Option<&Value>) -> Option<GenerationMetadata> {
    let record = value?.as_object()?;
    record.get("modelId")?.as_str()?;
    record.get("rawOutput")?.as_str()?;
    serde_json::from_value(Value::Object(record.clone())).ok()
}

/// Reads the dialogue: every entry must have a role of `user` or `assistant` and text
/// content, or there is no dialogue at all.
pub fn parse_messages(value: Option<&Value>) -> Option<Vec<ConversationMessage>> {
    let items = value?.as_array()?;
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        let record = item.as_object()?;
        let role = match record.get("role").and_then(Value::as_str) {
            Some("user") => ConversationMessageRole::User,
            Some("assistant") => ConversationMessageRole::Assistant,
            _ => return None,
        };
        let content = record.get("content")?.as_str()?;
        messages.push(ConversationMessage {
            generation_metadata: parse_generation_metadata(record.get("generationMetadata")),
            role,
            content: content.to_string(),
            activity_summary: safe_string(record.get("activitySummary")).map(str::to_string),
            submitted_content: record
                .get("submittedContent")
                .and_then(Value::as_str)
                .map(str::to_string),
            turn_id: integer(record.get("turnId")),
            created_at: record.get("createdAt").and_then(Value::as_f64),
        });
    }
    Some(messages)
}

fn parse_native_session(value: &Value) -> Option<NativeSessionReference> {
    let record = value.as_object()?;
    let source = ExternalSessionSource::from_id(&js_string(record.get("source")))?;
    let session_id = safe_string(record.get("sessionId"))?;
    let through_message_count = match record.get("throughMessageCount") {
        None => None,
        other => Some(non_negative_integer(other)?),
    };
    let transcript_hash = match record.get("transcriptHash") {
        None => None,
        other => Some(safe_string(other)?.to_string()),
    };
    Some(NativeSessionReference {
        source,
        session_id: session_id.to_string(),
        model_id: record
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::to_string),
        through_message_count,
        transcript_hash,
    })
}

/// Reads conversation metadata, filling what is missing as the reference does; `None` when
/// it is not an object or names a version other than 1.
pub fn parse_metadata(value: Option<&Value>, fallback_id: &str) -> Option<ConversationMetadata> {
    let record = value?.as_object()?;
    if record
        .get("version")
        .is_some_and(|version| version.as_f64() != Some(1.0))
    {
        return None;
    }
    let text = |key: &str| safe_string(record.get(key)).map(str::to_string);
    let created_at = text("createdAt").unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string());
    let message_count = match record.get("messageCount").and_then(Value::as_f64) {
        Some(count) if count.is_finite() && count.fract() == 0.0 => count.max(0.0) as u64,
        _ => 0,
    };
    let relocated_from = record
        .get("relocatedFrom")
        .and_then(Value::as_object)
        .and_then(|relocation| {
            let key = js_string(relocation.get("workspaceKey"));
            let conversation_id = relocation.get("conversationId")?.as_str()?;
            (WORKSPACE_KEY.is_match(&key) && is_safe_conversation_id(conversation_id)).then(|| {
                ConversationRelocation {
                    workspace_key: key,
                    conversation_id: conversation_id.to_string(),
                }
            })
        });
    Some(ConversationMetadata {
        version: 1,
        id: text("id").unwrap_or_else(|| fallback_id.to_string()),
        title: text("title").unwrap_or_else(|| UNTITLED.to_string()),
        updated_at: text("updatedAt").unwrap_or_else(|| created_at.clone()),
        created_at,
        provider_id: record
            .get("providerId")
            .and_then(Value::as_str)
            .map(str::to_string),
        model_id: text("modelId").unwrap_or_else(|| "unknown".to_string()),
        backend_kind: record
            .get("backendKind")
            .and_then(Value::as_str)
            .map(str::to_string),
        reasoning: text("reasoning"),
        local_backend: record
            .get("localBackend")
            .and_then(Value::as_str)
            .and_then(LocalBackendId::from_id),
        local_context_checkpoint: parse_context_checkpoint(record.get("localContextCheckpoint")),
        local_harness_session: parse_local_harness_session(record.get("localHarnessSession")),
        message_count,
        parent_conversation_id: record
            .get("parentConversationId")
            .and_then(Value::as_str)
            .filter(|id| is_safe_conversation_id(id))
            .map(str::to_string),
        parent_checkpoint_id: record
            .get("parentCheckpointId")
            .and_then(Value::as_str)
            .map(str::to_string),
        imported_from: parse_import_source(record.get("importedFrom")),
        workspace_root: text("workspaceRoot"),
        original_workspace_root: text("originalWorkspaceRoot"),
        relocated_from,
        last_activity_at: text("lastActivityAt").filter(|at| {
            crate::time::parse_iso(at, crate::time::Zone::UTC).is_some_and(f64::is_finite)
        }),
        native_sessions: record
            .get("nativeSessions")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().filter_map(parse_native_session).collect()),
    })
}

/// Every metadata key, in the order the reference's reader builds them.
pub const METADATA_KEYS: [&str; 21] = [
    "version",
    "id",
    "title",
    "createdAt",
    "updatedAt",
    "providerId",
    "modelId",
    "backendKind",
    "reasoning",
    "localBackend",
    "localContextCheckpoint",
    "localHarnessSession",
    "messageCount",
    "workspaceRoot",
    "originalWorkspaceRoot",
    "lastActivityAt",
    "relocatedFrom",
    "nativeSessions",
    "parentConversationId",
    "parentCheckpointId",
    "importedFrom",
];

/// The metadata key named `key`, as the `'static` name in [`METADATA_KEYS`].
pub fn metadata_key(key: &str) -> Option<&'static str> {
    METADATA_KEYS.iter().copied().find(|known| *known == key)
}

fn file_value<T: serde::Serialize>(value: &T) -> Value {
    ubume_json::to_value(value).unwrap_or(Value::Null)
}

fn optional_text(text: &Option<String>) -> Option<Value> {
    text.as_ref().map(|text| Value::String(text.clone()))
}

/// The value of one metadata key as it is written; `None` when the key is absent.
fn metadata_field(metadata: &ConversationMetadata, key: &str) -> Option<Value> {
    match key {
        "version" => Some(Value::from(metadata.version)),
        "id" => Some(Value::String(metadata.id.clone())),
        "title" => Some(Value::String(metadata.title.clone())),
        "createdAt" => Some(Value::String(metadata.created_at.clone())),
        "updatedAt" => Some(Value::String(metadata.updated_at.clone())),
        "providerId" => Some(optional_text(&metadata.provider_id).unwrap_or(Value::Null)),
        "modelId" => Some(Value::String(metadata.model_id.clone())),
        "backendKind" => Some(optional_text(&metadata.backend_kind).unwrap_or(Value::Null)),
        "reasoning" => optional_text(&metadata.reasoning),
        "localBackend" => metadata.local_backend.as_ref().map(file_value),
        "localContextCheckpoint" => metadata.local_context_checkpoint.as_ref().map(file_value),
        "localHarnessSession" => metadata.local_harness_session.as_ref().map(file_value),
        "messageCount" => Some(Value::from(metadata.message_count)),
        "workspaceRoot" => optional_text(&metadata.workspace_root),
        "originalWorkspaceRoot" => optional_text(&metadata.original_workspace_root),
        "lastActivityAt" => optional_text(&metadata.last_activity_at),
        "relocatedFrom" => metadata.relocated_from.as_ref().map(file_value),
        "nativeSessions" => metadata.native_sessions.as_ref().map(file_value),
        "parentConversationId" => optional_text(&metadata.parent_conversation_id),
        "parentCheckpointId" => optional_text(&metadata.parent_checkpoint_id),
        "importedFrom" => metadata.imported_from.as_ref().map(file_value),
        _ => None,
    }
}

/// The keys `metadata` holds, in the reader's order.
pub fn present_metadata_keys(metadata: &ConversationMetadata) -> Vec<&'static str> {
    METADATA_KEYS
        .iter()
        .copied()
        .filter(|key| metadata_field(metadata, key).is_some())
        .collect()
}

/// Metadata as the reference writes it: the keys named in `order` first, in that order, then
/// any other key it holds in the reader's order. Absent keys are left out wherever they are
/// named.
pub fn metadata_value(metadata: &ConversationMetadata, order: &[&str]) -> Value {
    let mut object = Object::new();
    for key in order.iter().copied().chain(METADATA_KEYS) {
        if object.contains_key(key) {
            continue;
        }
        if let Some(value) = metadata_field(metadata, key) {
            object.insert(key.to_string(), value);
        }
    }
    Value::Object(object)
}

/// A message as a save writes it: an empty activity summary is left out.
pub fn saved_message_value(message: &ConversationMessage) -> Value {
    message_value(message, true)
}

/// A message as it stands in a record, every present field included, in the order the
/// reader builds it.
pub fn record_message_value(message: &ConversationMessage) -> Value {
    message_value(message, false)
}

fn message_value(message: &ConversationMessage, saving: bool) -> Value {
    let mut object = Object::new();
    object.insert("role".into(), file_value(&message.role));
    object.insert("content".into(), Value::String(message.content.clone()));
    if let Some(summary) = &message.activity_summary
        && (!saving || !summary.is_empty())
    {
        object.insert("activitySummary".into(), Value::String(summary.clone()));
    }
    if let Some(metadata) = &message.generation_metadata {
        object.insert("generationMetadata".into(), file_value(metadata));
    }
    if let Some(submitted) = &message.submitted_content {
        object.insert("submittedContent".into(), Value::String(submitted.clone()));
    }
    if let Some(turn_id) = message.turn_id {
        object.insert("turnId".into(), Value::from(turn_id));
    }
    if let Some(created_at) = message.created_at {
        object.insert(
            "createdAt".into(),
            serde_json::Number::from_f64(created_at).map_or(Value::Null, Value::Number),
        );
    }
    Value::Object(object)
}

/// The title of a conversation: its first user message with any text, made into one line.
pub fn title_from_messages(messages: &[ConversationMessage]) -> String {
    messages
        .iter()
        .find(|message| {
            message.role == ConversationMessageRole::User && !js::trim(&message.content).is_empty()
        })
        .map_or_else(
            || UNTITLED.to_string(),
            |message| ubume_text::title_from_text(&message.content, 72),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(text: &str) -> Value {
        ubume_json::parse(text).unwrap()
    }

    #[test]
    fn metadata_fills_what_is_missing() {
        let metadata = parse_metadata(Some(&value("{}")), "chat_x").unwrap();
        assert_eq!(metadata.id, "chat_x");
        assert_eq!(metadata.title, UNTITLED);
        assert_eq!(metadata.created_at, "1970-01-01T00:00:00.000Z");
        assert_eq!(metadata.updated_at, metadata.created_at);
        assert_eq!(metadata.model_id, "unknown");
        assert!(parse_metadata(Some(&value(r#"{"version":2}"#)), "chat_x").is_none());
        assert!(parse_metadata(Some(&value("[]")), "chat_x").is_none());
        assert_eq!(
            parse_metadata(Some(&value(r#"{"messageCount":-4}"#)), "chat_x")
                .unwrap()
                .message_count,
            0
        );
    }

    #[test]
    fn keys_not_in_the_order_go_last_in_reader_order() {
        let metadata = parse_metadata(
            Some(&value(
                r#"{"id":"chat_a","parentConversationId":"chat_b","workspaceRoot":"/w"}"#,
            )),
            "chat_a",
        )
        .unwrap();
        let order = present_metadata_keys(&metadata);
        let mut written = metadata.clone();
        written.original_workspace_root = Some("/w".into());
        written.last_activity_at = Some("2026-01-01T00:00:00.000Z".into());
        let keys: Vec<String> = metadata_value(&written, &order)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys[keys.len() - 4..],
            [
                "workspaceRoot",
                "parentConversationId",
                "originalWorkspaceRoot",
                "lastActivityAt"
            ]
        );
        assert_eq!(metadata_key("title"), Some("title"));
        assert_eq!(metadata_key("other"), None);
    }

    #[test]
    fn strings_are_made_as_javascript_makes_them() {
        assert_eq!(js_string(Some(&value("[\"a\",null,[1,2]]"))), "a,,1,2");
        assert_eq!(js_string(None), "undefined");
        assert!(truthy(Some(&value("[]"))) && !truthy(Some(&value("0"))));
    }
}
