//! What the session panels' replay tests share: the layout and catalog records the parity
//! scripts write, and their conversion to the application's types.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ubume_core::Platform;
use ubume_core::external_sessions::types::{ExternalSessionSource, ExternalSessionSummary};
use ubume_core::provider_launcher::types::LocalBackendId;
use ubume_core::session::session_catalog::{
    NativeSessionRef, SessionAction, SessionCatalogResult, SessionRef, SessionSource,
    SessionSummary, UbumeSessionRef,
};
use ubume_core::time::Zone;
use ubume_core::workspace::conversation_store::ConversationListEntry;
use ubume_core::{Env, Host};
use ubume_ui::layout::{LayoutMode, PanelLayout};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PanelLayoutJson {
    pub mode: String,
    pub available_rows: usize,
    pub available_cols: usize,
}

/// The panel layout a record holds.
pub fn panel_layout(json: &PanelLayoutJson) -> PanelLayout {
    PanelLayout {
        mode: match json.mode.as_str() {
            "compact" => LayoutMode::Compact,
            "regular" => LayoutMode::Regular,
            _ => LayoutMode::Expanded,
        },
        available_rows: json.available_rows,
        available_cols: json.available_cols,
    }
}

/// A Linux host for the row texts and the conversion of conversations.
pub fn host() -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/me",
        "/work/app",
    )
}

/// The zone a record was written in.
pub fn zone(offset_minutes: i32) -> Zone {
    Zone::fixed_minutes(offset_minutes)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// A native session from its record.
pub fn native(value: &Value) -> ExternalSessionSummary {
    serde_json::from_value(value.clone()).expect("a native session")
}

/// A catalog entry from the reference's record of it.
pub fn session(value: &Value) -> SessionSummary {
    let reference = &value["ref"];
    let session_ref = if reference["kind"] == "ubume" {
        SessionRef::Ubume(UbumeSessionRef {
            conversation_id: text(reference, "conversationId").unwrap_or_default(),
            workspace_root: text(reference, "workspaceRoot"),
            workspace_key: text(reference, "workspaceKey").unwrap_or_default(),
        })
    } else {
        SessionRef::Native(NativeSessionRef {
            source: ExternalSessionSource::from_id(&text(reference, "source").unwrap_or_default())
                .expect("a native source"),
            session_id: text(reference, "sessionId").unwrap_or_default(),
            workspace_root: text(reference, "workspaceRoot"),
        })
    };
    let source = text(value, "source").unwrap_or_default();
    SessionSummary {
        key: text(value, "key").unwrap_or_default(),
        session_ref,
        source: if source == "ubume" {
            SessionSource::Ubume
        } else {
            SessionSource::External(
                ExternalSessionSource::from_id(&source).expect("a native source"),
            )
        },
        provider_id: text(value, "providerId"),
        workspace_root: text(value, "workspaceRoot"),
        model_id: text(value, "modelId"),
        local_backend: text(value, "localBackend")
            .and_then(|backend| LocalBackendId::from_id(&backend)),
        title: text(value, "title").unwrap_or_default(),
        updated_at: text(value, "updatedAt").unwrap_or_default(),
        message_count: value.get("messageCount").and_then(Value::as_u64),
        actions: value["actions"]
            .as_array()
            .map(|actions| {
                actions
                    .iter()
                    .filter_map(|action| action.as_str().and_then(SessionAction::from_id))
                    .collect()
            })
            .unwrap_or_default(),
        conversation: value
            .get("conversation")
            .filter(|conversation| !conversation.is_null())
            .map(|conversation| {
                serde_json::from_value::<ConversationListEntry>(conversation.clone())
                    .expect("a conversation")
            }),
        native: value
            .get("native")
            .filter(|native| !native.is_null())
            .map(native),
    }
}

/// A catalog from the reference's record of it.
pub fn catalog(value: &Value) -> SessionCatalogResult {
    SessionCatalogResult {
        sessions: value["sessions"]
            .as_array()
            .map(|sessions| sessions.iter().map(session).collect())
            .unwrap_or_default(),
        errors: value["errors"]
            .as_array()
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(|error| error.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}
