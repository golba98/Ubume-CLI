//! Saved sessions, in the files the harness 0.1.2-rc.1 reads and writes. References:
//! `dsh-session`, `dsh-session-persistence` and `dsh-session-persistence-jsonl`.
//!
//! A log belongs to one process at a time. An existing log is only ever added to; the one
//! exception is a last batch that was cut off while it was written, which is replaced by the
//! entries that can still be read from it.

mod codec;
pub mod live;
pub mod log;
pub mod paths;
mod restore;
pub mod store;
mod surface;
mod sys;
pub mod writer;

pub use live::LiveSession;
pub use log::{SessionLog, SurfaceMessage};
pub use store::JsonlStore;
pub use writer::SessionWriter;

use std::collections::HashMap;

use crate::event::{Event, SessionHeader};

/// Why a session could not be opened or saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// No such session. Ubume then starts another and tells it what was said.
    NotFound(String),
    /// Written by a version this one cannot read. Ubume treats it like a missing one.
    Unsupported(String),
    /// Damaged, unreadable or unwritable. This is always reported and nothing is replaced.
    Failed(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::NotFound(id) => write!(formatter, "session \"{id}\" not found"),
            SessionError::Unsupported(message) | SessionError::Failed(message) => {
                formatter.write_str(message)
            }
        }
    }
}

/// A session read back from its log.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSession {
    pub header: SessionHeader,
    /// Every entry, with the ends of an interrupted turn added.
    pub events: Vec<Event>,
}

/// What a look through the saved sessions found.
#[derive(Debug, Default)]
pub struct Saved {
    pub headers: Vec<SessionHeader>,
    /// The logs that were asked for, or why one could not be read.
    pub read: HashMap<String, Result<StoredSession, SessionError>>,
}

/// Where sessions are kept.
pub trait SessionStore: Send + Sync {
    /// Starts the log of a new session. Refuses when a log of that id exists.
    fn create(&self, header: &SessionHeader) -> Result<(), SessionError>;

    /// Adds entries to a log. They are on disk when this returns.
    fn append(&self, header: &SessionHeader, events: &[Event]) -> Result<(), SessionError>;

    /// Reads a session back, and repairs its log when the last write was cut off or a turn was
    /// left open.
    fn load(&self, id: &str) -> Result<StoredSession, SessionError>;

    /// The headers of every session there is, read from the first line of each log, and the
    /// logs of those `wanted` names among them. Nothing is written or repaired.
    ///
    /// `wanted` runs under the store's lock, so that no log is read while it is added to. It
    /// must not call this store, wait for a thread that writes a session, or let go of what
    /// may be the last reference to a session or an agent: dropping a session waits for its
    /// writer, which may be waiting for this lock.
    fn saved(
        &self,
        wanted: &dyn Fn(&[SessionHeader]) -> Vec<String>,
    ) -> Result<Saved, SessionError> {
        let _ = wanted;
        let why = "this session store cannot list its sessions";
        Err(SessionError::Failed(why.into()))
    }
}
