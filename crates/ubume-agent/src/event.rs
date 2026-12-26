//! The entries of a session's log. Reference: `dsh-session` `types.ts`.
//!
//! An entry's data stays JSON: a log written by the harness holds kinds of entries this runtime
//! only has to keep, and reading one must not change it.

use serde::{Deserialize, Serialize};
use ubume_core::Millis;
use ubume_json::{Object, Value};

/// How an entry changes the conversation the model sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceOp {
    /// Adds its message at the end.
    Append,
    /// Puts its message in the place of the entries `start` to `end`.
    Replace { start: u64, end: u64 },
}

/// One entry of a session's log.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// What happened, such as `turn/start`.
    pub kind: String,
    /// Its position in the log, from 0 without gaps.
    pub seq: u64,
    pub time: Millis,
    pub data: Value,
    /// The entries this one was made from.
    pub source_event_seqs: Option<Vec<u64>>,
    /// Present on the entries that carry a message: `user/message`, `assistant/message` and
    /// `tool/result`.
    pub surface_op: Option<SurfaceOp>,
    /// A reader that does not know this kind of entry may skip it.
    pub ignorable: bool,
}

/// What a session is, written once at the start of its log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    pub version: u64,
    pub id: String,
    pub created_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    /// How many entries it was started with, for a session that began as a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_length: Option<u64>,
    /// `subagent` for a session another agent started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation_depth: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_preset: Option<String>,
}

/// The version of the log format this runtime reads and writes.
pub const SESSION_FORMAT_VERSION: u64 = 0;

/// An entry about to be added to a log, before it has a position and a time.
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub kind: &'static str,
    pub data: Value,
    pub source_event_seqs: Option<Vec<u64>>,
    pub surface_op: Option<SurfaceOp>,
}

impl NewEvent {
    /// An entry that carries no message.
    pub fn new(kind: &'static str, data: Value) -> NewEvent {
        NewEvent {
            kind,
            data,
            source_event_seqs: None,
            surface_op: None,
        }
    }

    /// An entry whose message goes at the end of the conversation.
    pub fn append(kind: &'static str, data: Value) -> NewEvent {
        NewEvent {
            surface_op: Some(SurfaceOp::Append),
            ..NewEvent::new(kind, data)
        }
    }

    /// Records which entries this one was made from.
    pub fn from_events(mut self, seqs: Vec<u64>) -> NewEvent {
        self.source_event_seqs = Some(seqs);
        self
    }
}

/// `{ "turn": …, "step": … }` followed by `rest`: the start of most entries' data.
pub fn step_data(turn: u64, step: u64, rest: Object) -> Value {
    let mut data = Object::new();
    data.insert("turn".into(), turn.into());
    data.insert("step".into(), step.into());
    data.extend(rest);
    Value::Object(data)
}
