//! Replays conversation-store scenarios recorded from the reference
//! (`parity/core/workspace_store_conversations.ts`): every result, every diagnostic and, after
//! each save, every file in the scenario folder byte for byte, with its permission bits and
//! whether the summary cache names the snapshot's revision.
//!
//! Paths are compared relative to the scenario folder (`<scenario>`), the workspace's storage
//! key as `<key>`, UUIDs in file names as `<uuid>` and summary revisions as `<revision>`.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use ubume_core::session::workbench_snapshot::parse_workbench_detailed;
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationRecord, ConversationRoute, ConversationStore,
    ConversationStoreOptions, metadata_value, present_metadata_keys, record_message_value,
    snapshot_revision,
};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_testkit::{Report, by_conversation, load_golden};

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    steps: Vec<serde_json::Map<String, Value>>,
}

/// A store under test with the clock, id and diagnostics the scenario controls.
struct Entry {
    store: ConversationStore,
    clock: Arc<ManualClock>,
    id: Arc<Mutex<String>>,
    diagnostics: Arc<Mutex<Vec<String>>>,
}

/// Values compare as the reference's JSON: numbers by their JavaScript spelling, objects
/// without regard to key order.
fn canonical(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).unwrap()
}

fn millis(iso: &str) -> f64 {
    ubume_core::time::parse_iso(iso, ubume_core::time::Zone::UTC).unwrap()
}

fn record_value(store: &ConversationStore, record: &ConversationRecord) -> Value {
    let mut object = serde_json::Map::new();
    object.insert(
        "metadata".into(),
        metadata_value(&record.metadata, &present_metadata_keys(&record.metadata)),
    );
    object.insert(
        "messages".into(),
        Value::Array(record.messages.iter().map(record_message_value).collect()),
    );
    if let Some(session) = &record.session {
        let written = store.written_session(&record.metadata.id, session).unwrap();
        object.insert("session".into(), written);
    }
    Value::Object(object)
}

struct Run {
    dir: String,
    key: String,
    patterns: [(Regex, &'static str); 3],
}

impl Run {
    fn norm(&self, text: &str) -> String {
        let mut text = text
            .replace(&self.dir, "<scenario>")
            .replace(&self.key, "<key>");
        for (pattern, replacement) in &self.patterns {
            text = pattern.replace_all(&text, *replacement).into_owned();
        }
        text
    }

    fn norm_value(&self, value: &Value) -> Value {
        serde_json::from_str(&self.norm(&ubume_json::stringify(value))).unwrap()
    }

    fn at(&self, path: &Value) -> String {
        format!(
            "{}/{}",
            self.dir,
            path.as_str().unwrap().replace("<key>", &self.key)
        )
    }

    /// Every file under the scenario folder, as the parity script records them.
    fn files(&self) -> Value {
        let mut out = serde_json::Map::new();
        self.walk(&self.dir.clone(), &mut out);
        Value::Object(out)
    }

    fn walk(&self, folder: &str, out: &mut serde_json::Map<String, Value>) {
        let mut entries: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let full = format!("{folder}/{name}");
            if entry.file_type().unwrap().is_dir() {
                self.walk(&full, out);
                continue;
            }
            let path = self.norm(&full[self.dir.len() + 1..]);
            if path.contains("/locks/") {
                out.insert(path, serde_json::json!({ "lock": true }));
                continue;
            }
            let text = String::from_utf8_lossy(&fs::read(&full).unwrap()).into_owned();
            let mut record = serde_json::Map::new();
            record.insert("text".into(), Value::String(self.norm(&text)));
            record.insert(
                "mode".into(),
                Value::from(fs::metadata(&full).unwrap().permissions().mode() & 0o777),
            );
            if name == "summary.json" {
                let matches = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value.get("revision").cloned())
                    .zip(snapshot_revision(&format!("{folder}/snapshot.json")).ok())
                    .is_some_and(|(revision, actual)| revision == Value::String(actual));
                record.insert("revisionMatches".into(), Value::Bool(matches));
            }
            out.insert(path, Value::Object(record));
        }
    }
}

/// Where two file texts first differ, with some context; `None` when they are equal.
fn first_difference(got: Option<&Value>, want: Option<&Value>) -> Option<String> {
    let got = got.and_then(Value::as_str).unwrap_or("<none>");
    let want = want.and_then(Value::as_str).unwrap_or("<none>");
    if got == want {
        return None;
    }
    let at = got
        .char_indices()
        .zip(want.chars())
        .find(|((_, left), right)| left != right)
        .map_or(got.len().min(want.len()), |((index, _), _)| index);
    let around = |text: &str| -> String {
        let start = text[..at.min(text.len())]
            .char_indices()
            .rev()
            .nth(80)
            .map_or(0, |(index, _)| index);
        text[start..].chars().take(240).collect()
    };
    Some(format!(
        "\n  got:  {:?}\n  want: {:?}",
        around(got),
        around(want)
    ))
}

fn error(message: &str) -> Value {
    serde_json::json!({ "error": message })
}

fn assign(record: &mut ConversationRecord, field: &str, value: &Value) {
    let metadata = &mut record.metadata;
    match field {
        "localHarnessSession" => {
            metadata.local_harness_session = Some(serde_json::from_value(value.clone()).unwrap())
        }
        "localContextCheckpoint" => {
            metadata.local_context_checkpoint = Some(serde_json::from_value(value.clone()).unwrap())
        }
        "importedFrom" => {
            metadata.imported_from = Some(serde_json::from_value(value.clone()).unwrap())
        }
        other => panic!("the harness cannot assign {other}"),
    }
}

fn run_scenario(scenario: &Scenario, report: &mut Report) {
    let root = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(root.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let workspace = format!("{dir}/project");
    fs::create_dir_all(&workspace).unwrap();
    let run = Run {
        key: workspace_storage_key(&workspace),
        dir: dir.clone(),
        patterns: [
            (
                Regex::new(r"snapshot\.recovery-[0-9a-f-]{36}\.json").unwrap(),
                "snapshot.recovery-<uuid>.json",
            ),
            (Regex::new(r"\.[0-9a-f-]{36}\.tmp").unwrap(), ".<uuid>.tmp"),
            (
                Regex::new(r#""revision": "\d+:\d+:\d+:\d+""#).unwrap(),
                r#""revision": "<revision>""#,
            ),
        ],
    };
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{dir}/home"));
    env.set("UBUME_DATA_DIR", &format!("{dir}/data"));
    env.set("CODEXA_DATA_DIR", &format!("{dir}/legacy"));
    let host = Host::new(platform, env, &format!("{dir}/home"), &workspace);

    let mut stores: HashMap<String, Entry> = HashMap::new();
    let mut slots: HashMap<String, Option<ConversationRecord>> = HashMap::new();
    for (index, step) in scenario.steps.iter().enumerate() {
        let op = step["op"].as_str().unwrap();
        let what = || format!("{} / step {index} ({op})", scenario.name);
        let store_name = step.get("store").and_then(Value::as_str);
        let before = store_name
            .and_then(|name| stores.get(name))
            .map_or(0, |entry| entry.diagnostics.lock().unwrap().len());
        let mut out: Option<Value> = None;
        let mut files: Option<Value> = None;
        let text = |key: &str| step[key].as_str().unwrap().to_string();
        match op {
            "store" => {
                let clock = Arc::new(ManualClock::new(millis(step["now"].as_str().unwrap())));
                let id = Arc::new(Mutex::new(text("id")));
                let diagnostics = Arc::new(Mutex::new(Vec::new()));
                let (id_source, sink) = (Arc::clone(&id), Arc::clone(&diagnostics));
                let options = ConversationStoreOptions {
                    root_dir: (!step["managed"].as_bool().unwrap())
                        .then(|| format!("{dir}/conversations")),
                    legacy_root_dirs: step.get("legacyRootDirs").map(|dirs| {
                        dirs.as_array()
                            .unwrap()
                            .iter()
                            .map(|path| format!("{dir}/{}", path.as_str().unwrap()))
                            .collect()
                    }),
                    ownership: step
                        .get("ownership")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    clock: Some(clock.clone()),
                    id_factory: Some(Box::new(move || id_source.lock().unwrap().clone())),
                    on_diagnostic: Some(Box::new(move |message: &str| {
                        sink.lock().unwrap().push(message.to_string());
                    })),
                    ..ConversationStoreOptions::default()
                };
                stores.insert(
                    text("name"),
                    Entry {
                        store: ConversationStore::new(&host, &workspace, options),
                        clock,
                        id,
                        diagnostics,
                    },
                );
            }
            "now" => {
                let entry = &stores[store_name.unwrap()];
                entry.clock.set_now_ms(millis(&text("now")));
            }
            "id" => {
                *stores[store_name.unwrap()].id.lock().unwrap() = text("id");
            }
            "create" => {
                let route = &step["route"];
                let route = ConversationRoute {
                    provider_id: route["providerId"].as_str().map(str::to_string),
                    model_id: route["modelId"].as_str().unwrap().to_string(),
                    backend_kind: route["backendKind"].as_str().map(str::to_string),
                    reasoning: route
                        .get("reasoning")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    local_backend: route
                        .get("localBackend")
                        .map(|backend| serde_json::from_value(backend.clone()).unwrap()),
                };
                let entry = stores.get_mut(store_name.unwrap()).unwrap();
                match entry.store.create_conversation(route) {
                    Ok(record) => {
                        out = Some(run.norm_value(&record_value(&entry.store, &record)));
                        slots.insert(text("slot"), Some(record));
                    }
                    Err(message) => out = Some(error(&run.norm(&message))),
                }
            }
            "push" => {
                let message: ConversationMessage =
                    serde_json::from_value(step["message"].clone()).unwrap();
                slots
                    .get_mut(&text("slot"))
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .messages
                    .push(message);
            }
            "assign" => {
                let record = slots.get_mut(&text("slot")).unwrap().as_mut().unwrap();
                let field = text("field");
                let added = !present_metadata_keys(&record.metadata).contains(&field.as_str());
                report.check(
                    || format!("{} added", what()),
                    &Value::Bool(added),
                    &step["added"],
                );
                assign(record, &field, &step["value"]);
                // The store that will save the record is told the key was added, as a caller
                // that adds keys out of the reader's order does.
                if added {
                    for entry in stores.values_mut() {
                        entry.store.note_assigned(&record.metadata.id, &field);
                    }
                }
            }
            "session" => {
                let session = parse_workbench_detailed(&step["session"])
                    .unwrap_or_else(|rejection| panic!("{}: {rejection:?}", what()));
                slots
                    .get_mut(&text("slot"))
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .session = Some(session);
            }
            "save" => {
                let entry = stores.get_mut(store_name.unwrap()).unwrap();
                out = Some(match slots.get(&text("slot")).cloned().flatten() {
                    None => error("null is not an object (evaluating 'record.metadata')"),
                    Some(record) => match entry.store.save(&record) {
                        Ok(()) => serde_json::json!({ "ok": true }),
                        Err(failure) => error(&run.norm(failure.message())),
                    },
                });
                files = Some(run.files());
            }
            "load" => {
                let entry = stores.get_mut(store_name.unwrap()).unwrap();
                let loaded = entry.store.load(&text("id"));
                out = Some(match &loaded {
                    Some(record) => run.norm_value(&record_value(&entry.store, record)),
                    None => Value::Null,
                });
                if step.contains_key("slot") {
                    slots.insert(text("slot"), loaded);
                }
            }
            "list" => {
                let entry = stores.get_mut(store_name.unwrap()).unwrap();
                let listed: Vec<Value> = entry
                    .store
                    .list()
                    .iter()
                    .map(|listed| {
                        metadata_value(&listed.metadata, &present_metadata_keys(&listed.metadata))
                    })
                    .collect();
                out = Some(run.norm_value(&Value::Array(listed)));
            }
            "location" => {
                let entry = &stores[store_name.unwrap()];
                out = Some(match entry.store.location(&text("id")) {
                    Ok(path) => Value::String(run.norm(&path)),
                    Err(message) => error(&run.norm(&message)),
                });
            }
            "acquire" | "release" => {
                let entry = stores.get_mut(store_name.unwrap()).unwrap();
                let result = if op == "acquire" {
                    entry
                        .store
                        .acquire(&text("id"))
                        .map_err(|failure| failure.message().to_string())
                } else {
                    entry.store.release()
                };
                match result {
                    Ok(()) => {
                        out = Some(serde_json::json!({ "ok": true }));
                        files = Some(run.files());
                    }
                    Err(message) => out = Some(error(&run.norm(&message))),
                }
            }
            "write" => {
                let path = run.at(&step["path"]);
                fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
                fs::write(&path, text("text")).unwrap();
            }
            "mkdir" => fs::create_dir_all(run.at(&step["path"])).unwrap(),
            "rm" => {
                let path = run.at(&step["path"]);
                let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
            }
            "chmod" => {
                let mode = step["mode"].as_u64().unwrap() as u32;
                fs::set_permissions(run.at(&step["path"]), fs::Permissions::from_mode(mode))
                    .unwrap();
            }
            "files" => out = Some(run.files()),
            other => panic!("unknown op {other}"),
        }
        if let Some(want) = step.get("out") {
            report.check(
                || format!("{} out", what()),
                canonical(out.as_ref().unwrap_or(&Value::Null)),
                canonical(want),
            );
        }
        if let Some(want) = step.get("files") {
            let got = files.unwrap_or(Value::Null);
            let (Some(got), Some(want)) = (got.as_object(), want.as_object()) else {
                report.check(|| format!("{} files", what()), &got, want);
                continue;
            };
            let got_names: Vec<&String> = got.keys().collect();
            let want_names: Vec<&String> = want.keys().collect();
            report.check(|| format!("{} file names", what()), &got_names, &want_names);
            for (name, want) in want {
                if let Some(got) = got.get(name) {
                    let (got_text, want_text) = (got.get("text"), want.get("text"));
                    report.check(
                        || format!("{} file {name}", what()),
                        first_difference(got_text, want_text),
                        None,
                    );
                    let mut got = got.clone();
                    let mut want = want.clone();
                    for value in [&mut got, &mut want] {
                        if let Some(object) = value.as_object_mut() {
                            object.remove("text");
                        }
                    }
                    report.check(|| format!("{} file {name} details", what()), got, want);
                }
            }
        }
        if let Some(want) = step.get("diagnostics") {
            let got: Vec<String> = store_name
                .and_then(|name| stores.get(name))
                .map(|entry| entry.diagnostics.lock().unwrap()[before..].to_vec())
                .unwrap_or_default()
                .iter()
                .map(|message| run.norm(message))
                .collect();
            let want: Vec<String> = serde_json::from_value(want.clone()).unwrap();
            report.check(
                || format!("{} diagnostics", what()),
                by_conversation(got),
                by_conversation(want),
            );
        }
    }
}

#[test]
fn conversation_store_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_store_conversations.json");
    let mut report = Report::default();
    // Permission scenarios cannot fail for the superuser; the reference skips them too. A file
    // this process creates is owned by its user.
    let probe = tempfile::NamedTempFile::new().unwrap();
    let root_user = {
        use std::os::unix::fs::MetadataExt;
        probe.as_file().metadata().unwrap().uid() == 0
    };
    for scenario in &golden.scenarios {
        if root_user && scenario.name.starts_with("a failed canonical write") {
            ubume_testkit::skip("the superuser may write anywhere");
            continue;
        }
        run_scenario(scenario, &mut report);
    }
    report.finish("workspace_store_conversations");
}

// The reference's own tests of the conversation store.

use ubume_core::workspace::conversation_store::{
    ConversationContextCheckpoint, ConversationImportSource, ConversationMessageRole,
    LocalHarnessSessionMetadata,
};

/// A store over a fresh folder for the workspace `/workspace`, at `now`, naming its next
/// conversation `chat_<id>`.
struct TestStore {
    _directory: tempfile::TempDir,
    root: String,
    host: Host,
    store: ConversationStore,
    diagnostics: Arc<Mutex<Vec<String>>>,
}

fn options_for(
    root: &str,
    now: &str,
    id: &str,
) -> (ConversationStoreOptions, Arc<Mutex<Vec<String>>>) {
    let id = id.to_string();
    let diagnostics = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&diagnostics);
    let options = ConversationStoreOptions {
        root_dir: Some(root.to_string()),
        clock: Some(Arc::new(ManualClock::new(millis(now)))),
        id_factory: Some(Box::new(move || id.clone())),
        on_diagnostic: Some(Box::new(move |message: &str| {
            sink.lock().unwrap().push(message.to_string());
        })),
        ..ConversationStoreOptions::default()
    };
    (options, diagnostics)
}

fn test_store(now: &str, id: &str) -> TestStore {
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{root}/home"));
    env.set("UBUME_DATA_DIR", &format!("{root}/data"));
    let host = Host::new(platform, env, &format!("{root}/home"), "/workspace");
    let (options, diagnostics) = options_for(&root, now, id);
    let store = ConversationStore::new(&host, "/workspace", options);
    TestStore {
        _directory: directory,
        root,
        host,
        store,
        diagnostics,
    }
}

fn route(provider: &str, model: &str, backend: &str) -> ConversationRoute {
    ConversationRoute {
        provider_id: Some(provider.to_string()),
        model_id: model.to_string(),
        backend_kind: Some(backend.to_string()),
        reasoning: None,
        local_backend: None,
    }
}

fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content: content.to_string(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

fn user(content: &str) -> ConversationMessage {
    message(ConversationMessageRole::User, content)
}

fn assistant(content: &str) -> ConversationMessage {
    message(ConversationMessageRole::Assistant, content)
}

#[test]
fn a_conversation_is_created_and_reloaded() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "abc");
    let mut created = test
        .store
        .create_conversation(route("local", "qwen", "local-openai-compatible"))
        .unwrap();
    created.messages.push(user("Help me debug this."));
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(loaded.metadata.id, created.metadata.id);
    assert_eq!(loaded.metadata.message_count, 1);
    assert_eq!(loaded.metadata.title, "Help me debug this.");
    assert_eq!(loaded.messages[0].content, "Help me debug this.");
}

#[test]
fn the_selected_local_backend_is_kept() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "unsloth-route");
    let mut chosen = route("local", "qwen", "local-openai-compatible");
    chosen.local_backend = Some(serde_json::from_value(serde_json::json!("unsloth")).unwrap());
    let created = test.store.create_conversation(chosen).unwrap();
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(
        json_of(&loaded.metadata.local_backend),
        serde_json::json!("unsloth")
    );
}

fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn the_local_harness_session_is_kept_for_resume() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "local-harness");
    let mut created = test
        .store
        .create_conversation(route("local", "qwen", "local-openai-compatible"))
        .unwrap();
    let session = LocalHarnessSessionMetadata {
        version: 1,
        session_id: "session-123".into(),
        harness_version: "0.1.2-rc.1".into(),
        route_fingerprint: "route-hash".into(),
        through_message_count: 2,
        transcript_hash: "transcript-hash".into(),
        updated_at: "2026-08-16T10:00:00.000Z".into(),
    };
    created.metadata.local_harness_session = Some(session.clone());
    test.store
        .note_assigned(&created.metadata.id, "localHarnessSession");
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(loaded.metadata.local_harness_session, Some(session));
}

fn checkpoint(context_length: Option<u64>, through: u64) -> ConversationContextCheckpoint {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "modelId": "ornith",
        "contextLength": context_length,
        "throughMessageCount": through,
        "transcriptHash": "abc123",
        "summary": "Objective: continue the task.",
        "updatedAt": "2026-08-16T10:00:00.000Z",
    }))
    .unwrap()
}

#[test]
fn local_context_checkpoints_are_kept() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "local-checkpoint");
    let mut created = test
        .store
        .create_conversation(route("local", "ornith", "local-openai-compatible"))
        .unwrap();
    created.messages.push(user("Continue this task."));
    created.metadata.local_context_checkpoint = Some(checkpoint(Some(2_024), 1));
    test.store
        .note_assigned(&created.metadata.id, "localContextCheckpoint");
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(
        loaded.metadata.local_context_checkpoint,
        created.metadata.local_context_checkpoint
    );
}

#[test]
fn malformed_local_context_checkpoints_are_ignored() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "invalid-checkpoint");
    let created = test
        .store
        .create_conversation(route("local", "ornith", "local-openai-compatible"))
        .unwrap();
    test.store.save(&created).unwrap();
    let path = format!("{}/{}/snapshot.json", test.root, created.metadata.id);
    let mut snapshot: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    snapshot["metadata"]["localContextCheckpoint"] = serde_json::json!({
        "version": 1,
        "modelId": "ornith",
        "contextLength": -1,
        "throughMessageCount": -1,
        "transcriptHash": "abc123",
        "summary": "Invalid checkpoint",
        "updatedAt": "2026-08-16T10:00:00.000Z",
    });
    fs::write(
        &path,
        format!("{}\n", ubume_json::stringify_pretty(&snapshot)),
    )
    .unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(loaded.metadata.local_context_checkpoint, None);
}

#[test]
fn the_newest_activity_is_listed_first_and_malformed_conversations_are_ignored() {
    let mut test = test_store("2026-08-16T12:00:00.000Z", "first");
    let mut first = test
        .store
        .create_conversation(route("local", "one", "local-openai-compatible"))
        .unwrap();
    first.messages.push(user("Older"));
    test.store.save(&first).unwrap();
    let (options, _) = options_for(&test.root, "2026-08-16T13:00:00.000Z", "second");
    let mut newer = ConversationStore::new(&test.host, "/workspace", options);
    let mut second = newer
        .create_conversation(route("anthropic", "sonnet", "anthropic-api-key"))
        .unwrap();
    second.messages.push(user("Newer"));
    newer.save(&second).unwrap();
    fs::create_dir_all(format!("{}/chat_bad", test.root)).unwrap();
    fs::write(format!("{}/chat_bad/messages.json", test.root), "invalid").unwrap();
    let listed: Vec<String> = newer
        .list()
        .into_iter()
        .map(|entry| entry.metadata.id)
        .collect();
    assert_eq!(listed, [second.metadata.id, first.metadata.id]);
}

#[test]
fn a_successful_save_leaves_no_temporary_files() {
    let mut test = test_store("2026-08-16T10:00:00.000Z", "abc");
    let mut created = test
        .store
        .create_conversation(route("openai", "gpt", "codex-cli-auth"))
        .unwrap();
    created.messages.push(user("Atomic"));
    test.store.save(&created).unwrap();
    let names: Vec<String> = fs::read_dir(format!("{}/{}", test.root, created.metadata.id))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|name| !name.ends_with(".tmp")),
        "{names:?}"
    );
}

#[test]
fn activity_summaries_round_trip_and_messages_without_them_load() {
    let mut test = test_store("2026-09-12T10:00:00.000Z", "activity-summary");
    let mut created = test
        .store
        .create_conversation(route("local", "qwen", "local-openai-compatible"))
        .unwrap();
    let mut done = assistant("Done.");
    done.activity_summary = Some("Files changed: index.html (created)".into());
    created
        .messages
        .extend([user("Build it"), done.clone(), user("Thanks")]);
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(loaded.messages, [user("Build it"), done, user("Thanks")]);
    assert_eq!(loaded.messages[0].activity_summary, None);
}

#[test]
fn snapshots_keep_submitted_context_and_ignore_stale_legacy_dialogue() {
    let mut test = test_store("2026-09-30T12:00:00Z", "snapshot");
    let mut record = test
        .store
        .create_conversation(route("openai", "gpt-5.4", "cli-delegated"))
        .unwrap();
    let mut pasted = user("[Pasted Content 2000 chars]");
    pasted.submitted_content = Some("exact immutable source".into());
    pasted.turn_id = Some(12);
    record.messages.push(pasted);
    record.session = Some(
        parse_workbench_detailed(&serde_json::json!({
            "version": 1, "events": [], "uiState": { "kind": "IDLE" }, "plan": { "kind": "idle" },
            "draft": "unsent", "cursor": 6, "history": [], "pastes": [], "images": [],
            "files": [], "queue": [], "checkpoints": [],
        }))
        .unwrap(),
    );
    test.store.save(&record).unwrap();
    let folder = format!("{}/{}", test.root, record.metadata.id);
    fs::write(
        format!("{folder}/messages.json"),
        r#"[{"role":"user","content":"stale"}]"#,
    )
    .unwrap();
    let restored = test.store.load(&record.metadata.id).unwrap();
    assert_eq!(
        restored.messages[0].submitted_content.as_deref(),
        Some("exact immutable source")
    );
    assert_eq!(restored.session.as_ref().unwrap().draft, "unsent");
    let path = format!("{folder}/snapshot.json");
    let mut snapshot: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    snapshot["session"]["queue"] = serde_json::json!([null]);
    fs::write(&path, ubume_json::stringify(&snapshot)).unwrap();
    let reloaded = test.store.load(&record.metadata.id).unwrap();
    assert!(reloaded.session.is_none());
    assert_eq!(
        reloaded.messages[0].submitted_content.as_deref(),
        Some("exact immutable source")
    );
}

#[test]
fn conversations_without_messages_are_listed_by_nobody_but_still_load() {
    let mut test = test_store("2026-09-30T10:00:00.000Z", "empty");
    let empty = test
        .store
        .create_conversation(route("openai", "gpt", "codex-cli-auth"))
        .unwrap();
    test.store.save(&empty).unwrap();
    let (options, _) = options_for(&test.root, "2026-09-30T11:00:00.000Z", "real");
    let mut with_message = ConversationStore::new(&test.host, "/workspace", options);
    let mut real = with_message
        .create_conversation(route("openai", "gpt", "codex-cli-auth"))
        .unwrap();
    real.messages.push(user("Hello"));
    with_message.save(&real).unwrap();
    let listed: Vec<String> = with_message
        .list()
        .into_iter()
        .map(|entry| entry.metadata.id)
        .collect();
    assert_eq!(listed, ["chat_real"]);
    assert_eq!(
        with_message
            .load("chat_empty")
            .unwrap()
            .metadata
            .message_count,
        0
    );
}

#[test]
fn the_imported_external_session_round_trips() {
    let mut test = test_store("2026-09-30T10:00:00.000Z", "imported");
    let mut created = test
        .store
        .create_conversation(route("anthropic", "sonnet", "anthropic-cli-auth"))
        .unwrap();
    let source = ConversationImportSource {
        source: "claude".into(),
        session_id: "8b442d14-cec1-417d-b1de-917c24801914".into(),
    };
    created.metadata.imported_from = Some(source.clone());
    test.store
        .note_assigned(&created.metadata.id, "importedFrom");
    created.messages.push(user("Imported"));
    test.store.save(&created).unwrap();
    let loaded = test.store.load(&created.metadata.id).unwrap();
    assert_eq!(loaded.metadata.imported_from, Some(source.clone()));
    assert_eq!(test.store.list()[0].metadata.imported_from, Some(source));
}

/// A store with one saved conversation holding one message.
fn saved_once(id: &str) -> (TestStore, ConversationRecord, String) {
    let mut test = test_store("2026-10-18T10:00:00.000Z", id);
    let mut record = test
        .store
        .create_conversation(route("openai", "gpt-test", "codex-cli-auth"))
        .unwrap();
    record.messages.push(user("First message"));
    test.store.save(&record).unwrap();
    let folder = format!("{}/{}", test.root, record.metadata.id);
    (test, record, folder)
}

#[test]
fn a_failed_write_leaves_the_previous_snapshot_and_no_temporary_files() {
    let (mut test, mut record, folder) = saved_once("interrupted");
    let probe = fs::metadata(&folder).unwrap();
    if std::os::unix::fs::MetadataExt::uid(&probe) == 0 {
        ubume_testkit::skip("the superuser may write anywhere");
        return;
    }
    let before = fs::read_to_string(format!("{folder}/snapshot.json")).unwrap();
    record.messages.push(assistant("Never persisted"));
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let result = test.store.save(&record);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    assert_eq!(
        fs::read_to_string(format!("{folder}/snapshot.json")).unwrap(),
        before
    );
    assert_eq!(
        test.store.load(&record.metadata.id).unwrap().messages.len(),
        1
    );
    let temporary = fs::read_dir(&folder)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        })
        .count();
    assert_eq!(temporary, 0);
}

#[test]
fn summary_cache_failures_are_isolated_and_listing_falls_back_to_the_snapshot() {
    let (mut test, mut record, folder) = saved_once("cache-failure");
    fs::remove_file(format!("{folder}/summary.json")).unwrap();
    fs::create_dir(format!("{folder}/summary.json")).unwrap();
    record.messages.push(assistant("Saved despite cache"));
    test.store.save(&record).unwrap();
    let diagnostics = test.diagnostics.lock().unwrap().join("\n");
    assert!(
        diagnostics.contains("Summary cache unavailable"),
        "{diagnostics}"
    );
    assert_eq!(
        test.store.load(&record.metadata.id).unwrap().messages.len(),
        2
    );
    assert_eq!(test.store.list()[0].metadata.message_count, 2);
}

#[test]
fn a_stale_or_truncated_summary_cache_is_never_trusted() {
    let (mut test, mut record, folder) = saved_once("stale-cache");
    let cache = format!("{folder}/summary.json");
    let stale = fs::read_to_string(&cache).unwrap();
    record.messages.push(assistant("Second"));
    test.store.save(&record).unwrap();
    fs::write(&cache, &stale).unwrap();
    assert_eq!(test.store.list()[0].metadata.message_count, 2);
    fs::write(&cache, &stale[..10]).unwrap();
    assert_eq!(test.store.list()[0].metadata.message_count, 2);
}
