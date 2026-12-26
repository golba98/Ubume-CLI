//! The sessions Ubume has open. Reference: `ubume-local-harness-bridge.js`
//! (`UbumeHarnessServer`).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use ubume_core::Latch;
use ubume_core::provider_runtime::local_harness::runtime::transport::{AfterAnswer, Place};
use ubume_json::{Object, Value, json};

use super::link::{Link, SessionBrowser};
use super::meter::Meter;
use super::projection::{COMPACT_CONTEXT_WINDOW, is_essential};
use crate::agent::{Agent, Route};
use crate::event::{SESSION_FORMAT_VERSION, SessionHeader};
use crate::message::Message;
use crate::runtime::Runtime;
use crate::session::{LiveSession, SessionError, SessionStore};
use crate::tools::browser::browser_tools;

/// An answer, and what is left to do once it is sent.
type Answer = (Value, Option<AfterAnswer>);

/// What `initialize` says about the sessions to come.
#[derive(Debug, Clone)]
struct Launch {
    cwd: String,
    provider: String,
    model: String,
    max_tokens: Option<u64>,
    vision: bool,
    /// Whether Ubume has a browser for its sessions.
    browser: bool,
    /// Whether Ubume wants what a tool's row shows with its calls and results.
    tool_details: bool,
}

#[derive(Clone)]
struct Record {
    agent: Arc<Agent>,
    /// Whether it was read back from its log.
    resumed: bool,
}

struct State {
    launch: Launch,
    /// None for a session that is being opened.
    sessions: HashMap<String, Option<Record>>,
    closing: bool,
}

pub struct Sessions {
    runtime: Arc<Runtime>,
    link: Arc<Link>,
    meter: Arc<Meter>,
    state: Mutex<State>,
    changed: Condvar,
    /// Set once everything has stopped.
    ended: Latch,
}

fn text<'a>(params: &'a Object, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn flag(params: &Object, key: &str) -> bool {
    params.get(key) == Some(&Value::Bool(true))
}

/// `sessionId`, or nothing where it is missing.
fn session_id(params: &Object) -> &str {
    text(params, "sessionId").unwrap_or_default()
}

impl Sessions {
    pub fn new(runtime: Arc<Runtime>, link: Arc<Link>, meter: Arc<Meter>, cwd: &str) -> Sessions {
        Sessions {
            runtime,
            link,
            meter,
            state: Mutex::new(State {
                launch: Launch {
                    cwd: cwd.to_string(),
                    provider: "ubume-local".to_string(),
                    model: String::new(),
                    max_tokens: None,
                    vision: false,
                    browser: false,
                    tool_details: false,
                },
                sessions: HashMap::new(),
                closing: false,
            }),
            changed: Condvar::new(),
            ended: Latch::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let waited = self.changed.wait(state);
        waited.unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers one of Ubume's requests. `shutdown` is answered when everything has stopped.
    ///
    /// Requests take effect in the order they came: Ubume cancels a prompt without waiting for
    /// its answer. Each keeps its `place` until then, and gives it up before it waits.
    pub fn answer(&self, method: &str, params: &Object, place: &Place) -> Result<Answer, String> {
        place.wait();
        let plain = |answer: Value| (answer, None);
        match method {
            "initialize" => Ok(plain(self.initialize(params))),
            "session/open" => self.open(params, place).map(plain),
            "session/prompt" => self.prompt(params, place),
            "session/flush" => self.flush(params, place).map(plain),
            "session/cancel" => Ok(plain(self.cancel(params, place))),
            "session/close" => Ok(plain(self.close(params, place))),
            "shutdown" => {
                self.shutdown_in(Some(place));
                Ok(plain(json!({})))
            }
            _ => Err(format!("Unknown Ubume Local Harness method: {method}")),
        }
    }

    fn initialize(&self, params: &Object) -> Value {
        let mut state = self.lock();
        let launch = &mut state.launch;
        if let Some(cwd) = text(params, "cwd") {
            launch.cwd = cwd.to_string();
        }
        launch.provider = text(params, "provider").unwrap_or("ubume-local").into();
        launch.model = text(params, "model").unwrap_or_default().into();
        let limit = params.get("maxTokens").and_then(Value::as_f64);
        launch.max_tokens = limit
            .filter(|limit| *limit > 0.0 && limit.fract() == 0.0)
            .map(|limit| limit as u64);
        launch.vision = flag(params, "supportsVision");
        let browser = params.get("browserCapability");
        launch.browser = browser.is_some_and(|browser| browser["status"] == "available");
        // What Ubume can make use of; more names may come.
        let capabilities = params.get("capabilities").and_then(Value::as_array);
        launch.tool_details =
            capabilities.is_some_and(|names| names.iter().any(|name| name == "tool-details"));
        self.link.set_tool_details(launch.tool_details);
        json!({ "serverInfo": { "name": "ubume-local-harness-runtime", "version": "1" } })
    }

    /// Opens a session. When a saved one is missing or was written by a version this one
    /// cannot read, Ubume starts anew; every other failure is reported.
    fn open(&self, params: &Object, place: &Place) -> Result<Value, String> {
        let id = session_id(params);
        if id.is_empty() {
            return Err("session/open requires a sessionId".to_string());
        }
        let resume = flag(params, "resume");
        let unavailable = |why: &str| Ok(json!({ "resumeUnavailable": why }));
        match self.get_or_create(id, resume, place) {
            Ok(record) => Ok(json!({ "sessionId": id, "resumed": record.resumed })),
            Err(SessionError::Unsupported(_)) if resume => unavailable("incompatible"),
            Err(SessionError::NotFound(_)) if resume => unavailable("missing"),
            Err(error) => Err(error.to_string()),
        }
    }

    fn prompt(&self, params: &Object, place: &Place) -> Result<Answer, String> {
        let id = session_id(params);
        let record = self.get_or_create(id, flag(params, "resume"), place);
        let record = record.map_err(|error| error.to_string())?;
        let blocks = params
            .get("contentBlocks")
            .filter(|blocks| blocks.is_array());
        let content = blocks.cloned().unwrap_or_else(|| {
            let text = text(params, "content").unwrap_or_default();
            json!([{ "type": "text", "text": text }])
        });
        let message = json!({
            "role": "user",
            "content": content,
            "source": { "kind": "user" },
            "id": uuid::Uuid::new_v4().to_string(),
        });
        let message = Message::from_value(&message)?;
        if !flag(params, "continuation") {
            self.meter.reset(id);
        }
        let answer = json!({ "messageId": message.id });
        let activity = record.agent.followup(message);
        let activity = activity.map_err(|error| error.to_string())?;
        Ok((answer, Some(Box::new(move || activity.start()))))
    }

    fn flush(&self, params: &Object, place: &Place) -> Result<Value, String> {
        let agent = self.runtime.agents().get(session_id(params));
        let agent = agent.ok_or("No live Local Harness session to flush.")?;
        place.release();
        let flushed = agent.session().flush();
        flushed.map_err(|error| error.to_string())?;
        Ok(json!({ "durable": true }))
    }

    fn record(&self, id: &str) -> Option<Record> {
        self.lock().sessions.get(id).cloned().flatten()
    }

    fn cancel(&self, params: &Object, place: &Place) -> Value {
        let Some(record) = self.record(session_id(params)) else {
            return json!({ "cancelled": false });
        };
        record.agent.cancel(json!({ "kind": "user" }));
        place.release();
        record.agent.when_idle();
        json!({ "cancelled": true })
    }

    fn close(&self, params: &Object, place: &Place) -> Value {
        let id = session_id(params);
        let record = {
            let mut state = self.lock();
            match state.sessions.get(id) {
                Some(Some(_)) => state.sessions.remove(id).flatten(),
                _ => None,
            }
        };
        if let Some(record) = record {
            self.link.close(id);
            self.meter.reset(id);
            place.release();
            self.runtime.dispose(&record.agent);
        }
        json!({})
    }

    /// The open session `id`, or a new one. Several requests for the same session open it once.
    fn get_or_create(&self, id: &str, resume: bool, place: &Place) -> Result<Record, SessionError> {
        let refused = |message: &str| Err(SessionError::Failed(message.to_string()));
        if id.is_empty() {
            return refused("A non-empty Harness session id is required.");
        }
        let launch = {
            let mut state = self.lock();
            loop {
                if state.closing {
                    return refused("Local Harness is shutting down.");
                }
                match state.sessions.get(id) {
                    Some(Some(record)) => return Ok(record.clone()),
                    Some(None) => {
                        place.release();
                        state = self.wait(state);
                    }
                    None => break,
                }
            }
            state.sessions.insert(id.to_string(), None);
            place.release();
            state.launch.clone()
        };
        let created = self.create(id, resume, launch);
        let mut state = self.lock();
        match &created {
            Ok(record) => {
                self.link.open(id);
                state.sessions.insert(id.to_string(), Some(record.clone()));
            }
            Err(_) => {
                state.sessions.remove(id);
            }
        }
        drop(state);
        self.changed.notify_all();
        created
    }

    fn create(&self, id: &str, resume: bool, launch: Launch) -> Result<Record, SessionError> {
        let store = Arc::clone(self.runtime.store());
        let clock = Arc::clone(self.runtime.clock());
        let session = if resume {
            let stored = store.load(id)?;
            LiveSession::resume(store, stored, clock)?
        } else {
            let header = SessionHeader {
                version: SESSION_FORMAT_VERSION,
                id: id.to_string(),
                created_at: clock.now_ms().trunc(),
                cwd: Some(launch.cwd),
                parent_session: None,
                seed_length: None,
                origin: None,
                delegation_depth: Some(0),
                agent_preset: None,
            };
            LiveSession::create(store, header, clock)?
        };
        let model = &self.runtime.config().model;
        let mut blueprint = self.runtime.blueprint(Route {
            provider: launch.provider,
            model: launch.model,
            max_tokens: launch.max_tokens,
            reasoning_effort: model.reasoning_effort.map(|effort| effort.id().to_string()),
            context_window: model.context_window,
        });
        if !model.tools {
            blueprint.tools = blueprint.tools.restricted(|_| false);
        } else if model.context_window <= COMPACT_CONTEXT_WINDOW {
            let vision = launch.vision;
            blueprint.tools = blueprint
                .tools
                .restricted(|name| is_essential(name, vision));
        }
        if model.tools && launch.browser {
            let browser = SessionBrowser {
                link: Arc::clone(&self.link),
                session: id.to_string(),
            };
            for tool in browser_tools(Arc::new(browser)) {
                blueprint.tools = blueprint.tools.with(tool);
            }
        }
        blueprint.tools = blueprint.tools.with_details(launch.tool_details);
        let agent = self.runtime.build(Arc::new(session), blueprint, resume)?;
        Ok(Record {
            agent,
            resumed: resume,
        })
    }

    /// Takes no more work, waits for sessions that are being opened and ends them all. A
    /// second call waits for the first.
    pub fn shutdown(&self) {
        self.shutdown_in(None);
    }

    fn shutdown_in(&self, place: Option<&Place>) {
        let records: Vec<Record> = {
            let mut state = self.lock();
            if std::mem::replace(&mut state.closing, true) {
                drop(state);
                self.ended.wait();
                return;
            }
            if let Some(place) = place {
                place.release();
            }
            while state.sessions.values().any(Option::is_none) {
                state = self.wait(state);
            }
            std::mem::take(&mut state.sessions)
                .into_values()
                .flatten()
                .collect()
        };
        for record in &records {
            self.link.close(record.agent.id());
            record.agent.cancel(json!({ "kind": "disposed" }));
        }
        for record in &records {
            self.runtime.dispose(&record.agent);
        }
        self.runtime.close();
        self.ended.set();
    }
}
