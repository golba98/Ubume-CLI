//! The conversation store of one workspace: saves are whole-snapshot atomic replacements,
//! and ownership leases, when enabled, are taken and given up by the caller around changes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use ubume_json::{Object, Value};

use super::codec::{
    UNTITLED, is_safe_conversation_id, metadata_key, metadata_value, parse_messages,
    parse_metadata, present_metadata_keys, record_message_value, saved_message_value,
    title_from_messages, truthy,
};
use super::json_error::parse_json;
use super::layout::reference_layout;
use super::session::{SessionFills, parse_session};
use super::{ConversationListEntry, ConversationMetadata, ConversationRecord};
use crate::clock::{Clock, SystemClock};
use crate::config::atomic_file::create_private_dir_all;
use crate::host::Host;
use crate::provider_launcher::types::LocalBackendId;
use crate::session::types::TimelineEvent;
use crate::session::workbench::WorkbenchSnapshot;
use crate::workspace::app_data::{
    resolve_legacy_codexa_data_dir, resolve_legacy_conversation_dir,
    resolve_ubume_conversation_dir, workspace_storage_key,
};
use crate::workspace::checkpoints::sys;
use crate::workspace::ownership::{OwnershipError, OwnershipLease, acquire_ownership};
use crate::workspace::workspace_files::{node_fs_error, node_read_file_error};

/// Why a store operation failed.
#[derive(Debug, Clone, PartialEq)]
pub enum StoreError {
    /// The conversation's lease could not be taken.
    Ownership(OwnershipError),
    /// Anything else, with the message the reference gives.
    Failed(String),
}

impl StoreError {
    /// The message to show.
    pub fn message(&self) -> &str {
        match self {
            StoreError::Ownership(error) => error.message(),
            StoreError::Failed(message) => message,
        }
    }

    /// The process exit code this error calls for: 3 when another process holds the lease,
    /// else 1.
    pub fn exit_code(&self) -> i32 {
        match self {
            StoreError::Ownership(error) => error.exit_code(),
            StoreError::Failed(_) => 1,
        }
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for StoreError {}

impl From<String> for StoreError {
    fn from(message: String) -> StoreError {
        StoreError::Failed(message)
    }
}

/// Where a store's diagnostics go.
pub type DiagnosticSink = Box<dyn FnMut(&str) + Send>;

/// How a [`ConversationStore`] is set up. The default stores in the workspace's app data
/// without leases.
#[derive(Default)]
pub struct ConversationStoreOptions {
    /// Where conversations are stored; by default the workspace's chat folder in app data,
    /// which also records the workspace in a `workspace.json` beside it.
    pub root_dir: Option<String>,
    /// One older folder to read conversations from.
    pub legacy_root_dir: Option<String>,
    /// Older folders to read conversations from; wins over `legacy_root_dir`.
    pub legacy_root_dirs: Option<Vec<String>>,
    /// Whether saving takes the conversation's ownership lease.
    pub ownership: bool,
    /// The clock dates are read from.
    pub clock: Option<Arc<dyn Clock>>,
    /// Makes the part of a new conversation id after `chat_`; a random UUID by default.
    pub id_factory: Option<Box<dyn FnMut() -> String + Send>>,
    /// Receives every diagnostic.
    pub on_diagnostic: Option<DiagnosticSink>,
}

/// The route a new conversation starts on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConversationRoute {
    /// The provider's id, when known.
    pub provider_id: Option<String>,
    /// The model's id.
    pub model_id: String,
    /// How the provider is reached, when known.
    pub backend_kind: Option<String>,
    /// The reasoning level, when one was chosen.
    pub reasoning: Option<String>,
    /// The local server, for the local provider.
    pub local_backend: Option<LocalBackendId>,
}

/// A target conversation's lease, held without giving up the store's current one until it is
/// committed.
#[derive(Debug)]
pub struct PreparedLease {
    held: Option<(String, OwnershipLease)>,
    committed: bool,
}

impl PreparedLease {
    /// Makes the prepared lease the store's lease, giving up the one it held. Only the first
    /// call does anything.
    pub fn commit(&mut self, store: &mut ConversationStore) -> Result<(), String> {
        if self.committed {
            return Ok(());
        }
        if let Some(held) = self.held.take() {
            if let Err(message) = store.release() {
                self.held = Some(held);
                return Err(message);
            }
            store.lease = Some(held);
        }
        self.committed = true;
        Ok(())
    }

    /// Gives the prepared lease up unless it was committed.
    pub fn release(&mut self) -> Result<(), String> {
        if self.committed {
            return Ok(());
        }
        match self.held.as_mut() {
            Some((_, lease)) => lease.release(),
            None => Ok(()),
        }
    }
}

/// A workbench as it was read from a conversation's file.
#[derive(Debug, Clone)]
struct LoadedSession {
    original: Value,
    fills: SessionFills,
}

/// What reading a conversation gives: the record, whether its workspace root was added
/// because the stored metadata had none, and its workbench as it was in the file.
struct ReadRecord {
    record: ConversationRecord,
    added_workspace_root: bool,
    session: Option<LoadedSession>,
}

/// The last activity recorded for a conversation by this store: a hash of what counts as
/// activity, and when it last changed.
#[derive(Debug, Clone)]
struct Activity {
    hash: String,
    at: String,
}

/// A workspace's saved conversations: their canonical dialogue, metadata and workbench
/// snapshot, with optional ownership leases the caller takes and releases.
pub struct ConversationStore {
    host: Host,
    workspace: String,
    root_dir: String,
    legacy_root_dirs: Vec<String>,
    managed_root: bool,
    ownership: bool,
    lease: Option<(String, OwnershipLease)>,
    activities: HashMap<String, Activity>,
    /// The key order of each conversation's metadata as the caller's record holds it: keys
    /// it had when it was created or loaded, then keys added since, in the order added.
    key_orders: HashMap<String, Vec<&'static str>>,
    /// The metadata keys of each conversation the last [`ConversationStore::list`] returned,
    /// in the order the reference's listed object holds them.
    listed_orders: HashMap<String, Vec<&'static str>>,
    /// Keys a caller said it added to a record this store has not created or loaded.
    assigned: HashMap<String, Vec<&'static str>>,
    /// Each loaded conversation's workbench as it was in the file, with the keys filled in
    /// to read it, so a save writes it back as the reference would.
    sessions: HashMap<String, LoadedSession>,
    clock: Arc<dyn Clock>,
    id_factory: Box<dyn FnMut() -> String + Send>,
    on_diagnostic: DiagnosticSink,
}

impl std::fmt::Debug for ConversationStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConversationStore")
            .field("workspace", &self.workspace)
            .field("root_dir", &self.root_dir)
            .field("legacy_root_dirs", &self.legacy_root_dirs)
            .field("ownership", &self.ownership)
            .finish_non_exhaustive()
    }
}

/// Replaces `path` with `text` so readers see the old file or the new one, never part of
/// one. `durable` also flushes the file and its folder to disk; a rebuildable cache skips
/// that.
fn atomic_write(host: &Host, path: &str, text: &str, durable: bool) -> Result<(), String> {
    let temporary = format!("{path}.{}.tmp", uuid::Uuid::new_v4());
    let result = (|| -> Result<(), String> {
        let mut file = sys::create_file(Path::new(&temporary), 0o600, true)
            .map_err(|error| node_fs_error(&error, "open", &temporary, None))?;
        file.write_all(text.as_bytes())
            .map_err(|error| node_fs_error(&error, "write", &temporary, None))?;
        if durable {
            file.sync_all()
                .map_err(|error| node_fs_error(&error, "fsync", &temporary, None))?;
        }
        drop(file);
        fs::rename(&temporary, path)
            .map_err(|error| node_fs_error(&error, "rename", &temporary, Some(path)))?;
        if durable && !host.platform.is_windows() {
            let directory = host.flavor().dirname(path).to_string();
            let handle = fs::File::open(&directory)
                .map_err(|error| node_fs_error(&error, "open", &directory, None))?;
            handle
                .sync_all()
                .map_err(|error| node_fs_error(&error, "fsync", &directory, None))?;
        }
        Ok(())
    })();
    if Path::new(&temporary).exists() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `JSON.stringify(value, null, 2)` and a line break: how every store file is written.
fn file_text(value: &Value) -> String {
    format!("{}\n", ubume_json::stringify_pretty(value))
}

/// `JSON.parse` of a file's text, failing with an error worded like the reference's.
fn read_text(path: &str) -> Result<String, String> {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|error| node_read_file_error(&error, path))
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// `ino:size:mtimeNs:ctimeNs` of the snapshot: the summary cache is trusted only while it
/// still names this revision.
pub fn snapshot_revision(path: &str) -> Result<String, String> {
    sys::stat_revision(Path::new(path)).map_err(|error| node_fs_error(&error, "stat", path, None))
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A hash of what counts as activity in a record: its messages and its shell commands.
fn activity_hash(record: &ConversationRecord) -> String {
    let messages: Vec<Value> = record.messages.iter().map(record_message_value).collect();
    let shells: Vec<Value> = record
        .session
        .as_ref()
        .map(|session| {
            session
                .events
                .iter()
                .filter(|event| matches!(event, TimelineEvent::Shell(_)))
                .map(|event| ubume_json::to_value(event).unwrap_or(Value::Null))
                .collect()
        })
        .unwrap_or_default();
    sha256_hex(&ubume_json::stringify(&Value::Array(vec![
        Value::Array(messages),
        Value::Array(shells),
    ])))
}

impl ConversationStore {
    /// The store of the workspace at `workspace_root`.
    pub fn new(
        host: &Host,
        workspace_root: &str,
        options: ConversationStoreOptions,
    ) -> ConversationStore {
        let managed_root = options.root_dir.is_none();
        let root_dir = options
            .root_dir
            .unwrap_or_else(|| resolve_ubume_conversation_dir(host, workspace_root));
        let legacy_root_dirs = match (options.legacy_root_dirs, options.legacy_root_dir) {
            (Some(dirs), _) => dirs,
            (None, Some(dir)) if !dir.is_empty() => vec![dir],
            _ if managed_root => vec![
                resolve_legacy_conversation_dir(host, workspace_root),
                host.join(&[
                    &resolve_legacy_codexa_data_dir(host),
                    "workspaces",
                    &workspace_storage_key(workspace_root),
                    "conversations",
                ]),
            ],
            _ => Vec::new(),
        };
        ConversationStore {
            host: host.clone(),
            workspace: workspace_root.to_string(),
            root_dir,
            legacy_root_dirs,
            managed_root,
            ownership: options.ownership,
            lease: None,
            activities: HashMap::new(),
            key_orders: HashMap::new(),
            listed_orders: HashMap::new(),
            assigned: HashMap::new(),
            sessions: HashMap::new(),
            clock: options.clock.unwrap_or_else(|| Arc::new(SystemClock)),
            id_factory: options
                .id_factory
                .unwrap_or_else(|| Box::new(|| uuid::Uuid::new_v4().to_string())),
            on_diagnostic: options.on_diagnostic.unwrap_or_else(|| Box::new(|_| {})),
        }
    }

    /// The folder conversations are saved in.
    pub fn root_dir(&self) -> &str {
        &self.root_dir
    }

    fn now(&self) -> String {
        crate::time::to_iso_string(self.clock.now_ms()).unwrap_or_default()
    }

    fn diagnostic(&mut self, message: &str) {
        (self.on_diagnostic)(message);
    }

    fn join(&self, parts: &[&str]) -> String {
        self.host.join(parts)
    }

    /// Takes the conversation's lease when ownership is enabled, and keeps it until it is
    /// released or another conversation is taken.
    pub fn acquire(&mut self, id: &str) -> Result<(), StoreError> {
        if !self.ownership || self.lease.as_ref().is_some_and(|(held, _)| held == id) {
            return Ok(());
        }
        self.conversation_dir(id)?;
        let lease = acquire_ownership(&self.host, &self.workspace, id, self.clock.as_ref())
            .map_err(StoreError::Ownership)?;
        self.release()?;
        self.lease = Some((id.to_string(), lease));
        Ok(())
    }

    /// Takes a target conversation's lease without giving up the current one.
    pub fn prepare_lease(&mut self, id: &str) -> Result<PreparedLease, StoreError> {
        self.conversation_dir(id)?;
        if !self.ownership || self.lease.as_ref().is_some_and(|(held, _)| held == id) {
            return Ok(PreparedLease {
                held: None,
                committed: false,
            });
        }
        let lease = acquire_ownership(&self.host, &self.workspace, id, self.clock.as_ref())
            .map_err(StoreError::Ownership)?;
        Ok(PreparedLease {
            held: Some((id.to_string(), lease)),
            committed: false,
        })
    }

    /// Gives up this store's lease, if it still owns it. Calling it again does nothing.
    pub fn release(&mut self) -> Result<(), String> {
        if let Some((_, lease)) = self.lease.as_mut() {
            lease.release()?;
        }
        self.lease = None;
        Ok(())
    }

    /// The id of the conversation whose lease this store holds.
    pub fn leased(&self) -> Option<&str> {
        self.lease.as_ref().map(|(id, _)| id.as_str())
    }

    fn conversation_dir(&self, id: &str) -> Result<String, String> {
        if !is_safe_conversation_id(id) {
            return Err("Invalid conversation id.".to_string());
        }
        Ok(self.join(&[&self.root_dir, id]))
    }

    fn ensure_root(&self) -> Result<(), String> {
        create_private_dir_all(Path::new(&self.root_dir))
            .map_err(|error| node_fs_error(&error, "mkdir", &self.root_dir, None))?;
        if self.managed_root {
            let parent = self.host.flavor().dirname(&self.root_dir).to_string();
            let path = self.join(&[&parent, "workspace.json"]);
            if !exists(&path) {
                let value = ubume_json::json!({ "version": 1, "workspaceRoot": self.workspace });
                atomic_write(&self.host, &path, &file_text(&value), true)?;
            }
        }
        Ok(())
    }

    /// A new, unsaved conversation on `route`. Its folder's root is created, but nothing is
    /// written for the conversation until it is saved.
    pub fn create_conversation(
        &mut self,
        route: ConversationRoute,
    ) -> Result<ConversationRecord, String> {
        self.ensure_root()?;
        let id = format!("chat_{}", (self.id_factory)());
        let timestamp = self.now();
        let local = route.provider_id.as_deref() == Some("local");
        let metadata = ConversationMetadata {
            version: 1,
            id: id.clone(),
            title: UNTITLED.to_string(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
            provider_id: route.provider_id,
            model_id: route.model_id,
            backend_kind: route.backend_kind,
            reasoning: route.reasoning.filter(|reasoning| !reasoning.is_empty()),
            local_backend: if local {
                Some(route.local_backend.unwrap_or(LocalBackendId::LmStudio))
            } else {
                None
            },
            local_context_checkpoint: None,
            local_harness_session: None,
            message_count: 0,
            parent_conversation_id: None,
            parent_checkpoint_id: None,
            imported_from: None,
            workspace_root: Some(self.workspace.clone()),
            original_workspace_root: Some(self.workspace.clone()),
            relocated_from: None,
            last_activity_at: None,
            native_sessions: None,
        };
        self.key_orders.insert(id, present_metadata_keys(&metadata));
        Ok(ConversationRecord {
            metadata,
            messages: Vec::new(),
            session: None,
        })
    }

    /// Takes the lease when ownership is enabled and replaces the conversation's snapshot in
    /// one step. A failure to write the snapshot is an error; a failure to write the summary
    /// cache is only reported as a diagnostic.
    pub fn save(&mut self, record: &ConversationRecord) -> Result<(), StoreError> {
        let id = record.metadata.id.clone();
        self.acquire(&id)?;
        self.ensure_root()?;
        let dir = self.conversation_dir(&id)?;
        create_private_dir_all(Path::new(&dir))
            .map_err(|error| node_fs_error(&error, "mkdir", &dir, None))?;
        let messages: Vec<Value> = record.messages.iter().map(saved_message_value).collect();
        let mut previous_activity = self.activities.get(&id).cloned();
        if previous_activity.is_none()
            && exists(&self.location(&id)?)
            && let Some(ReadRecord {
                record: previous, ..
            }) = self.read_record(&id)
        {
            {
                previous_activity = Some(Activity {
                    hash: activity_hash(&previous),
                    at: previous
                        .metadata
                        .last_activity_at
                        .clone()
                        .unwrap_or_else(|| previous.metadata.updated_at.clone()),
                });
            }
        }
        let hash = activity_hash(record);
        let at = match previous_activity {
            Some(previous) if previous.hash == hash => previous.at,
            _ => self.now(),
        };
        let mut metadata = record.metadata.clone();
        if metadata.title == UNTITLED {
            metadata.title = title_from_messages(&record.messages);
        }
        metadata.updated_at = self.now();
        metadata.message_count = messages.len() as u64;
        metadata.original_workspace_root = record
            .metadata
            .original_workspace_root
            .clone()
            .or_else(|| record.metadata.workspace_root.clone())
            .or_else(|| Some(self.workspace.clone()));
        metadata.workspace_root = Some(self.workspace.clone());
        metadata.last_activity_at = Some(at.clone());
        let order = self.caller_key_order(&record.metadata);
        let metadata = metadata_value(&metadata, &order);

        let snapshot_path = self.join(&[&dir, "snapshot.json"]);
        if !self.activities.contains_key(&id) && exists(&snapshot_path) {
            let previous = parse_json(&read_text(&snapshot_path)?)?;
            if previous.is_null() {
                return Err("null is not an object (evaluating 'previous.session')"
                    .to_string()
                    .into());
            }
            let session = previous.get("session");
            if truthy(session) && session.is_some_and(|session| parse_session(session).is_err()) {
                self.preserve_snapshot(&id, &dir, &snapshot_path)?;
            }
        }
        let mut snapshot = Object::new();
        snapshot.insert("version".into(), Value::from(2));
        snapshot.insert("metadata".into(), metadata.clone());
        snapshot.insert("messages".into(), Value::Array(messages));
        if let Some(session) = &record.session {
            snapshot.insert("session".into(), self.written_session(&id, session)?);
        }
        atomic_write(
            &self.host,
            &snapshot_path,
            &file_text(&Value::Object(snapshot)),
            true,
        )?;
        self.activities.insert(id, Activity { hash, at });
        let summary = snapshot_revision(&snapshot_path).and_then(|revision| {
            let value =
                ubume_json::json!({ "version": 1, "revision": revision, "metadata": metadata });
            atomic_write(
                &self.host,
                &self.join(&[&dir, "summary.json"]),
                &file_text(&value),
                false,
            )
        });
        if let Err(message) = summary {
            self.diagnostic(&format!("Summary cache unavailable: {message}"));
        }
        Ok(())
    }

    /// The workbench of conversation `id` as a save writes it: values this store replaced
    /// with placeholders when it loaded the conversation are put back while unchanged, and
    /// keys are in the order the reference writes them.
    pub fn written_session(&self, id: &str, session: &WorkbenchSnapshot) -> Result<Value, String> {
        let mut written = session.to_json()?;
        let loaded = self.sessions.get(id);
        if let Some(loaded) = loaded {
            loaded.fills.restore(&mut written);
        }
        reference_layout(&mut written, loaded.map(|loaded| &loaded.original));
        Ok(written)
    }

    /// Copies a snapshot whose workbench data cannot be read aside before it is replaced, so
    /// that data is never lost.
    fn preserve_snapshot(
        &mut self,
        id: &str,
        dir: &str,
        snapshot_path: &str,
    ) -> Result<(), String> {
        let backup = self.join(&[
            dir,
            &format!("snapshot.recovery-{}.json", uuid::Uuid::new_v4()),
        ]);
        let bytes =
            fs::read(snapshot_path).map_err(|error| node_read_file_error(&error, snapshot_path))?;
        let mode = fs::metadata(snapshot_path)
            .map(|metadata| sys::mode_bits(&metadata))
            .unwrap_or(0o600);
        let copy =
            |error: io::Error| node_fs_error(&error, "copyfile", snapshot_path, Some(&backup));
        let mut file = sys::create_file(Path::new(&backup), mode, true).map_err(copy)?;
        file.write_all(&bytes).map_err(copy)?;
        file.sync_all()
            .map_err(|error| node_fs_error(&error, "fsync", &backup, None))?;
        drop(file);
        self.diagnostic(&format!(
            "Conversation {id}: original auxiliary data preserved at {backup}."
        ));
        Ok(())
    }

    /// Reads a conversation, current or legacy, without writing anything. An invalid or
    /// unreadable record is reported as a diagnostic and gives `None`.
    pub fn load(&mut self, id: &str) -> Option<ConversationRecord> {
        let ReadRecord {
            record,
            added_workspace_root,
            session,
        } = self.read_record(id)?;
        match session {
            Some(session) => self.sessions.insert(id.to_string(), session),
            None => self.sessions.remove(id),
        };
        let mut order = present_metadata_keys(&record.metadata);
        if added_workspace_root {
            // Loading put the workspace root after every key that was read.
            order.retain(|key| *key != "workspaceRoot");
            order.push("workspaceRoot");
        }
        self.assigned.remove(id);
        self.key_orders.insert(id.to_string(), order);
        Some(record)
    }

    /// Records that the caller added metadata key `key` (named as in the file, such as
    /// `localHarnessSession`) to conversation `id`'s record. A key a record did not have is
    /// written after the keys it had, as the reference's objects order them; keys added
    /// without this note follow in the reader's order. Unknown names are ignored.
    pub fn note_assigned(&mut self, id: &str, key: &str) {
        let Some(key) = metadata_key(key) else {
            return;
        };
        let order = match self.key_orders.get_mut(id) {
            Some(order) => order,
            None => self.assigned.entry(id.to_string()).or_default(),
        };
        if !order.contains(&key) {
            order.push(key);
        }
    }

    /// The key order of a record's metadata as the caller holds it, remembered for the next
    /// save: the order it had when it was created or loaded, then keys added since.
    fn caller_key_order(&mut self, metadata: &ConversationMetadata) -> Vec<&'static str> {
        let present = present_metadata_keys(metadata);
        let assigned = self.assigned.remove(&metadata.id).unwrap_or_default();
        let mut order = self.key_orders.remove(&metadata.id).unwrap_or_else(|| {
            present
                .iter()
                .copied()
                .filter(|key| !assigned.contains(key))
                .collect()
        });
        for key in assigned.into_iter().chain(present) {
            if !order.contains(&key) {
                order.push(key);
            }
        }
        self.key_orders.insert(metadata.id.clone(), order.clone());
        order
    }

    /// Reads a record, reporting diagnostics; with it, whether its workspace root was added
    /// because the stored metadata had none.
    fn read_record(&mut self, id: &str) -> Option<ReadRecord> {
        let mut diagnostics = Vec::new();
        let loaded = self.load_inner(id, &mut diagnostics);
        for message in &diagnostics {
            self.diagnostic(message);
        }
        match loaded {
            Ok(loaded) => Some(loaded),
            Err(message) => {
                self.diagnostic(&format!("Skipped conversation {id}: {message}"));
                None
            }
        }
    }

    /// The record as read, or why it could not be.
    fn load_inner(&self, id: &str, diagnostics: &mut Vec<String>) -> Result<ReadRecord, String> {
        let dir = self.read_directory(id)?;
        let snapshot_path = self.join(&[&dir, "snapshot.json"]);
        let snapshot = if exists(&snapshot_path) {
            parse_json(&read_text(&snapshot_path)?)?
        } else {
            Value::Null
        };
        let snapshot = truthy(Some(&snapshot)).then_some(snapshot);
        if let Some(snapshot) = &snapshot
            && snapshot.get("version").and_then(Value::as_f64) != Some(2.0)
        {
            return Err("Unsupported conversation snapshot version".to_string());
        }
        let raw_messages = match &snapshot {
            Some(snapshot) => snapshot.get("messages").cloned(),
            None => Some(parse_json(&read_text(
                &self.join(&[&dir, "messages.json"]),
            )?)?),
        };
        let messages = parse_messages(raw_messages.as_ref())
            .ok_or("messages.json is not a valid conversation message array")?;
        let mut metadata = match &snapshot {
            Some(snapshot) => Some(
                parse_metadata(snapshot.get("metadata"), id)
                    .ok_or("Invalid authoritative conversation metadata")?,
            ),
            None => None,
        };
        let metadata_path = self.join(&[&dir, "metadata.json"]);
        if snapshot.is_none() && exists(&metadata_path) {
            metadata = parse_metadata(Some(&parse_json(&read_text(&metadata_path)?)?), id);
        }
        let timestamp = self.now();
        let mut metadata = metadata.unwrap_or_else(|| ConversationMetadata {
            version: 1,
            id: id.to_string(),
            title: title_from_messages(&messages),
            created_at: timestamp.clone(),
            updated_at: timestamp,
            provider_id: None,
            model_id: "unknown".to_string(),
            backend_kind: None,
            reasoning: None,
            local_backend: None,
            local_context_checkpoint: None,
            local_harness_session: None,
            message_count: messages.len() as u64,
            parent_conversation_id: None,
            parent_checkpoint_id: None,
            imported_from: None,
            workspace_root: None,
            original_workspace_root: None,
            relocated_from: None,
            last_activity_at: None,
            native_sessions: None,
        });
        if metadata.id != id {
            return Err("Conversation identity does not match its directory".to_string());
        }
        metadata.message_count = messages.len() as u64;
        let added_workspace_root = self.managed_root && metadata.workspace_root.is_none();
        if self.managed_root {
            metadata.workspace_root = Some(self.workspace.clone());
        }
        let raw_session = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.get("session"));
        let parsed = raw_session.and_then(|session| parse_session(session).ok());
        if truthy(raw_session) && parsed.is_none() {
            diagnostics.push(format!(
                "Conversation {id}: auxiliary session data is invalid; restored dialogue only."
            ));
        }
        let (session, loaded) = match (parsed, raw_session) {
            (Some(parsed), Some(original)) => (
                Some(parsed.snapshot),
                Some(LoadedSession {
                    original: original.clone(),
                    fills: parsed.fills,
                }),
            ),
            _ => (None, None),
        };
        Ok(ReadRecord {
            record: ConversationRecord {
                metadata,
                messages,
                session,
            },
            added_workspace_root,
            session: loaded,
        })
    }

    fn read_directory(&self, id: &str) -> Result<String, String> {
        let current = self.conversation_dir(id)?;
        let candidates = std::iter::once(current.clone()).chain(
            self.legacy_root_dirs
                .iter()
                .map(|root| self.join(&[root, id])),
        );
        for dir in candidates {
            if exists(&self.join(&[&dir, "snapshot.json"]))
                || exists(&self.join(&[&dir, "messages.json"]))
            {
                return Ok(dir);
            }
        }
        Ok(current)
    }

    /// Where the conversation's authoritative file is, legacy folders included.
    pub fn location(&self, id: &str) -> Result<String, String> {
        let dir = self.read_directory(id)?;
        let snapshot = self.join(&[&dir, "snapshot.json"]);
        Ok(if exists(&snapshot) {
            snapshot
        } else {
            self.join(&[&dir, "messages.json"])
        })
    }

    /// The metadata keys of conversation `id` in the order the reference's object holds them
    /// after the last [`ConversationStore::load`] and whatever was recorded since: the keys
    /// as read, with a workspace root the store added after them. Give it to
    /// [`metadata_value`](super::metadata_value) to print the metadata as the reference does.
    pub fn loaded_key_order(&self, id: &str) -> Option<&[&'static str]> {
        self.key_orders.get(id).map(Vec::as_slice)
    }

    /// [`ConversationStore::loaded_key_order`] for an entry of the last
    /// [`ConversationStore::list`].
    pub fn listed_key_order(&self, id: &str) -> Option<&[&'static str]> {
        self.listed_orders.get(id).map(Vec::as_slice)
    }

    /// The conversations that have at least one message, current and legacy, newest activity
    /// first. Valid summary caches are used; malformed records are skipped with a diagnostic.
    pub fn list(&mut self) -> Vec<ConversationListEntry> {
        let mut ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let roots: Vec<String> = std::iter::once(self.root_dir.clone())
            .chain(self.legacy_root_dirs.iter().cloned())
            .collect();
        for root in roots {
            if root.is_empty() || !exists(&root) {
                continue;
            }
            match fs::read_dir(&root) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) => {
                                let message = node_fs_error(&error, "scandir", &root, None);
                                self.diagnostic(&format!(
                                    "Unable to list conversations: {message}"
                                ));
                                break;
                            }
                        };
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if entry.file_type().is_ok_and(|kind| kind.is_dir())
                            && is_safe_conversation_id(&name)
                            && seen.insert(name.clone())
                        {
                            ids.push(name);
                        }
                    }
                }
                Err(error) => {
                    let message = node_fs_error(&error, "scandir", &root, None);
                    self.diagnostic(&format!("Unable to list conversations: {message}"));
                }
            }
        }
        let mut entries: Vec<ConversationListEntry> = Vec::new();
        self.listed_orders.clear();
        for id in ids {
            let dir = match self.read_directory(&id) {
                Ok(dir) => dir,
                Err(message) => {
                    self.diagnostic(&format!("Skipped conversation {id}: {message}"));
                    continue;
                }
            };
            let snapshot_path = self.join(&[&dir, "snapshot.json"]);
            let mut metadata: Option<ConversationMetadata> = None;
            // Whether the workspace root was put in after the keys that were read.
            let mut added_workspace_root = false;
            if exists(&snapshot_path) {
                metadata = self.cached_metadata(&dir, &snapshot_path, &id);
            }
            if metadata.is_none()
                && let Some(read) = self.read_record(&id)
            {
                added_workspace_root = read.added_workspace_root;
                metadata = Some(read.record.metadata);
            }
            if let Some(mut metadata) = metadata
                && metadata.id == id
                && metadata.message_count > 0
            {
                if self.managed_root {
                    added_workspace_root |= metadata.workspace_root.is_none();
                    metadata.workspace_root = Some(self.workspace.clone());
                }
                let mut order = present_metadata_keys(&metadata);
                if added_workspace_root {
                    order.retain(|key| *key != "workspaceRoot");
                    order.push("workspaceRoot");
                }
                self.listed_orders.insert(id.clone(), order);
                entries.push(ConversationListEntry {
                    metadata,
                    storage_workspace_key: None,
                });
            }
        }
        entries.sort_by(|left, right| {
            let key = |entry: &ConversationListEntry| {
                entry
                    .metadata
                    .last_activity_at
                    .clone()
                    .unwrap_or_else(|| entry.metadata.updated_at.clone())
            };
            ubume_text::js::locale_compare(&key(right), &key(left))
                .then_with(|| ubume_text::js::locale_compare(&right.metadata.id, &left.metadata.id))
        });
        entries
    }

    /// The metadata in a summary cache that still names the snapshot's revision.
    fn cached_metadata(
        &self,
        dir: &str,
        snapshot_path: &str,
        id: &str,
    ) -> Option<ConversationMetadata> {
        let cached = parse_json(&read_text(&self.join(&[dir, "summary.json"])).ok()?).ok()?;
        if cached.is_null() {
            return None;
        }
        let revision = snapshot_revision(snapshot_path).ok()?;
        if cached.get("version").and_then(Value::as_f64) != Some(1.0)
            || cached.get("revision").and_then(Value::as_str) != Some(revision.as_str())
        {
            return None;
        }
        parse_metadata(cached.get("metadata"), id)
    }
}
