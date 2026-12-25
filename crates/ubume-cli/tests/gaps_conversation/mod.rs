//! Helpers of the second-look tests of the conversation hooks: saved chats on a throwaway
//! home, other processes holding locks, and what the application says and saves.
#![cfg_attr(windows, allow(unused_imports, unused_variables))]
#![allow(dead_code, reason = "each test file uses some of these")]

use std::fs;
use std::path::Path;
use std::sync::Arc;

use ubume_cli::app::App;
use ubume_core::Host;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::checkpoints::CheckpointStore;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationRecord, ConversationRoute,
    ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::ownership::{
    OwnershipLease, ProcessIdentity, acquire_ownership_as, inspect_ownership,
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

/// A store of the workspace for `root`, with ids named by `suffix`.
pub fn store_in(host: &Host, root: &str, suffix: &'static str) -> ConversationStore {
    ConversationStore::new(
        host,
        root,
        ConversationStoreOptions {
            ownership: false,
            id_factory: Some(Box::new(move || suffix.to_string())),
            clock: Some(Arc::new(ManualClock::new(1_764_000_000_000.0)) as Arc<dyn Clock>),
            ..ConversationStoreOptions::default()
        },
    )
}

/// A store of the application's workspace.
pub fn store(host: &Host, suffix: &'static str) -> ConversationStore {
    store_in(host, &workspace(host), suffix)
}

/// Saves the chat `chat_<suffix>` in `root` with a prompt and an answer.
pub fn seed_in(host: &Host, root: &str, suffix: &'static str) -> ConversationRecord {
    let mut store = store_in(host, root, suffix);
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

/// Saves the chat `chat_<suffix>` in the application's workspace.
pub fn seed(host: &Host, suffix: &'static str) -> ConversationRecord {
    seed_in(host, &workspace(host), suffix)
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

/// The content of the notice with this title, if there is one.
pub fn notice(app: &App, title: &str) -> Option<String> {
    notices(app)
        .into_iter()
        .find(|(found, _)| found == title)
        .map(|(_, content)| content)
}

/// The id of the conversation the application holds.
pub fn active_id(app: &App) -> Option<String> {
    app.state
        .active_conversation
        .as_ref()
        .map(|conversation| conversation.metadata.id.clone())
}

/// Whether the application's own workspace has a lock on `resource`.
pub fn locked(host: &Host, resource: &str) -> bool {
    locked_in(host, &workspace(host), resource)
}

/// Whether `root` has a lock on `resource`.
pub fn locked_in(host: &Host, root: &str, resource: &str) -> bool {
    inspect_ownership(host, root, resource)
        .expect("inspected")
        .locked
}

/// Whether the screen shows `text`.
pub fn on_screen(grid: &ubume_testkit::Grid, text: &str) -> bool {
    grid.text().iter().any(|row| row.contains(text))
}

/// A lease on `resource` held by another living process (this process's parent).
#[cfg(unix)]
pub fn other_process_holds(host: &Host, root: &str, resource: &str) -> OwnershipLease {
    let identity = ProcessIdentity {
        pid: std::os::unix::process::parent_id(),
        hostname: ubume_core::workspace::ownership::hostname(),
        start_time: None,
    };
    acquire_ownership_as(
        host,
        root,
        resource,
        &identity,
        "another-process",
        "2026-01-01T00:00:00.000Z",
    )
    .expect("the lease is free")
}

/// Where a conversation's checkpoints are kept.
pub fn checkpoint_dir(host: &Host, id: &str) -> String {
    CheckpointStore::new(host, &workspace(host), id, None)
        .expect("a store")
        .directory
}

/// Writes a file and the folders it is in.
pub fn write(path: &str, text: &str) {
    let path = Path::new(path);
    fs::create_dir_all(path.parent().expect("a folder")).expect("created");
    fs::write(path, text).expect("written");
}

/// The folder a conversation is saved in.
pub fn conversation_dir(host: &Host, id: &str) -> std::path::PathBuf {
    let path = store(host, "unused").location(id).expect("a location");
    Path::new(&path).parent().expect("a folder").to_path_buf()
}

/// Makes saving `id` fail: a file stands where its folder should be.
pub fn break_saving(host: &Host, id: &str) {
    let folder = conversation_dir(host, id);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.parent().expect("a parent")).expect("created");
    fs::write(&folder, "a file where the folder should be").expect("written");
}

/// The saved conversation, read by a store of its own.
pub fn load(host: &Host, id: &str) -> Option<ConversationRecord> {
    store(host, "unused").load(id)
}
