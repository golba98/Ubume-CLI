//! Replays the import of data left under the app's previous name against the reference
//! (`parity/core/workspace_base_migration.ts`), then runs the reference's own tests. Temporary
//! folders are used by their real paths: the import refuses a destination under a link, and on
//! some systems the temporary folder itself sits under one.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use ubume_core::workspace::legacy_data_migration::import_legacy_data;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Step {
    Put {
        path: String,
        content: String,
    },
    Mkdir {
        path: String,
    },
    Rm {
        path: String,
    },
    Symlink {
        target: String,
        path: String,
    },
    Lock {
        content: String,
    },
    Receipt {
        content: String,
    },
    Import {
        source: String,
        destination: String,
        result: bool,
    },
    Snapshot {
        source: Vec<Value>,
        target: Vec<Value>,
    },
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

fn real_temp_dir() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, real)
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn put(path: &str, content: &str) {
    fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Every path under `root`, sorted, as the parity script lists them.
fn snapshot(root: &str, key: &str) -> Vec<Value> {
    fn visit(dir: &Path, prefix: &str, key: &str, out: &mut Vec<Value>) {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
        for name in names {
            let path = dir.join(&name);
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let shown = relative.replace(key, "<key>");
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.file_type().is_symlink() {
                out.push(serde_json::json!({ "path": shown, "kind": "link" }));
            } else if metadata.is_dir() {
                out.push(serde_json::json!({ "path": shown, "kind": "dir" }));
                visit(&path, &relative, key, out);
            } else {
                let content = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                let mut entry = serde_json::json!({
                    "path": shown,
                    "kind": "file",
                    "private": metadata.permissions().mode() & 0o077 == 0,
                });
                let receipt = (name.ends_with(".json") && prefix.ends_with(".identity-migration"))
                    .then(|| serde_json::from_str::<Value>(&content).ok())
                    .flatten()
                    .filter(|receipt| receipt.get("completed").is_some_and(Value::is_array));
                match receipt {
                    Some(receipt) => {
                        let mut completed: Vec<Value> =
                            receipt["completed"].as_array().cloned().unwrap_or_default();
                        completed.sort_by(|left, right| {
                            left.as_str()
                                .unwrap_or_default()
                                .encode_utf16()
                                .cmp(right.as_str().unwrap_or_default().encode_utf16())
                        });
                        entry["receipt"] =
                            serde_json::json!({ "completed": completed, "done": receipt["done"] });
                    }
                    None => entry["content"] = Value::from(content),
                }
                out.push(entry);
            }
        }
    }
    let mut out = Vec::new();
    if Path::new(root).exists() {
        visit(Path::new(root), "", key, &mut out);
    }
    out
}

#[test]
fn importing_legacy_data_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_base_migration.json");
    let (_dir, base) = real_temp_dir();
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        let root = format!("{base}/scenarios/{}", scenario.name);
        fs::create_dir_all(&root).unwrap();
        let at = |path: &str| format!("{root}/{path}");
        let source = at("legacy");
        let target = at("ubume");
        let key = sha256(&source);
        for (index, step) in scenario.steps.iter().enumerate() {
            let what = |field: &str| format!("{field} at step {index} of {:?}", scenario.name);
            match step {
                Step::Put { path, content } => put(&at(path), content),
                Step::Mkdir { path } => fs::create_dir_all(at(path)).unwrap(),
                Step::Rm { path } => {
                    let path = at(path);
                    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
                        fs::remove_dir_all(&path).unwrap();
                    } else {
                        let _ = fs::remove_file(&path);
                    }
                }
                Step::Symlink { target, path } => {
                    std::os::unix::fs::symlink(at(target), at(path)).unwrap();
                }
                Step::Lock { content } => {
                    put(&format!("{target}/.identity-migration/{key}.lock"), content);
                }
                Step::Receipt { content } => {
                    put(&format!("{target}/.identity-migration/{key}.json"), content);
                }
                Step::Import {
                    source,
                    destination,
                    result,
                } => report.check(
                    || what(&format!("importing {source} into {destination}")),
                    import_legacy_data(&at(source), &at(destination)),
                    *result,
                ),
                Step::Snapshot {
                    source: want_source,
                    target: want_target,
                } => {
                    report.check(
                        || what("source"),
                        snapshot(&source, &key),
                        want_source.clone(),
                    );
                    report.check(
                        || what("destination"),
                        snapshot(&target, &key),
                        want_target.clone(),
                    );
                }
            }
        }
    }
    report.finish("legacy data import");
}

// ─── The reference's tests ────────────────────────────────────────────────────

struct Fixture {
    _dir: tempfile::TempDir,
    root: String,
    source: String,
    target: String,
}

fn fixture() -> Fixture {
    let (dir, root) = real_temp_dir();
    let source = format!("{root}/legacy");
    let target = format!("{root}/ubume");
    fs::create_dir(&source).unwrap();
    Fixture {
        _dir: dir,
        root,
        source,
        target,
    }
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap()
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

#[test]
fn imports_missing_artifacts_preserves_current_files_and_secrets_and_never_deletes_originals() {
    let Fixture { source, target, .. } = &fixture();
    put(
        &format!("{source}/providers.json"),
        r#"{"apiKey":"synthetic-secret","model":"codexa-934m-end3"}"#,
    );
    put(&format!("{source}/settings.json"), r#"{"theme":"old"}"#);
    put(&format!("{target}/settings.json"), r#"{"theme":"current"}"#);
    assert!(import_legacy_data(source, target));
    assert_eq!(
        read(&format!("{target}/settings.json")),
        r#"{"theme":"current"}"#
    );
    assert_eq!(
        read(&format!("{target}/providers.json")),
        read(&format!("{source}/providers.json"))
    );
    assert!(exists(&format!("{source}/providers.json")));
    let mode = fs::metadata(format!("{target}/providers.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    fs::remove_file(format!("{target}/providers.json")).unwrap();
    assert!(import_legacy_data(source, target));
    assert!(
        !exists(&format!("{target}/providers.json")),
        "completed imports never resurrect deleted files"
    );
}

#[test]
fn retries_failed_entries_after_a_partial_import_without_recopying_completed_artifacts() {
    let Fixture { source, target, .. } = &fixture();
    put(&format!("{source}/first.json"), r#"{"value":1}"#);
    put(&format!("{source}/broken.json"), "{broken");
    assert!(!import_legacy_data(source, target));
    assert!(exists(&format!("{target}/first.json")));
    assert!(!exists(&format!("{target}/broken.json")));
    fs::remove_file(format!("{target}/first.json")).unwrap();
    put(&format!("{source}/broken.json"), r#"{"fixed":true}"#);
    assert!(import_legacy_data(source, target));
    assert!(!exists(&format!("{target}/first.json")));
    assert_eq!(read(&format!("{target}/broken.json")), r#"{"fixed":true}"#);
}

#[test]
fn imports_conversations_as_complete_records_and_never_combines_conflicting_generations() {
    let Fixture { source, target, .. } = &fixture();
    let record = "workspaces/workspace/conversations/chat_one";
    put(
        &format!("{source}/{record}/messages.json"),
        r#"[{"role":"user","content":"original"}]"#,
    );
    put(
        &format!("{source}/{record}/metadata.json"),
        r#"{"title":"legacy"}"#,
    );
    put(
        &format!("{target}/{record}/snapshot.json"),
        r#"{"title":"current"}"#,
    );
    let other = "chats/workspace/conversations/chat_two";
    put(
        &format!("{source}/{other}/snapshot.json"),
        r#"{"modelId":"codexa-934m-base"}"#,
    );
    assert!(import_legacy_data(source, target));
    assert!(!exists(&format!("{target}/{record}/messages.json")));
    assert_eq!(
        read(&format!("{target}/{record}/snapshot.json")),
        r#"{"title":"current"}"#
    );
    assert_eq!(
        read(&format!("{target}/{other}/snapshot.json")),
        r#"{"modelId":"codexa-934m-base"}"#
    );
}

#[test]
fn does_not_publish_incomplete_or_malformed_conversation_records() {
    let Fixture { source, target, .. } = &fixture();
    let record = "conversations/chat_one";
    put(&format!("{source}/{record}/messages.json"), "[]");
    put(&format!("{source}/{record}/metadata.json"), "broken");
    assert!(!import_legacy_data(source, target));
    assert!(!exists(&format!("{target}/{record}")));
    put(&format!("{source}/{record}/metadata.json"), "{}");
    assert!(import_legacy_data(source, target));
    assert!(exists(&format!("{target}/{record}/messages.json")));
}

#[test]
fn rejects_source_and_destination_symlinks_and_overlapping_roots() {
    let Fixture {
        root,
        source,
        target,
        ..
    } = &fixture();
    put(&format!("{source}/outside.json"), "{}");
    std::os::unix::fs::symlink(
        format!("{source}/outside.json"),
        format!("{source}/linked.json"),
    )
    .unwrap();
    assert!(!import_legacy_data(source, target));
    assert!(!exists(&format!("{target}/linked.json")));
    assert!(!import_legacy_data(source, &format!("{source}/nested")));
    let linked = format!("{root}/linked");
    std::os::unix::fs::symlink(source, &linked).unwrap();
    assert!(!import_legacy_data(&linked, target));
    assert!(!import_legacy_data(source, &linked));
}

#[test]
fn keeps_blocked_destinations_intact_and_retries_once_filesystem_obstruction_is_removed() {
    let Fixture { source, target, .. } = &fixture();
    put(&format!("{source}/nested/data.json"), "{}");
    put(&format!("{target}/nested"), "current file");
    assert!(!import_legacy_data(source, target));
    assert_eq!(read(&format!("{target}/nested")), "current file");
    fs::remove_file(format!("{target}/nested")).unwrap();
    assert!(import_legacy_data(source, target));
    assert!(exists(&format!("{target}/nested/data.json")));
}

#[test]
fn honors_an_active_importer_lock_and_excludes_legacy_process_locks() {
    let Fixture { source, target, .. } = &fixture();
    put(&format!("{source}/data.json"), "{}");
    put(&format!("{source}/runtime.lock"), "old process");
    let lock = format!("{target}/.identity-migration/{}.lock", sha256(source));
    put(&lock, &std::process::id().to_string());
    assert!(!import_legacy_data(source, target));
    assert!(exists(&lock));
    fs::remove_file(&lock).unwrap();
    assert!(import_legacy_data(source, target));
    assert!(!exists(&format!("{target}/runtime.lock")));
}

#[test]
fn reclaims_the_lock_left_by_a_demonstrably_exited_local_importer() {
    let Fixture { source, target, .. } = &fixture();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(child.wait().unwrap().success());
    put(
        &format!("{target}/.identity-migration/{}.lock", sha256(source)),
        &pid.to_string(),
    );
    put(&format!("{source}/data.json"), "{}");
    assert!(import_legacy_data(source, target));
    assert!(exists(&format!("{target}/data.json")));
}

#[test]
fn permission_failures_retain_originals_and_remain_retryable() {
    let Fixture { source, target, .. } = &fixture();
    put(&format!("{source}/data.json"), "{}");
    fs::create_dir(target).unwrap();
    fs::set_permissions(target, fs::Permissions::from_mode(0o500)).unwrap();
    // A user who may write anywhere is not stopped by the permissions.
    let blocked = fs::write(format!("{target}/probe"), "").is_err();
    let _ = fs::remove_file(format!("{target}/probe"));
    if blocked {
        assert!(!import_legacy_data(source, target));
        assert!(exists(&format!("{source}/data.json")));
    }
    fs::set_permissions(target, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(import_legacy_data(source, target));
    assert!(exists(&format!("{target}/data.json")));
}

#[test]
fn imported_conversation_snapshots_keep_their_contents_byte_for_byte() {
    let Fixture { source, target, .. } = &fixture();
    // The files a saved conversation consists of.
    let record = format!("{source}/conversations/chat_2026-10-19-abc");
    let snapshot = r#"{"metadata":{"id":"chat_2026-10-19-abc","providerId":"codexa-native","modelId":"codexa-934m-end3","backendKind":"codexa-native-pytorch"},"messages":[{"role":"user","content":"retained prompt"},{"role":"assistant","content":"retained answer"}]}"#;
    put(&format!("{record}/snapshot.json"), snapshot);
    put(
        &format!("{record}/messages.jsonl"),
        "{\"role\":\"user\",\"content\":\"retained prompt\"}\n",
    );
    assert!(import_legacy_data(source, target));
    let imported = format!("{target}/conversations/chat_2026-10-19-abc");
    assert_eq!(read(&format!("{imported}/snapshot.json")), snapshot);
    assert_eq!(
        read(&format!("{imported}/messages.jsonl")),
        read(&format!("{record}/messages.jsonl"))
    );
    assert!(exists(&format!("{record}/snapshot.json")));
}

/// The reference's own test of this, with the real store on both sides of the import.
#[test]
fn imported_canonical_conversation_snapshots_retain_model_identity_messages_and_metadata() {
    use std::sync::Arc;

    use ubume_core::workspace::conversation_store::{
        ConversationMessage, ConversationMessageRole, ConversationRoute, ConversationStore,
        ConversationStoreOptions,
    };
    use ubume_core::{Env, Host, ManualClock, Platform};

    let Fixture {
        root,
        source,
        target,
        ..
    } = &fixture();
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{root}/home"));
    env.set("UBUME_DATA_DIR", &format!("{root}/data"));
    let host = Host::new(platform, env, &format!("{root}/home"), "/fixture/workspace");
    let now = ubume_core::time::parse_iso("2026-10-19T00:00:00Z", ubume_core::time::Zone::UTC)
        .expect("a valid time");
    let message = |role, content: &str| ConversationMessage {
        generation_metadata: None,
        role,
        content: content.to_string(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    };

    let mut original = ConversationStore::new(
        &host,
        "/fixture/workspace",
        ConversationStoreOptions {
            root_dir: Some(format!("{source}/conversations")),
            clock: Some(Arc::new(ManualClock::new(now))),
            ..ConversationStoreOptions::default()
        },
    );
    let mut record = original
        .create_conversation(ConversationRoute {
            provider_id: Some("codexa-native".into()),
            model_id: "codexa-934m-end3".into(),
            backend_kind: Some("codexa-native-pytorch".into()),
            ..ConversationRoute::default()
        })
        .expect("a new conversation");
    record.messages.extend([
        message(ConversationMessageRole::User, "retained prompt"),
        message(ConversationMessageRole::Assistant, "retained answer"),
    ]);
    original.save(&record).expect("the conversation is saved");
    let id = record.metadata.id.clone();

    assert!(import_legacy_data(source, target));

    let current = ConversationStore::new(
        &host,
        "/fixture/workspace",
        ConversationStoreOptions {
            root_dir: Some(format!("{target}/conversations")),
            ..ConversationStoreOptions::default()
        },
    )
    .load(&id)
    .expect("the imported conversation loads");
    assert_eq!(current.metadata.model_id, "codexa-934m-end3");
    assert_eq!(
        current.metadata.provider_id.as_deref(),
        Some("codexa-native")
    );
    assert_eq!(
        current.messages,
        original
            .load(&id)
            .expect("the original still loads")
            .messages
    );
    assert!(exists(&format!(
        "{source}/conversations/{id}/snapshot.json"
    )));
}
