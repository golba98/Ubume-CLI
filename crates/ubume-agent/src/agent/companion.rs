//! What accompanies an agent's work without being part of the loop: goals, skills and the
//! notices about ended jobs. In the harness these are plugins listening to the agent's events.

use std::sync::Arc;

use ubume_core::CancelToken;

use super::Agent;
use super::inbox::Target;
use crate::message::Message;

/// How a turn ended, as far as a companion wants to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    Completed,
    /// The last answer was cut off at its token limit.
    MaxTokens,
    /// A companion did not allow the step.
    Blocked,
    Aborted,
    Error,
}

/// A step that is about to start.
#[derive(Debug, Default)]
pub struct NextStep {
    /// What is added to the conversation, in order.
    pub messages: Vec<Message>,
    /// Whether the request begins a new series: the log then says so.
    pub starts_series: bool,
}

/// Follows one or more agents. Everything has a default that does nothing.
///
/// The methods are called in the order things happen and never while the agent is locked, so
/// they may send it messages.
pub trait Companion: Send + Sync {
    /// The agent is ready. `resumed`: its session was read back from its log.
    fn started(&self, _agent: &Arc<Agent>, _resumed: bool) {}

    /// A message has been put into the inbox.
    fn inserted(&self, _agent: &Arc<Agent>, _target: Target, _message: &Message) {}

    /// The next step has taken a message out of the inbox.
    fn claimed(&self, _agent: &Arc<Agent>, _message: &Message) {}

    /// A message was given up before any step took it.
    fn discarded(&self, _agent: &Arc<Agent>, _message: &Message) {}

    /// A message has become part of the conversation.
    fn admitted(&self, _agent: &Arc<Agent>, _message: &Message) {}

    /// Whether a step may start with `messages`. If not, the turn ends here.
    fn allows(&self, _agent: &Arc<Agent>, _messages: &[Message], _cancel: &CancelToken) -> bool {
        true
    }

    /// Adds to a step that may start. `claimed` are the messages it took from the inbox. False
    /// ends the turn after all. The companions are asked in reverse order.
    fn prepares(
        &self,
        _agent: &Arc<Agent>,
        _claimed: &[Message],
        _step: &mut NextStep,
        _cancel: &CancelToken,
    ) -> bool {
        true
    }

    /// Why a tool call that everyone else allows may not run; None when it may.
    fn refuses(&self, _agent: &Agent, _tool: &str) -> Option<String> {
        None
    }

    /// Something went wrong that ends the turn, or kept it from starting.
    fn failed(&self, _agent: &Arc<Agent>) {}

    /// The end of a turn is in the log.
    fn turn_ended(&self, _agent: &Arc<Agent>, _end: TurnEnd) {}

    /// The agent has run out of work.
    fn idle(&self, _agent: &Arc<Agent>) {}

    /// The agent is being closed; nothing it is sent is used any more.
    fn closed(&self, _agent: &Arc<Agent>) {}
}
