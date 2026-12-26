//! The goal of a session: folded from its log, changed by one revision at a time, and what
//! the three goal tools do with it. References: `dsh-goal`, `dsh-tool-goal` and the prompt of
//! `dsh-goal-round-driver`. Nothing here holds state, so every rule can be replayed.

use std::collections::HashSet;

use ubume_json::{Object, Value, json};
use ubume_text::js;

use crate::event::Event;
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::tool::ToolError;

/// The round cap of a goal that was created without one.
const DEFAULT_MAX_ROUNDS: u64 = 256;
/// How many goal rounds pass before the model may call a goal blocked.
const BLOCKED_AFTER: u64 = 3;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

ubume_core::string_enum! {
    pub enum Phase {
        Active = "active",
        Paused = "paused",
        Blocked = "blocked",
        Complete = "complete",
    }
}

ubume_core::string_enum! {
    /// What a `goal/change` entry did.
    pub enum Operation {
        Create = "create",
        Edit = "edit",
        Pause = "pause",
        Resume = "resume",
        Complete = "complete",
        Block = "block",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockedReason {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub id: String,
    pub revision: u64,
    pub objective: String,
    pub phase: Phase,
    pub max_rounds: u64,
    pub blocked_reason: Option<BlockedReason>,
    pub rounds_started: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

/// One change to a goal, ready for the log.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub operation: Operation,
    pub goal: Goal,
    /// Whether rounds may continue after it.
    pub armed: bool,
}

impl Change {
    /// The data of its `goal/change` entry.
    pub fn data(&self) -> Value {
        let goal = &self.goal;
        let mut snapshot = Object::new();
        snapshot.insert("id".into(), goal.id.as_str().into());
        snapshot.insert("revision".into(), goal.revision.into());
        snapshot.insert("objective".into(), goal.objective.as_str().into());
        snapshot.insert("phase".into(), goal.phase.id().into());
        snapshot.insert("maxGoalRounds".into(), goal.max_rounds.into());
        if let Some(reason) = &goal.blocked_reason {
            let reason = json!({ "code": reason.code, "message": reason.message });
            snapshot.insert("blockedReason".into(), reason);
        }
        json!({
            "kind": "goal/change",
            "version": 1,
            "operation": self.operation.id(),
            "goal": snapshot,
            "roundsStarted": goal.rounds_started,
            "createdAt": goal.created_at,
            "updatedAt": goal.updated_at,
        })
    }
}

/// What a tool tells the model about the goal.
pub fn view(goal: Option<&Goal>, armed: bool) -> Value {
    let Some(goal) = goal else {
        return json!({ "goal": null });
    };
    let mut shown = Object::new();
    shown.insert("id".into(), goal.id.as_str().into());
    shown.insert("revision".into(), goal.revision.into());
    shown.insert("objective".into(), goal.objective.as_str().into());
    shown.insert("phase".into(), goal.phase.id().into());
    shown.insert("roundsStarted".into(), goal.rounds_started.into());
    shown.insert("maxGoalRounds".into(), goal.max_rounds.into());
    if let Some(reason) = &goal.blocked_reason {
        let reason = json!({ "code": reason.code, "message": reason.message });
        shown.insert("blockedReason".into(), reason);
    }
    let activation = if armed { "armed" } else { "disarmed" };
    json!({ "goal": shown, "activation": activation })
}

// The fold.

fn safe_integer(value: Option<&Value>) -> Option<f64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE).then_some(number)
}

fn positive(value: Option<&Value>, field: &str) -> Result<u64, String> {
    safe_integer(value)
        .filter(|number| *number >= 1.0)
        .map(|number| number as u64)
        .ok_or_else(|| format!("goal change {field} must be a positive safe integer"))
}

fn non_negative(value: Option<&Value>, field: &str) -> Result<u64, String> {
    safe_integer(value)
        .filter(|number| *number >= 0.0)
        .map(|number| number as u64)
        .ok_or_else(|| format!("goal change {field} must be a non-negative safe integer"))
}

fn sorted_keys(record: &Object) -> String {
    let mut keys: Vec<&str> = record.keys().map(String::as_str).collect();
    // JavaScript sorts by UTF-16 units.
    keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    keys.join(",")
}

/// `String(value)`.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => js::number_to_string(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(Value::Array(items)) => {
            let items = items.iter().map(|item| match item {
                Value::Null => String::new(),
                item => js_string(Some(item)),
            });
            items.collect::<Vec<_>>().join(",")
        }
    }
}

/// `^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$`.
fn is_kebab(code: &str) -> bool {
    let word = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    };
    code.starts_with(|first: char| first.is_ascii_lowercase()) && code.split('-').all(word)
}

fn normalized(value: Option<&Value>) -> Option<&str> {
    let text = value?.as_str()?;
    (!text.is_empty() && js::trim(text) == text).then_some(text)
}

fn decode_reason(value: Option<&Value>) -> Result<BlockedReason, String> {
    let record = value
        .and_then(Value::as_object)
        .filter(|record| sorted_keys(record) == "code,message")
        .ok_or("goal change goal.blockedReason must have exactly code and message fields")?;
    let code = record["code"]
        .as_str()
        .filter(|code| is_kebab(code))
        .ok_or("goal change goal.blockedReason.code must be lower-kebab-case")?;
    let message = normalized(record.get("message"))
        .ok_or("goal change goal.blockedReason.message must be non-empty and normalized")?;
    Ok(BlockedReason {
        code: code.to_string(),
        message: message.to_string(),
    })
}

/// The snapshot of a change; its counters and times are filled in by the caller.
fn decode_snapshot(value: Option<&Value>) -> Result<Goal, String> {
    let record = value
        .and_then(Value::as_object)
        .ok_or("goal change goal must be a record")?;
    let id = record
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("goal change goal.id must be a non-empty string")?;
    let objective = normalized(record.get("objective"))
        .ok_or("goal change goal.objective must be non-empty and normalized")?;
    let phase = record
        .get("phase")
        .and_then(Value::as_str)
        .and_then(Phase::from_id)
        .ok_or("goal change goal.phase is invalid")?;
    let blocked = phase == Phase::Blocked;
    let expected = if blocked {
        "blockedReason,id,maxGoalRounds,objective,phase,revision"
    } else {
        "id,maxGoalRounds,objective,phase,revision"
    };
    if sorted_keys(record) != expected {
        return Err(format!(
            "goal change goal for phase {} must have exactly {expected} fields",
            phase.id()
        ));
    }
    Ok(Goal {
        id: id.to_string(),
        revision: positive(record.get("revision"), "goal.revision")?,
        objective: objective.to_string(),
        phase,
        max_rounds: positive(record.get("maxGoalRounds"), "goal.maxGoalRounds")?,
        blocked_reason: blocked
            .then(|| decode_reason(record.get("blockedReason")))
            .transpose()?,
        rounds_started: 0,
        created_at: 0,
        updated_at: 0,
    })
}

#[derive(Default)]
struct Fold {
    goal: Option<Goal>,
    seen: HashSet<String>,
}

fn next_revision(current: &Goal, id: &str, revision: u64, operation: &str) -> Result<(), String> {
    if id != current.id || revision != current.revision + 1 {
        return Err(format!(
            "goal {operation} must advance the current goal by one revision"
        ));
    }
    Ok(())
}

impl Fold {
    fn change(&mut self, data: &Value, seq: u64) -> Result<(), String> {
        let record = data
            .as_object()
            .filter(|record| record.get("kind").and_then(Value::as_str) == Some("goal/change"))
            .ok_or_else(|| format!("goal change at session event {seq} has an invalid kind"))?;
        if record.get("version").and_then(Value::as_f64) != Some(1.0) {
            let version = js_string(record.get("version"));
            return Err(format!("unsupported goal change version {version}"));
        }
        let operation = record.get("operation").and_then(Value::as_str);
        if operation == Some("clear") {
            return self.clear(record);
        }
        let operation = operation
            .and_then(Operation::from_id)
            .ok_or("goal change operation is invalid")?;
        let allowed = "createdAt,goal,kind,operation,roundsStarted,updatedAt,version";
        if sorted_keys(record) != allowed {
            return Err(format!(
                "goal snapshot change must have exactly {allowed} fields"
            ));
        }
        let created_at = non_negative(record.get("createdAt"), "createdAt")?;
        let updated_at = non_negative(record.get("updatedAt"), "updatedAt")?;
        if updated_at < created_at {
            return Err("goal change updatedAt cannot precede createdAt".into());
        }
        let mut next = decode_snapshot(record.get("goal"))?;
        next.rounds_started = non_negative(record.get("roundsStarted"), "roundsStarted")?;
        next.created_at = created_at;
        next.updated_at = updated_at;
        if operation == Operation::Create {
            let replaces = |goal: &Goal| goal.phase != Phase::Complete;
            if next.revision != 1
                || next.phase != Phase::Active
                || next.rounds_started != 0
                || self.goal.as_ref().is_some_and(replaces)
                || self.seen.contains(&next.id)
            {
                return Err(
                    "goal create requires a fresh active revision-one goal with zero rounds".into(),
                );
            }
            self.seen.insert(next.id.clone());
        } else {
            let current = self
                .goal
                .as_ref()
                .ok_or_else(|| format!("goal {} requires a current goal", operation.id()))?;
            check_transition(current, &next, operation)?;
        }
        self.goal = Some(next);
        Ok(())
    }

    fn clear(&mut self, record: &Object) -> Result<(), String> {
        let allowed = "cleared,clearedAt,kind,operation,version";
        if sorted_keys(record) != allowed {
            return Err(format!(
                "goal clear change must have exactly {allowed} fields"
            ));
        }
        let cleared = record
            .get("cleared")
            .and_then(Value::as_object)
            .filter(|cleared| sorted_keys(cleared) == "id,revision")
            .ok_or("goal clear tombstone must have exactly id and revision fields")?;
        let id = cleared["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("goal clear tombstone id must be a non-empty string")?;
        let revision = positive(cleared.get("revision"), "cleared.revision")?;
        let cleared_at = non_negative(record.get("clearedAt"), "clearedAt")?;
        let current = self
            .goal
            .as_ref()
            .ok_or("goal clear requires a current goal")?;
        next_revision(current, id, revision, "clear")?;
        if cleared_at < current.updated_at {
            return Err("goal clear timestamp cannot precede the current goal update".into());
        }
        self.goal = None;
        Ok(())
    }

    /// A message that starts a round counts it.
    fn round(&mut self, source: &Value, seq: u64) -> Result<(), String> {
        let id = source.get("goalId").and_then(Value::as_str);
        let at_least_one =
            |key: &str| safe_integer(source.get(key)).filter(|number| *number >= 1.0);
        let (Some(id), Some(revision), Some(round)) = (
            id.filter(|id| !id.is_empty()),
            at_least_one("revision"),
            at_least_one("round"),
        ) else {
            return Err("goal message source is invalid".into());
        };
        match &mut self.goal {
            Some(goal)
                if goal.phase == Phase::Active
                    && goal.id == id
                    && goal.revision as f64 == revision
                    && (goal.rounds_started + 1) as f64 == round
                    && round <= goal.max_rounds as f64 =>
            {
                goal.rounds_started += 1;
                Ok(())
            }
            _ => Err(format!(
                "goal round at session event {seq} is not the next admitted round of the active goal"
            )),
        }
    }
}

fn check_transition(current: &Goal, next: &Goal, operation: Operation) -> Result<(), String> {
    let name = operation.id();
    next_revision(current, &next.id, next.revision, name)?;
    if next.created_at != current.created_at
        || next.updated_at < current.updated_at
        || next.rounds_started != current.rounds_started
    {
        return Err(format!(
            "goal {name} does not preserve the current counters and timestamps"
        ));
    }
    if operation == Operation::Edit {
        if next.phase != current.phase || next.blocked_reason != current.blocked_reason {
            return Err("goal edit cannot change phase or blocked reason".into());
        }
        return Ok(());
    }
    if next.objective != current.objective || next.max_rounds != current.max_rounds {
        return Err(format!(
            "goal {name} cannot change objective or maxGoalRounds"
        ));
    }
    let valid = match operation {
        Operation::Pause => current.phase == Phase::Active && next.phase == Phase::Paused,
        Operation::Resume => {
            current.phase != Phase::Complete
                && next.phase == Phase::Active
                && current.rounds_started < next.max_rounds
        }
        Operation::Complete => current.phase != Phase::Complete && next.phase == Phase::Complete,
        Operation::Block => current.phase == Phase::Active && next.phase == Phase::Blocked,
        Operation::Create | Operation::Edit => false,
    };
    if valid {
        return Ok(());
    }
    Err(match operation {
        Operation::Resume => {
            "goal resume has an invalid phase transition or exhausted round budget".into()
        }
        _ => format!("goal {name} has an invalid phase transition"),
    })
}

/// The current goal of a session with these entries. An entry that breaks the rules makes the
/// goal unusable: nothing is guessed from a damaged log.
pub fn fold(events: &[Event]) -> Result<Option<Goal>, String> {
    let mut fold = Fold::default();
    for event in events {
        let result = match event.kind.as_str() {
            "goal/change" => fold.change(&event.data, event.seq),
            "user/message" if event.data["source"]["kind"] == "goal" => {
                fold.round(&event.data["source"], event.seq)
            }
            _ => continue,
        };
        result.map_err(|message| {
            format!(
                "goal replay failed at session event {}: {message}",
                event.seq
            )
        })?;
    }
    Ok(fold.goal)
}

// The changes.

fn refuse(code: &'static str, message: impl Into<String>) -> ToolError {
    ToolError::with_info("GoalError", code, message)
}

fn objective_of(text: &str) -> Result<String, ToolError> {
    let text = js::trim(text);
    if text.is_empty() {
        return Err(refuse(
            "GOAL_INVALID_OBJECTIVE",
            "goal objective must be a non-empty string",
        ));
    }
    Ok(text.to_string())
}

fn rounds_of(value: f64) -> Result<u64, ToolError> {
    if value.fract() != 0.0 || !(1.0..=MAX_SAFE).contains(&value) {
        return Err(refuse(
            "GOAL_INVALID_MAX_ROUNDS",
            "maxGoalRounds must be a positive safe integer",
        ));
    }
    Ok(value as u64)
}

/// The goal a change is meant for.
#[derive(Debug, Clone, PartialEq)]
pub struct GoalRef {
    pub id: String,
    pub revision: u64,
}

impl Goal {
    pub fn reference(&self) -> GoalRef {
        GoalRef {
            id: self.id.clone(),
            revision: self.revision,
        }
    }

    /// The next revision in `phase`, without a blocker.
    fn moved(&self, phase: Phase, now: u64) -> Goal {
        Goal {
            revision: self.revision + 1,
            phase,
            blocked_reason: None,
            updated_at: now.max(self.updated_at),
            ..self.clone()
        }
    }
}

fn expect<'a>(current: Option<&'a Goal>, wanted: &GoalRef) -> Result<&'a Goal, ToolError> {
    let goal = current.ok_or_else(|| refuse("GOAL_NOT_FOUND", "no current goal"))?;
    if wanted.id != goal.id || wanted.revision != goal.revision {
        return Err(refuse(
            "GOAL_STALE_REVISION",
            format!(
                "stale goal ref \"{}\" revision {}; current is \"{}\" revision {}",
                wanted.id, wanted.revision, goal.id, goal.revision
            ),
        ));
    }
    Ok(goal)
}

fn wrong_phase(goal: &Goal, operation: &str, allowed: &str) -> ToolError {
    refuse(
        "GOAL_INVALID_TRANSITION",
        format!(
            "cannot {operation} goal \"{}\" from phase \"{}\"; expected {allowed}",
            goal.id,
            goal.phase.id()
        ),
    )
}

/// Arguments of a new goal, checked before anything is read.
fn create(
    objective: &str,
    max_rounds: Option<f64>,
    events: &[Event],
    now: u64,
    id: impl FnOnce() -> String,
) -> Result<Change, ToolError> {
    let objective = objective_of(objective)?;
    let max_rounds = match max_rounds {
        Some(value) => rounds_of(value)?,
        None => DEFAULT_MAX_ROUNDS,
    };
    let current = fold(events)?;
    if let Some(goal) = current.filter(|goal| goal.phase != Phase::Complete) {
        return Err(refuse(
            "GOAL_ALREADY_EXISTS",
            format!(
                "goal \"{}\" already exists with phase \"{}\"",
                goal.id,
                goal.phase.id()
            ),
        ));
    }
    let goal = Goal {
        id: id(),
        revision: 1,
        objective,
        phase: Phase::Active,
        max_rounds,
        blocked_reason: None,
        rounds_started: 0,
        created_at: now,
        updated_at: now,
    };
    Ok(Change {
        operation: Operation::Create,
        goal,
        armed: true,
    })
}

fn edit(
    current: Option<&Goal>,
    wanted: &GoalRef,
    objective: Option<&str>,
    max_rounds: Option<f64>,
    armed: bool,
    now: u64,
) -> Result<Change, ToolError> {
    let goal = expect(current, wanted)?;
    if objective.is_none() && max_rounds.is_none() {
        return Err(refuse(
            "GOAL_INVALID_EDIT",
            "goal edit requires objective and/or maxGoalRounds",
        ));
    }
    let mut next = Goal {
        revision: goal.revision + 1,
        updated_at: now.max(goal.updated_at),
        ..goal.clone()
    };
    if let Some(objective) = objective {
        next.objective = objective_of(objective)?;
    }
    if let Some(max_rounds) = max_rounds {
        next.max_rounds = rounds_of(max_rounds)?;
    }
    Ok(Change {
        operation: Operation::Edit,
        goal: next,
        armed,
    })
}

/// Pauses an active goal.
pub fn pause(current: Option<&Goal>, wanted: &GoalRef, now: u64) -> Result<Change, ToolError> {
    let goal = expect(current, wanted)?;
    if goal.phase != Phase::Active {
        return Err(wrong_phase(goal, "pause", "active"));
    }
    Ok(Change {
        operation: Operation::Pause,
        goal: goal.moved(Phase::Paused, now),
        armed: false,
    })
}

fn resume(
    current: Option<&Goal>,
    wanted: &GoalRef,
    armed: bool,
    now: u64,
) -> Result<Change, ToolError> {
    let goal = expect(current, wanted)?;
    if goal.phase == Phase::Complete {
        return Err(wrong_phase(goal, "resume", "active or paused or blocked"));
    }
    if goal.phase == Phase::Active && armed {
        return Err(refuse(
            "GOAL_INVALID_TRANSITION",
            format!("goal \"{}\" is already active and armed", goal.id),
        ));
    }
    if goal.rounds_started >= goal.max_rounds {
        return Err(refuse(
            "GOAL_INVALID_TRANSITION",
            format!(
                "goal \"{}\" exhausted {} goal rounds; increase maxGoalRounds before resuming",
                goal.id, goal.max_rounds
            ),
        ));
    }
    Ok(Change {
        operation: Operation::Resume,
        goal: goal.moved(Phase::Active, now),
        armed: true,
    })
}

fn complete(current: Option<&Goal>, wanted: &GoalRef, now: u64) -> Result<Change, ToolError> {
    let goal = expect(current, wanted)?;
    if goal.phase == Phase::Complete {
        return Err(wrong_phase(goal, "complete", "active or paused or blocked"));
    }
    Ok(Change {
        operation: Operation::Complete,
        goal: goal.moved(Phase::Complete, now),
        armed: false,
    })
}

/// Blocks an active goal. `code` is one of the harness's lower-kebab-case codes.
pub fn block(
    current: Option<&Goal>,
    wanted: &GoalRef,
    code: &str,
    message: &str,
    now: u64,
) -> Result<Change, ToolError> {
    let goal = expect(current, wanted)?;
    if goal.phase != Phase::Active {
        return Err(wrong_phase(goal, "block", "active"));
    }
    let message = js::trim(message);
    if message.is_empty() {
        return Err(refuse(
            "GOAL_INVALID_BLOCK_REASON",
            "goal block reason requires a lower-kebab-case code and a non-empty message",
        ));
    }
    let mut next = goal.moved(Phase::Blocked, now);
    next.blocked_reason = Some(BlockedReason {
        code: code.to_string(),
        message: message.to_string(),
    });
    Ok(Change {
        operation: Operation::Block,
        goal: next,
        armed: false,
    })
}

// The texts.

fn quoted(text: &str) -> String {
    ubume_json::stringify(&Value::from(text))
}

/// What starts round `round` of a goal.
pub fn round_prompt(objective: &str, round: u64, max_rounds: u64) -> String {
    format!(
        "<goal_round>\nObjective: {}\nRound: {round}/{max_rounds}\n\nContinue working toward the objective in this same session. Treat the current workspace, tool results, and durable session state as authoritative; inspect them instead of assuming earlier narration is still current. Make concrete progress and verify the result. Before claiming completion, gather evidence that the whole objective is achieved, read the current goal, and mark it complete. If work remains, leave the goal active for the next round. Follow the configured goal-tool policy before reporting a blocker.\n</goal_round>",
        quoted(objective)
    )
}

/// What asks for the closing message after a round has ended its goal.
fn wrapup_text(objective: &str, blocked_reason: Option<&str>) -> String {
    let heading = format!("Objective: {}\n", quoted(objective));
    match blocked_reason {
        None => format!(
            "<goal_complete>\n{heading}The goal is marked complete and this autonomous run is ending. Write the closing message to the user now: state the outcome, summarize what was done and how it was verified, and point to the concrete results (files, commits, or other artifacts). Report only what earlier rounds and tool results in this session actually establish; when a detail is not in the session, say so instead of inventing it. Note anything the user should review or do next. Address the user directly. Do not call any more tools in this run; further work waits for the user's next instruction.\n</goal_complete>"
        ),
        Some(reason) => format!(
            "<goal_blocked>\n{heading}Blocked: {}\nThe goal is marked blocked and this autonomous run is ending. Write the closing message to the user now: state what has been completed so far, describe the concrete blocking condition and what you tried, and say exactly what you need from the user to continue. Report only what earlier rounds and tool results in this session actually establish; when a detail is not in the session, say so instead of inventing it. Address the user directly. Do not call any more tools in this run; further work waits for the user's next instruction.\n</goal_blocked>",
            quoted(reason)
        ),
    }
}

/// `boundContextSummary`: at most 120 UTF-16 units.
fn summary(action: &str, objective: &str) -> String {
    let summary = format!("{action}: {objective}");
    if js::utf16_len(&summary) <= 120 {
        return summary;
    }
    format!("{}…", js::slice(&summary, 0, 119))
}

fn wrapup(action: &str, objective: &str, blocked_reason: Option<&str>) -> Message {
    let mut rest = Object::new();
    rest.insert("summary".into(), summary(action, objective).into());
    let text = wrapup_text(objective, blocked_reason);
    Message::new(
        Role::User,
        vec![ContentBlock::text(text)],
        MessageSource::plugin("tool-goal", Some("notice"), rest),
    )
}

// The tools.

/// What a goal tool knows of the call.
pub struct Caller<'a> {
    /// The session's entries, the open turn included.
    pub events: &'a [Event],
    /// Whether no other agent started this one.
    pub root: bool,
    /// Whether rounds may continue.
    pub armed: bool,
    pub now: u64,
}

/// What a goal tool did.
pub struct Done {
    pub value: Value,
    pub change: Option<Change>,
    /// Goes to the model with its next step.
    pub wrapup: Option<Message>,
}

fn not_allowed(message: &str) -> ToolError {
    ToolError::with_info("HarnessError", "GOAL_TOOL_AUTHORITY_REQUIRED", message)
}

fn invalid_update(message: &str) -> ToolError {
    ToolError::with_info("HarnessError", "GOAL_TOOL_INVALID_UPDATE", message)
}

impl Caller<'_> {
    /// The entries of the turn that is open.
    fn open_turn(&self) -> Result<&[Event], ToolError> {
        let boundary = self
            .events
            .iter()
            .rposition(|event| matches!(event.kind.as_str(), "turn/start" | "turn/end"));
        match boundary {
            Some(at) if self.events[at].kind == "turn/start" => Ok(&self.events[at + 1..]),
            _ => Err(ToolError::with_info(
                "HarnessError",
                "GOAL_TOOL_DRIVER_REQUIRED",
                "goal tools require an open model turn",
            )),
        }
    }

    /// Whether a person's own message is part of this turn of a top-level agent.
    fn direct_human(&self, turn: &[Event]) -> bool {
        self.root
            && turn
                .iter()
                .any(|event| event.kind == "user/message" && event.data["source"]["kind"] == "user")
    }

    fn require_direct_human(&self, turn: &[Event]) -> Result<(), ToolError> {
        if self.direct_human(turn) {
            return Ok(());
        }
        Err(not_allowed(
            "this goal operation requires a direct human turn on a top-level agent",
        ))
    }

    /// Whether this turn is the round the goal counts as running.
    fn in_round(turn: &[Event], goal: &Goal) -> bool {
        turn.iter().any(|event| {
            let source = &event.data["source"];
            event.kind == "user/message"
                && source["kind"] == "goal"
                && source["goalId"] == goal.id.as_str()
                && safe_integer(source.get("revision")) == Some(goal.revision as f64)
                && safe_integer(source.get("round")) == Some(goal.rounds_started as f64)
        })
    }

    fn done(&self, change: Change) -> Done {
        Done {
            value: view(Some(&change.goal), change.armed),
            change: Some(change),
            wrapup: None,
        }
    }

    /// One call of `get_goal`, `create_goal` or `update_goal`, whose arguments fit the schema.
    /// `id` names a goal it creates.
    pub fn run(
        &self,
        tool: &str,
        arguments: &Object,
        id: impl FnOnce() -> String,
    ) -> Result<Done, ToolError> {
        let turn = self.open_turn()?;
        let text = |key: &str| arguments.get(key).and_then(Value::as_str);
        let number = |key: &str| arguments.get(key).and_then(Value::as_f64);
        match tool {
            "get_goal" => {
                let goal = fold(self.events)?;
                Ok(Done {
                    value: view(goal.as_ref(), self.armed),
                    change: None,
                    wrapup: None,
                })
            }
            "create_goal" => {
                self.require_direct_human(turn)?;
                let objective = text("objective").unwrap_or_default();
                let cap = number("max_goal_rounds");
                let change = create(objective, cap, self.events, self.now, id)?;
                Ok(self.done(change))
            }
            _ => self.update(turn, arguments),
        }
    }

    fn update(&self, turn: &[Event], arguments: &Object) -> Result<Done, ToolError> {
        let text = |key: &str| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        let goal_id = arguments.get("goal_id").and_then(Value::as_str);
        let goal_id = goal_id.filter(|id| !id.is_empty() && js::trim(id) == *id);
        let revision = safe_integer(arguments.get("revision")).filter(|number| *number >= 1.0);
        let (Some(goal_id), Some(revision)) = (goal_id, revision) else {
            return Err(invalid_update(
                "goal_id must be non-empty and revision must be a positive safe integer",
            ));
        };
        let wanted = GoalRef {
            id: goal_id.to_string(),
            revision: revision as u64,
        };
        let objective = text("objective");
        let cap = arguments.get("max_goal_rounds").and_then(Value::as_f64);
        let cap = cap.filter(|cap| *cap != 0.0);
        let reason = text("blocked_reason");
        let only_reason = "blocked_reason is valid only with action blocked";
        match arguments.get("action").and_then(Value::as_str) {
            Some("edit") => {
                self.require_direct_human(turn)?;
                if reason.is_some() {
                    return Err(invalid_update(only_reason));
                }
                let current = fold(self.events)?;
                let current = current.as_ref();
                let change = edit(current, &wanted, objective, cap, self.armed, self.now)?;
                Ok(self.done(change))
            }
            Some(action @ ("pause" | "resume")) => {
                self.require_direct_human(turn)?;
                if objective.is_some() || cap.is_some() || reason.is_some() {
                    return Err(invalid_update(
                        "objective and max_goal_rounds are valid only with action edit; blocked_reason is valid only with action blocked",
                    ));
                }
                let current = fold(self.events)?;
                let current = current.as_ref();
                let change = if action == "pause" {
                    pause(current, &wanted, self.now)?
                } else {
                    resume(current, &wanted, self.armed, self.now)?
                };
                Ok(self.done(change))
            }
            Some(action @ ("complete" | "blocked")) => {
                // A person's turn may do it, and the goal's own round may.
                let round = if self.direct_human(turn) {
                    None
                } else {
                    let goal = fold(self.events)?;
                    let goal = goal.filter(|goal| Caller::in_round(turn, goal));
                    Some(goal.ok_or_else(|| {
                        not_allowed(
                            "complete and blocked require a direct human turn or the current goal round",
                        )
                    })?)
                };
                if objective.is_some() || cap.is_some() {
                    return Err(invalid_update(
                        "objective and max_goal_rounds are valid only with action edit",
                    ));
                }
                if action == "complete" && reason.is_some() {
                    return Err(invalid_update(only_reason));
                }
                if action == "blocked" && reason.is_none_or(|reason| js::trim(reason).is_empty()) {
                    return Err(invalid_update(
                        "blocked_reason is required with action blocked",
                    ));
                }
                if let Some(goal) = &round
                    && action == "blocked"
                    && goal.rounds_started < BLOCKED_AFTER
                {
                    return Err(ToolError::with_info(
                        "HarnessError",
                        "GOAL_TOOL_BLOCK_THRESHOLD",
                        format!(
                            "blocked requires at least {BLOCKED_AFTER} consecutive goal rounds; current round is {}",
                            goal.rounds_started
                        ),
                    ));
                }
                let current = fold(self.events)?;
                let current = current.as_ref();
                let change = if action == "complete" {
                    complete(current, &wanted, self.now)?
                } else {
                    let reason = reason.unwrap_or_default();
                    block(current, &wanted, "model-reported", reason, self.now)?
                };
                let blocked_reason = reason.filter(|_| action == "blocked");
                let wrapup = round
                    .is_some()
                    .then(|| wrapup(action, &change.goal.objective, blocked_reason));
                Ok(Done {
                    wrapup,
                    ..self.done(change)
                })
            }
            // The schema allows no other action.
            _ => Err(invalid_update("unknown action")),
        }
    }
}
