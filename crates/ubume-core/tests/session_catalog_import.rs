//! Replays `parity/core/session_catalog_import.ts`: native imports and relocations run against
//! an isolated data folder, comparing every result and, after each import, relocation and save,
//! the whole folder byte for byte with its permission bits and whether each summary cache names
//! its snapshot.
//!
//! In the goldens `<scenario>` stands for the scenario folder, `<key:NAME>` for the storage key
//! of workspace NAME and `chat_<newN>` for the id of the Nth conversation a relocation created.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde_json::{Map, Value, json};
use ubume_core::external_sessions::types::ExternalTranscript;
use ubume_core::session::event_ids::EventIds;
use ubume_core::session::relocate_conversation::{RelocateOptions, relocate_conversation};
use ubume_core::session::session_catalog::{UbumeSessionRef, import_native_conversation};
use ubume_core::session::workbench_snapshot::parse_workbench_detailed;
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationRecord, ConversationRoute, ConversationStore,
    ConversationStoreOptions, metadata_value, present_metadata_keys, record_message_value,
    snapshot_revision,
};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_testkit::{Report, load_golden};

fn canon_value(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).expect("reads back")
}

fn millis(iso: &str) -> f64 {
    ubume_core::time::parse_iso(iso, ubume_core::time::Zone::UTC).unwrap()
}

/// The path of the first place two values differ, to make a mismatch readable.
fn difference(got: &Value, want: &Value, path: &str) -> String {
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                match right.get(key) {
                    Some(other) if other == value => {}
                    Some(other) => return difference(value, other, &format!("{path}.{key}")),
                    None => return format!("{path}.{key} (unexpected)"),
                }
            }
            for key in right.keys() {
                if !left.contains_key(key) {
                    return format!("{path}.{key} (missing)");
                }
            }
            path.to_string()
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (a, b)) in left.iter().zip(right).enumerate() {
                if a != b {
                    return difference(a, b, &format!("{path}[{index}]"));
                }
            }
            format!("{path} (length {} vs {})", left.len(), right.len())
        }
        _ => {
            let (got, want) = (got.to_string(), want.to_string());
            let at = got
                .char_indices()
                .zip(want.chars())
                .find(|((_, left), right)| left != right)
                .map_or(got.len().min(want.len()), |((index, _), _)| index);
            let around = |text: &str| -> String {
                let start = text[..at.min(text.len())]
                    .char_indices()
                    .rev()
                    .nth(60)
                    .map_or(0, |(index, _)| index);
                text[start..].chars().take(160).collect()
            };
            format!(
                "{path}:\n    got  {:?}\n    want {:?}",
                around(&got),
                around(&want)
            )
        }
    }
}

fn record_value(store: &ConversationStore, record: &ConversationRecord) -> Value {
    let mut object = Map::new();
    object.insert(
        "metadata".into(),
        metadata_value(&record.metadata, &present_metadata_keys(&record.metadata)),
    );
    object.insert(
        "messages".into(),
        Value::Array(record.messages.iter().map(record_message_value).collect()),
    );
    if let Some(session) = &record.session {
        object.insert(
            "session".into(),
            store.written_session(&record.metadata.id, session).unwrap(),
        );
    }
    Value::Object(object)
}

struct Entry {
    store: ConversationStore,
    id: Arc<Mutex<String>>,
}

struct Run {
    dir: String,
    keys: Vec<(String, String)>,
    created: Mutex<Vec<String>>,
    patterns: [(Regex, &'static str); 2],
}

impl Run {
    fn norm(&self, text: &str) -> String {
        let mut text = text.replace(&self.dir, "<scenario>");
        for (name, key) in &self.keys {
            text = text.replace(key, &format!("<key:{name}>"));
        }
        for (index, id) in self.created.lock().unwrap().iter().enumerate() {
            text = text.replace(id, &format!("chat_<new{}>", index + 1));
        }
        for (pattern, replacement) in &self.patterns {
            text = pattern.replace_all(&text, *replacement).into_owned();
        }
        text
    }

    fn norm_value(&self, value: &Value) -> Value {
        serde_json::from_str(&self.norm(&ubume_json::stringify(value))).unwrap()
    }

    /// Placeholders replaced by the real folder, keys and created ids.
    fn real_text(&self, text: &str) -> String {
        let mut text = text.replace("<scenario>", &self.dir);
        for (name, key) in &self.keys {
            text = text.replace(&format!("<key:{name}>"), key);
        }
        for (index, id) in self.created.lock().unwrap().iter().enumerate() {
            text = text.replace(&format!("chat_<new{}>", index + 1), id);
        }
        text
    }

    fn real(&self, value: &Value) -> Value {
        serde_json::from_str(&self.real_text(&ubume_json::stringify(value))).unwrap()
    }

    fn at(&self, path: &Value) -> String {
        let real = self.real_text(path.as_str().unwrap());
        let relative = real
            .strip_prefix(&format!("{}/", self.dir))
            .or_else(|| real.strip_prefix(&self.dir))
            .unwrap_or(&real)
            .to_string();
        format!("{}/{relative}", self.dir)
    }

    fn files(&self) -> Value {
        let mut out = Map::new();
        self.walk(&self.dir.clone(), &mut out);
        Value::Object(out)
    }

    fn walk(&self, folder: &str, out: &mut Map<String, Value>) {
        let mut entries: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let full = format!("{folder}/{name}");
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                let target = fs::read_link(&full).unwrap().to_string_lossy().into_owned();
                out.insert(
                    self.norm(&full[self.dir.len() + 1..]),
                    json!({ "link": self.norm(&target) }),
                );
                continue;
            }
            if kind.is_dir() {
                self.walk(&full, out);
                continue;
            }
            let path = self.norm(&full[self.dir.len() + 1..]);
            if path.contains("/locks/") {
                out.insert(path, json!({ "lock": true }));
                continue;
            }
            let text = String::from_utf8_lossy(&fs::read(&full).unwrap()).into_owned();
            let mut record = Map::new();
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

/// Whether two parsed snapshots are the same down to the order of keys, except in the events
/// hydration makes or changes (a reply, a shell command) where only the set of keys has to match.
///
/// This is the one place the port cannot match byte for byte. The reference builds the reply it
/// inserts when it repairs a snapshot with its keys in the order `id, type, turnId, createdAt,
/// content, contentChunks`, while the Rust event type writes `turnId` last, as the reference
/// does for every other reply; and it adds `summary` after the last key of a shell command it
/// finishes as interrupted, where the Rust event type writes it before `status`.
fn same_up_to_reply_key_order(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            let is_reply = |object: &Map<String, Value>| {
                (object.get("type") == Some(&Value::String("assistant".into()))
                    && object.contains_key("contentChunks"))
                    || (object.get("type") == Some(&Value::String("shell".into()))
                        && object.contains_key("stderrLines"))
            };
            let same_keys = if is_reply(left) && is_reply(right) {
                left.len() == right.len() && left.keys().all(|key| right.contains_key(key))
            } else {
                left.keys().eq(right.keys())
            };
            same_keys
                && left
                    .iter()
                    .all(|(key, value)| same_up_to_reply_key_order(value, &right[key]))
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(a, b)| same_up_to_reply_key_order(a, b))
        }
        _ => got == want,
    }
}

/// Counts the snapshots accepted by [`same_up_to_reply_key_order`] while differing in text.
static REORDERED_REPLIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `got` with each snapshot text replaced by `want`'s where they differ only in the key order
/// of an inserted reply; everything else is left for the exact comparison.
fn accept_reply_key_order(mut got: Value, want: &Value) -> Value {
    let (Some(got_files), Some(want_files)) = (got.as_object_mut(), want.as_object()) else {
        return got;
    };
    for (path, record) in got_files.iter_mut() {
        let Some(want_record) = want_files.get(path) else {
            continue;
        };
        let (Some(text), Some(want_text)) = (
            record.get("text").and_then(Value::as_str),
            want_record.get("text").and_then(Value::as_str),
        ) else {
            continue;
        };
        if text != want_text
            && path.ends_with("/snapshot.json")
            && let (Ok(left), Ok(right)) = (ubume_json::parse(text), ubume_json::parse(want_text))
            && same_up_to_reply_key_order(&left, &right)
        {
            REORDERED_REPLIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            record["text"] = Value::String(want_text.to_string());
        }
    }
    got
}

/// `got` with the folder the store failed to create replaced by the one the reference names:
/// the reference's recursive `mkdir` reports the first missing folder, this port the leaf.
fn accept_mkdir_leaf(got: Value, want: &Value) -> Value {
    let (Some(got_message), Some(want_message)) = (
        got.get("error").and_then(Value::as_str),
        want.get("error").and_then(Value::as_str),
    ) else {
        return got;
    };
    if let Some(prefix) = want_message.strip_suffix('\'')
        && let Some((head, folder)) = prefix.rsplit_once(" '")
        && head.ends_with("mkdir")
        && got_message == format!("{head} '{folder}/conversations'")
    {
        return want.clone();
    }
    got
}

fn error(message: &str) -> Value {
    json!({ "error": message })
}

fn assign(record: &mut ConversationRecord, step: &Map<String, Value>, run: &Run) {
    let field = step["field"].as_str().unwrap();
    let delete = step.get("delete").and_then(Value::as_bool).unwrap_or(false);
    let value = step.get("value").map(|value| run.real(value));
    let metadata = &mut record.metadata;
    let parsed = |value: &Option<Value>| value.clone().unwrap();
    match field {
        "importedFrom" => {
            metadata.imported_from = Some(serde_json::from_value(parsed(&value)).unwrap())
        }
        "nativeSessions" => {
            metadata.native_sessions = Some(serde_json::from_value(parsed(&value)).unwrap())
        }
        "localContextCheckpoint" => {
            metadata.local_context_checkpoint =
                Some(serde_json::from_value(parsed(&value)).unwrap())
        }
        "parentConversationId" => {
            metadata.parent_conversation_id =
                value.and_then(|value| value.as_str().map(str::to_string))
        }
        "originalWorkspaceRoot" => {
            metadata.original_workspace_root = if delete {
                None
            } else {
                value.and_then(|value| value.as_str().map(str::to_string))
            }
        }
        "workspaceRoot" => {
            metadata.workspace_root = if delete {
                None
            } else {
                value.and_then(|value| value.as_str().map(str::to_string))
            }
        }
        other => panic!("the harness cannot assign {other}"),
    }
}

/// Sets the permission bits so that the file's change time shows it. Linux takes that time from
/// a clock that stands still between two ticks: bits changed in the tick the file was written in
/// leave its revision as it was, and both programs then trust the summary cache.
fn change_mode(path: &str, mode: u32) {
    let changed = || {
        let meta = fs::metadata(path).unwrap();
        (meta.ctime(), meta.ctime_nsec())
    };
    let before = changed();
    for _ in 0..1000 {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        if changed() != before {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the change time of {path} never moved");
}

/// Whether permission bits do not stop this user: a privileged user cannot reproduce a refused
/// read or write.
fn permissions_ignored(path: &str, mode: u32) -> bool {
    if mode == 0 {
        return fs::File::open(path).is_ok();
    }
    fs::metadata(path).is_ok_and(|meta| meta.is_dir()) && {
        let probe = format!("{path}/.probe");
        let writable = fs::write(&probe, "x").is_ok();
        let _ = fs::remove_file(&probe);
        writable
    }
}

fn run_scenario(scenario: &Value, report: &mut Report) {
    let name = scenario["name"].as_str().unwrap();
    let root = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(root.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let paths: Vec<(String, String)> = scenario["workspaces"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(workspace, path)| {
            (
                workspace.clone(),
                path.as_str().unwrap().replace("<scenario>", &dir),
            )
        })
        .collect();
    let run = Run {
        keys: paths
            .iter()
            .map(|(workspace, path)| (workspace.clone(), workspace_storage_key(path)))
            .collect(),
        dir: dir.clone(),
        created: Mutex::new(Vec::new()),
        patterns: [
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
    let host = Host::new(platform, env, &format!("{dir}/home"), &dir);
    let clock = Arc::new(ManualClock::new(millis("2026-10-01T10:00:00.000Z")));

    let mut stores: HashMap<String, Entry> = HashMap::new();
    let mut slots: HashMap<String, ConversationRecord> = HashMap::new();
    let mut skipped = false;
    for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let step = step.as_object().unwrap();
        let op = step["op"].as_str().unwrap();
        let what = || format!("{name} / step {index} ({op})");
        let text = |key: &str| step[key].as_str().unwrap().to_string();
        let mut out: Option<Value> = None;
        let mut files: Option<Value> = None;
        let ids = || {
            EventIds::starting_at(
                step["base"]["event"].as_i64().unwrap(),
                step["base"]["turn"].as_i64().unwrap(),
            )
        };
        match op {
            "store" => {
                let id = Arc::new(Mutex::new(text("id")));
                let id_source = Arc::clone(&id);
                let workspace = paths
                    .iter()
                    .find(|(workspace, _)| *workspace == text("workspace"))
                    .map_or("", |(_, path)| path.as_str());
                let options = ConversationStoreOptions {
                    root_dir: (!step["managed"].as_bool().unwrap()).then(|| format!("{dir}/chats")),
                    clock: Some(clock.clone()),
                    id_factory: Some(Box::new(move || id_source.lock().unwrap().clone())),
                    ..ConversationStoreOptions::default()
                };
                stores.insert(
                    text("name"),
                    Entry {
                        store: ConversationStore::new(&host, workspace, options),
                        id,
                    },
                );
            }
            "now" => clock.set_now_ms(millis(&text("now"))),
            "id" => *stores[step["store"].as_str().unwrap()].id.lock().unwrap() = text("id"),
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
                let entry = stores.get_mut(step["store"].as_str().unwrap()).unwrap();
                slots.insert(
                    text("slot"),
                    entry.store.create_conversation(route).unwrap(),
                );
            }
            "push" => {
                let message: ConversationMessage =
                    serde_json::from_value(run.real(&step["message"])).unwrap();
                slots.get_mut(&text("slot")).unwrap().messages.push(message);
            }
            "assign" => {
                let record = slots.get_mut(&text("slot")).unwrap();
                let field = text("field");
                let delete = step.get("delete").and_then(Value::as_bool).unwrap_or(false);
                let added =
                    !delete && !present_metadata_keys(&record.metadata).contains(&field.as_str());
                assign(record, step, &run);
                if added {
                    for entry in stores.values_mut() {
                        entry.store.note_assigned(&record.metadata.id, &field);
                    }
                }
            }
            "session" => {
                let session = parse_workbench_detailed(&run.real(&step["session"]))
                    .unwrap_or_else(|rejection| panic!("{}: {rejection:?}", what()));
                slots.get_mut(&text("slot")).unwrap().session = Some(session);
            }
            "save" => {
                let entry = stores.get_mut(step["store"].as_str().unwrap()).unwrap();
                let record = &slots[&text("slot")];
                out = Some(match entry.store.save(record) {
                    Ok(()) => Value::Null,
                    Err(failure) => error(&run.norm(failure.message())),
                });
                files = Some(run.files());
            }
            "import" => {
                let entry = stores.get_mut(step["store"].as_str().unwrap()).unwrap();
                let transcript: ExternalTranscript =
                    serde_json::from_value(run.real(&step["transcript"])).unwrap();
                match import_native_conversation(
                    &mut entry.store,
                    &transcript,
                    &text("modelId"),
                    &ids(),
                    clock.as_ref(),
                ) {
                    Ok(record) => {
                        out = Some(run.norm_value(&record_value(&entry.store, &record)));
                        if let Some(slot) = step.get("slot").and_then(Value::as_str) {
                            slots.insert(slot.to_string(), record);
                        }
                    }
                    Err(message) => out = Some(error(&run.norm(&message))),
                }
                files = Some(run.files());
            }
            "relocate" => {
                let reference = run.real(&step["ref"]);
                let reference = UbumeSessionRef {
                    conversation_id: reference["conversationId"].as_str().unwrap().to_string(),
                    workspace_root: reference["workspaceRoot"].as_str().map(str::to_string),
                    workspace_key: reference["workspaceKey"].as_str().unwrap().to_string(),
                };
                let destination = run.real_text(step["destination"].as_str().unwrap());
                out = Some(
                    match relocate_conversation(
                        &host,
                        &ids(),
                        &reference,
                        &destination,
                        RelocateOptions {
                            clock: Some(clock.clone()),
                            id_factory: None,
                        },
                    ) {
                        Ok(relocated) => {
                            run.created.lock().unwrap().push(relocated.id.clone());
                            run.norm_value(
                                &json!({ "folder": relocated.folder, "id": relocated.id }),
                            )
                        }
                        Err(message) => error(&run.norm(&message)),
                    },
                );
                files = Some(run.files());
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
                let path = run.at(&step["path"]);
                change_mode(&path, mode);
                if permissions_ignored(&path, mode) {
                    ubume_testkit::skip("permission bits do not stop this user");
                    skipped = true;
                }
            }
            "symlink" => {
                let path = run.at(&step["path"]);
                fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(run.real_text(step["target"].as_str().unwrap()), &path)
                    .unwrap();
            }
            "files" => out = Some(run.files()),
            other => panic!("unknown op {other}"),
        }
        if skipped {
            continue;
        }
        if let Some(want) = step.get("out") {
            let got = out.clone().unwrap_or(Value::Null);
            let (got, want) = (canon_value(&got), canon_value(want));
            let got = accept_mkdir_leaf(got, &want);
            report.check(
                || format!("{} out at {}", what(), difference(&got, &want, "")),
                got.clone(),
                want.clone(),
            );
        }
        if let Some(want) = step.get("files") {
            let want = canon_value(want);
            let got = accept_reply_key_order(canon_value(&files.unwrap_or(Value::Null)), &want);
            report.check(
                || format!("{} files at {}", what(), difference(&got, &want, "")),
                got.clone(),
                want.clone(),
            );
        }
    }
    // Leave nothing unreadable for the folder's removal.
    for step in scenario["steps"].as_array().unwrap() {
        if step["op"] == "chmod" {
            let _ = fs::set_permissions(run.at(&step["path"]), fs::Permissions::from_mode(0o700));
        }
    }
}

#[test]
fn imports_and_relocations_write_the_files_the_reference_writes() {
    let golden: Value = load_golden("core", "session_catalog_import.json");
    let mut report = Report::default();
    for scenario in golden["scenarios"].as_array().unwrap() {
        run_scenario(scenario, &mut report);
    }
    println!(
        "snapshots accepted with event keys in another order: {}",
        REORDERED_REPLIES.load(std::sync::atomic::Ordering::Relaxed)
    );
    report.finish("imports and relocations");
}
