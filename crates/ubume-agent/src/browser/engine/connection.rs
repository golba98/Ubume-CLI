//! The protocol connection: one thread reads, one writes, and everything known about pages
//! is kept here under one lock. Nothing holds the lock while it waits for Chromium or calls
//! out.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ubume_core::Platform;
use ubume_json::{Value, json};

use super::frames::{ContextState, PageState};
use super::{Failure, FailureKind, Limit, PageEvent};

/// How often a waiting call looks at its cancel token.
const WAIT_STEP: Duration = Duration::from_millis(10);

/// What the reader does once the lock is released.
pub(super) enum Effect {
    Emit(Arc<dyn Fn(PageEvent) + Send + Sync>, PageEvent),
    /// Asks whether a paused request may be sent, and sends or fails it.
    Decide {
        allowed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
        url: String,
        session: String,
        permit: Box<(&'static str, Value)>,
    },
}

type Callback = Box<dyn FnOnce(&mut State, Result<Value, Failure>, &mut Vec<Effect>) + Send>;

enum Reply {
    /// A caller waits for it in `State::done`.
    Wait,
    Then(Callback),
    Ignore,
}

struct Pending {
    session: String,
    reply: Reply,
}

#[derive(Default)]
pub(super) struct Session {
    /// The target of the page it belongs to; `None` for a shared worker.
    pub page: Option<String>,
    pub context: String,
    pub target: String,
    pub kind: Kind,
    pub crashed: bool,
    /// Whether lifecycle events of this session count yet.
    pub lifecycle: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    #[default]
    Page,
    Frame,
    Worker,
}

pub(super) struct State {
    /// Why the connection ended, once it has.
    pub closed: Option<String>,
    writer: Option<Sender<Vec<u8>>>,
    last_id: u64,
    pending: HashMap<u64, Pending>,
    done: HashMap<u64, Result<Value, Failure>>,
    pub sessions: HashMap<String, Session>,
    pub contexts: HashMap<String, ContextState>,
    pub pages: HashMap<String, PageState>,
    /// The targets of the pages in the order they appeared.
    pub page_order: Vec<String>,
    /// Sizes asked for by `window.open`, by the opener's target.
    pub window_features: HashMap<String, VecDeque<Vec<String>>>,
    pub close_callbacks: Vec<Box<dyn Fn() + Send>>,
    /// The browser's user agent, which names the platform it runs on.
    pub user_agent: String,
    pub headless: bool,
    pub platform: Platform,
    /// Requests already allowed, whose redirects are not asked about again: by the id of the
    /// network events, with the ids interception gave them. Entries go when the request ends.
    pub allowed: HashMap<String, Vec<String>>,
    /// Requests whose proxy login has been answered once.
    pub logged_in: HashSet<String>,
    pub this: Weak<Connection>,
}

impl State {
    fn write(
        &mut self,
        session: &str,
        method: &str,
        params: Value,
        reply: Reply,
    ) -> Result<u64, Failure> {
        self.last_id += 1;
        let id = self.last_id;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            message["sessionId"] = json!(session);
        }
        let mut bytes = ubume_json::stringify(&message).into_bytes();
        bytes.push(0);
        let sent = self
            .writer
            .as_ref()
            .is_some_and(|writer| writer.send(bytes).is_ok());
        if !sent {
            return Err(Failure::closed("Browser has been closed"));
        }
        self.pending.insert(
            id,
            Pending {
                session: session.to_string(),
                reply,
            },
        );
        Ok(id)
    }

    /// Sends a command whose answer does not matter.
    pub fn tell(&mut self, session: &str, method: &str, params: Value) {
        let _ = self.write(session, method, params, Reply::Ignore);
    }

    /// Sends a command and runs `then` on the reader thread with its answer.
    pub fn then(
        &mut self,
        session: &str,
        method: &str,
        params: Value,
        then: impl FnOnce(&mut State, Result<Value, Failure>, &mut Vec<Effect>) + Send + 'static,
    ) {
        // A closed connection fails everything that waits, so a lost callback leaves no one.
        let _ = self.write(session, method, params, Reply::Then(Box::new(then)));
    }

    /// Fails every command still waiting on a session.
    pub fn fail_session(&mut self, session: &str, why: &str, effects: &mut Vec<Effect>) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.session == session)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.answer(id, Err(Failure::closed(why)), effects);
        }
    }

    fn answer(&mut self, id: u64, result: Result<Value, Failure>, effects: &mut Vec<Effect>) {
        match self.pending.remove(&id).map(|pending| pending.reply) {
            Some(Reply::Wait) => {
                self.done.insert(id, result);
            }
            Some(Reply::Then(then)) => then(self, result, effects),
            Some(Reply::Ignore) | None => {}
        }
    }

    fn receive(&mut self, message: &mut Value, effects: &mut Vec<Effect>) {
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            let result = match message.get("error") {
                Some(error) => Err(Failure::failed(
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Protocol error"),
                )),
                None => Ok(message["result"].take()),
            };
            self.answer(id, result, effects);
            return;
        }
        let params = message["params"].take();
        let session = message
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        self.event(session, method, &params, effects);
    }

    /// Ends the connection: every waiting call fails at once and every page is closed.
    fn lost(&mut self, effects: &mut Vec<Effect>) {
        if self.closed.is_some() {
            return;
        }
        self.closed = Some("Browser has been closed".to_string());
        self.writer = None;
        let ids: Vec<u64> = self.pending.keys().copied().collect();
        for id in ids {
            self.answer(id, Err(Failure::closed("Browser has been closed")), effects);
        }
        for target in self.page_order.clone() {
            self.page_closed(&target, effects);
        }
    }
}

pub(super) struct Connection {
    state: Mutex<State>,
    changed: Condvar,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Connection {
    /// Starts the reading and writing threads on the browser's pipes.
    pub fn start(
        mut from_browser: Box<dyn Read + Send>,
        mut to_browser: Box<dyn Write + Send>,
        headless: bool,
        platform: Platform,
    ) -> Arc<Connection> {
        let (writer, commands) = mpsc::channel::<Vec<u8>>();
        let connection = Arc::new_cyclic(|this| Connection {
            state: Mutex::new(State {
                closed: None,
                writer: Some(writer),
                last_id: 0,
                pending: HashMap::new(),
                done: HashMap::new(),
                sessions: HashMap::new(),
                contexts: HashMap::new(),
                pages: HashMap::new(),
                page_order: Vec::new(),
                window_features: HashMap::new(),
                close_callbacks: Vec::new(),
                user_agent: String::new(),
                headless,
                platform,
                allowed: HashMap::new(),
                logged_in: HashSet::new(),
                this: this.clone(),
            }),
            changed: Condvar::new(),
            threads: Mutex::new(Vec::new()),
        });
        // Writing has a thread of its own, so that the reader never blocks on a full pipe
        // while Chromium blocks on the other one.
        let writing = thread::spawn(move || {
            for bytes in commands {
                if to_browser.write_all(&bytes).is_err() || to_browser.flush().is_err() {
                    return;
                }
            }
        });
        let reader = Arc::clone(&connection);
        let reading = thread::spawn(move || {
            let mut unread = Vec::new();
            let mut buffer = vec![0u8; 65536];
            loop {
                let count = match from_browser.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => count,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let mut from = unread.len();
                unread.extend_from_slice(&buffer[..count]);
                let mut start = 0;
                while let Some(length) = unread[from..].iter().position(|byte| *byte == 0) {
                    let end = from + length;
                    reader.dispatch(&unread[start..end]);
                    start = end + 1;
                    from = start;
                }
                unread.drain(..start);
            }
            reader.lost();
        });
        connection.lock_threads().extend([writing, reading]);
        connection
    }

    fn lock_threads(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn dispatch(&self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let mut effects = Vec::new();
        match ubume_json::parse(&text) {
            Ok(mut message) => self.lock().receive(&mut message, &mut effects),
            Err(error) => {
                // A reply too deep to read still ends the call that waits for it.
                let id = text
                    .strip_prefix("{\"id\":")
                    .and_then(|rest| rest.split([',', '}']).next())
                    .and_then(|id| id.parse().ok());
                if let Some(id) = id {
                    self.lock()
                        .answer(id, Err(Failure::failed(error)), &mut effects);
                }
            }
        }
        self.run(effects);
    }

    fn lost(&self) {
        let mut effects = Vec::new();
        let callbacks = {
            let mut state = self.lock();
            state.lost(&mut effects);
            std::mem::take(&mut state.close_callbacks)
        };
        self.run(effects);
        for told in callbacks {
            told();
        }
    }

    fn run(&self, effects: Vec<Effect>) {
        self.changed.notify_all();
        for effect in effects {
            match effect {
                Effect::Emit(events, event) => events(event),
                Effect::Decide {
                    allowed,
                    url,
                    session,
                    permit,
                } => {
                    let (method, params) = *permit;
                    if allowed(&url) {
                        self.lock().tell(&session, method, params);
                    } else {
                        let request = params["requestId"].clone();
                        self.lock().tell(
                            &session,
                            "Fetch.failRequest",
                            json!({ "requestId": request, "errorReason": "BlockedByClient" }),
                        );
                    }
                }
            }
        }
    }

    /// Waits until `check` has an answer, the connection ends or the limit is reached.
    pub fn wait<T>(
        &self,
        limit: Limit<'_>,
        mut check: impl FnMut(&mut State) -> Option<Result<T, Failure>>,
    ) -> Result<T, Failure> {
        let mut state = self.lock();
        loop {
            if limit.cancel.is_cancelled() {
                return Err(Failure::new(FailureKind::Cancelled, "Cancelled"));
            }
            if let Some(answer) = check(&mut state) {
                return answer;
            }
            if let Some(why) = &state.closed {
                return Err(Failure::closed(why.clone()));
            }
            let left = limit.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::new(FailureKind::Timeout, "Timeout exceeded"));
            }
            state = self
                .changed
                .wait_timeout(state, left.min(WAIT_STEP))
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    /// Waits for `time`, ending early on cancel, at the deadline or with the connection.
    pub fn pause(&self, time: Duration, limit: Limit<'_>) -> Result<(), Failure> {
        let until = Instant::now() + time;
        self.wait(limit, |_| (Instant::now() >= until).then_some(Ok(())))
    }

    /// Sends a command and waits for its answer.
    pub fn call(
        &self,
        session: &str,
        method: &str,
        params: Value,
        limit: Limit<'_>,
    ) -> Result<Value, Failure> {
        if limit.cancel.is_cancelled() {
            return Err(Failure::new(FailureKind::Cancelled, "Cancelled"));
        }
        let id = {
            let mut state = self.lock();
            if let Some(found) = state.sessions.get(session)
                && found.crashed
            {
                return Err(Failure::closed("Page crashed"));
            }
            if !session.is_empty() && !state.sessions.contains_key(session) {
                return Err(Failure::closed("Target page has been closed"));
            }
            state.write(session, method, params, Reply::Wait)?
        };
        let answer = self.wait(limit, |state| state.done.remove(&id));
        if answer.is_err() {
            let mut state = self.lock();
            state.pending.remove(&id);
            state.done.remove(&id);
        }
        answer
    }

    /// Sends several commands at once, which Chromium carries out in that order, and waits for
    /// all of their answers.
    pub fn call_all(
        &self,
        session: &str,
        commands: Vec<(&str, Value)>,
        limit: Limit<'_>,
    ) -> Result<(), Failure> {
        let ids = {
            let mut state = self.lock();
            commands
                .into_iter()
                .map(|(method, params)| state.write(session, method, params, Reply::Wait))
                .collect::<Result<Vec<u64>, Failure>>()?
        };
        let mut first = Ok(());
        for id in &ids {
            let answer = self.wait(limit, |state| state.done.remove(id));
            if let Err(failure) = answer
                && first.is_ok()
            {
                first = Err(failure);
            }
        }
        let mut state = self.lock();
        for id in &ids {
            state.pending.remove(id);
            state.done.remove(id);
        }
        first
    }

    /// Joins the threads once the browser has ended. A process that got away with a copy of
    /// a pipe would keep a thread reading: after `within` it is left behind, and the
    /// connection ends without it.
    pub fn join(&self, within: Duration) {
        let threads = std::mem::take(&mut *self.lock_threads());
        // The writer ends once its channel is gone.
        self.lock().writer = None;
        if !join_within(threads, within) {
            self.lost();
        }
    }
}

/// Joins the threads that end in time; `false` when one did not and was left behind.
pub(super) fn join_within(threads: Vec<JoinHandle<()>>, within: Duration) -> bool {
    let until = Instant::now() + within;
    while threads.iter().any(|thread| !thread.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(2));
    }
    let mut all = true;
    for thread in threads {
        if thread.is_finished() {
            let _ = thread.join();
        } else {
            all = false;
        }
    }
    all
}
