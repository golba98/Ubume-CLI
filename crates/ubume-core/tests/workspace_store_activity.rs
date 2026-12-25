//! Replays display activity as recorded from the reference
//! (`parity/core/workspace_store_activity.ts`): line excerpts of two texts, the changes
//! between two snapshots and their run summary, and captures of fixture trees on disk.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde::Deserialize;
use serde_json::Value;
use ubume_core::path::Flavor;
use ubume_core::workspace::types::RunFileActivity;
use ubume_core::workspace::workspace_activity::{
    WorkspaceContentCache, WorkspaceFileSnapshot, WorkspaceSnapshot, capture_workspace_snapshot,
    create_text_diff_excerpt, diff_workspace_snapshots, summarize_run_activity,
};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    excerpts: Vec<Excerpt>,
    diffs: Vec<Diff>,
    summaries: Vec<Summary>,
    captures: Vec<Capture>,
}

#[derive(Deserialize)]
struct Excerpt {
    before: String,
    after: String,
    out: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    path: String,
    mtime_ms: f64,
    size: u64,
    content: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Diff {
    previous: Vec<File>,
    next: Vec<File>,
    detected_at: f64,
    activity: Value,
    summary: Value,
}

#[derive(Deserialize)]
struct Summary {
    activity: Vec<RunFileActivity>,
    summary: Value,
}

#[derive(Deserialize)]
struct Capture {
    name: String,
    entries: Vec<Value>,
    files: Value,
    cached: usize,
}

/// Values compare as the reference's JSON: numbers by their JavaScript spelling.
fn canonical(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).unwrap()
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    canonical(&ubume_json::to_value(value).unwrap())
}

fn snapshot(files: &[File]) -> WorkspaceSnapshot {
    files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                WorkspaceFileSnapshot {
                    path: file.path.clone(),
                    mtime_ms: file.mtime_ms,
                    size: file.size,
                    content: file.content.clone(),
                },
            )
        })
        .collect()
}

/// Builds a fixture tree as the parity script does.
fn make(root: &str, entries: &[Value]) {
    fs::create_dir_all(root).unwrap();
    for entry in entries {
        let path = format!("{root}/{}", entry["path"].as_str().unwrap());
        let parent = std::path::Path::new(&path).parent().unwrap();
        match entry["kind"].as_str().unwrap() {
            "dir" => fs::create_dir_all(&path).unwrap(),
            "file" => {
                fs::create_dir_all(parent).unwrap();
                let bytes: Vec<u8> = entry["bytes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|byte| byte.as_u64().unwrap() as u8)
                    .collect();
                fs::write(&path, bytes).unwrap();
            }
            "filled" => {
                fs::create_dir_all(parent).unwrap();
                let byte = entry["byte"].as_u64().unwrap() as u8;
                let count = entry["count"].as_u64().unwrap() as usize;
                fs::write(&path, vec![byte; count]).unwrap();
            }
            "link" => std::os::unix::fs::symlink(entry["target"].as_str().unwrap(), &path).unwrap(),
            "locked" => fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap(),
            other => panic!("unknown entry kind {other}"),
        }
    }
}

fn listed(snapshot: &WorkspaceSnapshot) -> Value {
    let mut files: Vec<&WorkspaceFileSnapshot> = snapshot.values().collect();
    files.sort_by(|left, right| left.path.encode_utf16().cmp(right.path.encode_utf16()));
    Value::Array(
        files
            .into_iter()
            .map(|file| {
                serde_json::json!({ "path": file.path, "size": file.size, "content": file.content })
            })
            .collect(),
    )
}

#[test]
fn workspace_activity_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_store_activity.json");
    let mut report = Report::default();

    for case in &golden.excerpts {
        let got = create_text_diff_excerpt(&case.before, &case.after).map(|excerpt| {
            let mut object = serde_json::Map::new();
            object.insert("addedLines".into(), excerpt.added_lines.into());
            object.insert("removedLines".into(), excerpt.removed_lines.into());
            if let Some(lines) = &excerpt.diff_lines {
                object.insert("diffLines".into(), json(lines));
            }
            Value::Object(object)
        });
        report.check(
            || format!("excerpt of {:?} to {:?}", case.before, case.after),
            got.unwrap_or(Value::Null),
            case.out.clone(),
        );
    }

    for (index, case) in golden.diffs.iter().enumerate() {
        let activity = diff_workspace_snapshots(
            &snapshot(&case.previous),
            &snapshot(&case.next),
            case.detected_at,
        );
        report.check(
            || format!("diff {index}"),
            json(&activity),
            canonical(&case.activity),
        );
        report.check(
            || format!("diff {index} summary"),
            summarize_run_activity(&activity).map_or(Value::Null, |summary| json(&summary)),
            canonical(&case.summary),
        );
    }

    for case in &golden.summaries {
        report.check(
            || format!("summary of {} changes", case.activity.len()),
            summarize_run_activity(&case.activity).map_or(Value::Null, |summary| json(&summary)),
            canonical(&case.summary),
        );
    }

    // Locked folders cannot be kept out of a superuser's reach.
    let probe = tempfile::NamedTempFile::new().unwrap();
    let root_user = {
        use std::os::unix::fs::MetadataExt;
        probe.as_file().metadata().unwrap().uid() == 0
    };
    let base = tempfile::tempdir().unwrap();
    for case in &golden.captures {
        if root_user && case.name == "locked" {
            ubume_testkit::skip("the superuser may read every folder");
            continue;
        }
        let root = format!(
            "{}/{}",
            fs::canonicalize(base.path()).unwrap().display(),
            case.name
        );
        make(&root, &case.entries);
        let plain = capture_workspace_snapshot(&root, Flavor::Posix, None);
        report.check(
            || format!("capture of {}", case.name),
            listed(&plain),
            case.files.clone(),
        );
        let mut cache = WorkspaceContentCache::new();
        let cached = capture_workspace_snapshot(&root, Flavor::Posix, Some(&mut cache));
        report.check(
            || format!("cached capture of {}", case.name),
            listed(&cached),
            case.files.clone(),
        );
        let again = capture_workspace_snapshot(&root, Flavor::Posix, Some(&mut cache));
        report.check(
            || format!("second cached capture of {}", case.name),
            listed(&again),
            case.files.clone(),
        );
        report.check(
            || format!("files remembered for {}", case.name),
            cache.len(),
            case.cached,
        );
        for entry in &case.entries {
            if entry["kind"] == "locked" {
                let path = format!("{root}/{}", entry["path"].as_str().unwrap());
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }
    report.finish("workspace_store_activity");
}

// The reference's own tests of display activity. The reference also has an asynchronous
// capture; here every capture is the synchronous walk, which it must equal.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use ubume_core::workspace::types::RunFileOperation;
use ubume_core::workspace::workspace_activity::{
    WorkspaceActivityTrackerOptions, WorkspaceActivityWatcher,
};
use ubume_core::{Clock, SystemClock};

fn workspace() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, root)
}

fn capture(root: &str) -> WorkspaceSnapshot {
    capture_workspace_snapshot(root, Flavor::Posix, None)
}

fn capture_cached(root: &str, cache: &mut WorkspaceContentCache) -> WorkspaceSnapshot {
    capture_workspace_snapshot(root, Flavor::Posix, Some(cache))
}

fn sorted(snapshot: &WorkspaceSnapshot) -> Vec<(String, WorkspaceFileSnapshot)> {
    let mut entries: Vec<_> = snapshot
        .iter()
        .map(|(path, file)| (path.clone(), file.clone()))
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

fn set_modified(path: &str, time: SystemTime) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// Waits up to two seconds for `done`.
fn wait_for(label: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn created_files_are_detected() {
    let (_dir, root) = workspace();
    let before = capture(&root);
    fs::write(format!("{root}/new-file.ts"), "const value = 1;\n").unwrap();
    let activity = diff_workspace_snapshots(&before, &capture(&root), 123.0);
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].operation, RunFileOperation::Created);
    assert_eq!(activity[0].path, "new-file.ts");
    assert_eq!(activity[0].added_lines, Some(1));
}

#[test]
fn modified_files_come_with_an_excerpt() {
    let (_dir, root) = workspace();
    let file = format!("{root}/edited.py");
    fs::write(&file, "print('before')\nvalue = 1\n").unwrap();
    let before = capture(&root);
    fs::write(&file, "print('after')\nvalue = 2\nextra = True\n").unwrap();
    let activity = diff_workspace_snapshots(&before, &capture(&root), 456.0);
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].operation, RunFileOperation::Modified);
    assert_eq!(activity[0].path, "edited.py");
    assert_eq!(activity[0].added_lines, Some(3));
    assert_eq!(activity[0].removed_lines, Some(2));
    let lines = activity[0].diff_lines.as_ref().unwrap();
    assert_eq!(json(&lines[0].kind), "removed");
    assert_eq!(json(&lines[lines.len() - 1].kind), "added");
}

#[test]
fn deleted_files_are_detected() {
    let (_dir, root) = workspace();
    let file = format!("{root}/gone.txt");
    fs::write(&file, "goodbye\n").unwrap();
    let before = capture(&root);
    fs::remove_file(&file).unwrap();
    let activity = diff_workspace_snapshots(&before, &capture(&root), 789.0);
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].operation, RunFileOperation::Deleted);
    assert_eq!(activity[0].path, "gone.txt");
    assert_eq!(activity[0].removed_lines, Some(1));
}

#[test]
fn dependency_and_repository_folders_are_ignored() {
    let (_dir, root) = workspace();
    let before = capture(&root);
    fs::create_dir_all(format!("{root}/node_modules")).unwrap();
    fs::create_dir_all(format!("{root}/.git")).unwrap();
    fs::write(
        format!("{root}/node_modules/ignored.js"),
        "console.log('x')",
    )
    .unwrap();
    fs::write(format!("{root}/.git/ignored.txt"), "internal").unwrap();
    assert!(diff_workspace_snapshots(&before, &capture(&root), 111.0).is_empty());
}

#[test]
fn the_watcher_can_start_from_a_given_snapshot() {
    let (_dir, root) = workspace();
    fs::write(format!("{root}/edited.txt"), "before\n").unwrap();
    fs::write(format!("{root}/gone.txt"), "delete me\n").unwrap();
    let before = capture(&root);
    fs::write(format!("{root}/new-file.ts"), "const value = 1;\n").unwrap();
    fs::write(format!("{root}/edited.txt"), "after\n").unwrap();
    fs::remove_file(format!("{root}/gone.txt")).unwrap();

    let seen: Arc<Mutex<Vec<RunFileActivity>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let mut options = WorkspaceActivityTrackerOptions::new(&root, Flavor::Posix);
    options.initial_snapshot = Some(before);
    options.poll_interval_ms = 10.0;
    let mut watcher =
        WorkspaceActivityWatcher::start(options, Arc::new(SystemClock), move |activity| {
            sink.lock().unwrap().extend(activity);
        });
    wait_for("workspace activity", || !seen.lock().unwrap().is_empty());
    watcher.stop();
    let seen = seen.lock().unwrap();
    let operation = |path: &str| {
        seen.iter()
            .find(|item| item.path == path)
            .map(|item| item.operation)
    };
    assert_eq!(operation("new-file.ts"), Some(RunFileOperation::Created));
    assert_eq!(operation("edited.txt"), Some(RunFileOperation::Modified));
    assert_eq!(operation("gone.txt"), Some(RunFileOperation::Deleted));
}

#[test]
fn oversized_files_get_no_excerpt() {
    let (_dir, root) = workspace();
    let file = format!("{root}/large.txt");
    let large = format!("{}\n", "a".repeat(129 * 1024));
    fs::write(&file, &large).unwrap();
    let before = capture(&root);
    fs::write(&file, format!("{large}tail\n")).unwrap();
    let activity = diff_workspace_snapshots(&before, &capture(&root), 222.0);
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].operation, RunFileOperation::Modified);
    assert_eq!(activity[0].diff_lines, None);
}

#[test]
fn mixed_edits_give_added_and_removed_lines() {
    let diff =
        create_text_diff_excerpt("alpha\nbeta\ngamma", "alpha\nbeta-2\ngamma\ndelta").unwrap();
    assert_eq!(diff.added_lines, 2);
    assert_eq!(diff.removed_lines, 1);
    let lines = diff.diff_lines.unwrap();
    assert!(lines.iter().any(|line| json(&line.kind) == "added"));
    assert!(lines.iter().any(|line| json(&line.kind) == "removed"));
}

#[test]
fn agent_scratch_files_are_ignored() {
    let (_dir, root) = workspace();
    let before = capture(&root);
    fs::create_dir_all(format!("{root}/.ubume/scratch/session-1")).unwrap();
    fs::write(
        format!("{root}/.ubume/scratch/session-1/_test_harness.html"),
        "<html></html>\n",
    )
    .unwrap();
    fs::write(format!("{root}/index.html"), "<html></html>\n").unwrap();
    let paths: Vec<String> = diff_workspace_snapshots(&before, &capture(&root), 789.0)
        .into_iter()
        .map(|item| item.path)
        .collect();
    assert_eq!(paths, ["index.html"]);
}

/// A fixture covering every scanner rule.
fn scanner_fixture() -> (tempfile::TempDir, String) {
    let (dir, root) = workspace();
    for index in 0..60 {
        let folder = format!("{root}/src/pkg{}/mod{}", index % 4, index % 3);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            format!("{folder}/file{index}.ts"),
            format!("export const v{index} = {index};\r\nline two\n"),
        )
        .unwrap();
    }
    for ignored in ["node_modules/pkg", ".git/objects", "dist", ".ubume/scratch"] {
        fs::create_dir_all(format!("{root}/{ignored}")).unwrap();
        fs::write(format!("{root}/{ignored}/ignored.js"), "ignored\n").unwrap();
    }
    fs::write(format!("{root}/.ubume/notes.txt"), "tracked\n").unwrap();
    fs::write(format!("{root}/.env"), "TRACKED=1\n").unwrap();
    fs::write(format!("{root}/image.png"), [1u8; 64]).unwrap();
    fs::write(format!("{root}/nul.txt"), [0x61, 0x00, 0x62]).unwrap();
    fs::write(format!("{root}/large.txt"), "z".repeat(129 * 1024)).unwrap();
    std::os::unix::fs::symlink(format!("{root}/src"), format!("{root}/src-link")).unwrap();
    std::os::unix::fs::symlink(&root, format!("{root}/src/loop")).unwrap();
    std::os::unix::fs::symlink(format!("{root}/.env"), format!("{root}/env-link")).unwrap();
    (dir, root)
}

#[test]
fn cached_and_uncached_captures_agree() {
    let (_dir, root) = scanner_fixture();
    let uncached = capture(&root);
    let mut cache = WorkspaceContentCache::new();
    let first = capture_cached(&root, &mut cache);
    let second = capture_cached(&root, &mut cache);
    let third = capture_cached(&root, &mut cache);
    for candidate in [&first, &second, &third, &capture(&root)] {
        assert_eq!(sorted(candidate), sorted(&uncached));
    }
    assert!(
        !uncached.contains_key("src-link/pkg0/mod0/file0.ts"),
        "links are not followed"
    );
    assert!(!uncached.contains_key("env-link"));
    assert!(!uncached.contains_key("node_modules/pkg/ignored.js"));
    assert!(!uncached.contains_key(".ubume/scratch/ignored.js"));
    let content = |path: &str| uncached.get(path).and_then(|file| file.content.clone());
    assert_eq!(content(".ubume/notes.txt").as_deref(), Some("tracked\n"));
    assert_eq!(content("image.png"), None);
    assert_eq!(content("nul.txt"), None);
    assert_eq!(content("large.txt"), None);
    assert_eq!(
        content("src/pkg0/mod0/file0.ts").as_deref(),
        Some("export const v0 = 0;\nline two\n")
    );
}

#[test]
fn cached_captures_see_creation_change_deletion_and_renaming() {
    let (_dir, root) = scanner_fixture();
    let mut cache = WorkspaceContentCache::new();
    let before = capture_cached(&root, &mut cache);
    fs::write(format!("{root}/created.ts"), "new\n").unwrap();
    fs::write(
        format!("{root}/src/pkg0/mod0/file0.ts"),
        "export const v0 = 1;\n",
    )
    .unwrap();
    fs::remove_file(format!("{root}/src/pkg1/mod1/file1.ts")).unwrap();
    fs::rename(
        format!("{root}/src/pkg2/mod2/file2.ts"),
        format!("{root}/src/pkg2/mod2/renamed.ts"),
    )
    .unwrap();
    let after = capture_cached(&root, &mut cache);
    let activity: Vec<String> = diff_workspace_snapshots(&before, &after, 1.0)
        .into_iter()
        .map(|item| format!("{}:{}", json(&item.operation).as_str().unwrap(), item.path))
        .collect();
    assert_eq!(
        activity,
        [
            "created:created.ts",
            "modified:src/pkg0/mod0/file0.ts",
            "deleted:src/pkg1/mod1/file1.ts",
            "deleted:src/pkg2/mod2/file2.ts",
            "created:src/pkg2/mod2/renamed.ts",
        ]
    );
    assert_eq!(sorted(&after), sorted(&capture(&root)));
}

#[test]
fn a_same_size_rewrite_with_its_old_time_is_read_again() {
    let (_dir, root) = workspace();
    let file = format!("{root}/same.txt");
    fs::write(&file, "aaaa\n").unwrap();
    let original = fs::metadata(&file).unwrap().modified().unwrap();
    let mut cache = WorkspaceContentCache::new();
    let before = capture_cached(&root, &mut cache);
    // Linux takes file times from a clock that moves in steps of up to ten milliseconds. Two
    // writes within one step have the same change time, and nothing could tell them apart.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(&file, "bbbb\n").unwrap();
    set_modified(&file, original);
    let after = capture_cached(&root, &mut cache);
    assert_eq!(
        after["same.txt"].content.as_deref(),
        Some("bbbb\n"),
        "the change time invalidates the cache"
    );
    let changes = diff_workspace_snapshots(&before, &after, 1.0);
    assert_eq!(changes[0].operation, RunFileOperation::Modified);
    assert_eq!(changes[0].added_lines, Some(1));
    assert_eq!(changes[0].removed_lines, Some(1));
}

#[test]
fn a_touch_is_a_modification_without_line_counts() {
    let (_dir, root) = workspace();
    let file = format!("{root}/touched.txt");
    fs::write(&file, "same\n").unwrap();
    let mut cache = WorkspaceContentCache::new();
    let before = capture_cached(&root, &mut cache);
    set_modified(&file, SystemTime::now() + Duration::from_secs(5));
    let after = capture_cached(&root, &mut cache);
    let changes = diff_workspace_snapshots(&before, &after, 1.0);
    assert_eq!(changes[0].operation, RunFileOperation::Modified);
    assert_eq!(changes[0].added_lines, None);
}

#[test]
fn unreadable_folders_are_skipped() {
    let (_dir, root) = workspace();
    let probe = fs::metadata(&root).unwrap();
    if std::os::unix::fs::MetadataExt::uid(&probe) == 0 {
        ubume_testkit::skip("the superuser may read every folder");
        return;
    }
    let locked = format!("{root}/locked");
    fs::create_dir(&locked).unwrap();
    fs::write(format!("{locked}/secret.txt"), "hidden\n").unwrap();
    fs::write(format!("{root}/visible.txt"), "visible\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let keys: Vec<String> = capture(&root).keys().cloned().collect();
    let cached: Vec<String> = capture_cached(&root, &mut WorkspaceContentCache::new())
        .keys()
        .cloned()
        .collect();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(keys, ["visible.txt"]);
    assert_eq!(cached, ["visible.txt"]);
}

#[test]
fn rapid_writes_are_reported_and_nothing_after_stop() {
    let (_dir, root) = workspace();
    let seen: Arc<Mutex<Vec<RunFileActivity>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let mut options = WorkspaceActivityTrackerOptions::new(&root, Flavor::Posix);
    options.poll_interval_ms = 15.0;
    let mut watcher =
        WorkspaceActivityWatcher::start(options, Arc::new(SystemClock), move |activity| {
            sink.lock().unwrap().extend(activity);
        });
    for index in 0..5 {
        fs::write(format!("{root}/rapid.txt"), format!("write {index}\n")).unwrap();
    }
    wait_for("rapid write", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|item| item.path == "rapid.txt")
    });
    watcher.stop();
    let count = seen.lock().unwrap().len();
    fs::write(format!("{root}/after-stop.txt"), "late\n").unwrap();
    std::thread::sleep(Duration::from_millis(80));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), count, "no activity after stop");
    assert_eq!(
        seen.iter()
            .find(|item| item.path == "rapid.txt")
            .map(|item| item.operation),
        Some(RunFileOperation::Created)
    );
}

#[test]
fn polling_goes_on_after_a_callback_panics() {
    let (_dir, root) = workspace();
    let paths: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&paths);
    let mut options = WorkspaceActivityTrackerOptions::new(&root, Flavor::Posix);
    options.poll_interval_ms = 10.0;
    let mut watcher =
        WorkspaceActivityWatcher::start(options, Arc::new(SystemClock), move |activity| {
            let first = {
                let mut paths = sink.lock().unwrap();
                paths.extend(activity.into_iter().map(|item| item.path));
                paths.len() == 1
            };
            assert!(!first, "display callback failure");
        });
    fs::write(format!("{root}/first.txt"), "1\n").unwrap();
    wait_for("first change", || {
        paths.lock().unwrap().iter().any(|path| path == "first.txt")
    });
    fs::write(format!("{root}/second.txt"), "2\n").unwrap();
    wait_for("change after a failure", || {
        paths
            .lock()
            .unwrap()
            .iter()
            .any(|path| path == "second.txt")
    });
    watcher.stop();
}

#[test]
fn the_tracker_follows_its_clock() {
    let (_dir, root) = workspace();
    let clock = ubume_core::ManualClock::new(1_000.0);
    let mut options = WorkspaceActivityTrackerOptions::new(&root, Flavor::Posix);
    options.poll_interval_ms = 50.0;
    let mut tracker =
        ubume_core::workspace::workspace_activity::WorkspaceActivityTracker::new(options, &clock);
    fs::write(format!("{root}/early.txt"), "x\n").unwrap();
    assert!(
        tracker.poll(&clock).is_empty(),
        "nothing is scanned before the interval"
    );
    clock.advance(Duration::from_millis(50));
    let changes = tracker.poll(&clock);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].detected_at, clock.now_ms());
    tracker.stop();
    assert_eq!(tracker.next_deadline(), None);
    clock.advance(Duration::from_millis(1_000));
    fs::write(format!("{root}/late.txt"), "x\n").unwrap();
    assert!(tracker.poll(&clock).is_empty());
}
