//! One session's conversation with a model. References: `dsh-agent-loop` and `dsh-agent`.
//!
//! An agent rests until a message wakes it. One thread then works through turns until nothing
//! waits any more: [`turn`] runs a turn and its steps, [`request`] asks the model and [`calls`]
//! runs the tools it calls. Everything that happens is an entry of the session's log.

pub mod approval;
mod calls;
pub mod companion;
pub mod inbox;
pub mod notices;
pub mod permission;
mod request;
mod title;
mod turn;

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use ubume_core::CancelToken;
use ubume_json::{Value, json};

use crate::context::instructions::{InboxChange, Instructions, Seen};
use crate::context::prompt::Section;
use crate::context::repeat::RepeatReminder;
use crate::event::Event;
use crate::message::Message;
use crate::model::ModelClient;
use crate::runtime::child::StopReason;
use crate::session::{LiveSession, SessionError, SessionLog};
use crate::tool::{SessionContext, ToolSet};
use companion::Companion;
use inbox::{Inbox, Target};

/// Which model an agent talks to, and what the session's log says about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub provider: String,
    pub model: String,
    pub max_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub context_window: u64,
}

/// What Ubume says about a tool call before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// The person decides; the reason is shown to them.
    Ask(Option<String>),
    /// Refused; the model reads the reason.
    Deny(String),
}

/// Whom an agent works for.
pub trait Front: Send + Sync {
    /// An entry was added to the log of `session`. Called with the log locked: it must be quick
    /// and must not use the session.
    fn event(&self, session: &str, event: &Event);

    /// `session` started to work, or ran out of work. Must be quick, too.
    fn status(&self, session: &str, running: bool);

    /// The agent `parent` starts the agent `child`. Told before anything happens in `child`.
    fn child_started(&self, parent: &str, child: &str);

    /// `child` has stopped.
    fn child_finished(&self, parent: &str, child: &str, stop: StopReason);

    /// Decides about a tool call. An error refuses it.
    fn decide(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        arguments: &Value,
        cancel: &CancelToken,
    ) -> Result<Decision, String>;
}

/// Everything an agent is made of.
pub struct AgentParts {
    pub session: Arc<LiveSession>,
    /// What its tools get; `id` and `cwd` are the session's.
    pub context: SessionContext,
    pub route: Route,
    pub model: Arc<dyn ModelClient>,
    pub tools: ToolSet,
    /// The system prompt.
    pub sections: Vec<Section>,
    /// The runtime context, which the model is told again whenever it changes.
    pub notes: Vec<Section>,
    pub instructions: Instructions,
    pub companions: Vec<Arc<dyn Companion>>,
    pub front: Arc<dyn Front>,
}

/// An agent at work.
struct Running {
    cancel: CancelToken,
    /// Why it was cancelled, as the log records it. Set together with whatever else the
    /// cancellation changes, a moment before `cancel` tells those who wait.
    cause: Option<Value>,
    /// A message came after the cancellation and wants another turn.
    wake: bool,
}

impl Running {
    /// Notes the cancellation. The caller cancels the token once the agent is unlocked.
    fn halt(&mut self, cause: Value) -> CancelToken {
        self.cause.get_or_insert(cause);
        self.cancel.clone()
    }
}

/// What follows a turn.
enum Next {
    Turn,
    /// The agent has been marked as resting.
    Rest {
        wake: bool,
    },
}

struct State {
    inbox: Inbox,
    running: Option<Running>,
    /// Threads that ran out of work and are still telling the companions.
    settling: usize,
    last_turn: u64,
    closed: bool,
}

/// What only the working thread uses.
struct Work {
    instructions: Instructions,
    reminder: RepeatReminder,
    /// Files that tools read or changed since instructions were last looked for.
    touched: Vec<String>,
    /// Whether this process has logged the head of a request, and how often the conversation
    /// had been rewritten by the last one.
    head: Option<usize>,
    /// Requests sent again because the conversation was too long, since the last answer.
    overflow_retries: u32,
}

pub struct Agent {
    session: Arc<LiveSession>,
    context: SessionContext,
    route: Route,
    model: Arc<dyn ModelClient>,
    tools: ToolSet,
    sections: Vec<Section>,
    notes: Vec<Section>,
    companions: Vec<Arc<dyn Companion>>,
    front: Arc<dyn Front>,
    state: Mutex<State>,
    rested: Condvar,
    work: Mutex<Work>,
}

/// The agents of this process, by the ids of their sessions.
#[derive(Default)]
pub struct Agents(Mutex<HashMap<String, Arc<Agent>>>);

impl Agents {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Agent>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Agent>> {
        self.lock().get(id).cloned()
    }

    pub fn insert(&self, agent: &Arc<Agent>) {
        self.lock()
            .insert(agent.id().to_string(), Arc::clone(agent));
    }

    pub fn remove(&self, id: &str) -> Option<Arc<Agent>> {
        self.lock().remove(id)
    }
}

/// Work that has been announced and starts when this is dropped. It lets the caller answer
/// whoever sent the message before the first event of the turn.
#[must_use = "the agent starts when this is dropped"]
pub struct Activity(Option<Arc<Agent>>);

impl Activity {
    /// Starts the work, if there is any to start.
    pub fn start(self) {}
}

impl Drop for Activity {
    fn drop(&mut self) {
        let Some(agent) = self.0.take() else { return };
        let worker = Arc::clone(&agent);
        let thread = std::thread::Builder::new().name("agent".into());
        if let Err(error) = thread.spawn(move || worker.work()) {
            eprintln!("The agent's thread cannot start: {error}.");
            agent.tell(|companion| companion.failed(&agent));
            let wake = agent.stop(&mut agent.lock());
            agent.rest(wake);
        }
    }
}

fn last_turn(log: &SessionLog) -> u64 {
    let mut events = log.events().iter().rev();
    let start = events.find(|event| event.kind == "turn/start");
    start
        .and_then(|event| event.data["turn"].as_u64())
        .unwrap_or(0)
}

impl Agent {
    /// An agent at rest. What was waiting when its session's log ended is still waiting.
    pub fn new(parts: AgentParts) -> Result<Arc<Agent>, SessionError> {
        let (inbox, last_turn) = parts
            .session
            .with_log(|log| (Inbox::from_log(log), last_turn(log)));
        let front = Arc::clone(&parts.front);
        let id = parts.context.id.clone();
        let watcher = move |event: &Event| front.event(&id, event);
        parts.session.watch(Box::new(watcher));
        Ok(Arc::new(Agent {
            session: parts.session,
            context: parts.context,
            route: parts.route,
            model: parts.model,
            tools: parts.tools,
            sections: parts.sections,
            notes: parts.notes,
            companions: parts.companions,
            front: parts.front,
            state: Mutex::new(State {
                inbox: inbox?,
                running: None,
                settling: 0,
                last_turn,
                closed: false,
            }),
            rested: Condvar::new(),
            work: Mutex::new(Work {
                instructions: parts.instructions,
                reminder: RepeatReminder::default(),
                touched: Vec::new(),
                head: None,
                overflow_retries: 0,
            }),
        }))
    }

    /// Tells the companions that the agent is ready.
    pub fn announce(self: &Arc<Self>, resumed: bool) {
        self.tell(|companion| companion.started(self, resumed));
    }

    pub fn id(&self) -> &str {
        &self.context.id
    }

    pub fn session(&self) -> &Arc<LiveSession> {
        &self.session
    }

    pub fn context(&self) -> &SessionContext {
        &self.context
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    pub fn tools(&self) -> &ToolSet {
        &self.tools
    }

    pub fn is_running(&self) -> bool {
        self.lock().running.is_some()
    }

    /// The messages that wait for `target`.
    pub fn waiting(&self, target: Target) -> Vec<Message> {
        self.lock().inbox.waiting(target).to_vec()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, about: impl Fn(&dyn Companion)) {
        for companion in &self.companions {
            about(companion.as_ref());
        }
    }

    /// Gives the agent a message for a turn of its own, and work if it has none.
    pub fn followup(self: &Arc<Self>, message: Message) -> Result<Activity, SessionError> {
        self.send(message, Target::NextTurn, true)
    }

    /// Gives the agent a message for its next step, and work if it has none.
    pub fn steer(self: &Arc<Self>, message: Message) -> Result<Activity, SessionError> {
        self.send(message, Target::NextStep, true)
    }

    /// Leaves a message for the agent's next step, whenever that is.
    pub fn inject(self: &Arc<Self>, message: Message) -> Result<(), SessionError> {
        self.send(message, Target::NextStep, false).map(drop)
    }

    /// Gives the agent a message that nobody typed: a turn of its own when the agent rests and
    /// `may_wake` allows it, else a place in its next step. Decided under the agent's lock, so
    /// that an agent about to rest is not left with a message it never looks at.
    pub fn notify(
        self: &Arc<Self>,
        message: Message,
        may_wake: impl FnOnce() -> bool,
    ) -> Result<Activity, SessionError> {
        let state = self.lock();
        let wake = state.running.is_none() && !state.closed && may_wake();
        let target = if wake {
            Target::NextTurn
        } else {
            Target::NextStep
        };
        self.place(state, message, target, wake)
    }

    /// Adds a message to the inbox of an agent that is at work.
    fn enqueue(self: &Arc<Self>, target: Target, message: Message) -> Result<(), SessionError> {
        let copy = message.clone();
        let mut state = self.lock();
        state
            .inbox
            .insert(&self.session, target, false, vec![message])?;
        drop(state);
        self.tell(|companion| companion.inserted(self, target, &copy));
        Ok(())
    }

    /// Looks for instruction files where tools have been since the last time, and leaves what
    /// there is to say in front of what waits for the next step.
    fn project_touches(self: &Arc<Self>, work: &mut Work) -> Result<(), SessionError> {
        for path in std::mem::take(&mut work.touched) {
            let seen = self.session.with_log(Seen::of);
            let pending = self.waiting(Target::NextStep);
            let changes = work.instructions.after_touch(&seen, &pending, &path);
            self.change_inbox(changes)?;
        }
        Ok(())
    }

    fn change_inbox(self: &Arc<Self>, changes: Vec<InboxChange>) -> Result<(), SessionError> {
        for change in changes {
            let mut state = self.lock();
            let waiting = state.inbox.waiting(Target::NextStep);
            let find = |id: &str| waiting.iter().find(|message| message.id == id).cloned();
            let (old, new) = match change {
                InboxChange::Prepend(new) => {
                    let messages = vec![new.clone()];
                    state
                        .inbox
                        .insert(&self.session, Target::NextStep, true, messages)?;
                    (None, Some(new))
                }
                InboxChange::Replace(id, new) => {
                    let old = find(&id);
                    let done = state.inbox.replace(&self.session, &id, new.clone())?;
                    (old, done.then_some(new))
                }
                InboxChange::Remove(id) => {
                    let old = find(&id);
                    state.inbox.remove(&self.session, &id)?;
                    (old, None)
                }
            };
            drop(state);
            if let Some(old) = old {
                self.tell(|companion| companion.discarded(self, &old));
            }
            if let Some(new) = new {
                self.tell(|companion| companion.inserted(self, Target::NextStep, &new));
            }
        }
        Ok(())
    }

    /// Puts a message back in front of those that wait for the same.
    pub fn put_back(
        self: &Arc<Self>,
        target: Target,
        message: Message,
    ) -> Result<(), SessionError> {
        let copy = message.clone();
        let mut state = self.lock();
        state
            .inbox
            .insert(&self.session, target, true, vec![message])?;
        drop(state);
        self.tell(|companion| companion.inserted(self, target, &copy));
        Ok(())
    }

    fn send(
        self: &Arc<Self>,
        message: Message,
        target: Target,
        wake: bool,
    ) -> Result<Activity, SessionError> {
        self.place(self.lock(), message, target, wake)
    }

    fn place(
        self: &Arc<Self>,
        mut state: MutexGuard<'_, State>,
        message: Message,
        target: Target,
        wake: bool,
    ) -> Result<Activity, SessionError> {
        let copy = message.clone();
        if state.closed {
            return Err(SessionError::Failed("the session is closed".into()));
        }
        let cancelled = state
            .running
            .as_ref()
            .is_some_and(|running| running.cause.is_some());
        // The turn that is being cancelled must not take it.
        let target = if wake && cancelled {
            Target::NextTurn
        } else {
            target
        };
        state
            .inbox
            .insert(&self.session, target, false, vec![message])?;
        let starts = wake && state.running.is_none();
        if starts {
            self.begin(&mut state);
        } else if let Some(running) = &mut state.running {
            running.wake |= wake && cancelled;
        }
        drop(state);
        self.tell(|companion| companion.inserted(self, target, &copy));
        Ok(Activity(starts.then(|| Arc::clone(self))))
    }

    /// Marks the agent as working. The status is sent while the state is locked, so that the
    /// two never disagree about the order.
    fn begin(&self, state: &mut State) {
        state.running = Some(Running {
            cancel: CancelToken::new(),
            cause: None,
            wake: false,
        });
        self.front.status(self.id(), true);
    }

    /// Marks the agent as resting; true when a message wants another turn. Done under the lock
    /// that found nothing to do, so that a message sent afterwards starts the agent again.
    fn stop(&self, state: &mut State) -> bool {
        let running = state.running.take();
        self.front.status(self.id(), false);
        state.settling += 1;
        running.is_some_and(|running| running.wake)
    }

    /// Stops the turn that runs and returns at once. What waits goes on waiting. `cause` goes
    /// into the log.
    pub fn interrupt(&self, cause: Value) {
        let token = self.lock().running.as_mut().map(|run| run.halt(cause));
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// Why the turn that runs was cancelled; None when it was not.
    fn cause(&self) -> Option<Value> {
        self.lock().running.as_ref()?.cause.clone()
    }

    /// Like [`Agent::interrupt`], and gives up everything that waits.
    pub fn cancel(self: &Arc<Self>, cause: Value) {
        let mut state = self.lock();
        let dropped = state.inbox.clear(&self.session).unwrap_or_default();
        let token = state.running.as_mut().map(|running| {
            running.wake = false;
            running.halt(cause)
        });
        drop(state);
        for message in &dropped {
            self.tell(|companion| companion.discarded(self, message));
        }
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// Returns when the agent rests.
    pub fn when_idle(&self) {
        let mut state = self.lock();
        while state.running.is_some() || state.settling > 0 {
            state = self
                .rested
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Stops the agent for good and returns when it has.
    pub fn close(self: &Arc<Self>) {
        self.lock().closed = true;
        self.cancel(json!({ "kind": "disposed" }));
        self.when_idle();
        self.tell(|companion| companion.closed(self));
    }

    /// The working thread.
    fn work(self: &Arc<Self>) {
        loop {
            let wake = {
                let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
                let wake = loop {
                    if let Next::Rest { wake } = turn::run(self, &mut work) {
                        break wake;
                    }
                };
                work.overflow_retries = 0;
                wake
            };
            if !self.rest(wake) {
                return;
            }
        }
    }

    /// Tells the companions that the agent has stopped. With `wake` it goes on when messages
    /// wait, and this returns true.
    fn rest(self: &Arc<Self>, wake: bool) -> bool {
        // A companion may give it new work right away.
        self.tell(|companion| companion.idle(self));
        let mut state = self.lock();
        state.settling -= 1;
        let again = wake && state.running.is_none() && !state.closed && !state.inbox.is_empty();
        if again {
            self.begin(&mut state);
        }
        drop(state);
        self.rested.notify_all();
        again
    }
}
