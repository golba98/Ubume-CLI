//! Helpers of the conversation tests: saved chats on a throwaway home, and what the
//! application says and saves.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::fs;
use std::path::Path;
use std::sync::Arc;

use ubume_cli::app::App;
use ubume_core::Host;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationRecord, ConversationRoute,
    ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::workspace_root::resolve_workspace_root;

/// A message of the dialogue.
pub fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content: content.to_string(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

/// What the user wrote.
pub fn user(content: &str) -> ConversationMessage {
    message(ConversationMessageRole::User, content)
}

/// What the assistant answered.
pub fn assistant(content: &str) -> ConversationMessage {
    message(ConversationMessageRole::Assistant, content)
}

/// The workspace the tests' applications open.
pub fn workspace(host: &Host) -> String {
    resolve_workspace_root(host)
}

/// A store of the workspace, as the application's own is made, with ids named by `suffix`.
pub fn store(host: &Host, suffix: &'static str) -> ConversationStore {
    ConversationStore::new(
        host,
        &workspace(host),
        ConversationStoreOptions {
            ownership: false,
            id_factory: Some(Box::new(move || suffix.to_string())),
            clock: Some(Arc::new(ManualClock::new(1_764_000_000_000.0)) as Arc<dyn Clock>),
            ..ConversationStoreOptions::default()
        },
    )
}

/// Saves the chat `chat_<suffix>` with a prompt and an answer, as the reference's fixture does.
pub fn seed(host: &Host, suffix: &'static str) -> ConversationRecord {
    let mut store = store(host, suffix);
    let mut record = store
        .create_conversation(ConversationRoute {
            provider_id: Some("openai".to_string()),
            model_id: "gpt-5.4".to_string(),
            backend_kind: Some("codex-cli-auth".to_string()),
            reasoning: None,
            local_backend: None,
        })
        .expect("created");
    record.metadata.title = format!("TITLE_{}", suffix.to_uppercase());
    record.messages = vec![
        user(&format!("{suffix}_PROMPT")),
        assistant(&format!("{suffix}_ANSWER")),
    ];
    store.save(&record).expect("saved");
    record
}

/// The notices of the transcript, as `(title, content)`, errors marked.
pub fn notices(app: &App) -> Vec<(String, String)> {
    app.session
        .latest()
        .static_events
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::System(event) => Some((event.title.clone(), event.content.clone())),
            TimelineEvent::Error(event) => {
                Some((format!("error: {}", event.title), event.content.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The titles of the notices.
pub fn titles(app: &App) -> Vec<String> {
    notices(app).into_iter().map(|(title, _)| title).collect()
}

/// The text of a saved conversation's file.
pub fn snapshot_text(host: &Host, id: &str) -> String {
    let path = store(host, "unused").location(id).expect("a location");
    fs::read_to_string(Path::new(&path)).expect("a saved snapshot")
}

/// The saved conversation, read by a store of its own.
pub fn load(host: &Host, id: &str) -> Option<ConversationRecord> {
    store(host, "unused").load(id)
}
