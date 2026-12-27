//! Agents with a model that says what a test tells it to, in a temporary folder.

// Each test program uses a part of this.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use ubume_agent::agent::{Agent, Decision, Front, Route};
use ubume_agent::config::{ApprovalPolicy, ModelConfig, RuntimeConfig};
use ubume_agent::event::{Event, SESSION_FORMAT_VERSION, SessionHeader};
use ubume_agent::message::{ContentBlock, Message, MessageSource, Role};
use ubume_agent::model::{ModelClient, ModelRequest};
use ubume_agent::runtime::child::StopReason;
use ubume_agent::runtime::{Blueprint, Connections, Runtime};
use ubume_agent::sandbox::{ApprovalOutcome, Approver, SandboxMode};
use ubume_agent::session::LiveSession;
use ubume_agent::stream::{FinishReason, LlmFailure, StreamChunk};
use ubume_core::clock::SystemClock;
use ubume_core::provider_runtime::local_harness::config::HarnessProtocol;
use ubume_core::{CancelToken, Env, Host, Platform};
use ubume_json::{Value, json};

/// Long enough for anything here to happen on a busy machine.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// An answer that is only text.
pub fn says(text: &str) -> Vec<StreamChunk> {
    let block = ContentBlock::text(text);
    vec![
        StreamChunk::BlockEnd { index: 0, block },
        finish(FinishReason::Stop),
    ]
}

/// An answer that calls tools: the id, the name and the arguments of each call.
pub fn calls(calls: &[(&str, &str, Value)]) -> Vec<StreamChunk> {
    let blocks = calls.iter().enumerate().map(|(index, (id, name, args))| {
        let block = ContentBlock::ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args.to_string(),
        };
        StreamChunk::BlockEnd { index, block }
    });
    blocks.chain([finish(FinishReason::ToolCalls)]).collect()
}

/// A request that failed for good.
pub fn fails(message: &str) -> Vec<StreamChunk> {
    let failure = LlmFailure::new("INVALID_REQUEST", message);
    vec![finish(FinishReason::Error { failure })]
}

pub fn finish(reason: FinishReason) -> StreamChunk {
    StreamChunk::Finish {
        reason,
        replay_state: None,
    }
}

/// What a request ends with, as text: the last message of a person, a tool or an agent. The
/// runtime context comes after it and is left out.
pub fn last_text(request: &ModelRequest) -> String {
    let said = |message: &&Message| match &message.source {
        MessageSource::Other(record) => {
            record.get("plugin") != Some(&json!("@deepseek-ai/dsh-system-prompt"))
        }
        _ => true,
    };
    let last = request.messages.iter().rev().find(said);
    last.map(text_of).unwrap_or_default()
}

pub fn text_of(message: &Message) -> String {
    fn texts(blocks: &[ContentBlock]) -> String {
        let texts = blocks.iter().map(|block| match block {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::ToolResult { content, .. } => texts(content),
            _ => String::new(),
        });
        texts.collect()
    }
    texts(&message.content)
}

type Script = dyn Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync;

struct Scripted {
    script: Box<Script>,
    requests: Arc<Mutex<Vec<ModelRequest>>>,
}

impl ModelClient for Scripted {
    fn stream(
        &self,
        request: &ModelRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamChunk),
    ) {
        self.requests.lock().unwrap().push(request.clone());
        for chunk in (self.script)(request, cancel) {
            if cancel.is_cancelled() {
                return sink(finish(FinishReason::Aborted { failure: None }));
            }
            sink(chunk);
        }
    }
}

/// What the agents told and asked, in order, one line each.
#[derive(Default)]
pub struct Recorder {
    lines: Mutex<Vec<String>>,
    changed: Condvar,
    /// Tools the person is asked about.
    pub asks_about: Mutex<Vec<String>>,
    /// Run before Ubume is told of a child, with the line that will say so. It may wait.
    pub holds: Mutex<Option<Arc<Hook>>>,
    /// Refuse the tools of a child that Ubume was last told has finished, as `Link` does.
    pub forgets: AtomicBool,
}

pub type Hook = dyn Fn(&str) + Send + Sync;

impl Recorder {
    fn note(&self, line: String) {
        self.lines.lock().unwrap().push(line);
        self.changed.notify_all();
    }

    fn hold(&self, line: &str) {
        let hook = self.holds.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(line);
        }
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Returns once a line starts with `start`; fails when none ever does.
    pub fn wait_for(&self, start: &str) -> String {
        let lines = self.lines.lock().unwrap();
        let missing = |lines: &mut Vec<String>| !lines.iter().any(|line| line.starts_with(start));
        let waited = self.changed.wait_timeout_while(lines, PATIENCE, missing);
        let (lines, _) = waited.unwrap();
        let found = lines.iter().find(|line| line.starts_with(start));
        found
            .unwrap_or_else(|| panic!("nothing starts with {start:?}: {lines:#?}"))
            .clone()
    }
}

impl Front for Recorder {
    fn event(&self, session: &str, event: &Event) {
        self.note(format!("{session} {} {}", event.kind, event.data));
    }

    fn status(&self, session: &str, running: bool) {
        self.note(format!("{session} running: {running}"));
    }

    fn child_started(&self, parent: &str, child: &str) {
        let line = format!("child started: {child} of {parent}");
        self.hold(&line);
        self.note(line);
    }

    fn child_finished(&self, parent: &str, child: &str, stop: StopReason) {
        let line = format!("child finished: {child} of {parent}: {}", stop.id());
        self.hold(&line);
        self.note(line);
    }

    fn decide(
        &self,
        session: &str,
        _call: &str,
        tool: &str,
        _arguments: &Value,
        _cancel: &CancelToken,
    ) -> Result<Decision, String> {
        let lines = self.lines();
        let last = lines.iter().rev().find(|line| {
            line.starts_with(&format!("child started: {session} "))
                || line.starts_with(&format!("child finished: {session} "))
        });
        if self.forgets.load(Ordering::Relaxed)
            && last.is_some_and(|line| line.starts_with("child finished"))
        {
            return Ok(Decision::Deny("forgotten".to_string()));
        }
        let asks = self.asks_about.lock().unwrap();
        Ok(if asks.iter().any(|name| name == tool) {
            Decision::Ask(None)
        } else {
            Decision::Allow
        })
    }
}

/// The person says yes to everything they are asked.
impl Approver for Recorder {
    fn request(
        &self,
        session_id: &str,
        tool: &str,
        _call_id: &str,
        _reason: Option<&str>,
        _cancel: &CancelToken,
    ) -> ApprovalOutcome {
        self.note(format!("the person is asked: {tool} in {session_id}"));
        ApprovalOutcome::AllowedOnce
    }
}

pub struct Bench {
    pub runtime: Arc<Runtime>,
    pub front: Arc<Recorder>,
    /// Every request the model got.
    pub requests: Arc<Mutex<Vec<ModelRequest>>>,
    /// The folder the agents work in.
    pub workspace: PathBuf,
    /// Dropped last: it holds the sessions.
    _home: tempfile::TempDir,
}

impl Bench {
    /// Agents that may write in their folder and ask, and whose model answers with `script`.
    pub fn new(
        script: impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static,
    ) -> Bench {
        Bench::with(script, |_| {})
    }

    pub fn with(
        script: impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static,
        change: impl FnOnce(&mut RuntimeConfig),
    ) -> Bench {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let folder = |name: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (person, dsh, work) = (folder("person"), folder("dsh"), folder("work"));
        let mut env = Env::from_process();
        env.set("TMPDIR", &folder("temp"));
        let host = Host::new(Platform::current(), env, &person, &work);
        let mut config = RuntimeConfig {
            home: dsh,
            sandbox: SandboxMode::WorkspaceWrite,
            approvals: ApprovalPolicy::Ask,
            model: ModelConfig {
                protocol: HarnessProtocol::OpenaiCompletions,
                base_url: "http://127.0.0.1:9".to_string(),
                api_key: String::new(),
                model: "fixture".to_string(),
                context_window: 131_072,
                max_tokens: 8_192,
                streaming: true,
                tools: true,
                vision: false,
                reasoning_effort: None,
                thinking:
                    ubume_core::provider_runtime::local_harness::config::HarnessThinking::Adaptive,
            },
            max_rss_bytes: u64::MAX,
        };
        change(&mut config);
        let front = Arc::new(Recorder::default());
        let requests: Arc<Mutex<Vec<ModelRequest>>> = Arc::default();
        let connections = Connections {
            front: Arc::clone(&front) as Arc<_>,
            person: Arc::clone(&front) as Arc<_>,
            model: Arc::new(Scripted {
                script: Box::new(script),
                requests: Arc::clone(&requests),
            }),
        };
        let program = env!("CARGO_BIN_EXE_ubume-agent").to_string();
        let clock = Arc::new(SystemClock);
        Bench {
            runtime: Runtime::new(host, config, connections, clock, program),
            front,
            requests,
            workspace: root.join("work"),
            _home: home,
        }
    }

    /// A second runtime over the same folders, as after the program was started again.
    pub fn reopened(
        self,
        script: impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static,
    ) -> Bench {
        self.reopened_with(script, |_| {})
    }

    pub fn reopened_with(
        self,
        script: impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static,
        change: impl FnOnce(&mut RuntimeConfig),
    ) -> Bench {
        let root = self.workspace.parent().unwrap().to_path_buf();
        let folder = |name: &str| root.join(name).to_string_lossy().into_owned();
        let mut env = Env::from_process();
        env.set("TMPDIR", &folder("temp"));
        let host = Host::new(Platform::current(), env, &folder("person"), &folder("work"));
        let front = Arc::new(Recorder::default());
        let requests: Arc<Mutex<Vec<ModelRequest>>> = Arc::default();
        let connections = Connections {
            front: Arc::clone(&front) as Arc<_>,
            person: Arc::clone(&front) as Arc<_>,
            model: Arc::new(Scripted {
                script: Box::new(script),
                requests: Arc::clone(&requests),
            }),
        };
        let program = env!("CARGO_BIN_EXE_ubume-agent").to_string();
        let mut config = self.runtime.config().clone();
        change(&mut config);
        let clock = Arc::new(SystemClock);
        Bench {
            runtime: Runtime::new(host, config, connections, clock, program),
            front,
            requests,
            workspace: self.workspace,
            _home: self._home,
        }
    }

    /// What an agent of a person's session is made of.
    pub fn blueprint(&self) -> Blueprint {
        self.runtime.blueprint(Route {
            provider: "ubume-local".to_string(),
            model: "fixture".to_string(),
            max_tokens: Some(8_192),
            reasoning_effort: None,
            context_window: self.runtime.config().model.context_window,
        })
    }

    /// What the log of the new session `id` starts with.
    pub fn header(&self, id: &str) -> SessionHeader {
        SessionHeader {
            version: SESSION_FORMAT_VERSION,
            id: id.to_string(),
            created_at: 0.0,
            cwd: Some(self.workspace.to_string_lossy().into_owned()),
            parent_session: None,
            seed_length: None,
            origin: None,
            delegation_depth: Some(0),
            agent_preset: None,
        }
    }

    /// An agent for the new session `id`.
    pub fn agent(&self, id: &str, blueprint: Blueprint) -> Arc<Agent> {
        let header = self.header(id);
        let store = Arc::clone(self.runtime.store());
        let clock = Arc::clone(self.runtime.clock());
        let session = LiveSession::create(store, header, clock).unwrap();
        let session = Arc::new(session);
        self.runtime.build(session, blueprint, false).unwrap()
    }
}

/// A message from the person.
pub fn from_person(text: &str) -> Message {
    let content = vec![ContentBlock::text(text)];
    Message::new(Role::User, content, MessageSource::User)
}

/// Sends `text` as the person and returns when the agent rests.
pub fn say(agent: &Arc<Agent>, text: &str) {
    agent.followup(from_person(text)).unwrap().start();
    agent.when_idle();
}

/// The entries of `kind` in the agent's log.
pub fn entries(agent: &Agent, kind: &str) -> Vec<Value> {
    agent.session().with_log(|log| {
        let events = log.events().iter().filter(|event| event.kind == kind);
        events.map(|event| event.data.clone()).collect()
    })
}

/// The id, the text and the failure of every tool result in the agent's log.
pub fn results(agent: &Agent) -> Vec<(String, String, bool)> {
    let entries = entries(agent, "tool/result");
    let results = entries.iter().map(|data| {
        let message = Message::from_value(&data["message"]).unwrap();
        let block = &data["message"]["content"][0];
        let id = block["toolCallId"].as_str().unwrap().to_string();
        (id, text_of(&message), block["isError"] == json!(true))
    });
    results.collect()
}
