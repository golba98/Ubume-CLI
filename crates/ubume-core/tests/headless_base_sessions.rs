//! Replays the `ubume sessions` and workspace-resolution goldens dumped from the reference by
//! `parity/core/headless_base_sessions.ts`: each scenario's saved data is written into a
//! temporary folder, every command runs through the real store, and what it returned (the
//! data as `JSON.stringify` writes it, the human form, the exit code) or failed with, and the
//! store's diagnostics, are compared byte for byte.

#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use ubume_core::headless::command_result::{CommandFailure, CommandOutcome, command_workspace};
use ubume_core::headless::session_commands::{
    SessionsArgs, SessionsCommandScope, has_pending_restore, run_sessions_command,
};
use ubume_core::time::Zone;
use ubume_core::workspace::app_data::{resolve_ubume_workspace_data_dir, workspace_storage_key};
use ubume_core::workspace::conversation_store::{
    ConversationStore, ConversationStoreOptions, snapshot_revision,
};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};
use ubume_testkit::{Report, by_conversation, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileSpec {
    path: String,
    text: Option<String>,
    summary_of: Option<String>,
    metadata: Option<Value>,
}

#[derive(Deserialize, Debug)]
struct Command {
    positional: Vec<String>,
    values: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Outcome {
    command: Command,
    result: Value,
    diagnostics: Vec<String>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    files: Vec<FileSpec>,
    outcomes: Vec<Outcome>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resolution {
    cwd: Option<String>,
    process_cwd: String,
    root: Option<String>,
    result: Value,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
    resolution: Vec<Resolution>,
}

fn canonical_temp_dir() -> (tempfile::TempDir, String) {
    let temp = tempfile::tempdir().unwrap();
    let path = fs::canonicalize(temp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (temp, path)
}

fn host(env: &[(&str, &str)], home: &str, cwd: &str) -> Host {
    let platform = Platform::current();
    Host::new(
        platform,
        Env::from_pairs(platform, env.iter().copied()),
        home,
        cwd,
    )
}

/// A failure as the parity script records a thrown error. Node's own error codes are not
/// part of any output, so only a command error's code is compared.
fn thrown(failure: &CommandFailure, norm: &dyn Fn(&str) -> String) -> Value {
    match failure {
        CommandFailure::Command(error) => json!({ "thrown": {
            "command": true,
            "message": norm(&error.message),
            "exitCode": error.exit_code,
            "code": error.code,
        }}),
        CommandFailure::Error { message, exit_code } => json!({ "thrown": {
            "command": false,
            "message": norm(message),
            "exitCode": exit_code,
        }}),
    }
}

fn recorded(result: &Value) -> Value {
    let mut result = result.clone();
    if let Some(thrown) = result.get_mut("thrown")
        && thrown["command"] == Value::Bool(false)
        && let Value::Object(object) = thrown
    {
        object.remove("code");
    }
    result
}

#[test]
fn sessions_commands_match_the_reference() {
    let golden: Golden = load_golden("core", "headless_base_sessions.json");
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        let (_temp, dir) = canonical_temp_dir();
        let workspace = format!("{dir}/project");
        fs::create_dir_all(&workspace).unwrap();
        let data = format!("{dir}/data");
        let legacy = format!("{dir}/legacy");
        let home = format!("{dir}/home");
        let host = host(
            &[
                ("UBUME_DATA_DIR", &data),
                ("CODEXA_DATA_DIR", &legacy),
                ("HOME", &home),
            ],
            &home,
            &dir,
        );
        let key = workspace_storage_key(&workspace);
        let at = |path: &str| format!("{data}/{}", path.replace("<key>", &key));
        for file in &scenario.files {
            let target = at(&file.path);
            fs::create_dir_all(Path::new(&target).parent().unwrap()).unwrap();
            let text = match &file.summary_of {
                Some(id) => {
                    let snapshot = at(&format!("chats/<key>/conversations/{id}/snapshot.json"));
                    let metadata = ubume_json::stringify(file.metadata.as_ref().unwrap())
                        .replace("<workspace>", &workspace);
                    format!(
                        "{{\"version\":1,\"revision\":{},\"metadata\":{metadata}}}",
                        ubume_json::stringify(&Value::String(
                            snapshot_revision(&snapshot).unwrap()
                        ))
                    )
                }
                None => file
                    .text
                    .clone()
                    .unwrap()
                    .replace("<workspace>", &workspace),
            };
            fs::write(&target, text).unwrap();
        }
        let norm = |text: &str| text.replace(&dir, "<scenario>").replace(&key, "<key>");
        let data_root = resolve_ubume_workspace_data_dir(&host, &workspace, true);
        for outcome in &scenario.outcomes {
            let diagnostics = Arc::new(Mutex::new(Vec::<String>::new()));
            let sink = Arc::clone(&diagnostics);
            let mut store = ConversationStore::new(
                &host,
                &workspace,
                ConversationStoreOptions {
                    on_diagnostic: Some(Box::new(move |message: &str| {
                        sink.lock().unwrap().push(message.to_string());
                    })),
                    ..ConversationStoreOptions::default()
                },
            );
            let args = SessionsArgs {
                positional: outcome.command.positional.clone(),
                values: outcome.command.values.iter().cloned().collect(),
            };
            let result = run_sessions_command(SessionsCommandScope {
                host: &host,
                workspace: &workspace,
                data_root: &data_root,
                store: &mut store,
                args: &args,
                zone: Zone::UTC,
            });
            let got = match &result {
                Ok(CommandOutcome::Result {
                    data,
                    exit_code,
                    human,
                    ..
                }) => json!({
                    "data": norm(&ubume_json::stringify(data)),
                    "human": human.as_deref().map(norm),
                    "exitCode": exit_code,
                }),
                Ok(CommandOutcome::Written { exit_code }) => json!({ "written": exit_code }),
                Err(failure) => thrown(failure, &norm),
            };
            let what = || format!("{}: {:?}", scenario.name, outcome.command);
            report.check(what, got, recorded(&outcome.result));
            let got_diagnostics: Vec<String> = diagnostics
                .lock()
                .unwrap()
                .iter()
                .map(|message| norm(message))
                .collect();
            report.check(
                || format!("diagnostics of {}: {:?}", scenario.name, outcome.command),
                by_conversation(got_diagnostics),
                by_conversation(outcome.diagnostics.clone()),
            );
        }
    }
    report.finish("headless_base_sessions");
}

#[test]
fn workspace_resolution_matches_the_reference() {
    let golden: Golden = load_golden("core", "headless_base_sessions.json");
    let (_temp, base) = canonical_temp_dir();
    let project = format!("{base}/project");
    fs::create_dir_all(format!("{project}/sub")).unwrap();
    fs::write(format!("{base}/file.txt"), "x").unwrap();
    std::os::unix::fs::symlink(&project, format!("{base}/link")).unwrap();
    std::os::unix::fs::symlink(format!("{base}/loop-a"), format!("{base}/loop-b")).unwrap();
    std::os::unix::fs::symlink(format!("{base}/loop-b"), format!("{base}/loop-a")).unwrap();
    std::os::unix::fs::symlink(format!("{base}/file.txt"), format!("{base}/file-link")).unwrap();
    let fill = |text: &str| text.replace("<base>", &base);
    let norm = |text: &str| text.replace(&base, "<base>");
    let mut report = Report::default();
    for case in &golden.resolution {
        let root = case.root.as_deref().map(fill);
        let mut env: Vec<(&str, &str)> = vec![("HOME", "/nonexistent-home")];
        if let Some(root) = &root {
            env.push(("CODEX_WORKSPACE_ROOT", root));
        }
        let host = host(&env, "/nonexistent-home", &fill(&case.process_cwd));
        let cwd = case.cwd.as_deref().map(fill);
        let got = match command_workspace(&host, cwd.as_deref()) {
            Ok(workspace) => json!({ "workspace": norm(&workspace) }),
            Err(failure) => thrown(&failure, &norm),
        };
        report.check(
            || {
                format!(
                    "cwd {:?} from {:?} with root {:?}",
                    case.cwd, case.process_cwd, case.root
                )
            },
            got,
            recorded(&case.result),
        );
    }
    report.finish("headless_base_sessions resolution");
}

#[test]
fn pending_restores_are_found_by_their_journal() {
    let (_temp, dir) = canonical_temp_dir();
    let host = host(&[], &dir, &dir);
    assert!(!has_pending_restore(&host, &dir, "chat_a"));
    fs::create_dir_all(format!("{dir}/checkpoints/chat_a")).unwrap();
    fs::write(format!("{dir}/checkpoints/chat_a/restore.json"), "{}").unwrap();
    assert!(has_pending_restore(&host, &dir, "chat_a"));
}
