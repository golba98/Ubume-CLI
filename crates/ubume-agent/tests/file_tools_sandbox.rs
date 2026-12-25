//! What the file tools may write under each sandbox mode, and how they leave files: every test
//! looks at the bytes on the disk afterwards. The names of the permission tests start with
//! `sandbox_`.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use ubume_agent::event::NewEvent;
use ubume_agent::fs::{FsErrorCode, Observations, WriteIntent, local, resolve, version_of};
use ubume_agent::message::ContentBlock;
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode, SandboxPolicy};
use ubume_agent::tool::{
    EventLog, SessionContext, SpillStore, ToolCall, ToolError, ToolOutput, ToolSet,
};
use ubume_agent::tools::files;
use ubume_core::env::{Env, Platform};
use ubume_core::{CancelToken, Host};
use ubume_json::{Value, json};

/// Refuses, so that nothing here gets a wider mode.
struct Refuse;

impl Approver for Refuse {
    fn request(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &CancelToken,
    ) -> ApprovalOutcome {
        ApprovalOutcome::Rejected
    }
}

impl EventLog for Refuse {
    fn append(&self, _: NewEvent) -> Result<u64, String> {
        Ok(0)
    }
}

impl SpillStore for Refuse {
    fn save(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        Err("full".into())
    }
}

/// A workspace beside a folder no policy lists, and a temporary folder of the session's own.
struct Place {
    _keep: tempfile::TempDir,
    session: SessionContext,
    ws: String,
    outside: String,
    temporary: String,
}

impl Place {
    fn new(mode: SandboxMode) -> Place {
        // Everything below `/tmp` is writable, so the folders are somewhere else.
        let parent = Path::new("/var/tmp").canonicalize().unwrap();
        let keep = tempfile::tempdir_in(parent).unwrap();
        let folder = |name: &str| {
            let path = keep.path().join(name);
            fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (ws, outside, temporary) = (folder("ws"), folder("outside"), folder("temporary"));
        let env = Env::from_pairs(
            Platform::current(),
            [("TMPDIR".to_string(), temporary.clone())],
        );
        let session = SessionContext {
            id: "s".into(),
            host: Host::new(Platform::current(), env, &folder("home"), &ws),
            cwd: ws.clone(),
            policy: SandboxPolicy {
                mode,
                workspace_root: ws.clone(),
            },
            observations: Observations::default(),
            vision: false,
            approver: Arc::new(Refuse),
            log: Arc::new(Refuse),
            spill: Arc::new(Refuse),
        };
        Place {
            _keep: keep,
            session,
            ws,
            outside,
            temporary,
        }
    }

    fn call(&self, name: &str, arguments: Value) -> Result<ToolOutput, ToolError> {
        let cancel = CancelToken::new();
        let call = ToolCall {
            id: "c",
            session: &self.session,
            cancel: &cancel,
        };
        let tools = ToolSet::new(files::tools());
        tools
            .get(name)
            .unwrap()
            .execute(arguments.as_object().unwrap(), &call)
    }

    /// What the model reads of a call that succeeds.
    fn answer(&self, name: &str, arguments: Value) -> String {
        let output = self.call(name, arguments).unwrap();
        let [ContentBlock::Text { text, .. }] = output.content.as_slice() else {
            panic!("{:?}", output.content);
        };
        text.clone()
    }

    fn read(&self, path: &str) {
        self.call("read", json!({ "file_path": path })).unwrap();
    }

    fn absolute(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.to_string()
        } else {
            format!("{}/{path}", self.ws)
        }
    }

    /// Every way a model can change the file at `path`, which holds `old\n` and has been read.
    fn changes(&self, path: &str) -> [(&'static str, Value); 4] {
        let absolute = self.absolute(path);
        [
            ("write", json!({ "file_path": path, "content": "new\n" })),
            (
                "edit",
                json!({ "file_path": path, "old_string": "old", "new_string": "new" }),
            ),
            (
                "str_replace_editor",
                json!({ "command": "str_replace", "path": absolute, "old_str": "old",
                    "new_str": "new" }),
            ),
            (
                "str_replace_editor",
                json!({ "command": "insert", "path": absolute, "insert_line": 0,
                    "new_str": "new" }),
            ),
        ]
    }

    /// Every way a model can make a file at `path`.
    fn creations(&self, path: &str) -> [(&'static str, Value); 2] {
        let absolute = self.absolute(path);
        [
            ("write", json!({ "file_path": path, "content": "new\n" })),
            (
                "str_replace_editor",
                json!({ "command": "create", "path": absolute, "file_text": "new\n" }),
            ),
        ]
    }

    /// Each tool is refused by the policy, and neither an old nor a new file is touched.
    fn assert_refused(&self, path: &str) {
        let real = Path::new(&self.ws).join(path);
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::write(&real, "old\n").unwrap();
        self.read(path);
        let denied = format!(
            "[sandbox: file access denied under {} mode]",
            self.session.policy.mode
        );
        for (tool, arguments) in self.changes(path) {
            let error = self.call(tool, arguments).unwrap_err();
            assert!(
                error.message.starts_with(&denied),
                "{tool} {path}: {error:?}"
            );
            assert_eq!(error.info, Some(("FsError", "FS_SANDBOX_DENIED")));
            assert_eq!(fs::read(&real).unwrap(), b"old\n", "{tool} {path}");
        }
        // A new name beside a link to a file does not go through the link.
        if fs::symlink_metadata(&real).unwrap().is_symlink() {
            return;
        }
        let unmade = format!("{path}.unmade");
        for (tool, arguments) in self.creations(&unmade) {
            let error = self.call(tool, arguments).unwrap_err();
            assert!(
                error.message.starts_with(&denied),
                "{tool} {path}: {error:?}"
            );
            assert!(!Path::new(&self.ws).join(&unmade).exists(), "{tool} {path}");
        }
        assert_no_leftovers(real.parent().unwrap());
    }

    /// Each tool may change and make the file.
    fn assert_allowed(&self, path: &str) {
        let real = Path::new(&self.ws).join(path);
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        for index in 0..4 {
            fs::write(&real, "old\n").unwrap();
            self.read(path);
            let (tool, arguments) = self.changes(path)[index].clone();
            self.call(tool, arguments).unwrap();
            assert_ne!(fs::read(&real).unwrap(), b"old\n", "{tool} {path}");
        }
        for index in 0..2 {
            let made = format!("{path}.made{index}");
            let (tool, arguments) = self.creations(&made)[index].clone();
            self.call(tool, arguments).unwrap();
            let made = Path::new(&self.ws).join(made);
            assert_eq!(fs::read(made).unwrap(), b"new\n", "{tool} {path}");
        }
        assert_no_leftovers(real.parent().unwrap());
    }

    /// Paths inside and around the workspace that reach files in different ways.
    fn paths(&self) -> (Vec<String>, Vec<String>) {
        fs::create_dir_all(format!("{}/sub", self.ws)).unwrap();
        symlink(&self.outside, format!("{}/out", self.ws)).unwrap();
        symlink(format!("{}/sub", self.ws), format!("{}/in", self.ws)).unwrap();
        fs::write(format!("{}/linked", self.outside), "old\n").unwrap();
        symlink(
            format!("{}/linked", self.outside),
            format!("{}/file-out", self.ws),
        )
        .unwrap();
        let inside = [
            "file".to_string(),
            "sub/deep/file".to_string(),
            "in/file".to_string(),
            ".git/config".to_string(),
            "sub/../climbed".to_string(),
            format!("{}/file", self.temporary),
            format!("/tmp/ubume-sandbox-{}/file", uuid::Uuid::new_v4()),
        ];
        let outside = [
            format!("{}/file", self.outside),
            "../outside/climbed".to_string(),
            "sub/../../sibling".to_string(),
            "out/through-a-folder-link".to_string(),
            "file-out".to_string(),
            format!("{}-other/file", self.ws),
        ];
        (inside.to_vec(), outside.to_vec())
    }
}

fn assert_no_leftovers(folder: &Path) {
    for entry in fs::read_dir(folder).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmpdir"), "{name} was left behind");
    }
}

fn remove_tmp(paths: &[String]) {
    for path in paths {
        if path.starts_with("/tmp/") {
            let _ = fs::remove_dir_all(Path::new(path).parent().unwrap());
        }
    }
}

#[test]
fn sandbox_read_only_lets_no_tool_write_anywhere() {
    let place = Place::new(SandboxMode::ReadOnly);
    let (inside, outside) = place.paths();
    let all: Vec<String> = inside.into_iter().chain(outside).collect();
    for path in &all {
        place.assert_refused(path);
    }
    remove_tmp(&all);
}

#[test]
fn sandbox_workspace_write_allows_the_workspace_and_temporary_folders_only() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let (inside, outside) = place.paths();
    for path in &inside {
        place.assert_allowed(path);
    }
    for path in &outside {
        place.assert_refused(path);
    }
    remove_tmp(&inside);
}

#[test]
fn sandbox_full_access_allows_every_path() {
    let place = Place::new(SandboxMode::DangerFullAccess);
    let (inside, outside) = place.paths();
    for path in inside.iter().chain(&outside) {
        // A file through a link to a file is written where the link leads.
        place.assert_allowed(path);
    }
    remove_tmp(&inside);
}

/// Reads a file in the workspace, turns its folder or itself into a link that leads outside,
/// and tries every change.
fn swapped(mode: SandboxMode, swap_folder: bool) {
    for index in 0..4 {
        let place = Place::new(mode);
        let real = format!("{}/sub/file", place.ws);
        fs::create_dir(format!("{}/sub", place.ws)).unwrap();
        fs::write(&real, "old\n").unwrap();
        let target = format!("{}/file", place.outside);
        fs::write(&target, "old\n").unwrap();
        place.read("sub/file");
        let (tool, arguments) = place.changes("sub/file")[index].clone();
        if swap_folder {
            fs::remove_dir_all(format!("{}/sub", place.ws)).unwrap();
            symlink(&place.outside, format!("{}/sub", place.ws)).unwrap();
        } else {
            fs::remove_file(&real).unwrap();
            symlink(&target, &real).unwrap();
        }
        let result = place.call(tool, arguments);
        // Refused under every mode: the link leads to a file this session never read.
        assert!(result.is_err(), "{tool} under {mode}");
        assert_eq!(fs::read(&target).unwrap(), b"old\n", "{tool} under {mode}");
        assert_no_leftovers(Path::new(&place.outside));
    }
}

#[test]
fn sandbox_a_link_swapped_in_after_reading_is_not_followed_out() {
    for mode in [
        SandboxMode::ReadOnly,
        SandboxMode::WorkspaceWrite,
        SandboxMode::DangerFullAccess,
    ] {
        swapped(mode, true);
        swapped(mode, false);
    }
}

#[test]
fn sandbox_write_text_checks_the_policy_on_the_target_as_it_is_now() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let host = &place.session.host;
    fs::create_dir(format!("{}/sub", place.ws)).unwrap();
    let target = resolve(host, &place.ws, "sub/new").unwrap();
    // The folder turns into a link after the path was resolved.
    fs::remove_dir(format!("{}/sub", place.ws)).unwrap();
    symlink(&place.outside, format!("{}/sub", place.ws)).unwrap();
    for intent in [
        WriteIntent::CreateIfAbsent,
        WriteIntent::ReplaceIfVersion(version_of(&place.ws).unwrap().unwrap()),
    ] {
        let error =
            local::write_text(host, &target, "new", &intent, &place.session.policy).unwrap_err();
        assert_eq!(error.code, FsErrorCode::SandboxDenied);
    }
    assert_eq!(fs::read_dir(&place.outside).unwrap().count(), 0);
}

#[test]
fn sandbox_a_link_at_the_new_files_own_path_is_never_written_through() {
    let place = Place::new(SandboxMode::DangerFullAccess);
    let host = &place.session.host;
    let target = resolve(host, &place.ws, "new").unwrap();
    let elsewhere = format!("{}/victim", place.outside);
    // Dangling, so nothing is at the path when it is looked at.
    symlink(&elsewhere, &target.key).unwrap();
    let error = local::write_text(
        host,
        &target,
        "new",
        &WriteIntent::CreateIfAbsent,
        &place.session.policy,
    )
    .unwrap_err();
    assert_eq!(error.code, FsErrorCode::NotRegularFile, "{}", error.message);
    assert!(!Path::new(&elsewhere).exists());
    assert_no_leftovers(Path::new(&place.ws));
}

#[test]
fn sandbox_a_folder_link_that_leads_nowhere_makes_nothing_outside() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let missing = format!("{}/missing", place.outside);
    symlink(&missing, format!("{}/dangling", place.ws)).unwrap();
    for path in ["dangling/file", "dangling/deep/file"] {
        for (tool, arguments) in place.creations(path) {
            assert!(place.call(tool, arguments).is_err(), "{tool} {path}");
            assert!(!Path::new(&missing).exists(), "{tool} {path}");
        }
    }
    assert_eq!(fs::read_dir(&place.outside).unwrap().count(), 0);
    assert_no_leftovers(Path::new(&place.ws));
}

#[test]
fn a_new_file_is_private_and_a_replaced_file_keeps_its_mode() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let path = Path::new(&place.ws).join("new");
    let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
    place
        .call("write", json!({ "file_path": "new", "content": "old\n" }))
        .unwrap();
    assert_eq!(mode(), 0o600);
    for kept in [0o755, 0o640, 0o444] {
        for index in 0..4 {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::write(&path, "old\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(kept)).unwrap();
            place.read("new");
            let (tool, arguments) = place.changes("new")[index].clone();
            place.call(tool, arguments).unwrap();
            assert_ne!(fs::read(&path).unwrap(), b"old\n", "{tool}");
            assert_eq!(mode(), kept, "{tool}");
        }
    }
    assert_no_leftovers(Path::new(&place.ws));
}

#[test]
fn a_replaced_file_is_a_new_one_so_other_names_keep_the_old_bytes() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let outside = format!("{}/original", place.outside);
    fs::write(&outside, "old\n").unwrap();
    fs::hard_link(&outside, format!("{}/second-name", place.ws)).unwrap();
    place.read("second-name");
    place
        .call(
            "write",
            json!({ "file_path": "second-name", "content": "new\n" }),
        )
        .unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"old\n");
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 1);
}

#[test]
fn a_write_that_fails_leaves_the_old_file_and_no_temporary_files() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let folder = Path::new(&place.ws).join("locked");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("file"), "old\n").unwrap();
    place.read("locked/file");
    // A call that was cancelled writes nothing.
    let cancel = CancelToken::new();
    cancel.cancel();
    let call = ToolCall {
        id: "c",
        session: &place.session,
        cancel: &cancel,
    };
    let arguments = json!({ "file_path": "locked/file", "content": "new\n" });
    let tools = ToolSet::new(files::tools());
    let error = tools
        .get("write")
        .unwrap()
        .execute(arguments.as_object().unwrap(), &call)
        .unwrap_err();
    assert_eq!(error.message, "write aborted");
    // Not even the folder of a new file is made.
    let arguments_new = json!({ "file_path": "new-folder/file", "content": "new\n" });
    let error = tools
        .get("write")
        .unwrap()
        .execute(arguments_new.as_object().unwrap(), &call)
        .unwrap_err();
    assert_eq!(error.message, "write aborted");
    assert!(!Path::new(&place.ws).join("new-folder").exists());
    assert_eq!(fs::read(folder.join("file")).unwrap(), b"old\n");
    assert_no_leftovers(&folder);
    // A folder nothing can be made in.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let locked = fs::write(folder.join("probe"), "").is_err();
    let result = place.call("write", arguments);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    if locked {
        assert!(result.is_err());
        assert_eq!(fs::read(folder.join("file")).unwrap(), b"old\n");
        assert_no_leftovers(&folder);
    } else {
        ubume_testkit::skip("root ignores file modes");
    }
}

#[test]
fn of_two_threads_that_write_one_version_of_a_file_one_wins() {
    let place = Place::new(SandboxMode::WorkspaceWrite);
    let host = &place.session.host;
    let policy = &place.session.policy;
    let target = resolve(host, &place.ws, "file").unwrap();
    for round in 0..50 {
        let _ = fs::remove_file(&target.key);
        // Both create in even rounds and both replace in odd ones.
        let intent = if round % 2 == 0 {
            WriteIntent::CreateIfAbsent
        } else {
            fs::write(&target.key, "old").unwrap();
            WriteIntent::ReplaceIfVersion(version_of(&target.key).unwrap().unwrap())
        };
        let start = Barrier::new(2);
        let contents = ["first".repeat(1000), "second!".repeat(1000)];
        let results: Vec<_> = std::thread::scope(|scope| {
            let writers: Vec<_> = contents
                .iter()
                .map(|content| {
                    let (start, target, intent) = (&start, &target, &intent);
                    scope.spawn(move || {
                        start.wait();
                        local::write_text(host, target, content, intent, policy).is_ok()
                    })
                })
                .collect();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        assert_eq!(
            results.iter().filter(|won| **won).count(),
            1,
            "round {round}"
        );
        let winner = &contents[usize::from(results[1])];
        assert_eq!(&fs::read_to_string(&target.key).unwrap(), winner);
        assert_no_leftovers(Path::new(&place.ws));
    }
}

#[test]
fn a_search_through_one_huge_file_ends_soon_after_the_cancellation() {
    let place = Place::new(SandboxMode::ReadOnly);
    // A file with a hole: long to read, and takes no room on the disk.
    let huge = fs::File::create(format!("{}/huge", place.ws)).unwrap();
    huge.set_len(64 << 30).unwrap();
    let cancel = CancelToken::new();
    let call = ToolCall {
        id: "c",
        session: &place.session,
        cancel: &cancel,
    };
    let arguments = json!({ "pattern": "needle", "path": "huge" });
    let tools = ToolSet::new(files::tools());
    let (error, waited) = std::thread::scope(|scope| {
        let search = scope.spawn(|| {
            tools
                .get("grep")
                .unwrap()
                .execute(arguments.as_object().unwrap(), &call)
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!search.is_finished());
        let cancelled = Instant::now();
        cancel.cancel();
        (search.join().unwrap().unwrap_err(), cancelled.elapsed())
    });
    assert_eq!(error.info, Some(("SearchError", "SEARCH_ABORTED")));
    assert!(waited < Duration::from_secs(5), "{waited:?}");
}

/// DIVERGENCES.md, entry 52: ripgrep prints files as its threads finish them, and waits at a pipe.
#[test]
fn grep_lists_files_by_path_and_does_not_wait_at_a_pipe() {
    let place = Place::new(SandboxMode::ReadOnly);
    for name in ["b.txt", "a/z.txt", "c.txt", "a.txt"] {
        let path = Path::new(&place.ws).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "needle\n").unwrap();
    }
    let pipe = format!("{}/pipe", place.ws);
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let found = place.answer("grep", json!({ "pattern": "needle" }));
    let files: Vec<&str> = found
        .lines()
        .filter(|line| line.ends_with(".txt"))
        .map(|line| line.strip_prefix(place.ws.as_str()).unwrap_or(line))
        .map(|line| line.trim_start_matches('/'))
        .collect();
    assert_eq!(files, ["a.txt", "a/z.txt", "b.txt", "c.txt"], "{found}");
    let nothing = place.answer("grep", json!({ "pattern": "needle", "path": pipe }));
    assert_eq!(nothing, "No matches found");
}

/// DIVERGENCES.md, entry 53.
#[test]
fn a_line_cut_inside_an_emoji_ends_with_a_replacement_character() {
    let place = Place::new(SandboxMode::ReadOnly);
    let line = format!("{}👋 and more\n", "x".repeat(1999));
    fs::write(format!("{}/long.txt", place.ws), line).unwrap();
    let shown = place.answer("read", json!({ "file_path": "long.txt" }));
    assert!(
        shown.contains("x\u{fffd}... (line truncated to 2000 chars)"),
        "{shown}"
    );
}
