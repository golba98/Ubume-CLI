//! Agents that another agent starts. References: `dsh-subagent` (`child-agent.ts`,
//! `lifecycle.ts`) and `dsh-subagent-in-process-driver`.
//!
//! A child works in its parent's folder and gets at most its parent's permissions: the same
//! sandbox mode, and nobody it could ask for more.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use ubume_core::CancelToken;
use ubume_core::cancel::CallbackId;
use ubume_json::{Object, Value, json};

use super::structured::Structured;
use super::{Blueprint, Runtime};
use crate::agent::companion::{Companion, NextStep};
use crate::agent::{Agent, Route};
use crate::config::ApprovalPolicy;
use crate::context::prompt::{Section, order};
use crate::event::{Event, NewEvent, SESSION_FORMAT_VERSION, SessionHeader};
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::session::{LiveSession, SessionStore, StoredSession};

const DELEGATION_CONTEXT: &str = "You are a delegated subagent: your permission scope was fixed \
    when you were started and cannot be widened from inside this session — operations that \
    require approval are rejected automatically. When the task needs access beyond that scope, \
    do not retry the denied operation; state the limitation in your reply so the delegating \
    agent can handle it.";

ubume_core::string_enum! {
    /// What a child knows when it starts.
    pub enum ChildKind {
        /// Only its task.
        Spawn = "spawn",
        /// Its parent's conversation up to the last finished turn, too.
        Fork = "fork",
    }
}

ubume_core::string_enum! {
    /// Why a child stopped.
    pub enum StopReason {
        Completed = "completed",
        MaxTokens = "max-tokens",
        Aborted = "aborted",
        Refusal = "refusal",
        Error = "error",
    }
}

/// A child with one task.
pub struct ChildRequest {
    pub kind: ChildKind,
    /// What it is called where children are listed.
    pub label: Option<String>,
    pub prompt: Vec<ContentBlock>,
    /// Another provider or model than the parent's.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// How deep children may be nested; None for any depth.
    pub max_depth: Option<u64>,
    /// The JSON Schema of the result, for a child that must report one. The caller has checked
    /// that it is a schema this runtime understands.
    pub schema: Option<Object>,
    /// Stops the child.
    pub cancel: CancelToken,
}

/// What a child left behind.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildResult {
    pub output: Vec<ContentBlock>,
    /// What it reported, when it was asked for something in particular.
    pub structured: Option<Value>,
    pub stop: StopReason,
}

/// The turn that did the work among `events`, and whether messages were given up after it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConsumedWork {
    /// The `kind` of the reason that turn ended with.
    pub end: Option<String>,
    pub dropped_unrun: bool,
}

/// Reference: `dsh-agent` `foldConsumedWork`.
pub fn consumed_work(events: &[Event]) -> ConsumedWork {
    let mut work = ConsumedWork::default();
    let (mut stepped, mut claimed) = (HashSet::new(), HashSet::new());
    let mut open = None;
    for event in events {
        let turn = event.data["turn"].as_u64();
        match event.kind.as_str() {
            "turn/start" => open = turn,
            "step/start" => {
                stepped.insert(turn);
            }
            "agent/inbox/spliced" if event.data.get("removedCount").is_some() => {
                if event.data["outcome"] == "canceled" {
                    let inserted = event.data["inserted"].as_array();
                    work.dropped_unrun |= inserted.is_none_or(Vec::is_empty);
                } else if open.is_some() {
                    claimed.insert(open);
                }
            }
            "turn/end" => {
                open = None;
                let reason = event.data["reason"]["kind"].as_str().unwrap_or_default();
                // A turn that took a message but never got to a step counts unless it says
                // that all went well.
                if stepped.remove(&turn) || (claimed.remove(&turn) && reason != "completed") {
                    work.end = Some(reason.to_string());
                    work.dropped_unrun = false;
                }
            }
            _ => {}
        }
    }
    work
}

/// The last answer with content among `events`; without one, the text that had arrived.
pub fn final_output(events: &[Event]) -> Option<Vec<ContentBlock>> {
    let mut answers = events
        .iter()
        .rev()
        .filter(|event| event.kind == "assistant/message");
    let content = answers.find_map(|event| {
        let content = &event.data["message"]["content"];
        let filled = content.as_array().is_some_and(|blocks| !blocks.is_empty());
        filled.then(|| Message::from_value(&event.data["message"]).ok())?
    });
    if let Some(message) = content {
        return Some(message.content);
    }
    let chunks = events
        .iter()
        .filter(|event| event.kind == "assistant/chunk")
        .map(|event| &event.data["chunk"]);
    let text: String = chunks
        .filter(|chunk| chunk["type"] == "text-delta")
        .filter_map(|chunk| chunk["text"].as_str())
        .collect();
    (!text.is_empty()).then(|| vec![ContentBlock::text(text)])
}

/// How deep `parent`'s children are nested. Fails beyond `max`.
pub fn child_depth(parent: &Agent, max: Option<u64>) -> Result<u64, String> {
    let header = |log: &crate::session::SessionLog| log.header().delegation_depth;
    let depth = parent.session().with_log(header).unwrap_or(0) + 1;
    match max {
        Some(max) if depth > max => Err(format!("subagent depth {depth} exceeds maxDepth {max}")),
        _ => Ok(depth),
    }
}

/// The parent's entries up to the end of its last finished turn.
pub fn finished_turns(parent: &Agent) -> Vec<Event> {
    parent.session().with_log(|log| {
        let events = log.events();
        let last = events.iter().rposition(|event| event.kind == "turn/end");
        last.map_or_else(Vec::new, |last| events[..=last].to_vec())
    })
}

/// The route of a child: its parent's, unless another provider or model is asked for. The
/// parent's reasoning effort only goes with the parent's model.
pub fn child_route(parent: &Agent, provider: Option<&str>, model: Option<&str>) -> Route {
    let own = parent.route();
    let provider = provider.unwrap_or(&own.provider);
    let model = model.unwrap_or(&own.model);
    let same = provider == own.provider && model == own.model;
    Route {
        provider: provider.to_string(),
        model: model.to_string(),
        reasoning_effort: own.reasoning_effort.clone().filter(|_| same),
        ..own.clone()
    }
}

/// Logs what kind of child it is, once its first step is certain to start.
struct Descriptor(Mutex<Option<Value>>);

impl Companion for Descriptor {
    fn prepares(
        &self,
        agent: &Arc<Agent>,
        _claimed: &[Message],
        _step: &mut NextStep,
        _cancel: &CancelToken,
    ) -> bool {
        let descriptor = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        let entry = descriptor.map(|data| NewEvent::new("subagent/descriptor", data));
        entry.is_none_or(|entry| agent.session().append(entry).is_ok())
    }
}

impl Runtime {
    /// What a child is made of. Nobody answers its questions, and it is told so.
    pub fn child_blueprint(&self, route: Route) -> Blueprint {
        let mut blueprint = self.blueprint(route);
        blueprint.approvals = ApprovalPolicy::Never;
        blueprint.notes.push(Section {
            name: "subagent:delegation",
            order: order::SUBAGENT_DELEGATION,
            text: DELEGATION_CONTEXT.to_string(),
        });
        blueprint
    }

    /// Makes the agent `id`, a child of `parent`. `seed` is what its log starts with, of which
    /// the first `inherited` entries are its parent's; None for an empty log.
    pub fn create_child(
        &self,
        parent: &Arc<Agent>,
        id: String,
        depth: u64,
        seed: Option<Vec<Event>>,
        inherited: Option<u64>,
        blueprint: Blueprint,
    ) -> Result<Arc<Agent>, String> {
        let failed = |error: crate::session::SessionError| error.to_string();
        let cwd = parent.session().with_log(|log| log.header().cwd.clone());
        let mode = parent.context().policy.mode.id();
        let header = SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: id.clone(),
            created_at: self.clock.now_ms().trunc(),
            cwd,
            parent_session: Some(parent.id().to_string()),
            seed_length: inherited,
            origin: Some("subagent".to_string()),
            delegation_depth: Some(depth),
            agent_preset: None,
        };
        let store = Arc::clone(&self.store) as Arc<dyn SessionStore>;
        let clock = Arc::clone(&self.clock);
        let session = match seed {
            None => LiveSession::create(store, header, clock),
            Some(seed) => LiveSession::seeded(store, header, seed, clock),
        };
        let session = Arc::new(session.map_err(failed)?);
        let data = json!({ "mode": mode, "source": "delegation" });
        let entry = NewEvent::new("sandbox/mode", data);
        session.append(entry).map_err(failed)?;
        let policy = blueprint.approvals.id();
        let data = json!({ "policy": policy, "source": "delegation" });
        let entry = NewEvent::new("approval/policy", data);
        session.append(entry).map_err(failed)?;
        self.open_child(parent, session, blueprint, false)
    }

    /// Brings back a child of `parent` that has been disposed of. It gets the least of what its
    /// log, the blueprint and its parent's mode allow.
    pub fn resume_child(
        &self,
        parent: &Arc<Agent>,
        stored: StoredSession,
        blueprint: Blueprint,
    ) -> Result<Arc<Agent>, String> {
        let store = Arc::clone(&self.store) as Arc<dyn SessionStore>;
        let session = LiveSession::resume(store, stored, Arc::clone(&self.clock));
        let session = session.map_err(|error| error.to_string())?;
        self.open_child(parent, Arc::new(session), blueprint, true)
    }

    fn open_child(
        &self,
        parent: &Arc<Agent>,
        session: Arc<LiveSession>,
        mut blueprint: Blueprint,
        resumed: bool,
    ) -> Result<Arc<Agent>, String> {
        blueprint.sandbox = blueprint.sandbox.narrower(parent.context().policy.mode);
        blueprint.tools = blueprint.tools.with_details(parent.tools().logs_details());
        let id = session.with_log(|log| log.header().id.clone());
        self.connections.front.child_started(parent.id(), &id);
        let built = self.build(session, blueprint, resumed);
        built.map_err(|error| {
            self.child_ended(parent.id(), &id, StopReason::Error);
            error.to_string()
        })
    }

    /// Tells Ubume that a child made with [`Runtime::create_child`] or
    /// [`Runtime::resume_child`] has done its work.
    pub fn child_ended(&self, parent: &str, child: &str, stop: StopReason) {
        self.connections.front.child_finished(parent, child, stop);
    }

    /// Starts a child on its task.
    pub fn start_child(
        self: &Arc<Self>,
        parent: &Arc<Agent>,
        request: ChildRequest,
    ) -> Result<Child, String> {
        if request.cancel.is_cancelled() {
            return Err("subagent request was aborted before child publication".to_string());
        }
        let depth = child_depth(parent, request.max_depth)?;
        let seed = match request.kind {
            ChildKind::Spawn => Vec::new(),
            ChildKind::Fork => finished_turns(parent),
        };
        let seed = Some(seed).filter(|seed| !seed.is_empty());
        let inherited = seed.as_ref().map(|seed| seed.len() as u64);
        let (provider, model) = (request.provider.as_deref(), request.model.as_deref());
        let mut blueprint = self.child_blueprint(child_route(parent, provider, model));
        let mut descriptor = json!({
            "version": 3,
            "mode": "one-shot",
            "provider": request.kind.id(),
        });
        if let Some(label) = request.label {
            descriptor["label"] = label.into();
        }
        let companion = Descriptor(Mutex::new(Some(descriptor)));
        // The last one asked before a step starts.
        blueprint.companions.insert(0, Arc::new(companion));
        let structured = request
            .schema
            .map(|schema| Structured::attach(schema, &mut blueprint));
        let id = uuid::Uuid::new_v4().to_string();
        let agent = self.create_child(parent, id, depth, seed, inherited, blueprint)?;
        let stopped = Arc::clone(&agent);
        let stop = move || stopped.cancel(json!({ "kind": "parent" }));
        let child = Child {
            runtime: Arc::clone(self),
            parent: parent.id().to_string(),
            boundary: inherited.unwrap_or(0) as usize,
            structured,
            callback: request.cancel.on_cancel(stop),
            cancel: request.cancel,
            result: None,
            agent,
        };
        if !child.cancel.is_cancelled() {
            let task = Message::new(Role::User, request.prompt, MessageSource::User);
            let activity = child.agent.followup(task);
            activity.map_err(|error| error.to_string())?.start();
            // The cancellation may have come before the task did.
            if child.cancel.is_cancelled() {
                child.agent.cancel(json!({ "kind": "parent" }));
            }
        }
        Ok(child)
    }
}

/// A child at work. Dropping it stops the child.
pub struct Child {
    runtime: Arc<Runtime>,
    agent: Arc<Agent>,
    parent: String,
    /// How many of its entries are its parent's.
    boundary: usize,
    structured: Option<Arc<Structured>>,
    cancel: CancelToken,
    callback: CallbackId,
    result: Option<ChildResult>,
}

impl Child {
    pub fn id(&self) -> &str {
        self.agent.id()
    }

    /// Waits until the child has stopped, ends it and returns what it left.
    pub fn finish(mut self) -> ChildResult {
        let result = self.wait();
        self.result = Some(result.clone());
        result
    }

    fn wait(&self) -> ChildResult {
        self.agent.when_idle();
        let result = self.read();
        self.runtime
            .child_ended(&self.parent, self.id(), result.stop);
        result
    }

    fn read(&self) -> ChildResult {
        let session = self.agent.session();
        let own = session.with_log(|log| log.events()[self.boundary..].to_vec());
        let recorded = match consumed_work(&own).end.as_deref() {
            Some("completed") => StopReason::Completed,
            Some("max-tokens") => StopReason::MaxTokens,
            Some("aborted") => StopReason::Aborted,
            Some("blocked") => StopReason::Refusal,
            _ => StopReason::Error,
        };
        let cancelled = self.cancel.is_cancelled();
        let mut stop = if cancelled && recorded != StopReason::Completed {
            StopReason::Aborted
        } else {
            recorded
        };
        // A result counts once its call has ended well.
        let accepted = own.iter().any(|event| {
            let result = &event.data["message"]["content"][0];
            let id = result["toolCallId"].as_str().unwrap_or_default();
            let wanted = self.structured.as_ref();
            event.kind == "tool/result"
                && result["isError"] == false
                && wanted.is_some_and(|wanted| wanted.took(id))
        });
        let structured = self.structured.as_ref();
        let structured = structured.map(|wanted| wanted.reported().filter(|_| accepted));
        if structured == Some(None) && stop == StopReason::Completed {
            // It ended without the result it was asked for.
            stop = if cancelled {
                StopReason::Aborted
            } else {
                StopReason::Error
            };
        }
        ChildResult {
            output: final_output(&own).unwrap_or_default(),
            structured: structured.flatten(),
            stop,
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.cancel.remove(self.callback);
        if self.result.is_none() {
            self.agent.cancel(json!({ "kind": "disposed" }));
            self.wait();
        }
        self.runtime.dispose(&self.agent);
    }
}
