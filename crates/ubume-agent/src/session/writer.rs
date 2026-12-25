//! Write-behind: entries are handed over and written shortly after, one thread per session.
//! Reference: `dsh-session-persistence` (`SessionWriteBehind` and the coordinator's cursor).

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{SessionError, SessionStore};
use crate::event::{Event, SessionHeader};

/// The longest an entry waits before its batch is written.
const DELAY: Duration = Duration::from_millis(200);

enum Command {
    Push(Instant, Vec<Event>),
    Flush(Sender<Result<(), SessionError>>),
}

/// Writes one session's entries. Dropping it writes what is left.
pub struct SessionWriter {
    sender: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

struct Batches {
    store: Arc<dyn SessionStore>,
    header: SessionHeader,
    /// How many entries the log holds.
    cursor: u64,
    /// Whether the log has been started.
    started: bool,
    /// What is not on disk yet. A write that fails leaves it as it is.
    pending: Vec<Event>,
}

impl Batches {
    fn write(&mut self) -> Result<(), SessionError> {
        // Entries the log already has are not written twice.
        self.pending.retain(|event| event.seq >= self.cursor);
        if self.pending.is_empty() {
            return Ok(());
        }
        for (index, event) in self.pending.iter().enumerate() {
            let expected = self.cursor + index as u64;
            if event.seq != expected {
                return Err(SessionError::Failed(format!(
                    "append seq mismatch for \"{}\": expected {expected} at index {index}, got {}",
                    self.header.id, event.seq
                )));
            }
        }
        if !self.started {
            self.start()?;
            self.started = true;
        }
        self.store.append(&self.header, &self.pending)?;
        self.cursor += self.pending.len() as u64;
        self.pending.clear();
        Ok(())
    }

    fn start(&self) -> Result<(), SessionError> {
        let Err(refused) = self.store.create(&self.header) else {
            return Ok(());
        };
        // A session resumed before it had any entry already has its header on disk.
        match self.store.load(&self.header.id) {
            Ok(stored) if stored.events.is_empty() && stored.header == self.header => Ok(()),
            _ => Err(refused),
        }
    }

    fn run(mut self, receiver: &Receiver<Command>) {
        // When to write; `None` while nothing waits, and after a failure until the next entry.
        let mut deadline: Option<Instant> = None;
        loop {
            // Checked first, so that a steady stream of entries cannot put the write off.
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                deadline = None;
                let _ = self.write();
            }
            let command = match deadline {
                None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(deadline) => {
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                }
            };
            match command {
                Ok(Command::Push(at, events)) => {
                    self.pending.extend(events);
                    deadline.get_or_insert(at + DELAY);
                }
                Ok(Command::Flush(reply)) => {
                    deadline = None;
                    let _ = reply.send(self.write());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = self.write();
                    return;
                }
            }
        }
    }
}

impl SessionWriter {
    /// Writes the session of `header`, whose log holds `saved`; empty for a new session.
    pub fn new(
        store: Arc<dyn SessionStore>,
        header: SessionHeader,
        saved: Vec<Event>,
    ) -> SessionWriter {
        let (sender, receiver) = mpsc::channel();
        let batches = Batches {
            store,
            header,
            cursor: saved.len() as u64,
            started: !saved.is_empty(),
            pending: Vec::new(),
        };
        let thread = thread::Builder::new()
            .name("session-writer".into())
            .spawn(move || batches.run(&receiver));
        match thread {
            Ok(thread) => SessionWriter {
                sender: Some(sender),
                thread: Some(thread),
            },
            // Without a thread nothing is written, and every flush says so.
            Err(_) => SessionWriter {
                sender: None,
                thread: None,
            },
        }
    }

    /// Takes entries; they are written within 200 ms, in order, in batches. What could not be
    /// written is kept and tried again with the next entries.
    pub fn push(&self, events: Vec<Event>) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(Command::Push(Instant::now(), events));
        }
    }

    /// Returns when everything pushed so far is on disk, or with the reason it is not. Nothing
    /// is given up then: the next flush tries again.
    pub fn flush(&self) -> Result<(), SessionError> {
        let stopped = || SessionError::Failed("the session writer has stopped".into());
        let (reply, answer) = mpsc::channel();
        let sender = self.sender.as_ref().ok_or_else(stopped)?;
        sender.send(Command::Flush(reply)).map_err(|_| stopped())?;
        answer.recv().map_err(|_| stopped())?
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
