//! The Rust half of the interoperability check driven by `parity/core/workspace_store_interop.ts`.
//!
//! These tests do nothing unless `UBUME_INTEROP_DIR` names a folder, and are ignored by
//! default. The script runs `write_files_for_the_reference` to have Rust write a conversation,
//! a lease, an interrupted restore and a plan into that folder, then checks with the
//! reference's own code that it reads them as Rust meant them; while it holds a conversation
//! lease it runs `report_a_lease_held_by_the_reference` to check that Rust refuses it, and
//! while `hold_a_lease_until_told` runs it checks that the reference refuses that one.

#![cfg(unix)]

use std::fs;
use std::sync::Arc;

use serde_json::Value;
use ubume_core::session::workbench_snapshot::parse_workbench_detailed;
use ubume_core::workspace::checkpoints::{
    CheckpointStore, FileCheckpoint, RestoreInterruption, RestoreStep,
};
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationRoute, ConversationStore,
    ConversationStoreOptions, metadata_value, present_metadata_keys, record_message_value,
};
use ubume_core::workspace::plan_storage::save_plan;
use ubume_core::{Env, Host, ManualClock, Platform};

const NOW: &str = "2026-03-04T05:06:07.089Z";

fn folder() -> Option<String> {
    std::env::var("UBUME_INTEROP_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
}

fn host(dir: &str) -> Host {
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &format!("{dir}/home"));
    env.set("UBUME_DATA_DIR", &format!("{dir}/data"));
    env.set("UBUME_PLAN_DIR", &format!("{dir}/plans"));
    Host::new(
        platform,
        env,
        &format!("{dir}/home"),
        &format!("{dir}/project"),
    )
}

fn now() -> f64 {
    ubume_core::time::parse_iso(NOW, ubume_core::time::Zone::UTC).unwrap_or(0.0)
}

fn store(host: &Host, workspace: &str, id: &str) -> ConversationStore {
    let id = id.to_string();
    ConversationStore::new(
        host,
        workspace,
        ConversationStoreOptions {
            ownership: true,
            clock: Some(Arc::new(ManualClock::new(now()))),
            id_factory: Some(Box::new(move || id.clone())),
            ..ConversationStoreOptions::default()
        },
    )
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

#[test]
#[ignore = "run by parity/core/workspace_store_interop.ts"]
fn write_files_for_the_reference() {
    let Some(dir) = folder() else {
        return;
    };
    let host = host(&dir);
    let workspace = format!("{dir}/project");
    fs::create_dir_all(&workspace).unwrap();
    let workbench: Value =
        serde_json::from_str(&fs::read_to_string(format!("{dir}/workbench.json")).unwrap())
            .unwrap();

    // A conversation with every kind of message and a full workbench, lease released.
    let mut conversations = store(&host, &workspace, "interop");
    let mut record = conversations
        .create_conversation(ConversationRoute {
            provider_id: Some("openai".into()),
            model_id: "gpt-5.4".into(),
            backend_kind: Some("codex-cli-auth".into()),
            reasoning: Some("high".into()),
            local_backend: None,
        })
        .unwrap();
    let mut pasted = message(ConversationMessageRole::User, "[Pasted Content 20 chars]");
    pasted.submitted_content = Some("exact submitted text".into());
    pasted.turn_id = Some(1);
    let mut reply = message(ConversationMessageRole::Assistant, "Done. 😀");
    reply.activity_summary = Some("Files changed: a.ts (modified)".into());
    record.messages.extend([pasted, reply]);
    record.session = Some(parse_workbench_detailed(&workbench).unwrap());
    conversations.acquire(&record.metadata.id).unwrap();
    conversations.save(&record).unwrap();
    conversations.release().unwrap();
    // What Rust reads back is what the reference must read.
    let record = conversations.load(&record.metadata.id).unwrap();
    let mut expected = serde_json::Map::new();
    expected.insert(
        "metadata".into(),
        metadata_value(&record.metadata, &present_metadata_keys(&record.metadata)),
    );
    expected.insert(
        "messages".into(),
        Value::Array(record.messages.iter().map(record_message_value).collect()),
    );
    expected.insert(
        "session".into(),
        conversations
            .written_session(&record.metadata.id, record.session.as_ref().unwrap())
            .unwrap(),
    );

    // A conversation whose lease this process still holds when it exits.
    let mut abandoned = store(&host, &workspace, "abandoned");
    let mut left = abandoned
        .create_conversation(ConversationRoute {
            provider_id: None,
            model_id: "unknown".into(),
            backend_kind: None,
            reasoning: None,
            local_backend: None,
        })
        .unwrap();
    left.messages
        .push(message(ConversationMessageRole::User, "left behind"));
    abandoned.save(&left).unwrap();
    std::mem::forget(abandoned);

    // A restore stopped after its first file, as a crash would leave it.
    let checkpoints = CheckpointStore::new(&host, &workspace, "chat_interop", None).unwrap();
    fs::write(format!("{workspace}/a.ts"), "a before\n").unwrap();
    fs::write(format!("{workspace}/b.ts"), "b before\r\n").unwrap();
    let before = checkpoints.capture().unwrap();
    fs::write(format!("{workspace}/a.ts"), "a after\n").unwrap();
    fs::remove_file(format!("{workspace}/b.ts")).unwrap();
    fs::write(format!("{workspace}/c.ts"), "c created\n").unwrap();
    let after = checkpoints.capture().unwrap();
    let point = FileCheckpoint {
        id: "1".into(),
        turn_id: 1,
        message_count: 2,
        prompt: "edit".into(),
        before: before.clone(),
        after: Some(after.clone()),
        recovery_invalidated: None,
    };
    let operations = checkpoints.preview(&[point]).unwrap();
    let stopped = checkpoints.restore_observed(&operations, &mut |step| match step {
        RestoreStep::Applied(0) => Err(RestoreInterruption::Crash),
        _ => Ok(()),
    });
    assert!(stopped.is_err());

    let plan = save_plan(
        &host,
        &ManualClock::new(now()),
        "# Plan\n\n- step é\r\n",
        &workspace,
    )
    .unwrap();

    let manifest = serde_json::json!({
        "now": NOW,
        "workspace": workspace,
        "conversation": record.metadata.id,
        "abandoned": left.metadata.id,
        "expected": Value::Object(expected),
        "before": before,
        "after": after,
        "operations": operations,
        "plan": plan,
    });
    fs::write(
        format!("{dir}/manifest.json"),
        ubume_json::stringify_pretty(&manifest),
    )
    .unwrap();
}

#[test]
#[ignore = "run by parity/core/workspace_store_interop.ts"]
fn report_a_lease_held_by_the_reference() {
    let Some(dir) = folder() else {
        return;
    };
    let host = host(&dir);
    let workspace = format!("{dir}/project");
    let mut conversations = store(&host, &workspace, "unused");
    let result = match conversations.acquire("chat_held") {
        Ok(()) => serde_json::json!({ "acquired": true }),
        Err(error) => serde_json::json!({ "acquired": false, "message": error.message() }),
    };
    let _ = conversations.release();
    fs::write(format!("{dir}/lease.json"), ubume_json::stringify(&result)).unwrap();
}

#[test]
#[ignore = "run by parity/core/workspace_store_interop.ts"]
fn hold_a_lease_until_told() {
    let Some(dir) = folder() else {
        return;
    };
    let host = host(&dir);
    let mut conversations = store(&host, &format!("{dir}/project"), "unused");
    conversations.acquire("chat_busy").unwrap();
    fs::write(format!("{dir}/holding"), "").unwrap();
    // A minute is far more than the script takes; it only bounds a script that failed.
    for _ in 0..1200 {
        if fs::exists(format!("{dir}/let-go")).unwrap() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    conversations.release().unwrap();
}
