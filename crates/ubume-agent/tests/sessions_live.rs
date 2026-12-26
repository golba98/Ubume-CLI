//! Both directions against the reference running under Node: it opens what this runtime writes
//! and repairs, and this runtime opens what it writes.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ubume_agent::event::{NewEvent, SessionHeader, SurfaceOp, step_data};
use ubume_agent::message::{ContentBlock, Message, MessageSource, Role};
use ubume_agent::session::{JsonlStore, SessionLog, SessionStore, SessionWriter};
use ubume_core::Host;
use ubume_json::{Object, Value, json};
use ubume_testkit::{oracle_dir, repo_root};

fn reference(oracle: &Path, root: &Path, args: &[&str]) -> Value {
    let output = Command::new("node")
        .arg(repo_root().join("parity/agent/sessions_open.mjs"))
        .arg(oracle)
        .arg(root)
        .args(args)
        .output()
        .expect("node runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    ubume_json::parse_slice(&output.stdout).unwrap()
}

fn object(pairs: &[(&str, Value)]) -> Object {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect()
}

fn header(id: &str, cwd: &Path) -> SessionHeader {
    SessionHeader {
        version: 0,
        id: id.into(),
        created_at: 1000.0,
        cwd: Some(cwd.to_string_lossy().into_owned()),
        parent_session: None,
        seed_length: None,
        origin: None,
        delegation_depth: Some(0),
        agent_preset: None,
    }
}

/// A turn with a tool call that was never answered, and a replaced message before it.
fn write_session(log: &mut SessionLog, writer: &SessionWriter) {
    let push = |log: &mut SessionLog, event: NewEvent| {
        let event = log.append(event, 2000.0).unwrap();
        writer.push(vec![event.clone()]);
        event.seq
    };
    let said = |text: &str| {
        Message::new(
            Role::User,
            vec![ContentBlock::text(text)],
            MessageSource::User,
        )
        .to_value()
    };
    let first = push(log, NewEvent::append("user/message", said("long 漢字 👋")));
    let mut summary = NewEvent::append("user/message", said("short")).from_events(vec![first]);
    summary.surface_op = Some(SurfaceOp::Replace {
        start: first,
        end: first,
    });
    push(log, summary);
    push(log, NewEvent::new("turn/start", json!({"turn": 1})));
    push(
        log,
        NewEvent::new("step/start", step_data(1, 1, Object::new())),
    );
    let chunks: Vec<u64> = ["a", "b", "c", "d"]
        .iter()
        .map(|text| {
            let chunk = json!({"type": "text-delta", "index": 0, "text": text});
            let data = step_data(1, 1, object(&[("chunk", chunk)]));
            push(log, NewEvent::new("assistant/chunk", data))
        })
        .collect();
    let answer = Message::new(
        Role::Assistant,
        vec![ContentBlock::ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: "{}".into(),
        }],
        MessageSource::Model {
            provider: "p".into(),
            model: "m".into(),
            replay_state: None,
        },
    );
    let data = step_data(1, 1, object(&[("message", answer.to_value())]));
    push(
        log,
        NewEvent::append("assistant/message", data).from_events(chunks),
    );
}

#[test]
fn the_reference_opens_what_this_runtime_writes_and_repairs() {
    let Some(oracle) = oracle_dir() else { return };
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let project = home.join("project");
    let store = Arc::new(JsonlStore::new(&Host::current(), home.to_str().unwrap()));
    let writer = SessionWriter::new(store.clone(), header("mine", &project), Vec::new());
    let mut log = SessionLog::new(header("mine", &project), Vec::new()).unwrap();
    write_session(&mut log, &writer);
    writer.flush().unwrap();

    // A second session with a frame cut off, repaired by this runtime before the reference sees it.
    let writer = SessionWriter::new(store.clone(), header("torn", &project), Vec::new());
    let mut torn = SessionLog::new(header("torn", &project), Vec::new()).unwrap();
    write_session(&mut torn, &writer);
    writer.flush().unwrap();
    let root = home.join("sessions");
    let project_folder = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(project_folder.join("torn/session.jsonl.zstd"))
        .unwrap();
    file.write_all(&[0x28, 0xb5, 0x2f, 0xfd, 0x04]).unwrap();
    drop(file);
    let repaired = store.load("torn").unwrap();

    let theirs = reference(&oracle, &root, &["open", "mine", "torn"]);
    let mine = store.load("mine").unwrap();
    for (id, stored) in [("mine", mine), ("torn", repaired)] {
        let restored = &theirs[id];
        assert_eq!(restored.get("error"), None, "{id}");
        let events = restored["events"].as_array().unwrap();
        assert_eq!(events.len(), stored.events.len(), "{id}");
        for (theirs, mine) in events.iter().zip(&stored.events) {
            assert_eq!(theirs["type"], mine.kind.as_str(), "{id}");
            assert_eq!(theirs["seq"], mine.seq, "{id}");
            assert_eq!(
                ubume_json::stringify(&theirs["data"]),
                ubume_json::stringify(&mine.data),
                "{id} {}",
                mine.seq
            );
        }
        let seen = SessionLog::new(stored.header, stored.events).unwrap();
        let theirs: Vec<Value> = restored["surface"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["message"].clone())
            .collect();
        let mine: Vec<Value> = seen
            .surface()
            .iter()
            .map(|entry| entry.message.to_value())
            .collect();
        assert_eq!(theirs, mine, "{id}");
    }
}

#[test]
fn this_runtime_opens_what_the_reference_writes_and_adds_to_it() {
    let Some(oracle) = oracle_dir() else { return };
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let root = home.join("sessions");
    fs::create_dir(&root).unwrap();
    let theirs = reference(&oracle, &root, &["write"]);
    let restored = &theirs["from-reference"];

    let store = Arc::new(JsonlStore::new(&Host::current(), home.to_str().unwrap()));
    let stored = store.load("from-reference").unwrap();
    let events = restored["events"].as_array().unwrap();
    assert_eq!(events.len(), stored.events.len());
    for (theirs, mine) in events.iter().zip(&stored.events) {
        assert_eq!(theirs["type"], mine.kind.as_str());
        assert_eq!(theirs["data"], mine.data);
    }

    let writer = SessionWriter::new(store, stored.header.clone(), stored.events.clone());
    let mut log = SessionLog::new(stored.header, stored.events).unwrap();
    writer.push(vec![
        log.append(NewEvent::new("session/end-seed", json!({})), 3000.0)
            .unwrap(),
    ]);
    writer.flush().unwrap();
    let again = reference(&oracle, &root, &["open", "from-reference"]);
    let again = &again["from-reference"];
    assert_eq!(again.get("error"), None);
    assert_eq!(
        again["events"].as_array().unwrap().len(),
        log.events().len()
    );
}
