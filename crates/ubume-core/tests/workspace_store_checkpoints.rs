//! Replays exact-byte checkpoints as recorded from the reference
//! (`parity/core/workspace_store_checkpoints.ts`): unified diffs, programs of file edits and
//! store calls with every result and file, and restores stopped at each of their steps
//! followed by startup recovery.
//!
//! Git runs through a wrapper that points its global and system configuration at an empty
//! file, so the user's settings cannot change what it lists.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use ubume_core::workspace::checkpoints::patch::create_two_files_patch;
use ubume_core::workspace::checkpoints::{
    CheckpointStore, FileBoundary, FileCheckpoint, RestoreInterruption, RestoreOperation,
    RestoreStep, assert_file_recovery_ready, pending_file_recoveries,
};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    umask: u32,
    patches: Vec<Patch>,
    scenarios: Vec<Scenario>,
    crashes: Vec<Crash>,
}

#[derive(Deserialize)]
struct Patch {
    path: String,
    before: String,
    after: String,
    patch: String,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    #[serde(default)]
    managed: bool,
    steps: Vec<serde_json::Map<String, Value>>,
    results: Vec<Value>,
}

#[derive(Deserialize)]
struct Crash {
    step: String,
    index: Option<usize>,
    operations: Value,
    stopped: Value,
    recovered: Value,
    after: Value,
}

static TEMPORARY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.ubume-restore-[0-9a-f-]{36}").unwrap());
static JOURNAL_TEMPORARY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"restore\.json\.[0-9a-f-]{36}\.tmp").unwrap());

/// JSON text as the reference writes it, keys in order.
fn text(value: &Value) -> String {
    ubume_json::stringify(value)
}

fn json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::from_str(&ubume_json::to_string(value).unwrap()).unwrap()
}

/// Restore operations keyed as the reference builds them: `path`, then `target` and `current`
/// when present.
fn operations_json(operations: &[RestoreOperation]) -> Value {
    Value::Array(
        operations
            .iter()
            .map(|operation| {
                let mut entry = serde_json::Map::new();
                entry.insert("path".into(), Value::String(operation.path.clone()));
                if let Some(target) = &operation.target {
                    entry.insert("target".into(), json(target));
                }
                if let Some(current) = &operation.current {
                    entry.insert("current".into(), json(current));
                }
                Value::Object(entry)
            })
            .collect(),
    )
}

/// A scenario's folder, its workspace, and a host whose data folder is inside it.
struct Place {
    root: String,
    workspace: String,
    host: Host,
    git: String,
    config: String,
}

impl Place {
    fn new(base: &str, name: &str) -> Place {
        let root = format!("{base}/{name}");
        let workspace = format!("{root}/project");
        fs::create_dir_all(&workspace).unwrap();
        let config = format!("{base}/empty-gitconfig");
        fs::write(&config, "").unwrap();
        let git = format!("{base}/git");
        if !std::path::Path::new(&git).exists() {
            fs::write(
                &git,
                format!(
                    "#!/bin/sh\nGIT_CONFIG_GLOBAL='{config}' GIT_CONFIG_SYSTEM='{config}' \
                     GIT_CONFIG_NOSYSTEM=1 exec git \"$@\"\n"
                ),
            )
            .unwrap();
            ubume_testkit::make_executable(&git);
        }
        let platform = Platform::current();
        let mut env = Env::new(platform);
        env.set("HOME", &format!("{base}/home"));
        env.set("UBUME_DATA_DIR", &format!("{root}/managed-data"));
        let host = Host::new(platform, env, &format!("{base}/home"), &workspace);
        Place {
            root,
            workspace,
            host,
            git,
            config,
        }
    }

    fn store(
        &self,
        conversation: &str,
        data_root: Option<&str>,
    ) -> Result<CheckpointStore, String> {
        Ok(
            CheckpointStore::new(&self.host, &self.workspace, conversation, data_root)?
                .with_git(Some(&self.git)),
        )
    }

    fn norm(&self, value: &str) -> String {
        let relative = value.replace(&self.root, "<scenario>");
        let named = TEMPORARY.replace_all(&relative, ".ubume-restore-<uuid>");
        JOURNAL_TEMPORARY
            .replace_all(&named, "restore.json.<uuid>.tmp")
            .into_owned()
    }

    /// Every entry under `folder`, as the parity script lists them.
    fn tree(&self, folder: &str) -> Value {
        let mut out = serde_json::Map::new();
        self.walk(folder, folder, &mut out);
        Value::Object(out)
    }

    fn walk(&self, folder: &str, dir: &str, out: &mut serde_json::Map<String, Value>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        for name in names {
            if name == ".git" {
                continue;
            }
            let full = format!("{dir}/{name}");
            let metadata = fs::symlink_metadata(&full).unwrap();
            let key = self.norm(&full[folder.len() + 1..]);
            let mode = metadata.permissions().mode() & 0o777;
            if metadata.file_type().is_symlink() {
                let target = fs::read_link(&full).unwrap();
                out.insert(key, serde_json::json!({ "link": target.to_string_lossy() }));
            } else if metadata.is_dir() {
                out.insert(format!("{key}/"), serde_json::json!({ "mode": mode }));
                self.walk(folder, &full, out);
            } else {
                let Ok(bytes) = fs::read(&full) else {
                    out.insert(key, serde_json::json!({ "unreadable": true, "mode": mode }));
                    continue;
                };
                let shown = if bytes.len() > 512 {
                    Value::String(format!("{} bytes", bytes.len()))
                } else {
                    Value::Array(bytes.iter().map(|byte| Value::from(*byte)).collect())
                };
                out.insert(key, serde_json::json!({ "bytes": shown, "mode": mode }));
            }
        }
    }

    fn git(&self, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.workspace)
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_SYSTEM", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

fn outcome<T: serde::Serialize>(place: &Place, result: Result<T, String>) -> Value {
    match result {
        Ok(value) => serde_json::json!({ "ok": json(&value) }),
        Err(message) => serde_json::json!({ "error": place.norm(&message) }),
    }
}

fn set_mode(path: &str, mode: u64) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode as u32)).unwrap();
}

fn write(path: &str, bytes: &[u8]) {
    fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn remove(path: &str) {
    let metadata = fs::symlink_metadata(path).unwrap();
    if metadata.is_dir() {
        fs::remove_dir_all(path).unwrap();
    } else {
        fs::remove_file(path).unwrap();
    }
}

fn point(
    spec: &Value,
    id: usize,
    boundaries: &HashMap<String, FileBoundary>,
) -> Result<FileCheckpoint, String> {
    let boundary = |key: &str| -> Option<FileBoundary> {
        spec.get(key)
            .and_then(Value::as_str)
            .map(|name| boundaries[name].clone())
    };
    let mut before = boundary("before").ok_or("a point needs a before boundary")?;
    let mut after = boundary("after");
    if spec.get("beforeIncomplete") == Some(&Value::Bool(true)) {
        before.complete = false;
    }
    if spec.get("afterIncomplete") == Some(&Value::Bool(true))
        && let Some(after) = after.as_mut()
    {
        after.complete = false;
    }
    if let (Some(skip), Some(after)) = (spec.get("skip").and_then(Value::as_array), after.as_mut())
    {
        after
            .skipped
            .extend(skip.iter().map(|path| path.as_str().unwrap().to_string()));
    }
    Ok(FileCheckpoint {
        id: id.to_string(),
        turn_id: id as i64,
        message_count: 0,
        prompt: "edit".to_string(),
        before,
        after,
        recovery_invalidated: spec.get("recoveryInvalidated").and_then(Value::as_bool),
    })
}

fn run_scenario(base: &str, index: usize, scenario: &Scenario, report: &mut Report) {
    let place = Place::new(base, &format!("scenarios/{index}"));
    let data_root = format!("{}/data", place.root);
    let data_root = (!scenario.managed).then_some(data_root.as_str());
    let mut stores: HashMap<String, CheckpointStore> = HashMap::new();
    let mut boundaries: HashMap<String, FileBoundary> = HashMap::new();
    let mut operations: HashMap<String, Vec<RestoreOperation>> = HashMap::new();
    for (step_index, (step, want)) in scenario.steps.iter().zip(&scenario.results).enumerate() {
        let op = step["op"].as_str().unwrap();
        let what = || format!("{} / step {step_index} ({op})", scenario.name);
        let path = step
            .get("path")
            .and_then(Value::as_str)
            .map(|path| format!("{}/{path}", place.workspace))
            .unwrap_or_default();
        let name = |key: &str| step[key].as_str().unwrap().to_string();
        let conversation = step
            .get("conversation")
            .and_then(Value::as_str)
            .unwrap_or("chat_test")
            .to_string();
        if !stores.contains_key(&conversation)
            && op != "open"
            && let Ok(store) = place.store(&conversation, data_root)
        {
            stores.insert(conversation.clone(), store);
        }
        let store = stores.get("chat_test");
        let mut got = Value::Null;
        match op {
            "write" => {
                let bytes: Vec<u8> = match step.get("bytes") {
                    Some(Value::Array(bytes)) => bytes
                        .iter()
                        .map(|byte| byte.as_u64().unwrap() as u8)
                        .collect(),
                    _ => step["text"].as_str().unwrap().as_bytes().to_vec(),
                };
                write(&path, &bytes);
                if let Some(mode) = step.get("mode").and_then(Value::as_u64) {
                    set_mode(&path, mode);
                }
            }
            "fill" => {
                let byte = step["byte"].as_u64().unwrap() as u8;
                write(&path, &vec![byte; step["count"].as_u64().unwrap() as usize]);
            }
            "chmod" => set_mode(&path, step["mode"].as_u64().unwrap()),
            "rm" => remove(&path),
            "mkdir" => fs::create_dir_all(&path).unwrap(),
            "symlink" => std::os::unix::fs::symlink(name("target"), &path).unwrap(),
            "git" => {
                let args: Vec<&str> = step["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap())
                    .collect();
                place.git(&args);
            }
            "open" => {
                got = outcome(
                    &place,
                    place
                        .store(&conversation, data_root)
                        .map(|store| place.norm(&store.directory)),
                );
            }
            "capture" => {
                let result = store.unwrap().capture();
                if let Ok(boundary) = &result {
                    boundaries.insert(name("name"), boundary.clone());
                }
                got = outcome(&place, result);
            }
            "changed" => {
                got = json(
                    &store
                        .unwrap()
                        .changed(&boundaries[&name("before")], &boundaries[&name("after")]),
                );
            }
            "patch" => {
                got = outcome(
                    &place,
                    store.unwrap().patch(
                        &boundaries[&name("before")],
                        &boundaries[&name("after")],
                        &name("path"),
                    ),
                );
            }
            "preview" => {
                let points: Vec<FileCheckpoint> = step["points"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(id, spec)| point(spec, id, &boundaries).unwrap())
                    .collect();
                let result = store.unwrap().preview(&points).map(|preview| {
                    operations.insert(name("name"), preview.clone());
                    serde_json::json!({ "points": json(&points), "operations": operations_json(&preview) })
                });
                got = outcome(&place, result);
            }
            "restore" => {
                got = outcome(&place, store.unwrap().restore(&operations[&name("ops")]));
            }
            "recover" => got = outcome(&place, store.unwrap().recover()),
            "journal" => {
                let target = &stores[&conversation];
                fs::create_dir_all(&target.directory).unwrap();
                let journal = format!("{}/restore.json", target.directory);
                fs::write(&journal, name("text")).unwrap();
                if !step.contains_key("conversation") {
                    let mut result = outcome(&place, target.recover());
                    result["files"] = place.tree(&place.workspace);
                    got = result;
                    let _ = fs::remove_file(&journal);
                }
            }
            "journalFor" => {
                let store = store.unwrap();
                fs::create_dir_all(&store.directory).unwrap();
                let text = text(&serde_json::json!({
                    "version": 1,
                    "operations": operations_json(&operations[&name("ops")]),
                }));
                fs::write(format!("{}/restore.json", store.directory), &text).unwrap();
                got = Value::String(text);
            }
            "journalRecover" => {
                let store = store.unwrap();
                let file = |spec: &Value| -> Value {
                    let boundary = &boundaries[spec["boundary"].as_str().unwrap()];
                    let file = &boundary.files[spec["path"].as_str().unwrap()];
                    match spec.get("mode") {
                        None => json(file),
                        Some(Value::String(mode)) if mode == "<undefined>" => {
                            serde_json::json!({ "hash": file.hash })
                        }
                        Some(mode) => serde_json::json!({ "hash": file.hash, "mode": mode }),
                    }
                };
                let current = file(&step["current"]);
                let target = file(&step["target"]);
                let a = format!("{}/a", place.workspace);
                fs::write(&a, "new").unwrap();
                set_mode(&a, target["mode"].as_u64().unwrap());
                fs::create_dir_all(&store.directory).unwrap();
                let journal = text(&serde_json::json!({
                    "version": 1,
                    "operations": [{ "path": "a", "target": target, "current": current }],
                }));
                fs::write(format!("{}/restore.json", store.directory), &journal).unwrap();
                let mut result = outcome(&place, store.recover());
                result["journal"] = Value::String(journal);
                result["files"] = place.tree(&place.workspace);
                got = result;
                let _ = fs::remove_file(format!("{}/restore.json", store.directory));
                for entry in fs::read_dir(&place.workspace).unwrap() {
                    let entry = entry.unwrap();
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .contains(".ubume-restore-")
                    {
                        fs::remove_file(entry.path()).unwrap();
                    }
                }
                set_mode(&a, 0o644);
                fs::write(&a, "old").unwrap();
            }
            "corrupt" | "removeBlob" => {
                let boundary = &boundaries[&name("boundary")];
                let hash = &boundary.files[step["path"].as_str().unwrap()].hash;
                let blob = format!("{}/blobs/{hash}", store.unwrap().directory);
                if op == "corrupt" {
                    fs::write(&blob, name("text")).unwrap();
                } else {
                    fs::remove_file(&blob).unwrap();
                }
            }
            "pending" => {
                let recovering = step.get("recovering").and_then(Value::as_str);
                got = serde_json::json!({
                    "pending": outcome(&place, pending_file_recoveries(&place.host, &place.workspace)),
                    "ready": outcome(
                        &place,
                        assert_file_recovery_ready(&place.host, &place.workspace, recovering),
                    ),
                });
            }
            "mkdirData" | "writeData" => {
                let probe = place.store("chat_x", None).unwrap();
                let data = std::path::Path::new(&probe.directory)
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let target = format!("{data}/{}", name("path"));
                if op == "mkdirData" {
                    fs::create_dir_all(&target).unwrap();
                } else {
                    write(&target, name("text").as_bytes());
                }
            }
            "files" => got = place.tree(&place.workspace),
            "store" => got = place.tree(&store.unwrap().directory),
            other => panic!("unknown op {other}"),
        }
        report.check(what, text(&got), text(want));
    }
}

/// A restore of four kinds of change, as the parity script sets it up.
fn crash_setup(place: &Place) -> (CheckpointStore, Vec<RestoreOperation>) {
    let store = place
        .store("chat_test", Some(&format!("{}/data", place.root)))
        .unwrap();
    let at = |name: &str| format!("{}/{name}", place.workspace);
    fs::write(at("a"), "a old\n").unwrap();
    fs::write(at("b"), "b old\n").unwrap();
    set_mode(&at("b"), 0o666);
    fs::write(at("d"), "d old\n").unwrap();
    set_mode(&at("d"), 0o750);
    let before = store.capture().unwrap();
    fs::write(at("a"), "a new\n").unwrap();
    fs::write(at("b"), "b new\n").unwrap();
    fs::write(at("c"), "c created\n").unwrap();
    fs::remove_file(at("d")).unwrap();
    let after = store.capture().unwrap();
    let point = FileCheckpoint {
        id: "1".into(),
        turn_id: 1,
        message_count: 0,
        prompt: "edit".into(),
        before,
        after: Some(after),
        recovery_invalidated: None,
    };
    let operations = store.preview(&[point]).unwrap();
    (store, operations)
}

fn step_of(case: &Crash) -> RestoreStep {
    match (case.step.as_str(), case.index) {
        ("Verified", _) => RestoreStep::Verified,
        ("JournalWritten", _) => RestoreStep::JournalWritten,
        ("JournalCommitted", _) => RestoreStep::JournalCommitted,
        ("Finished", _) => RestoreStep::Finished,
        ("BeforeOperation", Some(index)) => RestoreStep::BeforeOperation(index),
        ("TemporaryWritten", Some(index)) => RestoreStep::TemporaryWritten(index),
        ("Renamed", Some(index)) => RestoreStep::Renamed(index),
        ("Applied", Some(index)) => RestoreStep::Applied(index),
        other => panic!("unknown step {other:?}"),
    }
}

fn without_temporaries(tree: &Value) -> Value {
    let mut tree = tree.clone();
    if let Some(workspace) = tree.get_mut("workspace").and_then(Value::as_object_mut) {
        workspace.retain(|key, _| !key.contains(".ubume-restore-"));
    }
    // A failed restore removes its journal temporary; a crash leaves it.
    if let Some(store) = tree.get_mut("store").and_then(Value::as_object_mut) {
        store.retain(|key, _| !key.contains("restore.json.<uuid>.tmp"));
    }
    tree
}

fn run_crash(base: &str, case: &Crash, fail: bool, report: &mut Report) {
    let label = format!(
        "{} at {}{}",
        if fail { "failure" } else { "crash" },
        case.step,
        case.index
            .map(|index| format!("({index})"))
            .unwrap_or_default()
    );
    let place = Place::new(base, &format!("crashes/{label}"));
    let (store, operations) = crash_setup(&place);
    report.check(
        || format!("{label} operations"),
        text(&operations_json(&operations)),
        text(&case.operations),
    );
    let step = step_of(case);
    let state = |place: &Place| {
        serde_json::json!({
            "workspace": place.tree(&place.workspace),
            "store": place.tree(&store.directory),
        })
    };
    let result = store.restore_observed(&operations, &mut |reached| {
        if reached != step {
            return Ok(());
        }
        Err(if fail {
            RestoreInterruption::Fail("injected failure".into())
        } else {
            RestoreInterruption::Crash
        })
    });
    if fail {
        // A failure is the stop and the recovery in one: the restore rolls back as recovery
        // would, and reports the recovery's own failure when it has one.
        let want = match case.recovered.get("error") {
            Some(Value::String(message))
                if !matches!(step, RestoreStep::Verified | RestoreStep::JournalWritten) =>
            {
                message.clone()
            }
            _ => "injected failure".to_string(),
        };
        report.check(
            || format!("{label} result"),
            result.map_err(|message| place.norm(&message)),
            Err(want),
        );
        report.check(
            || format!("{label} files"),
            text(&state(&place)),
            text(&without_temporaries(&case.after)),
        );
        return;
    }
    report.check(|| format!("{label} result"), result.is_err(), true);
    report.check(
        || format!("{label} files when stopped"),
        text(&state(&place)),
        text(&case.stopped),
    );
    report.check(
        || format!("{label} recovery"),
        text(&outcome(&place, store.recover())),
        text(&case.recovered),
    );
    report.check(
        || format!("{label} files after recovery"),
        text(&state(&place)),
        text(&case.after),
    );
}

/// The permission bits the file creation mask leaves on a new file asking for 0o666.
fn umask_of_this_process(base: &str) -> u32 {
    let probe = format!("{base}/umask-probe");
    fs::write(&probe, "").unwrap();
    let mode = fs::metadata(&probe).unwrap().permissions().mode() & 0o777;
    fs::remove_file(&probe).unwrap();
    0o666 & !mode
}

#[test]
fn checkpoints_match_the_reference() {
    let golden: Golden = load_golden("core", "workspace_store_checkpoints.json");
    let mut report = Report::default();
    for case in &golden.patches {
        report.check(
            || format!("patch of {:?} to {:?}", case.before, case.after),
            create_two_files_patch(
                &case.path,
                &case.before,
                &case.after,
                ("before", "after"),
                3,
                1000.0,
                &Instant::now,
            ),
            Some(case.patch.clone()),
        );
    }

    let directory = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(directory.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let superuser = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&base).unwrap().uid() == 0
    };
    for (index, scenario) in golden.scenarios.iter().enumerate() {
        run_scenario(&base, index, scenario, &mut report);
    }
    // The crash states depend on the bits the file creation mask removes.
    if umask_of_this_process(&base) == golden.umask && !superuser {
        for case in &golden.crashes {
            run_crash(&base, case, false, &mut report);
            run_crash(&base, case, true, &mut report);
        }
    } else {
        ubume_testkit::skip(
            "restore interruptions need a file creation mask of 022 and an ordinary user",
        );
    }
    report.finish("workspace_store_checkpoints");
}

// The reference's own tests of checkpoints.

/// A project folder and a store for `chat_test` keeping its data beside it.
struct Fixture {
    _directory: tempfile::TempDir,
    place: Place,
    store: CheckpointStore,
}

impl Fixture {
    fn new() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(directory.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let place = Place::new(&base, "fixture");
        let store = place
            .store("chat_test", Some(&format!("{base}/data")))
            .unwrap();
        Fixture {
            _directory: directory,
            place,
            store,
        }
    }

    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.place.workspace)
    }

    fn write(&self, path: &str, text: &str) {
        write(&self.at(path), text.as_bytes());
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap()
    }

    fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.at(path)).is_ok()
    }
}

fn turn(id: &str, before: &FileBoundary, after: &FileBoundary) -> FileCheckpoint {
    FileCheckpoint {
        id: id.into(),
        turn_id: 1,
        message_count: 0,
        prompt: "edit".into(),
        before: before.clone(),
        after: Some(after.clone()),
        recovery_invalidated: None,
    }
}

#[test]
fn exact_bytes_modes_additions_and_deletions_are_restored() {
    let fixture = Fixture::new();
    fixture.write("dirty.ts", "dirty\r\nline\r\n");
    set_mode(&fixture.at("dirty.ts"), 0o755);
    fixture.write("deleted.ts", "restore me");
    let before = fixture.store.capture().unwrap();
    fixture.write("dirty.ts", "new\n");
    fixture.write("created.ts", "new");
    fs::remove_file(fixture.at("deleted.ts")).unwrap();
    let after = fixture.store.capture().unwrap();
    assert!(
        fixture
            .store
            .patch(&before, &after, "dirty.ts")
            .unwrap()
            .contains("+new")
    );
    let operations = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    fixture.store.restore(&operations).unwrap();
    assert_eq!(fixture.read("dirty.ts"), "dirty\r\nline\r\n");
    let mode = fs::metadata(fixture.at("dirty.ts"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(fixture.read("deleted.ts"), "restore me");
    assert!(!fixture.exists("created.ts"));
}

#[test]
fn a_file_created_then_modified_rewinds_to_absence() {
    let fixture = Fixture::new();
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "first");
    let after = fixture.store.capture().unwrap();
    fixture.write("a", "second");
    let last = fixture.store.capture().unwrap();
    let operations = fixture
        .store
        .preview(&[turn("one", &before, &after), turn("two", &after, &last)])
        .unwrap();
    fixture.store.restore(&operations).unwrap();
    assert!(!fixture.exists("a"));
}

#[test]
fn later_manual_edits_block_a_restore_without_changing_files() {
    let fixture = Fixture::new();
    fixture.write("a", "old");
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "agent");
    let after = fixture.store.capture().unwrap();
    let preview = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    fixture.write("a", "manual");
    let error = fixture.store.restore(&preview).unwrap_err();
    assert!(error.contains("Later edits"), "{error}");
    assert_eq!(fixture.read("a"), "manual");
}

#[test]
fn manual_changes_between_turns_block_a_rewind() {
    let fixture = Fixture::new();
    fixture.write("a", "old");
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "agent");
    let after = fixture.store.capture().unwrap();
    fixture.write("a", "manual");
    let next_before = fixture.store.capture().unwrap();
    fixture.write("a", "agent again");
    let next_after = fixture.store.capture().unwrap();
    let error = fixture
        .store
        .preview(&[
            turn("one", &before, &after),
            turn("two", &next_before, &next_after),
        ])
        .unwrap_err();
    assert!(error.contains("Manual edits"), "{error}");
}

#[test]
fn symlink_escapes_and_incomplete_boundaries_are_refused() {
    let fixture = Fixture::new();
    fixture.write("a", "old");
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "new");
    let after = fixture.store.capture().unwrap();
    let mut incomplete = turn("1", &before, &after);
    incomplete.before.complete = false;
    let error = fixture.store.preview(&[incomplete]).unwrap_err();
    assert!(error.contains("incomplete"), "{error}");
    fs::remove_file(fixture.at("a")).unwrap();
    std::os::unix::fs::symlink(format!("{}/..", fixture.place.workspace), fixture.at("a")).unwrap();
    let error = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap_err();
    assert!(error.contains("Symlink"), "{error}");
}

#[test]
fn a_failed_restore_rolls_back_and_clears_its_journal() {
    let fixture = Fixture::new();
    fixture.write("a", "old");
    fixture.write("b", "old");
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "new");
    fixture.write("b", "new");
    let after = fixture.store.capture().unwrap();
    let operations = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    let error = fixture
        .store
        .restore_observed(&operations, &mut |step| match step {
            RestoreStep::BeforeOperation(1) => {
                Err(RestoreInterruption::Fail("injected write failure".into()))
            }
            _ => Ok(()),
        })
        .unwrap_err();
    assert_eq!(error, "injected write failure");
    assert_eq!(fixture.read("a"), "new");
    assert_eq!(fixture.store.recover(), Ok(false));
}

#[test]
fn startup_recovery_rolls_a_journal_back_and_checks_blobs() {
    let fixture = Fixture::new();
    fixture.write("a", "old");
    let before = fixture.store.capture().unwrap();
    fixture.write("a", "new");
    let after = fixture.store.capture().unwrap();
    let operations = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    fs::write(
        format!("{}/restore.json", fixture.store.directory),
        text(&serde_json::json!({ "version": 1, "operations": operations_json(&operations) })),
    )
    .unwrap();
    fixture.write("a", "old");
    assert_eq!(fixture.store.recover(), Ok(true));
    assert_eq!(fixture.read("a"), "new");
    fs::write(
        format!(
            "{}/blobs/{}",
            fixture.store.directory, before.files["a"].hash
        ),
        "corrupt",
    )
    .unwrap();
    let error = fixture.store.patch(&before, &after, "a").unwrap_err();
    assert!(error.contains("corrupt"), "{error}");
}

#[test]
fn ignored_binary_and_oversized_files_are_left_out() {
    let fixture = Fixture::new();
    fixture.write(".gitignore", "*.log\n");
    fixture.write("src/.gitignore", "secret.ts\n");
    fixture.write("src/visible.ts", "old context");
    fixture.write("src/secret.ts", "secret");
    fixture.write("out.log", "ignored");
    fixture.write(".env", "secret");
    write(&fixture.at("image.bin"), &[0, 1]);
    fixture.write("large", &"x".repeat(1024 * 1024 + 1));
    let boundary = fixture.store.capture().unwrap();
    assert!(boundary.files.contains_key("src/visible.ts"));
    for hidden in ["src/secret.ts", ".env", "out.log"] {
        assert!(!boundary.files.contains_key(hidden), "{hidden}");
        assert!(
            !boundary.skipped.iter().any(|path| path == hidden),
            "{hidden}"
        );
    }
    assert!(boundary.skipped.iter().any(|path| path == "image.bin"));
    assert!(boundary.skipped.iter().any(|path| path == "large"));
}

#[test]
fn tracked_deletions_are_valid_boundaries_and_restore() {
    let fixture = Fixture::new();
    fixture.place.git(&["init", "--quiet"]);
    fixture.write("tracked.ts", "original\n");
    fixture.place.git(&["add", "tracked.ts"]);
    let before = fixture.store.capture().unwrap();
    fs::remove_file(fixture.at("tracked.ts")).unwrap();
    let after = fixture.store.capture().unwrap();
    assert!(after.complete);
    assert!(!after.files.contains_key("tracked.ts"));
    let operations = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    fixture.store.restore(&operations).unwrap();
    assert_eq!(fixture.read("tracked.ts"), "original\n");
}

#[test]
fn names_like_object_keys_behave_like_any_other() {
    let fixture = Fixture::new();
    let before = fixture.store.capture().unwrap();
    fixture.write("__proto__", "first");
    fixture.write("constructor", "second");
    let after: FileBoundary =
        serde_json::from_value(json(&fixture.store.capture().unwrap())).unwrap();
    assert_eq!(
        fixture.store.changed(&before, &after),
        ["__proto__", "constructor"]
    );
    let operations = fixture
        .store
        .preview(&[turn("1", &before, &after)])
        .unwrap();
    fixture.store.restore(&operations).unwrap();
    assert!(!fixture.exists("__proto__"));
    assert!(!fixture.exists("constructor"));
}

#[test]
fn a_capture_across_batches_keeps_listing_order_and_shares_blobs() {
    let fixture = Fixture::new();
    for index in 0..75 {
        let content = if index % 3 == 0 {
            "shared content\n".to_string()
        } else {
            format!("unique {index}\n")
        };
        fixture.write(&format!("nested/deep/file{index:03}.ts"), &content);
    }
    let boundary = fixture.store.capture().unwrap();
    assert!(boundary.complete);
    assert!(boundary.skipped.is_empty());
    let paths: Vec<&String> = boundary.files.keys().collect();
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted);
    assert_eq!(paths.len(), 75);
    let shared: std::collections::HashSet<&str> = paths
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 3 == 0)
        .map(|(_, path)| boundary.files[*path].hash.as_str())
        .collect();
    assert_eq!(shared.len(), 1);
    assert_eq!(fixture.store.capture().unwrap(), boundary);
}

#[test]
fn paths_below_a_symlinked_folder_are_skipped() {
    let fixture = Fixture::new();
    fixture.write("real/a.ts", "a\n");
    fixture.write("plain.ts", "plain\n");
    fixture.place.git(&["init", "-q"]);
    fixture.place.git(&["add", "real/a.ts", "plain.ts"]);
    fs::remove_dir_all(fixture.at("real")).unwrap();
    let outside = format!("{}/../outside", fixture.place.workspace);
    write(&format!("{outside}/a.ts"), b"outside\n");
    std::os::unix::fs::symlink(&outside, fixture.at("real")).unwrap();
    let boundary = fixture.store.capture().unwrap();
    assert_eq!(boundary.files.keys().collect::<Vec<_>>(), ["plain.ts"]);
    assert_eq!(boundary.skipped, ["real", "real/a.ts"]);
    assert!(!boundary.complete);
}
