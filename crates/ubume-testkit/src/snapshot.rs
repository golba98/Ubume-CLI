//! Snapshots: what the program shows or does, kept in files that people can read, so that every
//! change of it is seen and decided on.
//!
//! Goldens come from the program Ubume was ported from. Snapshots come from Ubume itself, and
//! are written again with `UBUME_UPDATE_SNAPSHOTS=1` when a change is wanted. Look at the
//! difference before committing it: a snapshot only proves what somebody has looked at.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::grid::{Cell, CellColor, Grid};
use crate::repo_root;

/// How many differing lines of one file a failure shows.
const SHOWN_DIFFERENCES: usize = 12;

/// The snapshots of one test: the files directly in one folder below `snapshots/`. A file there
/// that the test does not mention is a failure, so no other test may use the folder.
///
/// Call [`Snapshots::finish`] at the end; it reports everything at once.
pub struct Snapshots {
    folder: PathBuf,
    update: bool,
    seen: BTreeSet<String>,
    problems: Vec<String>,
    finished: bool,
}

impl Snapshots {
    /// The snapshots in `snapshots/<folder>`, such as `ui/text_entry_panel`.
    #[track_caller]
    pub fn new(folder: &str) -> Snapshots {
        let update = std::env::var_os("UBUME_UPDATE_SNAPSHOTS").is_some_and(|value| value == "1");
        assert!(
            !(update && std::env::var_os("CI").is_some()),
            "snapshots are never written in CI: unset UBUME_UPDATE_SNAPSHOTS"
        );
        Snapshots::at(repo_root().join("snapshots").join(folder), update)
    }

    fn at(folder: PathBuf, update: bool) -> Snapshots {
        Snapshots {
            folder,
            update,
            seen: BTreeSet::new(),
            problems: Vec::new(),
            finished: false,
        }
    }

    /// Compares a screen, its text and its styles, with `<name>.txt`.
    #[track_caller]
    pub fn screen(&mut self, name: &str, grid: &Grid) {
        self.text(&format!("{name}.txt"), &describe(grid));
    }

    /// Compares records, one line of JSON for each, with `<name>.jsonl`.
    #[track_caller]
    pub fn records(&mut self, name: &str, records: &[impl Serialize]) {
        let lines: String = records
            .iter()
            .map(|record| serde_json::to_string(record).expect("a record as JSON") + "\n")
            .collect();
        self.text(&format!("{name}.jsonl"), &lines);
    }

    /// Compares `content` with the file `name`.
    #[track_caller]
    pub fn text(&mut self, name: &str, content: &str) {
        assert!(
            !name.contains(['/', '\\', ':']),
            "{name:?} is not a file name"
        );
        assert!(
            self.seen.insert(name.to_string()),
            "{name} is compared twice in one test"
        );
        let path = self.folder.join(name);
        let saved = std::fs::read_to_string(&path).ok();
        if saved.as_deref() == Some(content) {
            return;
        }
        if self.update {
            std::fs::create_dir_all(&self.folder)
                .and_then(|()| std::fs::write(&path, content))
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            return;
        }
        self.problems.push(match saved {
            None => format!("{name}: there is no such snapshot. It would be:\n{content}"),
            Some(saved) => format!("{name}:\n{}", line_differences(&saved, content)),
        });
    }

    /// Fails with every difference found, and with every file nothing was compared with.
    #[track_caller]
    pub fn finish(mut self) {
        self.finished = true;
        for name in files_in(&self.folder) {
            if self.seen.contains(&name) {
                continue;
            }
            if self.update {
                std::fs::remove_file(self.folder.join(&name)).expect("an old snapshot removed");
            } else {
                self.problems
                    .push(format!("{name}: no test compares anything with it"));
            }
        }
        assert!(
            self.problems.is_empty(),
            "{} snapshot(s) in {} differ. If the change is wanted, run the test again with \
             UBUME_UPDATE_SNAPSHOTS=1 and look at what it changes.\n\n{}",
            self.problems.len(),
            self.folder.display(),
            self.problems.join("\n\n")
        );
    }
}

impl Drop for Snapshots {
    fn drop(&mut self) {
        // Without `finish` a difference would go unnoticed.
        if !self.finished && !std::thread::panicking() {
            panic!(
                "finish() was not called for the snapshots in {}",
                self.folder.display()
            );
        }
    }
}

/// The records saved in `snapshots/<folder>/<name>.jsonl`.
#[track_caller]
pub fn load_records<T: serde::de::DeserializeOwned>(folder: &str, name: &str) -> Vec<T> {
    let path = repo_root()
        .join("snapshots")
        .join(folder)
        .join(format!("{name}.jsonl"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{}:{}: {error}", path.display(), index + 1))
        })
        .collect()
}

fn files_in(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.expect("a folder entry"))
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        // Finder and editors leave files of their own.
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn line_differences(saved: &str, now: &str) -> String {
    let (saved, now): (Vec<&str>, Vec<&str>) = (saved.lines().collect(), now.lines().collect());
    let mut text = String::new();
    let mut found = 0;
    for index in 0..saved.len().max(now.len()) {
        let (old, new) = (saved.get(index), now.get(index));
        if old == new {
            continue;
        }
        found += 1;
        if found > SHOWN_DIFFERENCES {
            text.push_str("  …\n");
            break;
        }
        let _ = writeln!(text, "  line {}", index + 1);
        if let Some(old) = old {
            let _ = writeln!(text, "    saved: {old}");
        }
        if let Some(new) = new {
            let _ = writeln!(text, "    now:   {new}");
        }
    }
    if text.is_empty() {
        text.push_str("  only the line breaks at the end differ\n");
    }
    text
}

/// A screen as text: its size, its rows between bars, then which columns of which row have a
/// style of their own.
fn describe(grid: &Grid) -> String {
    let mut text = format!("{} columns, {} rows\n", grid.columns, grid.rows.len());
    for row in grid.text() {
        let _ = writeln!(text, "|{row}");
    }
    text.push_str("styles\n");
    for (index, row) in grid.rows.iter().enumerate() {
        let mut runs: Vec<(usize, usize, String)> = Vec::new();
        for (column, cell) in row.iter().enumerate() {
            // The second half of a wide character belongs to the first.
            let style = if cell.text.is_empty() {
                runs.last()
                    .filter(|(_, end, _)| *end == column)
                    .map_or_else(String::new, |(_, _, style)| style.clone())
            } else {
                style_of(cell)
            };
            if style.is_empty() {
                continue;
            }
            match runs.last_mut() {
                Some((_, end, last)) if *end == column && *last == style => *end += 1,
                _ => runs.push((column, column + 1, style)),
            }
        }
        if runs.is_empty() {
            continue;
        }
        let runs: Vec<String> = runs
            .into_iter()
            .map(|(start, end, style)| match end - start {
                1 => format!("{start} {style}"),
                _ => format!("{start}-{} {style}", end - 1),
            })
            .collect();
        let _ = writeln!(text, "{index}: {}", runs.join(", "));
    }
    text
}

/// What sets a cell apart from plain text, or nothing. The colour of a space cannot be seen.
fn style_of(cell: &Cell) -> String {
    let color = |name: &str, color: CellColor| match color {
        CellColor::Default => None,
        CellColor::Indexed(index) => Some(format!("{name}color{index}")),
        CellColor::Rgb(red, green, blue) => Some(format!("{name}#{red:02x}{green:02x}{blue:02x}")),
    };
    let blank = cell.text == " ";
    let seen = |on: bool, name: &str| on.then(|| name.to_string());
    [
        color("", cell.fg).filter(|_| !blank || cell.inverse),
        color("on ", cell.bg),
        seen(cell.bold && !blank, "bold"),
        seen(cell.dim && !blank, "dim"),
        seen(cell.italic && !blank, "italic"),
        seen(cell.underline, "underline"),
        seen(cell.inverse, "inverse"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    fn failure(test: impl FnOnce()) -> String {
        let panic = catch_unwind(AssertUnwindSafe(test)).expect_err("a failure");
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_string()))
            .expect("a message")
    }

    #[test]
    fn a_screen_is_described_with_its_text_and_styles() {
        let grid = Grid::from_ansi(
            "\x1b[1;34mab\x1b[0m c\n\x1b[7m漢\x1b[27m\x1b[48;2;1;2;3m \x1b[0m\x1b[32m \x1b[0m",
            6,
            3,
        );
        assert_eq!(
            describe(&grid),
            "6 columns, 3 rows\n|ab c\n|漢\n|\nstyles\n0: 0-1 color4 bold\n\
             1: 0-1 inverse, 2 on #010203\n"
        );
    }

    #[test]
    fn a_snapshot_is_written_only_when_asked_for() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("a/b");
        let missing = failure(|| {
            let mut snapshots = Snapshots::at(folder.clone(), false);
            snapshots.text("one.txt", "x\n");
            snapshots.finish();
        });
        assert!(missing.contains("one.txt: there is no such snapshot"));
        assert!(!folder.exists());

        let mut snapshots = Snapshots::at(folder.clone(), true);
        snapshots.text("one.txt", "x\ny\n");
        snapshots.records("two", &[1, 2]);
        snapshots.finish();
        assert_eq!(files_in(&folder), ["one.txt", "two.jsonl"]);

        let mut snapshots = Snapshots::at(folder.clone(), false);
        snapshots.text("one.txt", "x\ny\n");
        snapshots.records("two", &[1, 2]);
        snapshots.finish();
    }

    #[test]
    fn every_difference_and_every_leftover_is_reported_together() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().to_path_buf();
        let mut snapshots = Snapshots::at(folder.clone(), true);
        snapshots.text("one.txt", "a\nb\n");
        snapshots.text("two.txt", "a\n");
        snapshots.text("three.txt", "");
        snapshots.finish();

        let message = failure(|| {
            let mut snapshots = Snapshots::at(folder.clone(), false);
            snapshots.text("one.txt", "a\nc\n");
            snapshots.text("two.txt", "b\n");
            snapshots.finish();
        });
        for part in [
            "3 snapshot(s)",
            "one.txt:\n  line 2\n    saved: b\n    now:   c",
            "two.txt:\n  line 1\n    saved: a\n    now:   b",
            "three.txt: no test compares anything with it",
        ] {
            assert!(message.contains(part), "{part} is not in\n{message}");
        }

        // Writing them again also clears the leftover.
        let mut snapshots = Snapshots::at(folder.clone(), true);
        snapshots.text("one.txt", "a\nc\n");
        snapshots.finish();
        assert_eq!(files_in(&folder), ["one.txt"]);
    }

    #[test]
    fn forgetting_to_finish_fails() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().to_path_buf();
        assert!(failure(|| drop(Snapshots::at(folder, false))).contains("finish() was not called"));
    }
}
