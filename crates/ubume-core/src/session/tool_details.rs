//! What a tool's row in the conversation shows besides its command: the kind of action, what it
//! acted on, how it ended and the lines it changed.
//!
//! A provider fills in what it reports. Nothing but the display depends on these details, and
//! chats saved before they existed have none.

use std::time::Instant;

use serde::{Deserialize, Deserializer, Serialize};
use ubume_json::Value;

use crate::workspace::checkpoints::patch::create_two_files_patch;

/// The most lines kept of one file's change.
pub const CHANGE_LINES: usize = 12;
/// The most lines kept of the end of an output.
pub const TAIL_LINES: usize = 8;
/// The most bytes kept of one line of either.
const LINE_BYTES: usize = 500;
/// How long comparing two versions of a file may take before its lines are left out.
const COMPARE_LIMIT_MS: f64 = 200.0;

crate::string_enum! {
    /// What a tool call does. It decides the word its row starts with.
    pub enum ToolKind {
        Command = "command",
        Read = "read",
        List = "list",
        Search = "search",
        /// Changes a file that is there.
        Edit = "edit",
        /// Writes a whole file, whether it was there or not.
        Write = "write",
        Create = "create",
        Delete = "delete",
        Fetch = "fetch",
        WebSearch = "web-search",
        /// Gives a task to another agent.
        Agent = "agent",
        /// Asks the user.
        Question = "question",
        /// Anything else, such as a tool of an MCP server.
        Tool = "tool",
    }
}

crate::string_enum! {
    pub enum ChangeLineKind {
        Added = "added",
        Removed = "removed",
        /// An unchanged line next to a changed one.
        Context = "context",
    }
}

/// One line of a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeLine {
    pub kind: ChangeLineKind,
    /// The line's number from 1: in the old file for a removed line, else in the new one.
    /// `None` where the provider does not say where the change is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// The line as it is in the file. It can hold control characters.
    pub text: String,
}

/// What a tool call did to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolChange {
    /// The file, as the provider names it.
    pub path: String,
    /// [`ToolKind::Edit`], [`ToolKind::Write`], [`ToolKind::Create`] or [`ToolKind::Delete`].
    pub kind: ToolKind,
    /// How many lines were added; `None` where that is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u64>,
    /// The first [`CHANGE_LINES`] lines of the change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<ChangeLine>,
}

impl ToolChange {
    /// A change of which only the file is known.
    pub fn unknown(path: impl Into<String>, kind: ToolKind) -> ToolChange {
        ToolChange {
            path: path.into(),
            kind,
            added: None,
            removed: None,
            lines: Vec::new(),
        }
    }

    /// The change from `before` to `after`, where `None` is a file that does not exist.
    pub fn between(
        path: impl Into<String>,
        before: Option<&str>,
        after: Option<&str>,
    ) -> ToolChange {
        let kind = match (before, after) {
            (None, Some(_)) => ToolKind::Create,
            (Some(_), None) => ToolKind::Delete,
            _ => ToolKind::Edit,
        };
        let (old, new) = (before.unwrap_or(""), after.unwrap_or(""));
        // Comparing with nothing takes long for a large file and says nothing new.
        if old.is_empty() || new.is_empty() {
            return ToolChange::whole(path.into(), kind, old, new);
        }
        let patch =
            create_two_files_patch("f", old, new, ("", ""), 1, COMPARE_LIMIT_MS, &Instant::now);
        match patch {
            Some(patch) => ToolChange::from_patch(path, kind, &patch),
            None => ToolChange::unknown(path, kind),
        }
    }

    /// The change where one side is empty: every line of the other was added or removed.
    fn whole(path: String, kind: ToolKind, old: &str, new: &str) -> ToolChange {
        let (text, line_kind) = if old.is_empty() {
            (new, ChangeLineKind::Added)
        } else {
            (old, ChangeLineKind::Removed)
        };
        let lines = (1..).zip(text.lines().take(CHANGE_LINES));
        ToolChange {
            path,
            kind,
            added: Some(new.lines().count() as u64),
            removed: Some(old.lines().count() as u64),
            lines: lines
                .map(|(number, line)| ChangeLine {
                    kind: line_kind,
                    number: Some(number),
                    text: shortened(line),
                })
                .collect(),
        }
    }

    /// The change a unified diff of one file describes.
    pub fn from_patch(path: impl Into<String>, kind: ToolKind, patch: &str) -> ToolChange {
        let (mut added, mut removed) = (0, 0);
        let mut lines = Vec::new();
        // Where the current hunk goes on, and how much of it is left, in each file.
        let mut hunk: Option<Hunk> = None;
        for line in patch.split('\n') {
            let Some(at) = hunk
                .as_mut()
                .filter(|at| at.old_left > 0 || at.new_left > 0)
            else {
                hunk = Hunk::starting(line).or(hunk);
                continue;
            };
            let (kind, number) = match line.as_bytes().first() {
                Some(b'+') => (ChangeLineKind::Added, at.step(false, true).1),
                Some(b'-') => (ChangeLineKind::Removed, at.step(true, false).0),
                // "\ No newline at end of file" is about the line before it.
                Some(b'\\') => continue,
                // Some programs leave out the space of an empty line.
                _ => (ChangeLineKind::Context, at.step(true, true).1),
            };
            match kind {
                ChangeLineKind::Added => added += 1,
                ChangeLineKind::Removed => removed += 1,
                ChangeLineKind::Context => {}
            }
            if lines.len() < CHANGE_LINES {
                lines.push(ChangeLine {
                    kind,
                    number: Some(number),
                    text: shortened(line.get(1..).unwrap_or("")),
                });
            }
        }
        ToolChange {
            path: path.into(),
            kind,
            added: Some(added),
            removed: Some(removed),
            lines,
        }
    }

    /// This change without the line numbers, for one cut out of a file at an unknown place.
    pub fn without_numbers(mut self) -> ToolChange {
        for line in &mut self.lines {
            line.number = None;
        }
        self
    }
}

/// A place in a unified diff.
struct Hunk {
    old: u64,
    new: u64,
    old_left: u64,
    new_left: u64,
}

impl Hunk {
    /// Reads `@@ -1,3 +1,4 @@`; a missing length is 1.
    fn starting(line: &str) -> Option<Hunk> {
        let (ranges, _) = line.strip_prefix("@@ -")?.split_once(" @@")?;
        let (old, new) = ranges.split_once(" +")?;
        let range = |text: &str| -> Option<(u64, u64)> {
            match text.split_once(',') {
                Some((start, length)) => Some((start.parse().ok()?, length.parse().ok()?)),
                None => Some((text.parse().ok()?, 1)),
            }
        };
        let ((old, old_left), (new, new_left)) = (range(old)?, range(new)?);
        Some(Hunk {
            old,
            new,
            old_left,
            new_left,
        })
    }

    /// The numbers of this line in both files, after moving past it in the ones named.
    fn step(&mut self, in_old: bool, in_new: bool) -> (u64, u64) {
        let here = (self.old, self.new);
        if in_old {
            self.old += 1;
            self.old_left = self.old_left.saturating_sub(1);
        }
        if in_new {
            self.new += 1;
            self.new_left = self.new_left.saturating_sub(1);
        }
        here
    }
}

/// What a tool's row shows besides its command. Every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    /// What the call acts on, where the command does not say it well: a path, a pattern, an
    /// address, a task. A command line has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// The end of the output ([`output_tail`]), where the activity's own output was cut.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ToolChange>,
}

impl ToolDetails {
    /// Details of a call that acts on `target`.
    pub fn new(kind: ToolKind, target: Option<String>) -> ToolDetails {
        ToolDetails {
            kind: Some(kind),
            target,
            ..ToolDetails::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == ToolDetails::default()
    }

    /// These details with everything a later report of the same call knows better.
    pub fn updated(&self, later: &ToolDetails) -> ToolDetails {
        ToolDetails {
            kind: later.kind.or(self.kind),
            target: later.target.clone().or_else(|| self.target.clone()),
            exit_code: later.exit_code.or(self.exit_code),
            output_tail: later
                .output_tail
                .clone()
                .or_else(|| self.output_tail.clone()),
            changes: if later.changes.is_empty() {
                self.changes.clone()
            } else {
                later.changes.clone()
            },
        }
    }
}

/// Reads saved details. They only decide how a row looks, so damaged ones and those of a newer
/// version are left out rather than making the chat unreadable.
pub(super) fn read_leniently<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Box<ToolDetails>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(ToolDetails::deserialize(value).unwrap_or_default().into())
}

/// The last [`TAIL_LINES`] lines of `output`, without the blank ones at its end.
pub fn output_tail(output: &str) -> String {
    let lines: Vec<&str> = output.trim_end().split('\n').collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let kept: Vec<String> = lines[start..].iter().map(|line| shortened(line)).collect();
    kept.join("\n")
}

/// `line` without its carriage return, cut after [`LINE_BYTES`] bytes.
fn shortened(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut end = line.len().min(LINE_BYTES);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(change: &ToolChange) -> Vec<String> {
        change
            .lines
            .iter()
            .map(|line| {
                let mark = match line.kind {
                    ChangeLineKind::Added => '+',
                    ChangeLineKind::Removed => '-',
                    ChangeLineKind::Context => ' ',
                };
                let number = line
                    .number
                    .map_or("?".to_string(), |number| number.to_string());
                format!("{number} {mark}{}", line.text)
            })
            .collect()
    }

    #[test]
    fn a_change_has_its_counts_and_numbered_lines() {
        let before = "a\nb\nc\nd\ne\nf\n";
        let after = "a\nb\nC\nd\ne\nf\ng\n";
        let change = ToolChange::between("x.txt", Some(before), Some(after));
        assert_eq!((change.added, change.removed), (Some(2), Some(1)));
        assert_eq!(change.kind, ToolKind::Edit);
        assert_eq!(
            drawn(&change),
            ["2  b", "3 -c", "3 +C", "4  d", "6  f", "7 +g"]
        );
    }

    #[test]
    fn a_new_and_a_deleted_file_are_all_added_or_all_removed() {
        let made = ToolChange::between("x", None, Some("one\r\ntwo\r\n"));
        assert_eq!(
            (made.kind, made.added, made.removed),
            (ToolKind::Create, Some(2), Some(0))
        );
        assert_eq!(drawn(&made), ["1 +one", "2 +two"]);
        let gone = ToolChange::between("x", Some("one\ntwo"), None);
        assert_eq!(
            (gone.kind, gone.added, gone.removed),
            (ToolKind::Delete, Some(0), Some(2))
        );
        assert_eq!(drawn(&gone), ["1 -one", "2 -two"]);
        let same = ToolChange::between("x", Some("one\n"), Some("one\n"));
        assert_eq!((same.added, same.removed), (Some(0), Some(0)));
        assert!(same.lines.is_empty());
    }

    #[test]
    fn a_patch_line_that_looks_like_a_header_is_counted() {
        // Inside a hunk `--- a` is a removed line whose text is `-- a`.
        let patch = "--- a/q.sql\n+++ b/q.sql\n@@ -4,2 +4,2 @@ select\n--- a\n+++ b\n c\n\
                     \\ No newline at end of file\n@@ -9 +9,0 @@\n-z\n";
        let change = ToolChange::from_patch("q.sql", ToolKind::Edit, patch);
        assert_eq!((change.added, change.removed), (Some(1), Some(2)));
        assert_eq!(drawn(&change), ["4 --- a", "4 +++ b", "5  c", "9 -z"]);
        let nowhere = change.without_numbers();
        assert_eq!(drawn(&nowhere)[0], "? --- a");
    }

    #[test]
    fn only_the_first_lines_are_kept_but_all_are_counted() {
        let after: String = (0..500).map(|n| format!("{n}\n")).collect();
        let change = ToolChange::between("x", None, Some(&after));
        assert_eq!(change.added, Some(500));
        assert_eq!(change.lines.len(), CHANGE_LINES);
        let long = "é".repeat(400);
        let change = ToolChange::between("x", None, Some(&long));
        assert_eq!(change.lines[0].text.len(), LINE_BYTES);
    }

    #[test]
    fn the_tail_is_the_end_of_the_output() {
        assert_eq!(output_tail("a\r\nb\n\n \n"), "a\nb");
        let output: String = (0..30).map(|n| format!("{n}\n")).collect();
        assert_eq!(output_tail(&output), "22\n23\n24\n25\n26\n27\n28\n29");
        assert_eq!(output_tail(""), "");
    }

    #[test]
    fn a_later_report_keeps_what_it_does_not_mention() {
        let first = ToolDetails::new(ToolKind::Edit, Some("a.rs".into()));
        let later = ToolDetails {
            exit_code: Some(0),
            changes: vec![ToolChange::unknown("a.rs", ToolKind::Edit)],
            ..ToolDetails::default()
        };
        let both = first.updated(&later);
        assert_eq!(both.kind, Some(ToolKind::Edit));
        assert_eq!(both.target.as_deref(), Some("a.rs"));
        assert_eq!(both.exit_code, Some(0));
        assert_eq!(both.updated(&ToolDetails::default()), both);
        assert!(ToolDetails::default().is_empty() && !both.is_empty());
    }
}
