//! What a tool is, and what it gets from the agent that calls it. Reference: `dsh-tools`.

pub mod schema;

use std::sync::Arc;
use std::time::Duration;

use ubume_core::session::tool_details::ToolDetails;
use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value};

use crate::event::NewEvent;
use crate::fs::{FsError, Observations};
use crate::message::{ContentBlock, Message, ToolSchema};
use crate::sandbox::{Approver, SandboxPolicy};

/// Something a model can call.
pub trait Tool: Send + Sync {
    /// Its name, description and arguments, as offered to the model.
    fn schema(&self) -> &ToolSchema;

    /// The time after which a call is given up. Most tools have none.
    fn timeout(&self) -> Option<Duration> {
        None
    }

    /// Whether this call may run at the same time as others next to it. A call that may not
    /// waits for all earlier ones, and all later ones wait for it.
    fn runs_in_parallel(&self, _arguments: &Object) -> bool {
        false
    }

    /// Runs one call. The arguments fit the schema. The tool watches `call.cancel` and returns
    /// soon after it fires.
    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError>;
}

/// One call, and the session it is made in.
pub struct ToolCall<'a> {
    pub id: &'a str,
    pub session: &'a SessionContext,
    pub cancel: &'a CancelToken,
}

/// What a tool may know of, and do to, the session that calls it.
pub struct SessionContext {
    pub id: String,
    pub host: Host,
    /// The folder relative paths start from, absolute.
    pub cwd: String,
    /// What the session may write.
    pub policy: SandboxPolicy,
    /// What the session has seen of each file.
    pub observations: Observations,
    /// Whether the model can be shown pictures.
    pub vision: bool,
    pub approver: Arc<dyn Approver>,
    pub log: Arc<dyn EventLog>,
    pub spill: Arc<dyn SpillStore>,
}

/// A session's log, as far as a tool may add to it.
pub trait EventLog: Send + Sync {
    /// Adds an entry and returns its position.
    fn append(&self, event: NewEvent) -> Result<u64, String>;
}

/// Where a result that is too long for the model is kept.
pub trait SpillStore: Send + Sync {
    /// Saves `content` in a file named after `suggested_name` and returns its path. A failure
    /// is not an error for the call: the model is told that the rest could not be kept.
    fn save(&self, session_id: &str, suggested_name: &str, content: &str)
    -> Result<String, String>;
}

/// What tells the model how to read a saved result.
pub const SPILL_HINT: &str = "Use read with offset/limit, or grep this path to search within it.";

/// The result of a call that worked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolOutput {
    pub content: Vec<ContentBlock>,
    /// What only the interface and the log get, such as the lines a write changed.
    pub meta: Option<Value>,
    /// What only the tool knows of what its row shows: how it ended and what it changed.
    pub details: ToolDetails,
    /// Messages the model gets with its next step.
    pub contexts: Vec<Message>,
    /// Whether the turn ends with this step.
    pub concludes_turn: bool,
}

impl ToolOutput {
    /// A result that is only text.
    pub fn text(text: impl Into<String>) -> ToolOutput {
        ToolOutput {
            content: vec![ContentBlock::text(text)],
            ..ToolOutput::default()
        }
    }
}

/// A call that failed. The model reads `Error: ` and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    pub message: String,
    /// The name and code the log keeps, for the failures the harness has a class for.
    pub info: Option<(&'static str, &'static str)>,
}

impl ToolError {
    /// A failure without a class of its own.
    pub fn new(message: impl Into<String>) -> ToolError {
        ToolError {
            message: message.into(),
            info: None,
        }
    }

    pub fn with_info(
        name: &'static str,
        code: &'static str,
        message: impl Into<String>,
    ) -> ToolError {
        ToolError {
            message: message.into(),
            info: Some((name, code)),
        }
    }

    /// The arguments do not fit the schema.
    pub fn invalid_arguments(violations: &[String]) -> ToolError {
        ToolError::with_info(
            "ToolArgsError",
            "INVALID_ARGS",
            format!("invalid arguments: {}", violations.join("; ")),
        )
    }
}

impl From<FsError> for ToolError {
    fn from(error: FsError) -> ToolError {
        ToolError::with_info("FsError", error.code.id(), error.message)
    }
}

impl From<String> for ToolError {
    fn from(message: String) -> ToolError {
        ToolError::new(message)
    }
}

/// The tools one agent has.
#[derive(Clone, Default)]
pub struct ToolSet {
    tools: Vec<Arc<dyn Tool>>,
    /// Whether calls are logged with what their rows show, which Ubume has to ask for.
    details: bool,
}

impl ToolSet {
    /// The given tools, in the order a model is told about them: by name.
    pub fn new(mut tools: Vec<Arc<dyn Tool>>) -> ToolSet {
        tools.sort_by(|left, right| left.schema().name.cmp(&right.schema().name));
        ToolSet {
            tools,
            details: false,
        }
    }

    /// These tools, with their calls logged with details or without.
    pub fn with_details(mut self, details: bool) -> ToolSet {
        self.details = details;
        self
    }

    pub fn logs_details(&self) -> bool {
        self.details
    }

    /// These tools and `tool`.
    pub fn with(&self, tool: Arc<dyn Tool>) -> ToolSet {
        ToolSet::new(self.tools.iter().cloned().chain([tool]).collect()).with_details(self.details)
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.iter().find(|tool| tool.schema().name == name)
    }

    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .iter()
            .map(|tool| tool.schema().clone())
            .collect()
    }

    /// Only the tools `keep` accepts by name.
    pub fn restricted(&self, keep: impl Fn(&str) -> bool) -> ToolSet {
        ToolSet {
            tools: self
                .tools
                .iter()
                .filter(|tool| keep(&tool.schema().name))
                .cloned()
                .collect(),
            details: self.details,
        }
    }
}
