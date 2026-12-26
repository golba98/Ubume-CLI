//! The lines an edit changed, found by comparing the file with the run's checkpoint.

use std::fs;
use std::process::Command;
use std::sync::Arc;

use ubume_core::session::file_versions::{FileVersions, apply};
use ubume_core::session::tool_details::{ChangeLineKind, ToolChange, ToolKind};
use ubume_core::workspace::checkpoints::{CheckpointStore, FileBoundary};
use ubume_core::{Env, Host, Platform};

/// A workspace in a temporary folder and the store of one of its conversations.
struct Place {
    _folder: tempfile::TempDir,
    root: String,
    workspace: String,
    host: Host,
}

impl Place {
    fn new() -> Place {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().display().to_string();
        let workspace = format!("{root}/project");
        fs::create_dir_all(&workspace).unwrap();
        let platform = Platform::current();
        let mut env = Env::new(platform);
        env.set("HOME", &root);
        // Where the store finds Git.
        env.set("PATH", &std::env::var("PATH").unwrap_or_default());
        let host = Host::new(platform, env, &root, &workspace);
        Place {
            _folder: folder,
            root,
            workspace,
            host,
        }
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = std::path::Path::new(&self.workspace).join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(format!("{}/{path}", self.workspace)).unwrap();
    }

    fn store(&self, git: Option<&str>) -> Arc<CheckpointStore> {
        let data = format!("{}/data", self.root);
        let store = CheckpointStore::new(&self.host, &self.workspace, "chat_a", Some(&data));
        Arc::new(store.unwrap().with_git(git))
    }

    /// The versions of a run that starts now.
    fn start_with(&self, git: Option<&str>) -> FileVersions {
        let store = self.store(git);
        let before = store.capture().unwrap();
        FileVersions::new(store, before, self.host.flavor())
    }

    fn start(&self) -> FileVersions {
        self.start_with(None)
    }
}

/// What a provider that only names its files says.
fn said(path: &str) -> ToolChange {
    ToolChange::unknown(path, ToolKind::Write)
}

/// The changes of one call that no other call follows.
fn call(versions: &mut FileVersions, mut changes: Vec<ToolChange>) -> Vec<ToolChange> {
    let reading = versions.read(&changes);
    apply(&versions.settle(reading, []), &mut changes);
    changes
}

fn compare(versions: &mut FileVersions, path: &str) -> ToolChange {
    let mut changes = call(versions, vec![said(path)]);
    assert_eq!(changes.len(), 1);
    changes.remove(0)
}

fn drawn(change: &ToolChange) -> Vec<String> {
    let line = |line: &ubume_core::session::tool_details::ChangeLine| {
        let mark = match line.kind {
            ChangeLineKind::Added => '+',
            ChangeLineKind::Removed => '-',
            ChangeLineKind::Context => ' ',
        };
        format!("{} {mark}{}", line.number.unwrap_or(0), line.text)
    };
    change.lines.iter().map(line).collect()
}

#[test]
fn each_edit_of_a_file_shows_only_what_it_changed() {
    let place = Place::new();
    place.write("src/a.rs", "one\ntwo\nthree\n");
    let mut versions = place.start();

    place.write("src/a.rs", "one\nTWO\nthree\n");
    let first = compare(&mut versions, "src/a.rs");
    assert_eq!(first.kind, ToolKind::Edit);
    assert_eq!((first.added, first.removed), (Some(1), Some(1)));
    assert_eq!(drawn(&first), ["1  one", "2 -two", "2 +TWO", "3  three"]);

    place.write("src/a.rs", "one\nTWO\nthree\nfour\n");
    let second = compare(&mut versions, "src/a.rs");
    assert_eq!((second.added, second.removed), (Some(1), Some(0)));
    assert_eq!(drawn(&second), ["3  three", "4 +four"]);
}

#[test]
fn new_and_deleted_files_are_named_so_whatever_the_provider_called_them() {
    let place = Place::new();
    place.write("gone.txt", "a\nb\n");
    let mut versions = place.start();

    place.write("made.txt", "new\n");
    let made = compare(&mut versions, "made.txt");
    assert_eq!(made.kind, ToolKind::Create);
    assert_eq!((made.added, made.removed), (Some(1), Some(0)));

    place.remove("gone.txt");
    let gone = compare(&mut versions, "gone.txt");
    assert_eq!(gone.kind, ToolKind::Delete);
    assert_eq!((gone.added, gone.removed), (Some(0), Some(2)));

    place.remove("made.txt");
    assert_eq!(compare(&mut versions, "made.txt").kind, ToolKind::Delete);
}

#[test]
fn the_providers_change_stays_where_the_file_did_not_change_or_cannot_be_read() {
    let place = Place::new();
    let large = "x".repeat(1024 * 1024 + 1);
    place.write("same.txt", "same\n");
    place.write("large.txt", &large);
    place.write("grows.txt", "small\n");
    place.write("binary.bin", [0u8, 1, 2]);
    place.write("latin1.txt", [b'a', 0xE9]);
    place.write(".env", "KEY=1\n");
    fs::write(format!("{}/outside.txt", place.root), "out\n").unwrap();
    let mut versions = place.start();

    place.write("large.txt", "small now\n");
    place.write("grows.txt", &large);
    place.write("binary.bin", "text now\n");
    place.write("latin1.txt", "text now\n");
    place.write(".env", "KEY=2\n");
    fs::write(format!("{}/outside.txt", place.root), "changed\n").unwrap();
    let absolute = format!("{}/outside.txt", place.root);
    for path in [
        "same.txt",
        "large.txt",
        "grows.txt",
        "binary.bin",
        "latin1.txt",
        ".env",
        "../outside.txt",
        absolute.as_str(),
        "never.txt",
        "",
    ] {
        assert_eq!(compare(&mut versions, path), said(path), "{path}");
    }
}

#[test]
fn a_file_that_could_not_be_read_once_is_not_compared_with_an_older_version() {
    let place = Place::new();
    place.write("a.txt", "one\n");
    let mut versions = place.start();
    place.write("a.txt", [0u8]);
    assert_eq!(compare(&mut versions, "a.txt"), said("a.txt"));
    place.write("a.txt", "two\n");
    assert_eq!(compare(&mut versions, "a.txt"), said("a.txt"));
    place.write("a.txt", "three\n");
    assert_eq!(compare(&mut versions, "a.txt").added, Some(1));
}

#[test]
fn a_file_the_checkpoint_left_out_is_not_called_new() {
    // By Git's rules and by the walk that stands in for them.
    for git in [Some("git"), None] {
        let place = Place::new();
        if git.is_some() {
            let done = Command::new("git")
                .args(["init", "-q"])
                .current_dir(&place.workspace)
                .status()
                .unwrap();
            assert!(done.success());
        }
        place.write(".gitignore", "ignored.txt\n");
        place.write("ignored.txt", "old\n");
        place.write("Case.txt", "old\n");
        let mut versions = place.start_with(git);

        place.write("ignored.txt", "new\n");
        assert_eq!(compare(&mut versions, "ignored.txt"), said("ignored.txt"));
        // Where the file system ignores case this is the same file under another name.
        place.write("case.txt", "new\n");
        if fs::read_to_string(format!("{}/Case.txt", place.workspace)).unwrap() == "new\n" {
            assert_eq!(compare(&mut versions, "case.txt"), said("case.txt"));
        }
        place.write("made.txt", "new\n");
        assert_eq!(compare(&mut versions, "made.txt").kind, ToolKind::Create);
        // Git quotes names like this one unless told not to.
        place.write("é.txt", "new\n");
        assert_eq!(compare(&mut versions, "é.txt").kind, ToolKind::Create);
        // The files of a repository within are not Git's to list here; the walk would.
        if git.is_some() {
            let done = Command::new("git")
                .args(["init", "-q", "nested"])
                .current_dir(&place.workspace)
                .status()
                .unwrap();
            assert!(done.success());
            place.write("nested/in.txt", "new\n");
            assert_eq!(
                compare(&mut versions, "nested/in.txt"),
                said("nested/in.txt")
            );
        }
    }
}

#[test]
fn without_a_finished_checkpoint_the_providers_change_stays() {
    let place = Place::new();
    place.write("a.txt", "one\n");
    let store = place.store(None);
    let not_captured = FileBoundary {
        files: Default::default(),
        complete: false,
        skipped: Vec::new(),
    };
    let mut versions = FileVersions::new(store, not_captured, place.host.flavor());
    place.write("a.txt", "two\n");
    place.write("b.txt", "new\n");
    for path in ["a.txt", "b.txt"] {
        assert_eq!(compare(&mut versions, path), said(path));
    }
}

#[test]
fn an_absolute_path_in_the_workspace_keeps_its_name() {
    let place = Place::new();
    place.write("a.txt", "one\n");
    let mut versions = place.start();
    place.write("a.txt", "two\n");
    // As a provider does that has resolved the links on the way to the workspace.
    let real = fs::canonicalize(&place.workspace).unwrap();
    let name = real.join("a.txt").display().to_string();
    let name = name.strip_prefix(r"\\?\").unwrap_or(&name);
    let change = compare(&mut versions, name);
    assert_eq!(change.path, name);
    assert_eq!(change.added, Some(1));
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;

    let place = Place::new();
    let outside = format!("{}/outside", place.root);
    fs::create_dir_all(&outside).unwrap();
    fs::write(format!("{outside}/secret.txt"), "secret\n").unwrap();
    place.write("file.txt", "one\n");
    let mut versions = place.start();

    symlink(&outside, format!("{}/folder", place.workspace)).unwrap();
    place.remove("file.txt");
    symlink(
        format!("{outside}/secret.txt"),
        format!("{}/file.txt", place.workspace),
    )
    .unwrap();
    for path in ["folder/secret.txt", "file.txt"] {
        assert_eq!(compare(&mut versions, path), said(path));
    }
}

#[test]
fn one_call_compares_twenty_files_and_counts_each_once() {
    let place = Place::new();
    for number in 0..25 {
        place.write(&format!("{number}.txt"), "one\n");
    }
    let mut versions = place.start();
    for number in 0..25 {
        place.write(&format!("{number}.txt"), "two\n");
    }
    let changes: Vec<ToolChange> = (0..25).map(|n| said(&format!("{n}.txt"))).collect();
    let compared = call(&mut versions, changes.clone());
    assert_eq!(compared.len(), 25);
    let counted = |change: &&ToolChange| change.added.is_some();
    assert_eq!(compared.iter().filter(counted).count(), 20);
    assert_eq!(compared[24], changes[24]);

    place.write("0.txt", "three\n");
    let twice = call(&mut versions, vec![said("0.txt"), said("./0.txt")]);
    assert_eq!(twice.len(), 1);
}

#[test]
fn a_providers_exact_lines_are_kept_and_the_next_edit_starts_from_the_file() {
    let place = Place::new();
    place.write("a.txt", "one\ntwo\nthree\n");
    let mut versions = place.start();
    // A command changes line 1, then an edit changes line 3 and says so exactly.
    place.write("a.txt", "ONE\ntwo\nTHREE\n");
    let exact = ToolChange::between(
        "a.txt",
        Some("ONE\ntwo\nthree\n"),
        Some("ONE\ntwo\nTHREE\n"),
    );
    assert_eq!(call(&mut versions, vec![exact.clone()]), [exact]);
    place.write("a.txt", "ONE\nTWO\nTHREE\n");
    assert_eq!(compare(&mut versions, "a.txt").added, Some(1));
}

/// Long enough for a later creation time to show on every file system.
fn pause() {
    std::thread::sleep(std::time::Duration::from_millis(100));
}

#[test]
fn a_file_that_was_ignored_when_the_run_began_is_not_called_new() {
    for git in [Some("git"), None] {
        let place = Place::new();
        if git.is_some() {
            let done = Command::new("git")
                .args(["init", "-q"])
                .current_dir(&place.workspace)
                .status()
                .unwrap();
            assert!(done.success());
        }
        place.write(".gitignore", "old.txt\n");
        place.write("old.txt", "old\n");
        // Where no creation time is kept there is nothing to tell the two apart by.
        let made = fs::metadata(format!("{}/old.txt", place.workspace)).and_then(|m| m.created());
        if made.is_err() {
            return;
        }
        pause();
        let mut versions = place.start_with(git);
        place.write(".gitignore", "");
        place.write("old.txt", "new\n");
        assert_eq!(
            compare(&mut versions, "old.txt"),
            said("old.txt"),
            "{git:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_git_that_hangs_does_not_hold_up_the_comparison() {
    let place = Place::new();
    let git = format!("{}/git", place.root);
    // Capture falls back to walking the folder; asking about one file hangs.
    fs::write(
        &git,
        "#!/bin/sh\ncase \"$*\" in *--literal-pathspecs*) exec sleep 30;; esac\nexit 1\n",
    )
    .unwrap();
    ubume_testkit::make_executable(&git);
    let mut versions = place.start_with(Some(&git));
    place.write("a.txt", "new\n");
    let started = std::time::Instant::now();
    assert_eq!(compare(&mut versions, "a.txt"), said("a.txt"));
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
}

#[test]
fn the_folder_without_git_is_listed_once_for_a_call() {
    let place = Place::new();
    let store = place.store(None);
    let before = store.capture().unwrap();
    let mut walked = None;
    place.write("a.txt", "new\n");
    assert_eq!(store.content_at(&before, "a.txt", &mut walked), Some(None));
    place.write("b.txt", "new\n");
    assert_eq!(store.content_at(&before, "b.txt", &mut walked), None);
    assert_eq!(store.content_at(&before, "b.txt", &mut None), Some(None));
}
