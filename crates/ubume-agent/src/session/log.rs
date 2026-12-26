//! One session's entries in memory, and the conversation they make. Reference: `dsh-session`
//! (`Session`).

use std::collections::HashMap;

use ubume_core::Millis;
use ubume_json::Value;

use super::SessionError;
use super::codec::number;
use super::restore;
use super::surface::{Surface, is_eligible};
use crate::event::{Event, NewEvent, SESSION_FORMAT_VERSION, SessionHeader};
use crate::message::Message;

/// One message of the conversation the model sees.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceMessage {
    /// The number of the entry that carries it: what a replacement starts or ends at.
    pub seq: u64,
    /// The entries that one was made from.
    pub source_event_seqs: Vec<u64>,
    pub message: Message,
}

/// The entries of a session, checked as they are added.
#[derive(Debug)]
pub struct SessionLog {
    header: SessionHeader,
    events: Vec<Event>,
    surface: Surface,
    messages: Vec<SurfaceMessage>,
}

/// The message an entry adds to the conversation. An answer without content only holds the
/// cost of its step.
fn message_of(event: &Event) -> Result<Option<SurfaceMessage>, SessionError> {
    if !is_eligible(&event.kind) {
        return Ok(None);
    }
    let value = match event.kind.as_str() {
        "user/message" => Some(&event.data),
        _ => event.data.get("message"),
    };
    let empty = value
        .and_then(|value| value.get("content")?.as_array())
        .is_some_and(Vec::is_empty);
    if empty && event.kind == "assistant/message" {
        return Ok(None);
    }
    let message = Message::from_value(value.unwrap_or(&Value::Null))
        .map_err(|error| SessionError::Failed(format!("entry {}: {error}", event.seq)))?;
    Ok(Some(SurfaceMessage {
        seq: event.seq,
        source_event_seqs: event.source_event_seqs.clone().unwrap_or_default(),
        message,
    }))
}

impl SessionLog {
    /// A session holding `events`, which are numbered from 0.
    pub fn new(header: SessionHeader, events: Vec<Event>) -> Result<SessionLog, SessionError> {
        if header.version != SESSION_FORMAT_VERSION {
            return Err(SessionError::Unsupported(format!(
                "session \"{}\" uses log format v{}",
                header.id, header.version
            )));
        }
        let mut log = SessionLog {
            header,
            events: Vec::with_capacity(events.len()),
            surface: Surface::default(),
            messages: Vec::new(),
        };
        for event in events {
            log.admit(event)?;
        }
        Ok(log)
    }

    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Gives the entry its number and time, checks it as the reference does, and returns it.
    ///
    /// Beyond the reference's own checks on appending, an entry that could not be read back
    /// (an unknown kind, a message without an identity) is refused.
    pub fn append(&mut self, event: NewEvent, now: Millis) -> Result<Event, SessionError> {
        let failed = SessionError::Failed;
        let kind = event.kind;
        let mut data = event.data;
        ubume_json::normalize(&mut data);
        if !restore::is_known(kind) {
            return Err(failed(format!("unknown session event type \"{kind}\"")));
        }
        if kind == "request/header"
            && data.get("reason").and_then(Value::as_str) == Some("fallback")
        {
            return Err(failed(format!(
                "session event \"{kind}\" uses unsupported legacy request/header reason \"fallback\""
            )));
        }
        let event = Event {
            kind: kind.to_string(),
            seq: self.events.len() as u64,
            time: now.trunc(),
            data,
            source_event_seqs: event.source_event_seqs,
            surface_op: event.surface_op,
            ignorable: false,
        };
        // The same checks a reader makes, so that nothing unreadable is ever written.
        let mut value = ubume_json::parse(&super::codec::event_line(&event)).map_err(failed)?;
        if event.source_event_seqs.is_some() {
            value["sourceEventSeqs"] = event.source_event_seqs.clone().into();
        }
        value["time"] = number(event.time);
        restore::to_event(&value, self.events.len()).map_err(failed)?;
        self.admit(event.clone())?;
        Ok(event)
    }

    /// The messages the model sees now: appended ones, without those a later entry replaced or
    /// hid.
    pub fn surface(&self) -> &[SurfaceMessage] {
        &self.messages
    }

    /// The numbers of the entries in the conversation, in order. An answer without content is
    /// among them although it has no message, and a replacement must name it as a source.
    pub fn nodes(&self) -> &[u64] {
        &self.surface.nodes
    }

    fn admit(&mut self, event: Event) -> Result<(), SessionError> {
        let expected = self.events.len() as u64;
        if event.seq != expected {
            return Err(SessionError::Failed(format!(
                "session event seq {} is not contiguous; expected {expected}",
                event.seq
            )));
        }
        if !is_eligible(&event.kind) {
            if event.surface_op.is_some() || event.source_event_seqs.is_some() {
                return Err(SessionError::Failed(format!(
                    "session event \"{}\" is not surface-eligible and cannot carry surfaceOp",
                    event.kind
                )));
            }
        } else if event.surface_op.is_none() {
            return Err(SessionError::Failed(format!(
                "session event \"{}\" is surface-eligible and requires a surfaceOp marker",
                event.kind
            )));
        }
        let message = message_of(&event)?;
        let replaced = self
            .surface
            .apply(&event, &self.events)
            .map_err(SessionError::Failed)?;
        if replaced.is_empty() {
            self.messages.extend(message);
        } else {
            let mut by_seq: HashMap<u64, SurfaceMessage> = std::mem::take(&mut self.messages)
                .into_iter()
                .chain(message)
                .map(|message| (message.seq, message))
                .collect();
            self.messages = self
                .surface
                .nodes
                .iter()
                .filter_map(|seq| by_seq.remove(seq))
                .collect();
        }
        self.events.push(event);
        Ok(())
    }
}
