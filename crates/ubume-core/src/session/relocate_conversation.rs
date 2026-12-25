//! Copies a saved conversation into another workspace.

use std::fs;
use std::sync::Arc;

use crate::clock::Clock;
use crate::host::Host;
use crate::node_error::path_error_message;
use crate::session::event_ids::EventIds;
use crate::session::restore_conversation::hydrate_conversation_events;
use crate::session::session_catalog::{UbumeSessionRef, idle_snapshot, read_owned_conversation};
use crate::workspace::conversation_store::{
    ConversationRelocation, ConversationRoute, ConversationStore, ConversationStoreOptions,
};
use crate::workspace::workspace_root::strip_verbatim_prefix;

/// Where a relocated conversation was saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocatedConversation {
    /// The destination folder, with symbolic links resolved.
    pub folder: String,
    /// The new conversation's id.
    pub id: String,
}

/// What a relocation reads the time from and how it names the new conversation.
#[derive(Default)]
pub struct RelocateOptions {
    /// The clock dates are read from; the system clock by default.
    pub clock: Option<Arc<dyn Clock>>,
    /// Makes the part of the new id after `chat_`; a random UUID by default.
    pub id_factory: Option<Box<dyn FnMut() -> String + Send>>,
}

/// Copies the conversation `reference` into the workspace folder `destination`: an explicit
/// copy, never an in-place path migration. No execution grants survive relocation. The copy
/// remembers where it came from and the folder the conversation was first saved in.
pub fn relocate_conversation(
    host: &Host,
    ids: &EventIds,
    reference: &UbumeSessionRef,
    destination: &str,
    options: RelocateOptions,
) -> Result<RelocatedConversation, String> {
    let resolved = if destination.is_empty() {
        std::path::PathBuf::from(&host.cwd)
    } else if host.flavor().is_absolute(destination) {
        std::path::PathBuf::from(destination)
    } else {
        std::path::PathBuf::from(host.flavor().join(&[&host.cwd, destination]))
    };
    let folder = strip_verbatim_prefix(
        &fs::canonicalize(&resolved)
            .map_err(|error| path_error_message(&error, "lstat", destination))?
            .to_string_lossy(),
    );
    let is_directory = fs::metadata(&folder)
        .map_err(|error| path_error_message(&error, "stat", &folder))?
        .is_dir();
    if !is_directory {
        return Err("Select an existing project directory.".to_string());
    }
    let original = read_owned_conversation(host, reference)?;
    let clock: Arc<dyn Clock> = options
        .clock
        .unwrap_or_else(|| Arc::new(crate::clock::SystemClock));
    let mut store = ConversationStore::new(
        host,
        &folder,
        ConversationStoreOptions {
            ownership: true,
            clock: Some(Arc::clone(&clock)),
            id_factory: options.id_factory,
            ..ConversationStoreOptions::default()
        },
    );
    let outcome = copy_into(&mut store, &original, reference, ids, clock.as_ref());
    let released = store.release();
    let id = outcome?;
    released?;
    Ok(RelocatedConversation { folder, id })
}

/// Creates and saves the copy; its id.
fn copy_into(
    store: &mut ConversationStore,
    original: &crate::workspace::conversation_store::ConversationRecord,
    reference: &UbumeSessionRef,
    ids: &EventIds,
    clock: &dyn Clock,
) -> Result<String, String> {
    let metadata = &original.metadata;
    let mut record = store.create_conversation(ConversationRoute {
        provider_id: metadata.provider_id.clone(),
        model_id: metadata.model_id.clone(),
        backend_kind: metadata.backend_kind.clone(),
        reasoning: metadata.reasoning.clone(),
        local_backend: metadata.local_backend,
    })?;
    record.metadata.title = metadata.title.clone();
    record.metadata.original_workspace_root = metadata
        .original_workspace_root
        .clone()
        .or_else(|| metadata.workspace_root.clone())
        .or_else(|| reference.workspace_root.clone());
    record.metadata.relocated_from = Some(ConversationRelocation {
        workspace_key: reference.workspace_key.clone(),
        conversation_id: reference.conversation_id.clone(),
    });
    store.note_assigned(&record.metadata.id, "relocatedFrom");
    record.messages = original.messages.clone();
    if let Some(session) = &original.session {
        record.session = Some(idle_snapshot(
            hydrate_conversation_events(original, ids, clock),
            session.history.clone(),
        ));
    }
    store
        .save(&record)
        .map_err(|error| error.message().to_string())?;
    Ok(record.metadata.id)
}
