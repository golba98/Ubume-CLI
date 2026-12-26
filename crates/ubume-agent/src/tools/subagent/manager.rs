//! Continuable children: agents that work in the background, keep their session and can be
//! sent more. Reference: `dsh-subagent` (`continuation.ts`).
//!
//! A child that is in memory has an [`Activation`]. A thread of its own ends it once the child
//! rests, no message it was sent waits for it and no child of its own is left, and then tells
//! its parent.
//!
//! Locks: the lock of one child id serialises delivering to it, reviving it and deciding that
//! it has ended. It is taken before the manager's lock or an activation's, which are never
//! held together and never while an agent, the runtime or the store is called.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use ubume_core::{CancelToken, Latch};
use ubume_json::{Value, json};

use super::control::{Node, Row, listing};
use super::texts;
use crate::agent::companion::Companion;
use crate::agent::{Activity, Agent, Agents, Route};
use crate::event::{Event, NewEvent, SessionHeader};
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::runtime::Runtime;
use crate::runtime::child::{StopReason, child_depth, child_route, consumed_work, final_output};
use crate::session::{SessionError, SessionStore, StoredSession};
use crate::tool::ToolError;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(code: &'static str, message: impl Into<String>) -> ToolError {
    ToolError::with_info("SubagentError", code, message)
}

fn aborted() -> ToolError {
    ToolError::with_info("AbortError", "ABORTED", "tool call aborted")
}

fn draining() -> ToolError {
    refused(
        "DRAINING",
        "continuable subagents are draining; the operation was not admitted",
    )
}

fn unavailable(child: &str) -> ToolError {
    refused(
        "NOT_RESUMABLE",
        format!("subagent \"{child}\" is unavailable"),
    )
}

fn not_resumable(child: &str) -> ToolError {
    refused(
        "NOT_RESUMABLE",
        format!(
            "subagent \"{child}\" has no supported continuation state and cannot be resumed; \
             choose a different target"
        ),
    )
}

fn parent_gone() -> ToolError {
    refused(
        "PARENT_UNAVAILABLE",
        "direct parent is not live; the message was not delivered",
    )
}

/// What a child's log says it is, as far as bringing it back needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Descriptor {
    pub continuable: bool,
    pub label: Option<String>,
    pub agent_provider: Option<String>,
    pub agent_model: Option<String>,
    pub agent_reasoning_effort: Option<String>,
    /// It restricts its tools or changes its persona, which this runtime cannot do.
    pub composed: bool,
}

/// The first `subagent/descriptor` among `events` (`foldSubagentDescriptor`). None without one
/// of a version this runtime knows.
pub fn descriptor(events: &[Event]) -> Result<Option<Descriptor>, String> {
    let found = events
        .iter()
        .find(|event| event.kind == "subagent/descriptor");
    let Some(event) = found else {
        return Ok(None);
    };
    let bad = |what: &str| Err(format!("persisted subagent descriptor {what}"));
    let Some(data) = event.data.as_object() else {
        return bad("payload must be an object");
    };
    let Some(version) = data.get("version").and_then(Value::as_f64) else {
        return bad("version must be a number");
    };
    if version != 3.0 {
        return Ok(None);
    }
    let continuable = match data.get("mode").and_then(Value::as_str) {
        Some("one-shot") => false,
        Some("continuable") => true,
        _ => return bad("mode must be \"one-shot\" or \"continuable\""),
    };
    let mut known = vec!["version", "mode", "provider", "label"];
    if continuable {
        known.extend([
            "agentProvider",
            "agentModel",
            "agentReasoningEffort",
            "persona",
            "toolFilter",
        ]);
    }
    if let Some(key) = data.keys().find(|key| !known.contains(&key.as_str())) {
        return bad(&format!("payload has unknown field \"{key}\""));
    }
    if !data.get("provider").is_some_and(Value::is_string) {
        return bad("provider must be a string");
    }
    let optional = |key: &str| match data.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!(
            "persisted subagent descriptor {key} must be a string"
        )),
    };
    if !continuable {
        return Ok(Some(Descriptor {
            label: optional("label")?,
            ..Descriptor::default()
        }));
    }
    let Some(label) = data.get("label").and_then(Value::as_str) else {
        return bad("label must be a string");
    };
    Ok(Some(Descriptor {
        continuable,
        label: Some(label.to_string()),
        agent_provider: optional("agentProvider")?,
        agent_model: optional("agentModel")?,
        agent_reasoning_effort: optional("agentReasoningEffort")?,
        composed: optional("persona")?.is_some() || data.contains_key("toolFilter"),
    }))
}

/// One child while it is in memory.
struct Activation {
    agent: Arc<Agent>,
    parent: String,
    /// The child itself and everyone above it when it was brought into memory. They, and only
    /// they of the agents there are, may stop it.
    lineage: Vec<Weak<Agent>>,
    /// How many entries its log had when this began.
    boundary: usize,
    live: Mutex<Live>,
    /// Rung with every change of `live`.
    changed: Condvar,
    /// Set when the activation is over.
    done: Latch,
}

#[derive(Default)]
struct Live {
    /// Messages sent to it that no step has taken yet.
    accepted: HashSet<String>,
    /// Its own children in memory.
    owned: HashSet<String>,
    /// Its starter was told its id, so its parent is told how it ends.
    announced: bool,
    disposing: bool,
    changes: u64,
}

impl Activation {
    fn change<T>(&self, change: impl FnOnce(&mut Live) -> T) -> T {
        let mut live = lock(&self.live);
        let result = change(&mut live);
        live.changes += 1;
        drop(live);
        self.changed.notify_all();
        result
    }

    /// Sends a message to the child of this activation and counts it until a step takes it.
    fn admit(
        &self,
        id: &str,
        send: impl FnOnce() -> Result<Activity, SessionError>,
    ) -> Result<Activity, SessionError> {
        self.change(|live| live.accepted.insert(id.to_string()));
        let sent = send();
        self.change(|live| {
            if sent.is_err() {
                live.accepted.remove(id);
            }
        });
        sent
    }

    fn taken(&self, id: &str) {
        self.change(|live| live.accepted.remove(id));
    }
}

/// Tells the activation when its child takes or gives up a message.
struct Watch(Arc<OnceLock<Weak<Activation>>>);

impl Watch {
    fn taken(&self, message: &Message) {
        if let Some(activation) = self.0.get().and_then(Weak::upgrade) {
            activation.taken(&message.id);
        }
    }
}

impl Companion for Watch {
    fn claimed(&self, _agent: &Arc<Agent>, message: &Message) {
        self.taken(message);
    }

    fn discarded(&self, _agent: &Arc<Agent>, message: &Message) {
        self.taken(message);
    }
}

#[derive(Default)]
struct State {
    activations: HashMap<String, Arc<Activation>>,
    locks: HashMap<String, Arc<Mutex<()>>>,
    /// Children being brought into memory.
    making: usize,
    draining: bool,
}

/// Where a child comes from.
enum Origin {
    New { depth: u64, seed: Vec<Event> },
    Stored(StoredSession),
}

/// Counts a child that is being made, for as long as it lives.
struct Making<'a>(&'a Manager);

impl Drop for Making<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).making -= 1;
        self.0.made.notify_all();
    }
}

/// How a message reaches a child: as a turn of its own, or with its next step.
#[derive(Clone, Copy, PartialEq)]
enum Delivery {
    Queue,
    Steer,
}

/// The continuable children of this process.
pub struct Manager {
    runtime: Weak<Runtime>,
    pub(super) agents: Arc<Agents>,
    state: Mutex<State>,
    made: Condvar,
}

impl Manager {
    pub fn new(runtime: Weak<Runtime>, agents: Arc<Agents>) -> Arc<Manager> {
        Arc::new(Manager {
            runtime,
            agents,
            state: Mutex::default(),
            made: Condvar::new(),
        })
    }

    fn runtime(&self) -> Result<Arc<Runtime>, ToolError> {
        self.runtime.upgrade().ok_or_else(draining)
    }

    fn activation(&self, id: &str) -> Option<Arc<Activation>> {
        lock(&self.state).activations.get(id).cloned()
    }

    /// Runs `work` while nothing else is done with the child `id`. The id may be one the
    /// model made up, so what nobody waits for is not kept (`ChildLock`).
    fn with_child<T>(&self, id: &str, work: impl FnOnce() -> T) -> T {
        let child = Arc::clone(lock(&self.state).locks.entry(id.to_string()).or_default());
        let held = lock(&child);
        let done = work();
        drop(held);
        let mut state = lock(&self.state);
        // Ours and the map's: others are only made under the lock held here.
        if Arc::strong_count(&child) == 2 {
            state.locks.remove(id);
        }
        done
    }

    /// Whether this exact agent is the one that is known by its id.
    fn is_live(&self, agent: &Arc<Agent>) -> bool {
        let known = self.agents.get(agent.id());
        known.is_some_and(|known| Arc::ptr_eq(&known, agent))
    }

    fn assert_admitting(&self) -> Result<(), ToolError> {
        if lock(&self.state).draining {
            Err(draining())
        } else {
            Ok(())
        }
    }

    /// Starts a child on its task and returns its id as soon as the task is accepted.
    pub fn start(
        self: &Arc<Self>,
        parent: &Arc<Agent>,
        label: &str,
        mut prompt: Vec<ContentBlock>,
        max_depth: Option<u64>,
        cancel: &CancelToken,
    ) -> Result<String, ToolError> {
        self.assert_admitting()?;
        let depth = child_depth(parent, max_depth)?;
        let route = child_route(parent, None, None);
        let mut data = json!({
            "version": 3,
            "mode": "continuable",
            "provider": "spawn",
            "label": label,
            "agentProvider": route.provider,
            "agentModel": route.model,
        });
        if let Some(effort) = &route.reasoning_effort {
            data["agentReasoningEffort"] = effort.as_str().into();
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.with_child(&id, || {
            if cancel.is_cancelled() {
                return Err(aborted());
            }
            let entry = NewEvent::new("subagent/descriptor", data);
            let seed = vec![Event {
                kind: entry.kind.to_string(),
                seq: 0,
                time: self.runtime()?.clock().now_ms(),
                data: entry.data,
                source_event_seqs: None,
                surface_op: None,
                ignorable: false,
            }];
            let origin = Origin::New { depth, seed };
            let activation = self.materialize(parent, &id, route, origin, cancel)?;
            if activation.agent.tools().get("send_message").is_some() {
                prompt.push(ContentBlock::text(texts::parent_prompt(parent.id())));
            }
            self.submit_new(&activation, parent, prompt, Delivery::Queue, cancel)?;
            Ok::<_, ToolError>(())
        })?;
        Ok(id)
    }

    /// Delivers what `sender` says to its direct parent or a direct child of its own.
    pub fn send_message(
        self: &Arc<Self>,
        sender: &Arc<Agent>,
        target: &str,
        content: Vec<ContentBlock>,
        cancel: &CancelToken,
    ) -> Result<(), ToolError> {
        if !self.is_live(sender) {
            return Err(refused(
                "UNAUTHORIZED",
                "message delivery requires the exact live sender agent",
            ));
        }
        self.assert_admitting()?;
        let own = self.activation(sender.id());
        if let Some(own) = own.filter(|own| Arc::ptr_eq(&own.agent, sender) && own.parent == target)
        {
            if cancel.is_cancelled() {
                return Err(aborted());
            }
            return self.send_to_parent(&own, content);
        }
        let above = sender
            .session()
            .with_log(|log| log.header().parent_session.clone());
        if above.as_deref() == Some(target) {
            return Err(refused(
                "UNAUTHORIZED",
                format!(
                    "agent \"{}\" is not a resident continuable child and cannot send to parent \
                     \"{target}\"",
                    sender.id()
                ),
            ));
        }
        self.deliver_to_child(sender, target, content, cancel)
    }

    fn send_to_parent(
        &self,
        own: &Activation,
        content: Vec<ContentBlock>,
    ) -> Result<(), ToolError> {
        let sender = own.agent.id();
        if lock(&own.live).disposing {
            return Err(refused(
                "ACTIVATION_CLOSING",
                format!(
                    "subagent \"{sender}\" activation is being disposed; the message was not \
                     delivered"
                ),
            ));
        }
        let parent = self.agents.get(&own.parent).ok_or_else(parent_gone)?;
        let message = texts::agent_message(sender, content);
        let id = message.id.clone();
        let sent = self.send_waking(&parent, &id, || parent.steer(message));
        sent.map(Activity::start).map_err(|_| parent_gone())
    }

    /// A send that wakes `parent`, counted when it is a continuable child itself.
    fn send_waking(
        &self,
        parent: &Arc<Agent>,
        id: &str,
        send: impl FnOnce() -> Result<Activity, SessionError>,
    ) -> Result<Activity, SessionError> {
        let own = self.activation(parent.id());
        match own.filter(|own| Arc::ptr_eq(&own.agent, parent)) {
            Some(own) => own.admit(id, send),
            None => send(),
        }
    }

    fn deliver_to_child(
        self: &Arc<Self>,
        parent: &Arc<Agent>,
        id: &str,
        content: Vec<ContentBlock>,
        cancel: &CancelToken,
    ) -> Result<(), ToolError> {
        self.assert_admitting()?;
        loop {
            // Delivered, or the activation that is ending and has to be waited for.
            let ending = self.with_child(id, || match self.activation(id) {
                None => self
                    .cold_resume(parent, id, content.clone(), cancel)
                    .map(|()| None),
                Some(activation) if lock(&activation.live).disposing => Ok(Some(activation)),
                Some(activation) => {
                    if cancel.is_cancelled() {
                        return Err(aborted());
                    }
                    self.assert_admitting()?;
                    let header = activation
                        .agent
                        .session()
                        .with_log(|log| log.header().parent_session.clone());
                    self.authorize(parent, id, header.as_deref())?;
                    let sent = self.submit(&activation, parent, content.clone(), Delivery::Steer);
                    sent.map(|()| None)
                }
            })?;
            let Some(ending) = ending else { return Ok(()) };
            // It is ending: when it has, it is brought back.
            ending.done.wait();
            self.assert_admitting()?;
            if cancel.is_cancelled() {
                return Err(aborted());
            }
        }
    }

    /// Only a child's own parent, and only the agent that is that parent now, may speak to it.
    fn authorize(
        &self,
        parent: &Arc<Agent>,
        child: &str,
        parent_session: Option<&str>,
    ) -> Result<(), ToolError> {
        if !self.is_live(parent) {
            return Err(refused(
                "UNAUTHORIZED",
                format!("subagent \"{child}\" delivery requires the exact live parent agent"),
            ));
        }
        if parent_session != Some(parent.id()) {
            return Err(refused(
                "UNAUTHORIZED",
                format!("subagent \"{child}\" belongs to another parent session"),
            ));
        }
        Ok(())
    }

    /// Brings a child back from its log and gives it the message. The child's lock is held.
    fn cold_resume(
        self: &Arc<Self>,
        parent: &Arc<Agent>,
        id: &str,
        content: Vec<ContentBlock>,
        cancel: &CancelToken,
    ) -> Result<(), ToolError> {
        // A session that is in use is judged from memory: reading its file could repair it
        // under the agent that writes it. It is no continuable child, which would have an
        // activation.
        if let Some(live) = self.agents.get(id) {
            let header = live
                .session()
                .with_log(|log| log.header().parent_session.clone());
            self.authorize(parent, id, header.as_deref())?;
            return Err(not_resumable(id));
        }
        let runtime = self.runtime()?;
        let stored = runtime.store().load(id).map_err(|_| unavailable(id))?;
        self.assert_admitting()?;
        self.authorize(parent, id, stored.header.parent_session.as_deref())?;
        let inherited = stored.header.seed_length.unwrap_or(0) as usize;
        let own = stored.events.get(inherited..).unwrap_or_default();
        let found = descriptor(own)?.filter(|found| found.continuable && !found.composed);
        let Some(found) = found else {
            return Err(not_resumable(id));
        };
        let provider = found.agent_provider.as_deref();
        let mut route = child_route(parent, provider, found.agent_model.as_deref());
        route.reasoning_effort = found.agent_reasoning_effort;
        let origin = Origin::Stored(stored);
        let activation = self
            .materialize(parent, id, route, origin, cancel)
            .map_err(|error| match error.info {
                None => unavailable(id),
                _ => error,
            })?;
        self.submit_new(&activation, parent, content, Delivery::Steer, cancel)?;
        Ok(())
    }

    /// Makes or revives a child and starts watching it. The child's lock is held.
    fn materialize(
        self: &Arc<Self>,
        parent: &Arc<Agent>,
        id: &str,
        route: Route,
        origin: Origin,
        cancel: &CancelToken,
    ) -> Result<Arc<Activation>, ToolError> {
        let _making = {
            let mut state = lock(&self.state);
            if state.draining {
                return Err(draining());
            }
            state.making += 1;
            Making(self)
        };
        if cancel.is_cancelled() {
            return Err(aborted());
        }
        let runtime = self.runtime()?;
        let mut lineage = vec![];
        let mut above = Some(Arc::clone(parent));
        let mut seen = HashSet::new();
        while let Some(agent) = above.filter(|agent| seen.insert(agent.id().to_string())) {
            lineage.push(Arc::downgrade(&agent));
            let next = agent
                .session()
                .with_log(|log| log.header().parent_session.clone());
            above = next.and_then(|id| self.agents.get(&id));
        }
        let slot = Arc::default();
        let mut blueprint = runtime.child_blueprint(route);
        let details = parent.tools().logs_details();
        blueprint.tools = blueprint.tools.with_details(details);
        blueprint
            .companions
            .push(Arc::new(Watch(Arc::clone(&slot))));
        let agent = match origin {
            Origin::New { depth, seed } => {
                runtime.create_child(parent, id.to_string(), depth, Some(seed), None, blueprint)
            }
            Origin::Stored(stored) => runtime.resume_child(parent, stored, blueprint),
        }?;
        lineage.push(Arc::downgrade(&agent));
        let activation = Arc::new(Activation {
            boundary: agent.session().with_log(|log| log.events().len()),
            agent,
            parent: parent.id().to_string(),
            lineage,
            live: Mutex::default(),
            changed: Condvar::new(),
            done: Latch::new(),
        });
        let _ = slot.set(Arc::downgrade(&activation));
        lock(&self.state)
            .activations
            .insert(id.to_string(), Arc::clone(&activation));
        let admitted = if cancel.is_cancelled() {
            Err(aborted())
        } else {
            self.assert_admitting()
                .and_then(|()| self.acquire_ownership(parent, id))
                .and_then(|()| self.watch(&activation))
        };
        if let Err(error) = admitted {
            self.roll_back(&runtime, &activation);
            return Err(error);
        }
        Ok(activation)
    }

    /// Takes back a child whose start nobody has been told of.
    fn roll_back(&self, runtime: &Runtime, activation: &Activation) {
        activation.change(|live| live.disposing = true);
        let id = activation.agent.id();
        runtime.dispose(&activation.agent);
        lock(&self.state).activations.remove(id);
        self.release_ownership(id);
        runtime.child_ended(&activation.parent, id, StopReason::Error);
        activation.done.set();
    }

    /// Keeps a parent that is a continuable child itself from ending before this child.
    fn acquire_ownership(&self, parent: &Agent, child: &str) -> Result<(), ToolError> {
        let Some(own) = self.activation(parent.id()) else {
            return Ok(());
        };
        let owned = own.change(|live| {
            let open = !live.disposing;
            if open {
                live.owned.insert(child.to_string());
            }
            open
        });
        if owned {
            Ok(())
        } else {
            Err(refused(
                "ACTIVATION_CLOSING",
                format!(
                    "subagent parent \"{}\" is being disposed; the child was not established",
                    parent.id()
                ),
            ))
        }
    }

    fn release_ownership(&self, child: &str) {
        let all: Vec<_> = lock(&self.state).activations.values().cloned().collect();
        for activation in all {
            if lock(&activation.live).owned.contains(child) {
                activation.change(|live| live.owned.remove(child));
            }
        }
    }

    /// The first message of a child that has just been brought into memory, which is taken back
    /// when the message is not accepted. The child's lock is held.
    fn submit_new(
        &self,
        activation: &Activation,
        parent: &Arc<Agent>,
        content: Vec<ContentBlock>,
        delivery: Delivery,
        cancel: &CancelToken,
    ) -> Result<(), ToolError> {
        let submitted = if cancel.is_cancelled() {
            Err(aborted())
        } else {
            self.assert_admitting()
                .and_then(|()| self.submit(activation, parent, content, delivery))
        };
        if submitted.is_err() {
            self.dispose(activation);
        }
        submitted
    }

    fn submit(
        &self,
        activation: &Activation,
        parent: &Arc<Agent>,
        content: Vec<ContentBlock>,
        delivery: Delivery,
    ) -> Result<(), ToolError> {
        let child = &activation.agent;
        // Only the program's end can have begun to dispose of it since the caller looked.
        if lock(&activation.live).disposing {
            let id = child.id();
            return Err(refused(
                "ACTIVATION_CLOSING",
                format!(
                    "subagent \"{id}\" activation is being disposed; the message was not accepted"
                ),
            ));
        }
        self.acquire_ownership(parent, child.id())?;
        let message = match delivery {
            Delivery::Queue => Message::new(Role::User, content, MessageSource::User),
            Delivery::Steer => texts::agent_message(parent.id(), content),
        };
        let id = message.id.clone();
        let sent = activation.admit(&id, || match delivery {
            Delivery::Queue => child.followup(message),
            Delivery::Steer => child.steer(message),
        });
        let activity = sent.map_err(|error| ToolError::new(error.to_string()))?;
        activation.change(|live| live.announced = true);
        activity.start();
        Ok(())
    }

    /// Stops the turn of a child below `caller`. What waits for it goes on waiting. A child
    /// that is not there is left alone.
    pub fn interrupt(&self, caller: &Arc<Agent>, target: &str) -> Result<(), ToolError> {
        if !self.is_live(caller) {
            return Err(refused(
                "UNAUTHORIZED",
                format!("interrupting \"{target}\" requires the exact live ancestor agent"),
            ));
        }
        if caller.id() == target {
            return Err(refused(
                "UNAUTHORIZED",
                format!("agent \"{}\" cannot interrupt itself", caller.id()),
            ));
        }
        let Some(activation) = self.activation(target) else {
            return Ok(());
        };
        let mut lineage = activation.lineage.iter();
        if !lineage.any(|above| std::ptr::eq(above.as_ptr(), Arc::as_ptr(caller))) {
            return Err(refused(
                "UNAUTHORIZED",
                format!(
                    "subagent \"{target}\" is not a live descendant of agent \"{}\"",
                    caller.id()
                ),
            ));
        }
        if !lock(&activation.live).disposing {
            activation.agent.interrupt(json!({ "kind": "parent" }));
        }
        Ok(())
    }

    /// Starts the thread that ends the activation when the child has settled.
    fn watch(self: &Arc<Self>, activation: &Arc<Activation>) -> Result<(), ToolError> {
        let (manager, activation) = (Arc::clone(self), Arc::clone(activation));
        let thread = std::thread::Builder::new().name("subagent".into());
        let spawned = thread.spawn(move || manager.watch_settlement(&activation));
        spawned
            .map(drop)
            .map_err(|error| ToolError::new(error.to_string()))
    }

    fn watch_settlement(&self, activation: &Activation) {
        loop {
            let seen = {
                let live = lock(&activation.live);
                if live.disposing {
                    return;
                }
                live.changes
            };
            activation.agent.when_idle();
            if self.with_child(activation.agent.id(), || self.settle(activation)) {
                self.finish(activation);
                return;
            }
            // Nothing but a change can end what still keeps it.
            let mut live = lock(&activation.live);
            while !live.disposing
                && live.changes == seen
                && !(live.accepted.is_empty() && live.owned.is_empty())
            {
                live = activation
                    .changed
                    .wait(live)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// Claims the end of an activation whose child has settled.
    fn settle(&self, activation: &Activation) -> bool {
        let before = lock(&activation.live).changes;
        let running = activation.agent.is_running();
        let mut live = lock(&activation.live);
        let settled = !running
            && !live.disposing
            && live.changes == before
            && live.accepted.is_empty()
            && live.owned.is_empty();
        live.disposing |= settled;
        settled
    }

    /// Ends an activation and returns when it is over, whoever ends it.
    fn dispose(&self, activation: &Activation) {
        if activation.change(|live| std::mem::replace(&mut live.disposing, true)) {
            activation.done.wait();
        } else {
            self.finish(activation);
        }
    }

    /// Stops the child, its children first, and tells its parent.
    fn finish(&self, activation: &Activation) {
        let agent = &activation.agent;
        let id = agent.id();
        agent.cancel(json!({ "kind": "parent" }));
        let owned: Vec<_> = lock(&activation.live).owned.iter().cloned().collect();
        let children: Vec<_> = owned.iter().filter_map(|id| self.activation(id)).collect();
        self.dispose_all(&children);
        agent.when_idle();
        if let Err(error) = agent.session().flush() {
            eprintln!("The session {id} was not saved: {error}.");
        }
        let (stop, output) = agent.session().with_log(|log| {
            let own = log.events().get(activation.boundary..).unwrap_or_default();
            (epoch_stop(own), final_output(own))
        });
        let runtime = self.runtime.upgrade();
        if let Some(runtime) = &runtime {
            runtime.dispose(agent);
        }
        // In the reference the rest is one step. Here the activation stays known until it is
        // through, so that a message for the child waits, as `drain` does: a child brought
        // back in between would lose its parent's ownership and Ubume's knowledge of it to the
        // end of this one. Nothing here waits for `done` on this thread: what the notice wakes
        // runs on threads of its own, and neither companions nor Ubume are waited on by them.
        let woken = self.notify(activation, stop, output);
        self.release_ownership(id);
        if let Some(runtime) = &runtime {
            runtime.child_ended(&activation.parent, id, stop);
        }
        // Ubume hears that the child is over before it hears what the parent makes of it.
        drop(woken);
        lock(&self.state).activations.remove(id);
        activation.done.set();
    }

    fn dispose_all(&self, activations: &[Arc<Activation>]) {
        std::thread::scope(|scope| {
            for activation in activations {
                scope.spawn(move || self.dispose(activation));
            }
        });
    }

    /// The notice to the parent, and the work it wakes the parent for unless the program is
    /// ending.
    fn notify(
        &self,
        activation: &Activation,
        stop: StopReason,
        output: Option<Vec<ContentBlock>>,
    ) -> Option<Activity> {
        if !lock(&activation.live).announced {
            return None;
        }
        let parent = self.agents.get(&activation.parent)?;
        let child = activation.agent.id();
        let message = texts::settlement_notice(child, stop, output);
        let id = message.id.clone();
        let sent = if lock(&self.state).draining {
            parent.inject(message).map(|()| None)
        } else {
            let sent = self.send_waking(&parent, &id, || {
                if parent.is_running() {
                    parent.steer(message)
                } else {
                    parent.followup(message)
                }
            });
            sent.map(Some)
        };
        sent.unwrap_or_else(|error| {
            eprintln!(
                "subagent \"{child}\" settlement notice was not delivered to its parent: {error}"
            );
            None
        })
    }

    /// Takes no more work and ends every child, the deepest first.
    pub fn drain(&self) {
        let roots: Vec<_> = {
            let mut state = lock(&self.state);
            state.draining = true;
            while state.making > 0 {
                state = self
                    .made
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            state.activations.values().cloned().collect()
        };
        let owned: HashSet<String> = roots
            .iter()
            .flat_map(|activation| lock(&activation.live).owned.clone())
            .collect();
        let roots: Vec<_> = roots
            .into_iter()
            .filter(|activation| !owned.contains(activation.agent.id()))
            .collect();
        self.dispose_all(&roots);
    }

    /// The children of `root`, or everyone below it, as `list_agents` says it: the saved
    /// sessions and those in memory, which win (`listChildren` and `listDescendants`).
    pub(super) fn list(&self, root: &str, descendants: bool) -> Result<String, ToolError> {
        // Whatever is in memory and may not be saved yet: the continuable children and
        // everything between them and the person's session.
        let mut live: HashMap<String, SessionHeader> = HashMap::new();
        let resident: Vec<_> = lock(&self.state).activations.values().cloned().collect();
        for activation in resident {
            let mut next = Some(Arc::clone(&activation.agent));
            while let Some(agent) = next {
                let header = agent.session().with_log(|log| log.header().clone());
                next = header
                    .parent_session
                    .as_deref()
                    .and_then(|id| self.agents.get(id));
                if live.insert(header.id.clone(), header).is_some() {
                    break;
                }
            }
        }
        // `saved` calls back under the store's lock. An agent looked up there may be disposed
        // at that moment and the reference here the last one; letting go of it would wait for
        // the session's writer, which may be waiting for that lock. So each is kept until the
        // listing is done.
        let kept = RefCell::new(Vec::new());
        let agent = |id: &str| {
            let agent = self.agents.get(id)?;
            kept.borrow_mut().push(Arc::clone(&agent));
            Some(agent)
        };
        // Every session by the newest header there is of it.
        let corpus = |saved: &[SessionHeader]| {
            let mut corpus = live.clone();
            for header in saved {
                let known = agent(&header.id);
                let header = known.map_or_else(
                    || header.clone(),
                    |agent| agent.session().with_log(|log| log.header().clone()),
                );
                corpus.entry(header.id.clone()).or_insert(header);
            }
            corpus
        };
        let listed = |headers: &HashMap<String, SessionHeader>| {
            let children = below(headers, root, descendants);
            let subagent = |id: &String| headers[id].origin.as_deref() == Some("subagent");
            children.into_iter().filter(subagent).collect::<Vec<_>>()
        };
        let runtime = self.runtime()?;
        let saved = runtime.store().saved(&|saved| {
            let mut cold = listed(&corpus(saved));
            cold.retain(|id| agent(id).is_none());
            cold
        });
        let saved = saved.map_err(|error| {
            ToolError::with_info(
                "SessionQueryError",
                "SESSION_QUERY_PERSISTENCE_FAILED",
                format!("session persistence listing failed: {error}"),
            )
        })?;
        let headers = corpus(&saved.headers);
        let mut rows: HashMap<String, Row> = listed(&headers)
            .into_iter()
            .map(|id| {
                let row = match (self.agents.get(&id), saved.read.get(&id)) {
                    (Some(agent), _) => agent.session().with_log(|log| {
                        let inherited = log.header().seed_length.unwrap_or(0);
                        identity(log.events(), inherited).unwrap_or(Row::Hidden)
                    }),
                    (None, Some(Ok(stored))) => {
                        let inherited = stored.header.seed_length.unwrap_or(0);
                        let found = identity(&stored.events, inherited);
                        found.unwrap_or(Row::Diagnostic("corrupt"))
                    }
                    (None, Some(Err(error))) => Row::Diagnostic(unreadable(error)),
                    // It has left memory since the look at the disk.
                    (None, None) => Row::Diagnostic("unavailable"),
                };
                (id, row)
            })
            .collect();
        let nodes: Vec<_> = headers
            .into_values()
            .filter_map(|header| {
                let row = rows.remove(&header.id).unwrap_or(Row::Hidden);
                Some(Node {
                    parent: header.parent_session?,
                    created_at: header.created_at,
                    id: header.id,
                    row,
                })
            })
            .collect();
        Ok(listing(&nodes, root, descendants, |id| self.status(id)))
    }

    /// `running`, `idle` or `ready`, for a child that is only on disk.
    pub(super) fn status(&self, id: &str) -> &'static str {
        match self.agents.get(id) {
            None => "ready",
            Some(agent) if agent.is_running() => "running",
            Some(_) => "idle",
        }
    }
}

/// The sessions whose parent is `root`, or all that are below it.
fn below(headers: &HashMap<String, SessionHeader>, root: &str, all: bool) -> Vec<String> {
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for header in headers.values() {
        if let Some(parent) = &header.parent_session {
            children.entry(parent).or_default().push(&header.id);
        }
    }
    let mut found = Vec::new();
    let mut seen = HashSet::from([root]);
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        for child in children.get(id).into_iter().flatten() {
            if seen.insert(child) {
                found.push(child.to_string());
                if all {
                    stack.push(child);
                }
            }
        }
    }
    found
}

/// What a child's log says to list it as; None when it does not say. The last descriptor
/// counts, and only one of the child's own: a fork's log holds its parent's (`subagent`
/// projection).
fn identity(events: &[Event], inherited: u64) -> Option<Row> {
    let last = events
        .iter()
        .rfind(|event| event.kind == "subagent/descriptor")?;
    if last.seq < inherited {
        return None;
    }
    let found = descriptor(std::slice::from_ref(last)).ok()??;
    Some(match found.label {
        Some(label) if found.continuable => Row::Child(label),
        _ => Row::Hidden,
    })
}

/// Why a saved child cannot be read, as the reference tells them apart: a log that fails its
/// checks, or one that cannot be read at all.
fn unreadable(error: &SessionError) -> &'static str {
    match error {
        SessionError::Failed(message) if message.starts_with("stored session ") => "corrupt",
        _ => "unavailable",
    }
}

/// Why the work since a child was brought into memory ended (`epochStopReason`).
fn epoch_stop(events: &[Event]) -> StopReason {
    let work = consumed_work(events);
    match work.end.as_deref() {
        Some("max-tokens") => StopReason::MaxTokens,
        Some("aborted" | "interrupted") => StopReason::Aborted,
        Some("error") => StopReason::Error,
        Some("blocked") => StopReason::Refusal,
        None | Some("completed") if work.dropped_unrun => StopReason::Aborted,
        None | Some("completed") => StopReason::Completed,
        Some(_) => StopReason::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_childs_lock_is_kept_only_while_it_is_used() {
        let manager = Manager::new(Weak::new(), Arc::default());
        let kept = || lock(&manager.state).locks.len();
        manager.with_child("made up", || assert_eq!(kept(), 1));
        assert_eq!(kept(), 0);
        // One that another waits for stays for it.
        std::thread::scope(|scope| {
            let waiting = manager.with_child("shared", || {
                let waiting = scope.spawn(|| manager.with_child("shared", kept));
                let start = std::time::Instant::now();
                while Arc::strong_count(&lock(&manager.state).locks["shared"]) < 2 {
                    assert!(start.elapsed().as_secs() < 20);
                    std::thread::yield_now();
                }
                waiting
            });
            assert_eq!(waiting.join().unwrap(), 1);
        });
        assert_eq!(kept(), 0);
    }
}
