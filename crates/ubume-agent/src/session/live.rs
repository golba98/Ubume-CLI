//! A session in use. Reference: `dsh-session` (`Session`) with its persistence attached.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use ubume_core::Clock;
use ubume_json::json;

use super::{SessionError, SessionLog, SessionStore, SessionWriter, StoredSession};
use crate::event::{Event, NewEvent, SessionHeader};
use crate::tool::EventLog;

/// Told about every entry, in their order.
pub type Watcher = Box<dyn Fn(&Event) + Send + Sync>;

/// The entries in memory together with the thread that saves them. Shared by everything that
/// works on one session.
pub struct LiveSession {
    log: Mutex<SessionLog>,
    writer: SessionWriter,
    clock: Arc<dyn Clock>,
    watcher: OnceLock<Watcher>,
}

impl LiveSession {
    /// A new session. It has a file once it has an entry.
    pub fn create(
        store: Arc<dyn SessionStore>,
        header: SessionHeader,
        clock: Arc<dyn Clock>,
    ) -> Result<LiveSession, SessionError> {
        LiveSession::start(store, header, Vec::new(), clock)
    }

    /// A new session that starts with the entries `seed`, which were another session's or made
    /// for it.
    pub fn seeded(
        store: Arc<dyn SessionStore>,
        header: SessionHeader,
        seed: Vec<Event>,
        clock: Arc<dyn Clock>,
    ) -> Result<LiveSession, SessionError> {
        let log = SessionLog::new(header.clone(), seed.clone())?;
        let session = LiveSession {
            log: Mutex::new(log),
            writer: SessionWriter::new(store, header, Vec::new()),
            clock,
            watcher: OnceLock::new(),
        };
        let marked = seed
            .last()
            .is_some_and(|last| last.kind == "session/end-seed");
        session.writer.push(seed);
        if !marked {
            session.append(NewEvent::new("session/end-seed", json!({})))?;
        }
        Ok(session)
    }

    /// A session read back from its log, which then says that what follows is new.
    pub fn resume(
        store: Arc<dyn SessionStore>,
        stored: StoredSession,
        clock: Arc<dyn Clock>,
    ) -> Result<LiveSession, SessionError> {
        let session = LiveSession::start(store, stored.header, stored.events, clock)?;
        let last = session.with_log(|log| log.events().last().map(|last| last.kind.clone()));
        if last.is_some_and(|kind| kind != "session/end-seed") {
            session.append(NewEvent::new("session/end-seed", json!({})))?;
        }
        Ok(session)
    }

    fn start(
        store: Arc<dyn SessionStore>,
        header: SessionHeader,
        saved: Vec<Event>,
        clock: Arc<dyn Clock>,
    ) -> Result<LiveSession, SessionError> {
        let log = SessionLog::new(header.clone(), saved.clone())?;
        Ok(LiveSession {
            log: Mutex::new(log),
            writer: SessionWriter::new(store, header, saved),
            clock,
            watcher: OnceLock::new(),
        })
    }

    /// Tells `watcher` about every entry added from now on. It is called while the log is
    /// locked, so it must be quick and must not use this session. Only the first one counts.
    pub fn watch(&self, watcher: Watcher) {
        let _ = self.watcher.set(watcher);
    }

    fn lock(&self) -> MutexGuard<'_, SessionLog> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds an entry and hands it over to be saved. Returns it with its number and time.
    pub fn append(&self, event: NewEvent) -> Result<Event, SessionError> {
        let mut log = self.lock();
        let event = log.append(event, self.clock.now_ms())?;
        // Still locked, so that entries are handed over in the order of their numbers.
        self.writer.push(vec![event.clone()]);
        if let Some(watcher) = self.watcher.get() {
            watcher(&event);
        }
        Ok(event)
    }

    /// Looks at the entries. Nothing can be added meanwhile, so `look` must be quick and must
    /// not use this session.
    pub fn with_log<T>(&self, look: impl FnOnce(&SessionLog) -> T) -> T {
        look(&self.lock())
    }

    /// Returns when everything added so far is on disk.
    pub fn flush(&self) -> Result<(), SessionError> {
        self.writer.flush()
    }
}

impl EventLog for LiveSession {
    fn append(&self, event: NewEvent) -> Result<u64, String> {
        let appended = LiveSession::append(self, event);
        appended
            .map(|event| event.seq)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::SESSION_FORMAT_VERSION;
    use crate::session::JsonlStore;
    use ubume_core::{Host, ManualClock};

    #[test]
    fn a_session_goes_on_where_it_was_left() {
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(JsonlStore::new(
            &Host::current(),
            home.path().to_str().unwrap(),
        ));
        let clock = Arc::new(ManualClock::new(1_000.0));
        let header = SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: "s".into(),
            created_at: 1_000.0,
            cwd: None,
            parent_session: None,
            seed_length: None,
            origin: None,
            delegation_depth: Some(0),
            agent_preset: None,
        };
        let live = LiveSession::create(store.clone(), header, clock.clone()).unwrap();
        let first = live
            .append(NewEvent::new("turn/start", json!({ "turn": 1 })))
            .unwrap();
        live.append(NewEvent::new(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ))
        .unwrap();
        live.flush().unwrap();
        assert_eq!((first.seq, first.time), (0, 1_000.0));
        drop(live);

        let live = LiveSession::resume(store.clone(), store.load("s").unwrap(), clock).unwrap();
        let next = live
            .append(NewEvent::new("turn/start", json!({ "turn": 2 })))
            .unwrap();
        assert_eq!(next.seq, 3);
        let reason = json!({ "kind": "completed" });
        let end = json!({ "turn": 2, "reason": reason });
        live.append(NewEvent::new("turn/end", end)).unwrap();
        live.flush().unwrap();
        let stored = store.load("s").unwrap().events;
        let kinds: Vec<&str> = stored.iter().map(|event| event.kind.as_str()).collect();
        // What was there before is marked off.
        let expected = [
            "turn/start",
            "turn/end",
            "session/end-seed",
            "turn/start",
            "turn/end",
        ];
        assert_eq!(kinds, expected);
        assert_eq!(live.with_log(|log| log.events().to_vec()), stored);
    }
}
