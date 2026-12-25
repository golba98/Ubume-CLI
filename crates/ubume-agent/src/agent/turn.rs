//! Turns and their steps. Reference: `dsh-agent-loop` (`turn`, `preStep`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use ubume_core::CancelToken;
use ubume_json::{Object, Value, json};

use super::companion::{NextStep, TurnEnd};
use super::inbox::Target;
use super::{Agent, Next, Work, title};
use crate::context::compaction::{self, At, Outcome};
use crate::context::instructions::{Seen, is_instructions, same_payload, sync_inbox};
use crate::context::prompt::{self, Variables};
use crate::event::{Event, NewEvent, step_data};
use crate::message::{Message, MessageSource};
use crate::session::SessionError;
use crate::stream::LlmFailure;

/// Why a turn cannot go on.
pub(super) enum Stop {
    Cancelled,
    Failed(LlmFailure),
}

impl From<String> for Stop {
    fn from(message: String) -> Stop {
        Stop::Failed(LlmFailure::new("UNKNOWN", message))
    }
}

impl From<SessionError> for Stop {
    fn from(error: SessionError) -> Stop {
        Stop::from(error.to_string())
    }
}

/// The turn that runs.
pub(super) struct Turn<'a> {
    pub agent: &'a Arc<Agent>,
    pub work: &'a mut Work,
    pub turn: u64,
    pub step: u64,
    pub cancel: CancelToken,
}

/// How far a turn got.
enum Course {
    /// It ran to its end; what still waits gets another turn.
    Ended(TurnEnd),
    /// It ended before its first step.
    Left(TurnEnd),
}

/// Runs one turn. Another one follows when it ended well and messages wait.
pub(super) fn run(agent: &Arc<Agent>, work: &mut Work) -> Next {
    let goes_on = one(agent, work);
    let mut state = agent.lock();
    if !goes_on || state.closed || state.inbox.is_empty() {
        let wake = agent.stop(&mut state);
        let closed = state.closed;
        drop(state);
        // What the last step brought up waits for whatever comes next, without waking it.
        if !closed && agent.project_touches(work).is_err() {
            agent.tell(|companion| companion.failed(agent));
        }
        return Next::Rest { wake };
    }
    if let Some(running) = &mut state.running {
        running.cancel = CancelToken::new();
        running.cause = None;
        running.wake = false;
    }
    Next::Turn
}

/// Runs one turn; whether another one may follow.
fn one(agent: &Arc<Agent>, work: &mut Work) -> bool {
    let (cancel, turn) = {
        let state = agent.lock();
        let Some(running) = &state.running else {
            return false;
        };
        (running.cancel.clone(), state.last_turn + 1)
    };
    if agent.cause().is_some() {
        return false;
    }
    let start = NewEvent::new("turn/start", json!({ "turn": turn }));
    if agent.session.append(start).is_err() {
        agent.tell(|companion| companion.failed(agent));
        return false;
    }
    agent.lock().last_turn = turn;
    let mut running = Turn {
        agent,
        work,
        turn,
        step: 0,
        cancel,
    };
    // A mistake in the program must not leave the agent at work for ever.
    let course = catch_unwind(AssertUnwindSafe(|| running.steps()))
        .unwrap_or_else(|_| Err(Stop::from("the agent stopped unexpectedly".to_string())));
    let cause = agent.cause();
    let (end, reason, more) = match course {
        Ok(Course::Ended(end)) => (end, plain(end), true),
        Ok(Course::Left(end)) => (end, plain(end), false),
        // Whatever failed after a cancellation failed because of it.
        Err(_) if cause.is_some() => {
            let reason = json!({ "kind": "aborted", "reason": cause });
            (TurnEnd::Aborted, reason, false)
        }
        Err(Stop::Cancelled) => (TurnEnd::Aborted, json!({ "kind": "aborted" }), false),
        Err(Stop::Failed(failure)) => {
            agent.tell(|companion| companion.failed(agent));
            let failure = ubume_json::to_value(&failure).unwrap_or_default();
            let reason = json!({ "kind": "error", "error": failure });
            (TurnEnd::Error, reason, false)
        }
    };
    let data = json!({ "turn": turn, "reason": reason });
    if agent
        .session
        .append(NewEvent::new("turn/end", data))
        .is_err()
    {
        agent.tell(|companion| companion.failed(agent));
        return false;
    }
    agent.tell(|companion| companion.turn_ended(agent, end));
    more
}

fn plain(end: TurnEnd) -> Value {
    let kind = match end {
        TurnEnd::Completed => "completed",
        TurnEnd::MaxTokens => "max-tokens",
        TurnEnd::Blocked => "blocked",
        TurnEnd::Aborted => "aborted",
        TurnEnd::Error => "error",
    };
    json!({ "kind": kind })
}

impl Turn<'_> {
    /// Fails once the turn has been cancelled.
    pub fn check(&self) -> Result<(), Stop> {
        if self.agent.cause().is_some() {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Adds an entry about this step to the log.
    pub fn log(&self, kind: &'static str, rest: Object) -> Result<Event, SessionError> {
        let data = step_data(self.turn, self.step, rest);
        self.agent.session.append(NewEvent::new(kind, data))
    }

    fn steps(&mut self) -> Result<Course, Stop> {
        let mut end: Option<TurnEnd> = None;
        let mut target = Target::NextTurn;
        loop {
            self.check()?;
            let Some(next) = self.prepare(target)? else {
                return Ok(Course::Left(TurnEnd::Blocked));
            };
            if next.messages.is_empty() {
                // Nothing may be left because a cancellation has just taken it.
                self.check()?;
                if let Some(end) = end {
                    return Ok(Course::Ended(end));
                }
                if self.step == 0 {
                    return Ok(Course::Left(TurnEnd::Completed));
                }
            }
            self.check()?;
            self.step += 1;
            self.log("step/start", Object::new())?;
            let outcome = self.whole_step(next);
            self.log("step/end", Object::new())?;
            let step_end = outcome?;
            // An answer that was cut off stays the reason, whatever follows it.
            if end != Some(TurnEnd::MaxTokens) {
                end = step_end;
            }
            self.check()?;
            let waits = !self.agent.lock().inbox.waiting(Target::NextStep).is_empty();
            if let Some(end) = end.filter(|_| !waits) {
                return Ok(Course::Ended(end));
            }
            target = Target::NextStep;
        }
    }

    /// Puts together what the next step starts with; None when it may not start.
    fn prepare(&mut self, target: Target) -> Result<Option<NextStep>, Stop> {
        let agent = self.agent;
        let session = &agent.session;
        let claimed = agent.lock().inbox.claim(session, target)?;
        for message in &claimed {
            agent.tell(|companion| companion.claimed(agent, message));
        }
        self.check()?;
        let variables = self.variables();
        let notes = agent.notes.clone();
        let context = session.with_log(|log| prompt::runtime_context(log, notes, variables))?;
        session.flush()?;
        if claimed
            .iter()
            .any(|message| message.source == MessageSource::User)
        {
            self.work.reminder.reset();
        }
        // The harness looks after a step's end, so what it finds is not claimed with the rest.
        agent.project_touches(self.work)?;
        self.make_room()?;
        let mut companions = agent.companions.iter();
        if !companions.all(|companion| companion.allows(agent, &claimed, &self.cancel)) {
            self.keep_instructions(&claimed)?;
            return Ok(None);
        }
        let mut next = NextStep {
            messages: claimed.iter().cloned().chain(context).collect(),
            starts_series: false,
        };
        let mut companions = agent.companions.iter().rev();
        if !companions.all(|companion| companion.prepares(agent, &claimed, &mut next, &self.cancel))
        {
            self.keep_instructions(&claimed)?;
            return Ok(None);
        }
        self.check()?;
        self.add_instructions(&claimed, &mut next)?;
        self.check()?;
        Ok(Some(next))
    }

    pub fn variables(&self) -> Variables<'_> {
        Variables {
            provider: &self.agent.route.provider,
            model: &self.agent.route.model,
            cwd: Some(&self.agent.context.cwd),
        }
    }

    /// Shortens the conversation when it has reached its share of the context window. A failure
    /// to do so does not end the turn: the request may still fit.
    fn make_room(&mut self) -> Result<(), Stop> {
        let agent = self.agent;
        let at = self.position();
        let outcome = compaction::before_step(&agent.session, at, &mut self.summarizer())?;
        if let Outcome::Failed(message) = outcome {
            eprintln!("step compaction failed: {message}");
        }
        self.check()
    }

    pub fn position(&self) -> At<'_> {
        At {
            context_window: self.agent.route.context_window,
            cancel: &self.cancel,
            overflow_retries: self.work.overflow_retries,
        }
    }

    /// Adds the instruction files the model does not have yet, right after the messages the
    /// step took from the inbox.
    fn add_instructions(&mut self, claimed: &[Message], next: &mut NextStep) -> Result<(), Stop> {
        // A turn with nothing to start with ends here; what there is to say goes on waiting.
        if self.step == 0 && next.messages.is_empty() {
            return Ok(self.keep_instructions(claimed)?);
        }
        let agent = self.agent;
        let seen = agent.session.with_log(Seen::of);
        let pending = agent.waiting(Target::NextStep);
        let instructions = &mut self.work.instructions;
        let desired = instructions.before_step(&seen, claimed, &pending);
        for message in pending.iter().filter(|message| is_instructions(message)) {
            agent.lock().inbox.remove(&agent.session, &message.id)?;
            agent.tell(|companion| companion.discarded(agent, message));
        }
        let entered = |new: &Message| next.messages.iter().any(|old| same_payload(old, new));
        let Some(desired) = desired.filter(|desired| !entered(desired)) else {
            return Ok(());
        };
        let taken = |message: &Message| claimed.iter().any(|old| old.id == message.id);
        let at = next.messages.iter().rposition(taken).map_or(0, |at| at + 1);
        next.messages.insert(at, desired);
        Ok(())
    }

    /// For a step that does not start: what there is to say waits in the inbox.
    fn keep_instructions(&mut self, claimed: &[Message]) -> Result<(), SessionError> {
        let agent = self.agent;
        let seen = agent.session.with_log(Seen::of);
        let pending = agent.waiting(Target::NextStep);
        let instructions = &mut self.work.instructions;
        let desired = instructions.before_step(&seen, claimed, &pending);
        agent.change_inbox(sync_inbox(&seen, claimed, &pending, desired))
    }

    /// The step between its two entries in the log.
    fn whole_step(&mut self, next: NextStep) -> Result<Option<TurnEnd>, Stop> {
        let agent = self.agent;
        for message in &next.messages {
            let entry = NewEvent::append("user/message", message.to_value());
            agent.session.append(entry)?;
            agent.tell(|companion| companion.admitted(agent, message));
        }
        title::ensure(&agent.session)?;
        self.ask(next.starts_series)
    }
}
