//! Messages that wait for the agent. Reference: `dsh-agent` (`Inbox`).
//!
//! Every change is an entry of the session's log, so a message that was accepted is not lost
//! when the process ends before the agent got to it.

use ubume_json::{Object, Value};

use crate::event::NewEvent;
use crate::message::Message;
use crate::session::{LiveSession, SessionError, SessionLog};

ubume_core::string_enum! {
    /// When a waiting message is taken up.
    pub enum Target {
        /// At the start of a turn, one message for each turn.
        NextTurn = "next-turn",
        /// With the next step, whichever turn it belongs to.
        NextStep = "next-step",
    }
}

/// The messages that wait, in order.
#[derive(Debug, Default)]
pub struct Inbox {
    next_turn: Vec<Message>,
    next_step: Vec<Message>,
}

impl Inbox {
    /// What was still waiting when the log ended. Entries a session was started with belong to
    /// the session they were copied from.
    pub fn from_log(log: &SessionLog) -> Result<Inbox, SessionError> {
        let copied = log.header().seed_length.unwrap_or(0);
        let mut inbox = Inbox::default();
        for event in log.events() {
            if event.seq < copied || event.kind != "agent/inbox/spliced" {
                continue;
            }
            inbox.replay(&event.data).ok_or_else(|| {
                let seq = event.seq;
                SessionError::Failed(format!(
                    "invalid persisted inbox splice at session seq {seq}"
                ))
            })?;
        }
        Ok(inbox)
    }

    /// Repeats one logged change; None when it does not fit.
    fn replay(&mut self, data: &Value) -> Option<()> {
        let count = |key: &str| match data.get(key) {
            None => Some(0),
            Some(value) => usize::try_from(value.as_u64()?).ok(),
        };
        let messages = data.get("inserted")?.as_array()?;
        let inserted = messages
            .iter()
            .map(|message| Message::from_value(message).ok())
            .collect::<Option<Vec<_>>>()?;
        let (start, removed) = (count("start")?, count("removedCount")?);
        let list = self.list(Target::from_id(data.get("target")?.as_str()?)?);
        let end = start
            .checked_add(removed)
            .filter(|end| *end <= list.len())?;
        list.splice(start..end, inserted);
        Some(())
    }

    fn list(&mut self, target: Target) -> &mut Vec<Message> {
        match target {
            Target::NextTurn => &mut self.next_turn,
            Target::NextStep => &mut self.next_step,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.next_turn.is_empty() && self.next_step.is_empty()
    }

    /// The messages waiting for `target`.
    pub fn waiting(&self, target: Target) -> &[Message] {
        match target {
            Target::NextTurn => &self.next_turn,
            Target::NextStep => &self.next_step,
        }
    }

    /// Adds messages at the end, or in front of the others.
    pub fn insert(
        &mut self,
        session: &LiveSession,
        target: Target,
        in_front: bool,
        messages: Vec<Message>,
    ) -> Result<(), SessionError> {
        let start = if in_front {
            0
        } else {
            self.waiting(target).len()
        };
        self.splice(session, target, start, 0, messages, false)?;
        Ok(())
    }

    /// Takes what the next step starts with: everything meant for it and, at the start of a
    /// turn, one message for the turn.
    pub fn claim(
        &mut self,
        session: &LiveSession,
        target: Target,
    ) -> Result<Vec<Message>, SessionError> {
        let count = self.next_step.len();
        let mut claimed = self.splice(session, Target::NextStep, 0, count, Vec::new(), false)?;
        if target == Target::NextTurn {
            let count = self.next_turn.len().min(1);
            claimed.extend(self.splice(session, target, 0, count, Vec::new(), false)?);
        }
        Ok(claimed)
    }

    /// Gives up everything that waits and returns it.
    pub fn clear(&mut self, session: &LiveSession) -> Result<Vec<Message>, SessionError> {
        let mut dropped = Vec::new();
        for target in [Target::NextStep, Target::NextTurn] {
            let count = self.waiting(target).len();
            dropped.extend(self.splice(session, target, 0, count, Vec::new(), true)?);
        }
        Ok(dropped)
    }

    /// Gives up the message `id`; whether it was waiting.
    pub fn remove(&mut self, session: &LiveSession, id: &str) -> Result<bool, SessionError> {
        for target in [Target::NextTurn, Target::NextStep] {
            let waiting = self.waiting(target);
            if let Some(index) = waiting.iter().position(|message| message.id == id) {
                self.splice(session, target, index, 1, Vec::new(), true)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Puts `message` where the message `id` waits; whether that one was still waiting.
    pub fn replace(
        &mut self,
        session: &LiveSession,
        id: &str,
        message: Message,
    ) -> Result<bool, SessionError> {
        for target in [Target::NextTurn, Target::NextStep] {
            let waiting = self.waiting(target);
            if let Some(index) = waiting.iter().position(|message| message.id == id) {
                self.splice(session, target, index, 1, vec![message], true)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Changes one list, in the log first. `canceled` says that the removed messages will not
    /// be used.
    fn splice(
        &mut self,
        session: &LiveSession,
        target: Target,
        start: usize,
        remove: usize,
        inserted: Vec<Message>,
        canceled: bool,
    ) -> Result<Vec<Message>, SessionError> {
        if remove == 0 && inserted.is_empty() {
            return Ok(Vec::new());
        }
        let known = self.next_turn.iter().chain(&self.next_step);
        let known: Vec<&str> = known.map(|message| message.id.as_str()).collect();
        if let Some(twice) = inserted.iter().find(|new| known.contains(&new.id.as_str())) {
            let id = &twice.id;
            return Err(SessionError::Failed(format!(
                "message \"{id}\" is already pending"
            )));
        }
        let mut data = Object::new();
        data.insert("target".into(), target.id().into());
        data.insert("start".into(), start.into());
        if remove > 0 {
            data.insert("removedCount".into(), remove.into());
        }
        let values: Value = inserted.iter().map(Message::to_value).collect();
        data.insert("inserted".into(), values);
        if canceled && remove > 0 {
            data.insert("outcome".into(), "canceled".into());
        }
        session.append(NewEvent::new("agent/inbox/spliced", Value::Object(data)))?;
        let list = self.list(target);
        Ok(list.splice(start..start + remove, inserted).collect())
    }
}
