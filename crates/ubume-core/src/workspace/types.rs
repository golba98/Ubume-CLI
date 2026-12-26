//! File changes observed in the workspace during a run.

use serde::{Deserialize, Serialize};

use crate::clock::Millis;

crate::string_enum! {
    /// What happened to a file.
    pub enum RunFileOperation {
        Created = "created",
        Modified = "modified",
        Deleted = "deleted",
    }
}

crate::string_enum! {
    /// Which side of a change a diff line is on.
    pub enum RunDiffLineKind {
        Added = "added",
        Removed = "removed",
    }
}

/// One changed line of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunDiffLine {
    pub kind: RunDiffLineKind,
    pub text: String,
}

/// One observed change to a workspace file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileActivity {
    pub path: String,
    pub operation: RunFileOperation,
    pub detected_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_lines: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_lines: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_lines: Option<Vec<RunDiffLine>>,
}

/// Totals for a run's file changes, with the most recent ones.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunActivitySummary {
    pub created: u64,
    pub modified: u64,
    pub deleted: u64,
    pub total_activity_count: u64,
    pub recent: Vec<RunFileActivity>,
}
