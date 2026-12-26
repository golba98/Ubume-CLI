//! One conversation to replay: the settings, the files, what the model answers, what Ubume
//! decides and what the person does. Read from `parity/agent/scenarios`.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

/// The model server's protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    #[default]
    Openai,
    Anthropic,
}

/// Everything a replay needs. `${ws}`, `${home}` and `${outside}` stand for the workspace, the
/// home folder and a folder no session may write.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scenario {
    /// What the scenario is there to show.
    #[allow(dead_code)]
    pub about: String,
    /// Whether each system has a recording of its own, for output that no two systems share.
    #[serde(default)]
    pub per_system: bool,
    /// Whether agents work at the same time, so that only the order within each is fixed.
    #[serde(default)]
    pub parallel: bool,
    #[serde(default)]
    pub protocol: Protocol,
    #[serde(default = "large_window")]
    pub context_window: u64,
    #[serde(default = "answer_limit")]
    pub max_tokens: u64,
    #[serde(default = "workspace_write")]
    pub mode: String,
    #[serde(default = "yes")]
    pub streaming: bool,
    #[serde(default = "yes")]
    pub tools: bool,
    #[serde(default)]
    pub vision: bool,
    /// Files in the workspace before the start. A name that ends in `/` is a folder.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    pub responses: Vec<Response>,
    /// What Ubume answers when asked about a tool call. The first rule that fits decides; a
    /// call no rule fits is allowed.
    #[serde(default)]
    pub policy: Vec<Rule>,
    /// What the person answers when asked for approval. Without a rule: yes, once.
    #[serde(default)]
    pub approvals: Vec<Rule>,
    /// Whether Ubume has a browser for the session.
    #[serde(default)]
    pub browser: bool,
    /// What the browser answers. Without a rule: that it worked. With `null` it answers only
    /// when the call is cancelled.
    #[serde(default)]
    pub browser_answers: Vec<Rule>,
    pub steps: Vec<Step>,
}

fn large_window() -> u64 {
    131_072
}

fn answer_limit() -> u64 {
    8_192
}

fn workspace_write() -> String {
    "workspace-write".into()
}

fn yes() -> bool {
    true
}

/// One answer of the model server. Each request gets the first answer not given yet whose
/// `when` fits it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Response {
    /// Texts the request must all contain.
    #[serde(default)]
    pub when: Vec<String>,
    /// Texts the request must not contain.
    #[serde(default)]
    pub without: Vec<String>,
    /// Whether the answer can be given again.
    #[serde(default)]
    pub repeat: bool,
    /// Milliseconds before the answer starts.
    #[serde(default)]
    pub delay: u64,
    /// Whether the answer waits for the step `answer`.
    #[serde(default)]
    pub hold: bool,
    /// A plain answer.
    pub text: Option<String>,
    /// Tool calls: names and arguments.
    pub calls: Option<Vec<(String, Value)>>,
    /// The tokens reported for `text` and `calls`: those of the request and of the answer.
    pub usage: Option<(u64, u64)>,
    /// The pieces of a streamed answer, sent as they are: for `anthropic` with their `type` as
    /// the event name.
    pub stream: Option<Vec<Value>>,
    /// How a stream ends early: `drop` or `stall`.
    pub ending: Option<String>,
    /// A status other than 200.
    pub status: Option<u16>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// A whole JSON body.
    pub body: Option<Value>,
}

/// An answer to one of the runtime's questions.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    /// The tool it is about; any without one.
    pub tool: Option<String>,
    /// A text the question must contain.
    pub contains: Option<String>,
    pub answer: Value,
}

/// One thing the person or Ubume does.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Step {
    /// Opens the session: a new one or the saved one.
    Open { resume: bool },
    /// Sends a prompt and waits for the end of the turn.
    Prompt(String),
    /// Sends a prompt and cancels the turn `after` milliseconds past the first event of the
    /// kind `on`.
    Cancel {
        prompt: String,
        on: String,
        after: u64,
    },
    /// Calls a method with these parameters and goes on, also when it fails.
    Call(String, Value),
    /// Waits until the model has been asked for an answer that is held back. What is sent now
    /// arrives in the middle of a step, however slow the computer is.
    Asked,
    /// Lets the answer go that is held back, and waits for the end of the turn.
    Answer,
    /// Ends the runtime and starts another.
    Restart,
    /// Lets this many milliseconds pass.
    Wait(u64),
}
