//! The log in memory, the files the store writes and the write-behind thread.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ubume_agent::event::{Event, NewEvent, SessionHeader, SurfaceOp};
use ubume_agent::message::{ContentBlock, Message, MessageSource, Role};
use ubume_agent::session::{
    JsonlStore, SessionError, SessionLog, SessionStore, SessionWriter, StoredSession,
};
use ubume_core::Host;
use ubume_json::json;

const LOG: &str = "sessions/--work-project--/s1/session.jsonl.zstd";

fn header(id: &str) -> SessionHeader {
    SessionHeader {
        version: 0,
        id: id.into(),
        created_at: 1000.0,
        cwd: Some("/work/project".into()),
        parent_session: None,
        seed_length: None,
        origin: None,
        delegation_depth: Some(0),
        agent_preset: None,
    }
}

fn user(text: &str) -> NewEvent {
    let message = Message::new(
        Role::User,
        vec![ContentBlock::text(text)],
        MessageSource::User,
    );
    NewEvent::append("user/message", message.to_value())
}

fn log() -> SessionLog {
    SessionLog::new(header("s1"), Vec::new()).unwrap()
}

fn numbered(log: &mut SessionLog, count: usize) -> Vec<Event> {
    (0..count)
        .map(|number| log.append(user(&number.to_string()), 2000.0).unwrap())
        .collect()
}

fn store(home: &Path) -> Arc<JsonlStore> {
    Arc::new(JsonlStore::new(&Host::current(), home.to_str().unwrap()))
}

fn size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

#[test]
fn entries_are_numbered_and_the_conversation_follows_replacements() {
    let mut log = log();
    let first = log.append(user("one"), 5.0).unwrap();
    let answer = json!({"turn": 1, "step": 1, "message": {
        "role": "assistant", "content": [],
        "source": {"kind": "model", "provider": "p", "model": "m"}, "id": "a",
    }});
    let hollow = log
        .append(NewEvent::append("assistant/message", answer), 6.0)
        .unwrap();
    let last = log.append(user("three"), 7.0).unwrap();
    assert_eq!((first.seq, hollow.seq, last.seq), (0, 1, 2));
    assert_eq!(first.time, 5.0);
    assert_eq!(log.nodes(), [0, 1, 2]);
    assert_eq!(log.surface().len(), 2);

    let replace = |sources: Vec<u64>| {
        let mut event = user("summary").from_events(sources);
        event.surface_op = Some(SurfaceOp::Replace { start: 0, end: 1 });
        event
    };
    let refused = log.append(replace(vec![0]), 8.0).unwrap_err();
    assert_eq!(
        refused,
        SessionError::Failed(
            "surface replace: sourceEventSeqs must include every shadowed surface node; missing 1"
                .into()
        )
    );
    assert_eq!(log.events().len(), 3, "a refused entry leaves no trace");

    log.append(replace(vec![0, 1]), 8.0).unwrap();
    assert_eq!(log.nodes(), [3, 2]);
    let seen: Vec<u64> = log.surface().iter().map(|entry| entry.seq).collect();
    assert_eq!(seen, [3, 2]);
}

#[test]
fn an_entry_that_could_not_be_read_back_is_refused() {
    let mut log = log();
    let unknown = NewEvent::new("x/unknown", json!({}));
    assert!(log.append(unknown, 1.0).is_err());
    let off_surface = NewEvent::new("user/message", user("a").data);
    assert!(log.append(off_surface, 1.0).is_err());
    let nameless = NewEvent::append("user/message", json!({"role": "user"}));
    assert!(log.append(nameless, 1.0).is_err());
    let bare = NewEvent::new("request/header", json!({"header": {"config": {}}}));
    assert!(log.append(bare, 1.0).is_err());
    assert_eq!(log.events(), []);
}

#[test]
fn a_new_log_appears_with_its_first_entries_and_is_private() {
    let home = tempfile::tempdir().unwrap();
    let store = store(home.path());
    let path = home.path().join(LOG);
    store.create(&header("s1")).unwrap();
    assert!(!path.exists());
    assert_eq!(
        store.load("s1"),
        Err(SessionError::NotFound("s1".into())),
        "nothing is on disk before the first entry"
    );
    let events = numbered(&mut log(), 2);
    store.append(&header("s1"), &events).unwrap();
    let StoredSession {
        header: read,
        events: restored,
    } = store.load("s1").unwrap();
    assert_eq!(read, header("s1"));
    assert_eq!(restored, events);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        let folders = path.ancestors().skip(1).take(3);
        assert!(folders.into_iter().all(|folder| mode(folder) == 0o700));
    }
}

#[test]
fn a_second_log_for_one_id_is_refused_and_the_first_is_not_touched() {
    let home = tempfile::tempdir().unwrap();
    let first = store(home.path());
    first.create(&header("s1")).unwrap();
    first
        .append(&header("s1"), &numbered(&mut log(), 1))
        .unwrap();
    let path = home.path().join(LOG);
    let before = fs::read(&path).unwrap();

    let mut elsewhere = header("s1");
    elsewhere.cwd = Some("/other".into());
    for header in [header("s1"), elsewhere] {
        let refused = store(home.path()).create(&header).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "session \"s1\" already has a persisted log on disk; load/resume it instead of creating"
        );
    }
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    writer.push(numbered(&mut log(), 1));
    assert!(writer.flush().is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn flushing_puts_everything_pushed_on_disk_in_order_whoever_pushed_it() {
    let home = tempfile::tempdir().unwrap();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    let log = Mutex::new(log());
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..50 {
                    let mut log = log.lock().unwrap();
                    let event = log.append(user("x"), 1.0).unwrap();
                    writer.push(vec![event]);
                }
                writer.flush().unwrap();
            });
        }
    });
    let stored = store(home.path()).load("s1").unwrap();
    assert_eq!(stored.events, log.lock().unwrap().events());
    assert_eq!(stored.events.len(), 400);
}

#[test]
fn entries_reach_the_disk_without_a_flush_even_while_more_keep_coming() {
    let home = tempfile::tempdir().unwrap();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    let path = home.path().join(LOG);
    let mut log = log();
    let started = Instant::now();
    // The limit is 200 ms; the margin is for a busy machine.
    while size(&path) == 0 {
        writer.push(numbered(&mut log, 1));
        assert!(started.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "entries are batched"
    );
}

#[test]
fn dropping_a_writer_writes_what_is_left_and_a_resumed_one_adds_to_the_log() {
    let home = tempfile::tempdir().unwrap();
    let mut log = log();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    writer.push(numbered(&mut log, 2));
    drop(writer);

    let saved = store(home.path()).load("s1").unwrap().events;
    let writer = SessionWriter::new(store(home.path()), header("s1"), saved.clone());
    // What is saved already is not written again.
    writer.push(saved);
    writer.push(numbered(&mut log, 1));
    writer.flush().unwrap();
    assert_eq!(store(home.path()).load("s1").unwrap().events, log.events());
}

#[test]
fn what_a_failed_write_left_out_is_written_later() {
    let home = tempfile::tempdir().unwrap();
    let mut log = log();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    writer.push(numbered(&mut log, 1));
    writer.flush().unwrap();
    let path = home.path().join(LOG);
    let before = fs::read(&path).unwrap();
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut read_only = permissions.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&path, read_only).unwrap();
    // The superuser writes to a read-only file; nothing can be shown then.
    if fs::OpenOptions::new().append(true).open(&path).is_ok() {
        fs::set_permissions(&path, permissions).unwrap();
        return;
    }
    writer.push(numbered(&mut log, 1));
    let error = writer.flush().unwrap_err();
    assert_eq!(writer.flush(), Err(error));
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::set_permissions(&path, permissions).unwrap();
    // The next entry starts the clock again; nobody has to flush.
    writer.push(numbered(&mut log, 1));
    let started = Instant::now();
    while size(&path) == before.len() as u64 {
        assert!(started.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(store(home.path()).load("s1").unwrap().events, log.events());
}

#[cfg(unix)]
#[test]
fn a_log_that_could_not_be_created_is_created_once_it_can_be() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let mode = |mode| fs::set_permissions(home.path(), fs::Permissions::from_mode(mode)).unwrap();
    mode(0o500);
    // The superuser creates files in a read-only folder; nothing can be shown then.
    if fs::write(home.path().join("probe"), "").is_ok() {
        mode(0o700);
        return;
    }
    let mut log = log();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    writer.push(numbered(&mut log, 1));
    assert!(writer.flush().is_err());
    assert!(!home.path().join("sessions").exists());
    mode(0o700);
    writer.push(numbered(&mut log, 1));
    writer.flush().unwrap();
    assert_eq!(store(home.path()).load("s1").unwrap().events, log.events());
}

#[test]
fn a_gap_in_what_is_pushed_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let writer = SessionWriter::new(store(home.path()), header("s1"), Vec::new());
    let events = numbered(&mut log(), 3);
    writer.push(vec![events[0].clone(), events[2].clone()]);
    assert_eq!(
        writer.flush(),
        Err(SessionError::Failed(
            "append seq mismatch for \"s1\": expected 1 at index 1, got 2".into()
        ))
    );
    assert!(!home.path().join(LOG).exists());
}

/// A log of the header and two entries, followed by a frame of `text` without its checksum.
fn cut_off(home: &Path, text: &str) -> Vec<u8> {
    let store = store(home);
    store.create(&header("s1")).unwrap();
    store
        .append(&header("s1"), &numbered(&mut log(), 1))
        .unwrap();
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    encoder.include_checksum(true).unwrap();
    std::io::Write::write_all(&mut encoder, text.as_bytes()).unwrap();
    let frame = encoder.finish().unwrap();
    let mut bytes = fs::read(home.join(LOG)).unwrap();
    bytes.extend_from_slice(&frame[..frame.len() - 2]);
    fs::write(home.join(LOG), &bytes).unwrap();
    bytes
}

/// The reference encodes these again, packing the run; here they stay as they were written,
/// with the half of a character that this program cannot hold.
#[test]
fn a_repair_writes_the_recovered_lines_back_as_they_were() {
    let home = tempfile::tempdir().unwrap();
    let recovered: String = (1..4)
        .map(|seq| {
            format!(
                "{{\"type\":\"assistant/chunk\",\"seq\":{seq},\"time\":1,\"data\":{{\"turn\":1,\"step\":1,\
                 \"chunk\":{{\"type\":\"text-delta\",\"index\":0,\"text\":\"\\ud83d\"}}}}}}\n"
            )
        })
        .collect();
    let before = cut_off(home.path(), &recovered);
    // The header and the first batch: every frame but the cut one.
    let mut whole = 0;
    for _ in 0..2 {
        whole += zstd::zstd_safe::find_frame_compressed_size(&before[whole..]).unwrap();
    }
    let stored = store(home.path()).load("s1").unwrap();
    assert_eq!(stored.events.len(), 4);
    let after = fs::read(home.path().join(LOG)).unwrap();
    assert_eq!(after[..whole], before[..whole]);
    let text = zstd::stream::decode_all(&after[..]).unwrap();
    assert!(String::from_utf8(text).unwrap().ends_with(&recovered));
}

#[test]
fn a_line_this_program_cannot_read_is_never_cut_off() {
    let home = tempfile::tempdir().unwrap();
    // Deeper than this program's JSON reader goes.
    let deep = format!(
        "{{\"seq\":1,\"data\":{}{}}}\n",
        "[".repeat(200),
        "]".repeat(200)
    );
    let bytes = cut_off(home.path(), &deep);
    let error = store(home.path()).load("s1").unwrap_err().to_string();
    assert!(
        error.starts_with("session log line 2 cannot be read by this program"),
        "{error}"
    );
    assert_eq!(fs::read(home.path().join(LOG)).unwrap(), bytes);
}
