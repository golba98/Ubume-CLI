//! Exact snapshots of the workspace's files before and after each turn, used to restore them.
//!
//! These are separate from the display-only activity tracking. Conflicting edits and
//! incomplete coverage block a restore, and a restore interrupted by a crash must be recovered
//! before the workspace runs anything else.

/// Unified diffs of two texts, as the restore preview shows them.
pub mod patch;
mod store;
pub(crate) mod sys;

pub use store::{
    CheckpointStore, RestoreInterruption, RestoreObserver, RestoreStep, assert_file_recovery_ready,
    pending_file_recoveries,
};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// One file as a checkpoint remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointFile {
    /// The SHA-256 of the file's bytes, in lowercase hex.
    pub hash: String,
    /// The file's permission bits.
    pub mode: u64,
}

/// The workspace's files at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileBoundary {
    /// Every captured file by its path within the workspace.
    pub files: IndexMap<String, CheckpointFile>,
    /// False when a file could not be read or did not fit the storage limits. Files cannot be
    /// restored across an incomplete boundary.
    pub complete: bool,
    /// The paths that were not captured.
    pub skipped: Vec<String>,
}

/// The workspace's files around one turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCheckpoint {
    /// Names the checkpoint within its conversation.
    pub id: String,
    /// The turn the checkpoint belongs to.
    pub turn_id: i64,
    /// How many messages the conversation held when the turn began.
    pub message_count: u64,
    /// The prompt that started the turn.
    pub prompt: String,
    /// The files before the turn ran.
    pub before: FileBoundary,
    /// Absent while the turn is still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<FileBoundary>,
    /// Set when a later restore replaced this file history, so files can no longer be
    /// restored from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_invalidated: Option<bool>,
}

/// One file to change when restoring a checkpoint: from what it is expected to be now to what
/// it was. An absent `current` means the file does not exist now; an absent `target` means
/// restoring removes it.
/// The fields are in the order the reference builds the object, which is the order it writes
/// them to the restore journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOperation {
    /// The file's path within the workspace.
    pub path: String,
    /// What the file is restored to; absent when restoring removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<CheckpointFile>,
    /// What the file is expected to be now; absent when it is expected not to exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<CheckpointFile>,
}
