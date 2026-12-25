//! Keeps an agent working on its goal: when it rests with an active, armed goal, it is sent the
//! next round. References: `dsh-goal-round-driver` and the activation of `dsh-goal`.
//!
//! Locks: `changing` is taken first and held while a goal is read and changed; the session's
//! log and `states` are taken inside it, never one inside the other. Nothing else is called
//! with `states` held.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ubume_core::{CancelToken, Clock};

use super::state::{self, Change, Goal, GoalRef, Phase};
use crate::agent::companion::{Companion, NextStep, TurnEnd};
use crate::agent::inbox::Target;
use crate::agent::{Agent, Agents};
use crate::event::NewEvent;
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::session::SessionError;
use crate::tool::ToolError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Queued,
    Claimed,
    Admitted,
}

/// The round that was sent to the agent.
struct Attempt {
    goal: GoalRef,
    round: u64,
    message: String,
    content: Vec<ContentBlock>,
    stage: Stage,
    cancelled: bool,
    stale: bool,
    /// Its step may start as far as the driver is concerned.
    passed: bool,
}

/// What is known of one agent besides its log.
#[derive(Default)]
struct State {
    /// Whether rounds may continue. Only in memory: a session that is read back waits for a
    /// person to resume its goal.
    armed: bool,
    attempt: Option<Attempt>,
    /// Someone else's message waits for a turn.
    competing: bool,
    /// The goal or a round changed, and that is to be on disk before the next round.
    checkpoint: bool,
    requested: bool,
    driving: bool,
}

/// The round a message asks for, if it is one.
fn round_of(message: &Message) -> Option<(GoalRef, u64)> {
    let MessageSource::Other(source) = &message.source else {
        return None;
    };
    if source.get("kind")? != "goal" {
        return None;
    }
    let number = |key: &str| source.get(key)?.as_u64();
    let goal = GoalRef {
        id: source.get("goalId")?.as_str()?.to_string(),
        revision: number("revision")?,
    };
    Some((goal, number("round")?)).filter(|(_, round)| *round > 0)
}

impl Attempt {
    fn same_round(&self, goal: &GoalRef, round: u64) -> bool {
        self.goal == *goal && self.round == round
    }

    fn is(&self, message: &Message) -> bool {
        round_of(message).is_some_and(|(goal, round)| self.same_round(&goal, round))
            && message.content == self.content
    }
}

/// The goals of this process's agents.
pub struct Goals {
    agents: Arc<Agents>,
    clock: Arc<dyn Clock>,
    changing: Mutex<()>,
    states: Mutex<HashMap<String, State>>,
    stopping: AtomicBool,
}

impl Goals {
    pub fn new(agents: Arc<Agents>, clock: Arc<dyn Clock>) -> Goals {
        Goals {
            agents,
            clock,
            changing: Mutex::new(()),
            states: Mutex::default(),
            stopping: AtomicBool::new(false),
        }
    }

    pub fn agents(&self) -> &Agents {
        &self.agents
    }

    pub fn now(&self) -> u64 {
        self.clock.now_ms() as u64
    }

    fn states(&self) -> MutexGuard<'_, HashMap<String, State>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with<T>(&self, agent: &Agent, look: impl FnOnce(&mut State) -> T) -> T {
        let mut states = self.states();
        look(states.entry(agent.id().to_string()).or_default())
    }

    pub fn is_armed(&self, agent: &Agent) -> bool {
        self.with(agent, |state| state.armed)
    }

    fn disarm(&self, agent: &Agent) {
        self.with(agent, |state| state.armed = false);
    }

    fn goal(agent: &Agent) -> Result<Option<Goal>, String> {
        agent.session().with_log(|log| state::fold(log.events()))
    }

    /// Lets `decide` read the goal and writes the change it makes, if any, to the log. No other
    /// change comes between the two.
    pub fn change<T, E: From<String>>(
        &self,
        agent: &Arc<Agent>,
        decide: impl FnOnce() -> Result<(T, Option<Change>), E>,
    ) -> Result<T, E> {
        let changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let (result, change) = decide()?;
        let Some(change) = change else {
            return Ok(result);
        };
        let entry = NewEvent::new("goal/change", change.data());
        let appended = agent.session().append(entry);
        appended.map_err(|error| error.to_string())?;
        self.with(agent, |state| {
            state.armed = change.armed;
            state.checkpoint = true;
        });
        drop(changing);
        self.drive_soon(agent);
        Ok(result)
    }

    /// A change the driver makes itself.
    fn move_goal(
        &self,
        agent: &Arc<Agent>,
        decide: impl FnOnce(Option<&Goal>, u64) -> Result<Change, ToolError>,
    ) -> Result<(), String> {
        let result = self.change(agent, || {
            let goal = Goals::goal(agent)?;
            Ok(((), Some(decide(goal.as_ref(), self.now())?)))
        });
        result.map_err(|error: ToolError| error.message)
    }

    fn live(&self, agent: &Arc<Agent>) -> bool {
        let found = self.agents.get(agent.id());
        found.is_some_and(|found| Arc::ptr_eq(&found, agent))
    }

    fn ready(&self, agent: &Arc<Agent>) -> bool {
        !self.stopping.load(Ordering::SeqCst)
            && self.live(agent)
            && !agent.is_running()
            && !self.with(agent, |state| state.competing)
    }

    /// Looks for a next round, now or right after the look that is under way.
    fn drive_soon(&self, agent: &Arc<Agent>) {
        let busy = self.with(agent, |state| {
            state.requested = true;
            std::mem::replace(&mut state.driving, true)
        });
        if busy {
            return;
        }
        loop {
            let again = self.with(agent, |state| {
                let again = state.requested && !self.stopping.load(Ordering::SeqCst);
                state.requested = false;
                state.driving = again;
                again
            });
            if !again {
                return;
            }
            if let Err(error) = self.drive(agent) {
                eprintln!(
                    "goal-round-driver: driver failed for agent \"{}\": {error}",
                    agent.id()
                );
                self.disarm(agent);
            }
        }
    }

    /// Finishes with the last round and then sends at most one more.
    fn drive(&self, agent: &Arc<Agent>) -> Result<(), String> {
        if !self.ready(agent) {
            return Ok(());
        }
        if self.with(agent, |state| std::mem::take(&mut state.checkpoint)) {
            if let Err(error) = agent.session().flush() {
                eprintln!(
                    "goal-round-driver: durability checkpoint failed for agent \"{}\": {error}",
                    agent.id()
                );
                self.disarm(agent);
                return Ok(());
            }
            if !self.ready(agent) || self.with(agent, |state| state.checkpoint) {
                return Ok(());
            }
        }
        let finished = self.with(agent, |state| {
            let finished = state.attempt.take().is_some();
            state.checkpoint |= finished;
            state.requested |= finished;
            finished
        });
        if finished {
            return Ok(());
        }
        let Some(goal) = Goals::goal(agent)? else {
            return Ok(());
        };
        if goal.phase != Phase::Active || !self.is_armed(agent) {
            return Ok(());
        }
        let wanted = goal.reference();
        if goal.rounds_started >= goal.max_rounds {
            let limit = goal.max_rounds;
            let message = format!("Goal reached its configured limit of {limit} rounds.");
            return self.move_goal(agent, |goal, now| {
                state::block(goal, &wanted, "round-limit", &message, now)
            });
        }
        self.send_round(agent, &goal)
    }

    fn send_round(&self, agent: &Arc<Agent>, goal: &Goal) -> Result<(), String> {
        let round = goal.rounds_started + 1;
        let prompt = state::round_prompt(&goal.objective, round, goal.max_rounds);
        let content = vec![ContentBlock::text(prompt)];
        let mut source = ubume_json::Object::new();
        source.insert("kind".into(), "goal".into());
        source.insert("goalId".into(), goal.id.as_str().into());
        source.insert("revision".into(), goal.revision.into());
        source.insert("round".into(), round.into());
        let message = Message::new(Role::User, content.clone(), MessageSource::Other(source));
        let attempt = Attempt {
            goal: goal.reference(),
            round,
            message: message.id.clone(),
            content,
            stage: Stage::Queued,
            cancelled: false,
            stale: false,
            passed: false,
        };
        self.with(agent, |state| state.attempt = Some(attempt));
        match agent.followup(message) {
            Ok(activity) => activity.start(),
            Err(error) => {
                self.with(agent, |state| state.attempt = None);
                // Only an agent that is being closed refuses a message here; its goal is not
                // at fault and stays as it is.
                if matches!(&error, SessionError::Failed(text) if text == "the session is closed") {
                    self.disarm(agent);
                    return Ok(());
                }
                eprintln!(
                    "goal-round-driver: could not queue round {round} for agent \"{}\": {error}",
                    agent.id()
                );
                let wanted = goal.reference();
                if self.is_armed(agent) {
                    let message = format!("Could not queue goal round {round}: {error}");
                    return self.move_goal(agent, |goal, now| {
                        state::block(goal, &wanted, "queue-failed", &message, now)
                    });
                }
            }
        }
        Ok(())
    }

    /// Whether the claimed round still is the one to run.
    fn valid(&self, agent: &Arc<Agent>, message: &Message) -> bool {
        let Some((source, round)) = round_of(message) else {
            return false;
        };
        let goal = match Goals::goal(agent) {
            Ok(goal) => goal,
            Err(error) => {
                eprintln!(
                    "goal-round-driver: step check failed for agent \"{}\": {error}",
                    agent.id()
                );
                self.disarm(agent);
                return false;
            }
        };
        let Some(goal) = goal else { return false };
        let live = !self.stopping.load(Ordering::SeqCst) && self.live(agent);
        self.with(agent, |state| {
            let reserved = state.attempt.as_ref().is_some_and(|attempt| {
                attempt.stage == Stage::Claimed && !attempt.stale && attempt.is(message)
            });
            live && reserved
                && state.armed
                && goal.reference() == source
                && goal.phase == Phase::Active
                && round == goal.rounds_started + 1
        })
    }

    /// Blocks the goal whose round was refused, so that it is not sent again and again. A goal
    /// that has changed since keeps its own state.
    fn reject(&self, agent: &Arc<Agent>, wanted: &GoalRef) {
        let goal = Goals::goal(agent).ok().flatten();
        let unchanged =
            goal.is_some_and(|goal| goal.reference() == *wanted && goal.phase == Phase::Active);
        if !unchanged || !self.is_armed(agent) {
            return;
        }
        let message = "Goal round was rejected before entering its step.";
        let blocked = self.move_goal(agent, |goal, now| {
            state::block(goal, wanted, "prompt-rejected", message, now)
        });
        if let Err(error) = blocked {
            eprintln!(
                "goal-round-driver: could not block the rejected goal of agent \"{}\": {error}",
                agent.id()
            );
            self.disarm(agent);
        }
    }

    /// Puts what a refused step had taken besides the round back for the next step.
    fn restore(agent: &Arc<Agent>, messages: &[Message], round: &str) {
        // From the last to the first, each in front, which leaves them in their order.
        for message in messages.iter().rev() {
            let marker = matches!(&message.source, MessageSource::Other(source)
                if source.get("kind").is_some_and(|kind| kind == "goal")
                    && source.get("round").and_then(|round| round.as_u64()) == Some(0));
            let waiting = |target| {
                let waiting = agent.waiting(target);
                waiting.iter().any(|other| other.id == message.id)
            };
            if message.id == round
                || marker
                || waiting(Target::NextStep)
                || waiting(Target::NextTurn)
            {
                continue;
            }
            if let Err(error) = agent.put_back(Target::NextStep, message.clone()) {
                eprintln!("goal-round-driver: a message could not be put back: {error}");
            }
        }
    }

    /// Gives up every goal's right to continue: the program stops.
    pub fn close(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        for state in self.states().values_mut() {
            state.armed = false;
        }
    }

    fn mine(&self, agent: &Agent, message: &Message, change: impl FnOnce(&mut Attempt)) {
        self.with(agent, |state| {
            if let Some(attempt) = state.attempt.as_mut().filter(|a| a.is(message)) {
                change(attempt);
            }
        });
    }
}

impl Companion for Goals {
    fn started(&self, agent: &Arc<Agent>, _resumed: bool) {
        self.with(agent, |state| {
            state.armed = false;
            state.attempt = None;
            state.competing = false;
            state.checkpoint = false;
        });
    }

    fn inserted(&self, agent: &Arc<Agent>, target: Target, message: &Message) {
        if target != Target::NextTurn {
            return;
        }
        self.with(agent, |state| {
            if state.attempt.as_ref().is_some_and(|a| a.is(message)) {
                return;
            }
            state.competing = true;
            if let Some(attempt) = &mut state.attempt
                && attempt.stage == Stage::Queued
            {
                attempt.stale = true;
            }
        });
    }

    fn claimed(&self, agent: &Arc<Agent>, message: &Message) {
        self.mine(agent, message, |attempt| attempt.stage = Stage::Claimed);
    }

    fn discarded(&self, agent: &Arc<Agent>, message: &Message) {
        self.mine(agent, message, |attempt| attempt.cancelled = true);
    }

    fn admitted(&self, agent: &Arc<Agent>, message: &Message) {
        self.with(agent, |state| {
            if let Some(attempt) = &mut state.attempt
                && attempt.message == message.id
            {
                attempt.stage = Stage::Admitted;
            }
        });
    }

    fn allows(&self, agent: &Arc<Agent>, messages: &[Message], _cancel: &CancelToken) -> bool {
        let Some(submitted) = messages.iter().find(|m| round_of(m).is_some()) else {
            return true;
        };
        if self.valid(agent, submitted) {
            self.mine(agent, submitted, |attempt| attempt.passed = true);
            return true;
        }
        let round = round_of(submitted);
        self.with(agent, |state| {
            let same = |a: &Attempt| {
                let mut round = round.iter();
                round.any(|(goal, number)| a.same_round(goal, *number))
            };
            if state.attempt.as_ref().is_some_and(same) {
                state.attempt = None;
            }
        });
        Goals::restore(agent, messages, &submitted.id);
        false
    }

    fn prepares(
        &self,
        agent: &Arc<Agent>,
        claimed: &[Message],
        step: &mut NextStep,
        cancel: &CancelToken,
    ) -> bool {
        let Some(submitted) = claimed.iter().find(|m| round_of(m).is_some()) else {
            return true;
        };
        if cancel.is_cancelled() {
            Goals::restore(agent, &step.messages, &submitted.id);
            return true;
        }
        if !self.valid(agent, submitted) {
            self.with(agent, |state| state.attempt = None);
            Goals::restore(agent, &step.messages, &submitted.id);
            return false;
        }
        step.starts_series = true;
        true
    }

    fn failed(&self, agent: &Arc<Agent>) {
        self.disarm(agent);
    }

    fn turn_ended(&self, agent: &Arc<Agent>, end: TurnEnd) {
        match end {
            TurnEnd::MaxTokens => self.disarm(agent),
            TurnEnd::Aborted => self.with(agent, |state| match &mut state.attempt {
                Some(attempt) if attempt.stage != Stage::Queued => attempt.cancelled = true,
                _ => state.armed = false,
            }),
            // Another companion refused the step of a round the driver had let through.
            TurnEnd::Blocked => {
                let refused = self.with(agent, |state| {
                    let refused = |a: &Attempt| a.passed && a.stage == Stage::Claimed;
                    state.attempt.take_if(|a| refused(a))
                });
                if let Some(attempt) = refused {
                    self.reject(agent, &attempt.goal);
                }
            }
            TurnEnd::Completed | TurnEnd::Error => {}
        }
    }

    fn idle(&self, agent: &Arc<Agent>) {
        let goal = Goals::goal(agent).ok().flatten();
        let active = goal.filter(|goal| goal.phase == Phase::Active);
        let interrupted = self.with(agent, |state| {
            state.competing = false;
            let interrupted = state
                .attempt
                .as_ref()
                .is_some_and(|a| a.stage != Stage::Admitted || a.cancelled);
            let interrupted = interrupted && state.armed && active.is_some();
            if interrupted {
                state.attempt = None;
            }
            interrupted
        });
        if let Some(goal) = active.filter(|_| interrupted) {
            let wanted = goal.reference();
            let paused = self.move_goal(agent, |goal, now| state::pause(goal, &wanted, now));
            if let Err(error) = paused {
                eprintln!(
                    "goal-round-driver: could not pause cancelled goal for agent \"{}\": {error}",
                    agent.id()
                );
                self.disarm(agent);
            }
        }
        self.drive_soon(agent);
    }

    fn closed(&self, agent: &Arc<Agent>) {
        self.states().remove(agent.id());
    }
}
