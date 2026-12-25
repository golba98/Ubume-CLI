//! Sessions saved by the native provider tools: where they come from, how they are listed and
//! what a transcript read from one holds.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

crate::string_enum! {
    /// A native command-line tool whose saved sessions `/resume` can browse.
    pub enum ExternalSessionSource {
        Claude = "claude" => "Claude Code",
        Codex = "codex" => "Codex",
        Google = "google" => "Google",
        Vibe = "vibe" => "Mistral Vibe",
        /// A compatibility name for `google`.
        Antigravity = "antigravity" => "Google",
    }
}

/// The sources offered for browsing, in display order. `antigravity` is only a compatibility
/// name for `google`, so it is not offered separately.
pub const EXTERNAL_SESSION_SOURCES: [ExternalSessionSource; 4] = [
    ExternalSessionSource::Claude,
    ExternalSessionSource::Codex,
    ExternalSessionSource::Google,
    ExternalSessionSource::Vibe,
];

/// Whether a stored session identifier can be handed to a native tool: it must stay one
/// positional argument and never read as an option.
pub fn is_safe_native_session_id(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value
            .chars()
            .any(|character| character <= '\u{20}' || character == '\u{7f}')
}

/// Which sessions to list: those of one workspace folder, or every session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ExternalSessionScope {
    Workspace { root: String },
    All,
}

/// One saved native session, as listed in the picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSessionSummary {
    pub source: ExternalSessionSource,
    pub id: String,
    pub title: String,
    /// The folder the session ran in; `None` when the store does not record one.
    pub cwd: Option<String>,
    /// When the session was last active, as an ISO timestamp.
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_count: Option<u64>,
    /// The session file the transcript is read from, when the store has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

crate::string_enum! {
    /// Who or what a transcript entry came from.
    pub enum ExternalTranscriptEntryKind {
        User = "user",
        Assistant = "assistant",
        Tool = "tool",
        Note = "note",
    }
}

crate::string_enum! {
    /// How the action behind a transcript entry ended.
    pub enum ExternalTranscriptEntryStatus {
        Completed = "completed",
        Failed = "failed",
        Interrupted = "interrupted",
        Unknown = "unknown",
    }
}

/// One entry of a native session's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalTranscriptEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ExternalTranscriptEntryStatus>,
    pub id: String,
    pub kind: ExternalTranscriptEntryKind,
    pub title: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// A native session read in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalTranscript {
    pub summary: ExternalSessionSummary,
    pub entries: Vec<ExternalTranscriptEntry>,
    /// Shown above the transcript when the content is incomplete or approximate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Overrides for locating the native stores; tests point these at fixture folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSessionOptions {
    /// The home folder to search instead of the user's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The environment variables to consult instead of the process environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
}

/// The display name of a native session source; compatibility names share their label.
pub fn external_source_label(source: ExternalSessionSource) -> &'static str {
    source.label()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_id_must_be_one_plain_argument() {
        for safe in [
            "abc",
            "019a-7f3e",
            "session_1.jsonl",
            "a-b",
            "é",
            "x\u{a0}y",
        ] {
            assert!(is_safe_native_session_id(safe), "{safe:?}");
        }
        for unsafe_id in [
            "", "-", "--resume", "-x", "a b", " a", "a\t", "a\nb", "a\u{0}b", "a\u{1f}", "a\u{7f}",
        ] {
            assert!(!is_safe_native_session_id(unsafe_id), "{unsafe_id:?}");
        }
    }

    #[test]
    fn every_source_has_a_label_and_aliases_share_one() {
        let labels: Vec<&str> = ExternalSessionSource::ALL
            .iter()
            .map(|source| external_source_label(*source))
            .collect();
        assert_eq!(
            labels,
            ["Claude Code", "Codex", "Google", "Mistral Vibe", "Google"]
        );
    }

    #[test]
    fn the_offered_sources_leave_out_the_compatibility_name() {
        let ids: Vec<&str> = EXTERNAL_SESSION_SOURCES
            .iter()
            .map(|source| source.id())
            .collect();
        assert_eq!(ids, ["claude", "codex", "google", "vibe"]);
    }
}
