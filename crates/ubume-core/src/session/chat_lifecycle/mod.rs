//! How a streaming run is represented in the timeline.
//!
//! A run's raw stream (reply text, plan text, tool activity, file activity, thinking text)
//! arrives interleaved. These pure transformations of a [`RunEvent`] append each kind of
//! content, hand out the turn-global `streamSeq` that orders thinking, actions and response
//! segments, and finish the event when the run ends. The module also holds the [`UiState`]
//! machine behind every busy, idle and question decision, and the detection of a blocking
//! question in a final reply.
//!
//! Functions that stamp a time take a [`Clock`]; none has any other side effect apart from
//! opt-in diagnostics.

mod progress;

use std::sync::LazyLock;

use regex::Regex;
use ubume_json::{Object, Tri, Value};
use ubume_text::js;

use crate::clock::{Clock, Millis};
use crate::config::runtime_types::ResolvedRuntimeConfig;
use crate::perf::render_debug;
use crate::session::types::{
    ResponsePresentation, RunEvent, RunPlanBlock, RunResponseSegment, RunStatus, RunStreamItem,
    RunStreamItemKind, RunToolActivity, StreamStatus, TimelineEvent, ToolAuthorization, ToolStatus,
    UiState,
};
use crate::workspace::types::{RunFileActivity, RunFileOperation};
use crate::workspace::workspace_activity::summarize_run_activity;

pub use progress::append_run_thinking;

/// The notice shown when a run's oldest progress entries were dropped.
pub const RUN_OUTPUT_TRUNCATION_NOTICE: &str =
    "Older output was truncated to keep the UI responsive.";

/// Diagnostic fields from a JSON object literal.
pub(crate) fn fields(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => Object::new(),
    }
}

// ─── Agent question detection ─────────────────────────────────────────────────

/// A JavaScript `\s` class for the `regex` crate, whose own `\s` differs.
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

/// `literal` matched without regard to ASCII case, as a regular expression with the `i` flag
/// and without `u` matches it: no non-ASCII character matches an ASCII letter.
fn ascii_case_insensitive(literal: &str) -> String {
    literal
        .chars()
        .map(|scalar| {
            if scalar.is_ascii_alphabetic() {
                format!(
                    "[{}{}]",
                    scalar.to_ascii_lowercase(),
                    scalar.to_ascii_uppercase()
                )
            } else {
                regex::escape(&scalar.to_string())
            }
        })
        .collect()
}

/// The `=====` / `[ACTION REQUIRED]` / `Verification Question:` block some agents print.
static ACTION_REQUIRED_BLOCK: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let pattern = format!(
        r"\*{{0,2}}=+\*{{0,2}}{s}*\n\*{{0,2}}{action}\*{{0,2}}{s}*\n\*{{0,2}}{question}\*{{0,2}}{s}*\n((?s:.)*?)\n\*{{0,2}}=+\*{{0,2}}",
        s = JS_SPACE,
        action = ascii_case_insensitive("[ACTION REQUIRED]"),
        question = ascii_case_insensitive("Verification Question:"),
    );
    Regex::new(&pattern).ok()
});

/// A JavaScript line terminator, which `.` does not match.
fn is_line_terminator(scalar: char) -> bool {
    matches!(scalar, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `text.match(/\[QUESTION\]:\s*(.+)/)?.[1].trim()`.
fn detect_agent_question(text: &str) -> Option<String> {
    const MARKER: &str = "[QUESTION]:";
    for (index, _) in text.match_indices(MARKER) {
        let start = index + MARKER.len();
        let rest = &text[start..];
        let space_end = rest
            .char_indices()
            .find(|(_, scalar)| !js::is_whitespace(*scalar))
            .map_or(rest.len(), |(offset, _)| offset);
        // `\s*` gives back characters until `.+` can take at least one.
        let group_start = if space_end < rest.len() {
            Some(space_end)
        } else {
            rest[..space_end]
                .char_indices()
                .rev()
                .find(|(_, scalar)| !is_line_terminator(*scalar))
                .map(|(offset, _)| offset)
        };
        let Some(group_start) = group_start else {
            continue;
        };
        let group = &rest[group_start..];
        let group_end = group
            .char_indices()
            .find(|(_, scalar)| is_line_terminator(*scalar))
            .map_or(group.len(), |(offset, _)| offset);
        return Some(js::trim(&group[..group_end]).to_string());
    }
    None
}

/// A final reply split into what is shown and the blocking question it asks, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRequired {
    /// The reply with any `[ACTION REQUIRED]` block removed.
    pub content: String,
    /// The blocking question: from the `[ACTION REQUIRED]` block, else from an explicit
    /// `[QUESTION]:` line. Ordinary prose ending in a question mark is never a question.
    pub question: Option<String>,
}

/// Finds the blocking question in a final reply.
pub fn extract_assistant_action_required(text: &str) -> ActionRequired {
    let captures = ACTION_REQUIRED_BLOCK
        .as_ref()
        .and_then(|pattern| pattern.captures(text));
    if let Some(captures) = captures {
        let whole = captures.get(0).map_or("", |found| found.as_str());
        let inner = captures.get(1).map_or("", |found| found.as_str());
        let stripped = inner.replace("**", "");
        let lines: Vec<&str> = js::trim(&stripped)
            .split('\n')
            .map(js::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let joined = lines.join("\n");
        let question = js::trim(&joined).to_string();
        let content = js::trim(&text.replacen(whole, "", 1)).to_string();
        return ActionRequired {
            content,
            question: (!question.is_empty()).then_some(question),
        };
    }

    ActionRequired {
        content: text.to_string(),
        question: detect_agent_question(text),
    }
}

/// The prompt that resumes a task after the user answered its blocking question.
pub fn build_follow_up_prompt(
    original_prompt: &str,
    assistant_question: &str,
    user_answer: &str,
) -> String {
    [
        "You are continuing an earlier task after pausing for one genuinely blocking clarification.",
        "",
        "Original task:",
        original_prompt,
        "",
        "Your blocking question:",
        assistant_question,
        "",
        "User answer:",
        user_answer,
        "",
        "Continue the task using that answer.",
        "Default to best-effort continuation instead of stopping for clarification.",
        "If another detail is missing but non-critical, make the most reasonable assumption and state it briefly.",
        "Only ask another blocking question if proceeding would likely use the wrong file, wrong command, destructive behavior, or produce fundamentally incorrect output.",
        "If you are still truly blocked on one critical missing fact, end the response with exactly one [QUESTION]: line.",
    ]
    .join("\n")
}

// ─── UI state reducer ────────────────────────────────────────────────────────

/// What moves the [`UiState`] machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiStateAction {
    /// A prompt run started: always enters `THINKING` for the turn.
    PromptRunStarted { turn_id: i64 },
    /// The first reply or plan text arrived.
    FirstAssistantDelta { turn_id: i64 },
    /// The final answer is visible while the process may still be running.
    FinalAnswerVisible { turn_id: i64 },
    /// The turn's run completed.
    RunCompleted { turn_id: i64 },
    /// The turn's run failed with `message`.
    RunFailed { turn_id: i64, message: String },
    /// The turn's run was canceled.
    RunCanceled { turn_id: i64 },
    /// The turn ended with a blocking question.
    AwaitingUserAction { turn_id: i64, question: String },
    /// Dismisses an error, and a question too unless `only_error`.
    DismissTransient { only_error: bool },
    /// A `!` shell command started.
    ShellStarted { shell_id: i64 },
    /// A `!` shell command finished.
    ShellFinished { shell_id: i64 },
}

impl UiStateAction {
    /// The reference's `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            UiStateAction::PromptRunStarted { .. } => "PROMPT_RUN_STARTED",
            UiStateAction::FirstAssistantDelta { .. } => "FIRST_ASSISTANT_DELTA",
            UiStateAction::FinalAnswerVisible { .. } => "FINAL_ANSWER_VISIBLE",
            UiStateAction::RunCompleted { .. } => "RUN_COMPLETED",
            UiStateAction::RunFailed { .. } => "RUN_FAILED",
            UiStateAction::RunCanceled { .. } => "RUN_CANCELED",
            UiStateAction::AwaitingUserAction { .. } => "AWAITING_USER_ACTION",
            UiStateAction::DismissTransient { .. } => "DISMISS_TRANSIENT",
            UiStateAction::ShellStarted { .. } => "SHELL_STARTED",
            UiStateAction::ShellFinished { .. } => "SHELL_FINISHED",
        }
    }

    /// The turn the action names; shell and dismiss actions name none.
    pub fn turn_id(&self) -> Option<i64> {
        match self {
            UiStateAction::PromptRunStarted { turn_id }
            | UiStateAction::FirstAssistantDelta { turn_id }
            | UiStateAction::FinalAnswerVisible { turn_id }
            | UiStateAction::RunCompleted { turn_id }
            | UiStateAction::RunFailed { turn_id, .. }
            | UiStateAction::RunCanceled { turn_id }
            | UiStateAction::AwaitingUserAction { turn_id, .. } => Some(*turn_id),
            UiStateAction::DismissTransient { .. }
            | UiStateAction::ShellStarted { .. }
            | UiStateAction::ShellFinished { .. } => None,
        }
    }
}

/// The turn a state belongs to; `IDLE` and `SHELL_RUNNING` belong to none.
pub fn ui_state_turn_id(state: &UiState) -> Option<i64> {
    match state {
        UiState::Thinking { turn_id }
        | UiState::Responding { turn_id }
        | UiState::AnswerVisible { turn_id }
        | UiState::AwaitingUserAction { turn_id, .. }
        | UiState::Error { turn_id, .. } => Some(*turn_id),
        UiState::Idle | UiState::ShellRunning { .. } => None,
    }
}

/// The reference's `kind` string for a state.
pub fn ui_state_kind(state: &UiState) -> &'static str {
    match state {
        UiState::Idle => "IDLE",
        UiState::Thinking { .. } => "THINKING",
        UiState::Responding { .. } => "RESPONDING",
        UiState::AnswerVisible { .. } => "ANSWER_VISIBLE",
        UiState::AwaitingUserAction { .. } => "AWAITING_USER_ACTION",
        UiState::Error { .. } => "ERROR",
        UiState::ShellRunning { .. } => "SHELL_RUNNING",
    }
}

fn state_matches_turn(state: &UiState, turn_id: i64) -> bool {
    ui_state_turn_id(state) == Some(turn_id)
}

/// The next state, or `None` when the action leaves the state as it is. Every transition
/// builds a new state, even one equal to the old; diagnostics record those too.
pub fn transition_ui_state(state: &UiState, action: &UiStateAction) -> Option<UiState> {
    match action {
        UiStateAction::PromptRunStarted { turn_id } => {
            Some(UiState::Thinking { turn_id: *turn_id })
        }
        UiStateAction::FirstAssistantDelta { turn_id } => {
            matches!(state, UiState::Thinking { turn_id: current } if current == turn_id)
                .then_some(UiState::Responding { turn_id: *turn_id })
        }
        UiStateAction::FinalAnswerVisible { turn_id } => state_matches_turn(state, *turn_id)
            .then_some(UiState::AnswerVisible { turn_id: *turn_id }),
        UiStateAction::RunCompleted { turn_id } | UiStateAction::RunCanceled { turn_id } => {
            state_matches_turn(state, *turn_id).then_some(UiState::Idle)
        }
        UiStateAction::RunFailed { turn_id, message } => {
            state_matches_turn(state, *turn_id).then(|| UiState::Error {
                turn_id: *turn_id,
                message: message.clone(),
            })
        }
        UiStateAction::AwaitingUserAction { turn_id, question } => {
            Some(UiState::AwaitingUserAction {
                turn_id: *turn_id,
                question: question.clone(),
            })
        }
        UiStateAction::DismissTransient { only_error } => {
            let dismiss = matches!(state, UiState::Error { .. })
                || (!only_error && matches!(state, UiState::AwaitingUserAction { .. }));
            dismiss.then_some(UiState::Idle)
        }
        UiStateAction::ShellStarted { shell_id } => Some(UiState::ShellRunning {
            shell_id: *shell_id,
        }),
        UiStateAction::ShellFinished { shell_id } => {
            matches!(state, UiState::ShellRunning { shell_id: current } if current == shell_id)
                .then_some(UiState::Idle)
        }
    }
}

/// The state after `action`. Actions for another turn or shell leave the state unchanged.
pub fn reduce_ui_state(state: &UiState, action: &UiStateAction) -> UiState {
    transition_ui_state(state, action).unwrap_or_else(|| state.clone())
}

// ─── Run event creation ───────────────────────────────────────────────────────

/// What a new run event is made from.
#[derive(Debug, Clone)]
pub struct RunEventParams {
    /// The event id, unique in the transcript.
    pub id: i64,
    /// The provider that runs the prompt.
    pub backend_id: String,
    /// The provider's name as shown.
    pub backend_label: String,
    /// The settings the run uses, kept with the run.
    pub runtime: ResolvedRuntimeConfig,
    /// The prompt sent.
    pub prompt: String,
    /// The turn the run belongs to.
    pub turn_id: i64,
    /// When the run started; the clock's time when absent.
    pub started_at_ms: Option<Millis>,
    /// A plan approved earlier, shown as a completed plan block at the top of the run.
    pub approved_plan: Option<String>,
    /// How the final text is presented; `assistant` when absent.
    pub response_presentation: Option<ResponsePresentation>,
}

/// A run event in its starting state.
pub fn create_run_event(params: RunEventParams, clock: &dyn Clock) -> RunEvent {
    let now = params.started_at_ms.unwrap_or_else(|| clock.now_ms());
    let plan = params
        .approved_plan
        .as_deref()
        .filter(|plan| !plan.is_empty())
        .map(|approved| RunPlanBlock {
            id: format!("plan-{}", params.id),
            stream_seq: 1,
            chunks: vec![approved.to_string()],
            status: StreamStatus::Completed,
            started_at: now,
        });
    let stream_items = plan
        .as_ref()
        .map(|plan| {
            vec![RunStreamItem {
                stream_seq: plan.stream_seq,
                kind: RunStreamItemKind::Plan,
                ref_id: plan.id.clone(),
            }]
        })
        .unwrap_or_default();
    let last_stream_seq = plan.as_ref().map_or(0, |plan| plan.stream_seq);
    RunEvent {
        id: params.id,
        created_at: now,
        backend_id: params.backend_id,
        backend_label: params.backend_label,
        runtime: params.runtime,
        prompt: params.prompt,
        progress_entries: Vec::new(),
        status: RunStatus::Running,
        summary: "starting...".into(),
        truncated_output: false,
        started_at: now,
        duration_ms: None,
        tool_activities: Vec::new(),
        activity: Vec::new(),
        touched_file_count: 0,
        activity_summary: None,
        error_message: Tri::Null,
        turn_id: params.turn_id,
        stream_items: Some(stream_items),
        response_segments: Some(Vec::new()),
        last_stream_seq: Some(last_stream_seq),
        active_response_segment_id: Tri::Null,
        plan: plan.map_or(Tri::Null, Tri::Value),
        approved_plan: params.approved_plan,
        response_presentation: Some(
            params
                .response_presentation
                .unwrap_or(ResponsePresentation::Assistant),
        ),
    }
}

/// The highest stream position used by the event or by any of `items`.
fn max_stream_seq(event: &RunEvent, items: &[RunStreamItem]) -> u64 {
    items
        .iter()
        .map(|item| item.stream_seq)
        .fold(event.last_stream_seq.unwrap_or(0), u64::max)
}

fn create_plan_block(
    event: &RunEvent,
    text: &str,
    status: StreamStatus,
    clock: &dyn Clock,
) -> RunPlanBlock {
    let items = event.stream_items.as_deref().unwrap_or_default();
    RunPlanBlock {
        id: format!("plan-{}", event.id),
        stream_seq: max_stream_seq(event, items) + 1,
        chunks: if text.is_empty() {
            Vec::new()
        } else {
            vec![text.to_string()]
        },
        status,
        started_at: clock.now_ms(),
    }
}

fn push_item(items: Option<Vec<RunStreamItem>>, item: RunStreamItem) -> Option<Vec<RunStreamItem>> {
    let mut items = items.unwrap_or_default();
    items.push(item);
    Some(items)
}

/// Appends plan text to the run's plan block, opening one at the end of the stream if
/// there is none.
pub fn append_run_plan_chunk(event: RunEvent, chunk: &str, clock: &dyn Clock) -> RunEvent {
    if chunk.is_empty() {
        return event;
    }
    let mut event = event;
    if let Tri::Value(plan) = &mut event.plan {
        plan.chunks.push(chunk.to_string());
        plan.status = StreamStatus::Active;
        event.active_response_segment_id = Tri::Null;
        event.summary = "planning...".into();
        return event;
    }

    let plan = create_plan_block(&event, chunk, StreamStatus::Active, clock);
    let item = RunStreamItem {
        stream_seq: plan.stream_seq,
        kind: RunStreamItemKind::Plan,
        ref_id: plan.id.clone(),
    };
    RunEvent {
        last_stream_seq: Some(plan.stream_seq),
        stream_items: push_item(event.stream_items.take(), item),
        plan: Tri::Value(plan),
        active_response_segment_id: Tri::Null,
        summary: "planning...".into(),
        ..event
    }
}

/// Completes the plan block and moves it to the end of the stream, with `final_plan` as its
/// text when given and not empty. Without a plan block, a non-blank text opens a completed
/// one.
pub fn finalize_plan_block(
    event: RunEvent,
    final_plan: Option<&str>,
    clock: &dyn Clock,
) -> RunEvent {
    let mut event = event;
    let text = match final_plan {
        Some(text) => text.to_string(),
        None => event
            .plan
            .value()
            .map(RunPlanBlock::text)
            .unwrap_or_default(),
    };

    if let Tri::Value(plan) = event.plan.clone() {
        let without_plan: Vec<RunStreamItem> = event
            .stream_items
            .take()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| !(item.kind == RunStreamItemKind::Plan && item.ref_id == plan.id))
            .collect();
        let stream_seq = max_stream_seq(&event, &without_plan) + 1;
        let item = RunStreamItem {
            stream_seq,
            kind: RunStreamItemKind::Plan,
            ref_id: plan.id.clone(),
        };
        let chunks = if text.is_empty() {
            plan.chunks
        } else {
            vec![text]
        };
        return RunEvent {
            plan: Tri::Value(RunPlanBlock {
                stream_seq,
                chunks,
                status: StreamStatus::Completed,
                ..plan
            }),
            stream_items: push_item(Some(without_plan), item),
            last_stream_seq: Some(stream_seq),
            active_response_segment_id: Tri::Null,
            ..event
        };
    }

    if js::trim(&text).is_empty() {
        event.active_response_segment_id = Tri::Null;
        return event;
    }

    let plan = create_plan_block(&event, &text, StreamStatus::Completed, clock);
    let item = RunStreamItem {
        stream_seq: plan.stream_seq,
        kind: RunStreamItemKind::Plan,
        ref_id: plan.id.clone(),
    };
    RunEvent {
        last_stream_seq: Some(plan.stream_seq),
        stream_items: push_item(event.stream_items.take(), item),
        plan: Tri::Value(plan),
        active_response_segment_id: Tri::Null,
        ..event
    }
}

/// Plan-mode runs stream every reply delta into the run's one plan block. When a tool call
/// starts while that block is still active, the text so far was the model's exploration
/// commentary, not the plan: it becomes a completed response segment at the same stream
/// position, and the plan block is dropped so the next plan delta opens a fresh one at the
/// end. Approved plans are never demoted.
fn demote_active_plan_to_response_segment(event: RunEvent) -> RunEvent {
    let plan = match &event.plan {
        Tri::Value(plan)
            if plan.status == StreamStatus::Active
                && event.approved_plan.as_deref().is_none_or(str::is_empty) =>
        {
            plan.clone()
        }
        _ => return event,
    };
    let mut event = event;
    let stream_items: Vec<RunStreamItem> = event
        .stream_items
        .take()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| !(item.kind == RunStreamItemKind::Plan && item.ref_id == plan.id))
        .collect();
    let text = plan.text();
    if js::trim(&text).is_empty() {
        return RunEvent {
            plan: Tri::Null,
            stream_items: Some(stream_items),
            active_response_segment_id: Tri::Null,
            ..event
        };
    }

    let id = format!("response-{}-{}", event.id, plan.stream_seq);
    render_debug::trace_event("action", "planDemoted", || {
        fields(serde_json::json!({
            "runId": event.id,
            "turnId": event.turn_id,
            "streamSeq": plan.stream_seq,
            "chars": js::utf16_len(&text),
        }))
    });
    let mut segments = event.response_segments.take().unwrap_or_default();
    segments.push(RunResponseSegment {
        id: id.clone(),
        stream_seq: plan.stream_seq,
        chunks: vec![text],
        status: StreamStatus::Completed,
        started_at: plan.started_at,
    });
    RunEvent {
        plan: Tri::Null,
        response_segments: Some(segments),
        stream_items: push_item(
            Some(stream_items),
            RunStreamItem {
                stream_seq: plan.stream_seq,
                kind: RunStreamItemKind::Response,
                ref_id: id,
            },
        ),
        active_response_segment_id: Tri::Null,
        ..event
    }
}

// ─── Tool activities ─────────────────────────────────────────────────────────

/// `{ ...base, ...over }`: every field `over` holds replaces the one in `base`.
pub fn spread_tool_activity(base: &RunToolActivity, over: &RunToolActivity) -> RunToolActivity {
    fn tri<T: Clone>(base: &Tri<T>, over: &Tri<T>) -> Tri<T> {
        if over.is_absent() {
            base.clone()
        } else {
            over.clone()
        }
    }
    RunToolActivity {
        authorization: over.authorization.or(base.authorization),
        id: over.id.clone(),
        command: over.command.clone(),
        status: over.status,
        started_at: over.started_at,
        completed_at: tri(&base.completed_at, &over.completed_at),
        summary: tri(&base.summary, &over.summary),
        output: over.output.clone().or_else(|| base.output.clone()),
        output_truncated: over.output_truncated.or(base.output_truncated),
        stream_seq: over.stream_seq.or(base.stream_seq),
        details: base.details.updated(&over.details).into(),
    }
}

/// The first sighting of a tool: demotes an active plan block, takes the next stream
/// position, and ends the active response segment so later reply text opens a new one
/// after the tool.
fn insert_run_tool_activity(event: RunEvent, activity: &RunToolActivity) -> RunEvent {
    let mut event = demote_active_plan_to_response_segment(event);
    let stream_seq = event.last_stream_seq.unwrap_or(0) + 1;
    let enriched = RunToolActivity {
        stream_seq: Some(stream_seq),
        ..activity.clone()
    };
    render_debug::trace_event("action", "normalized", || {
        fields(serde_json::json!({
            "runId": event.id,
            "turnId": event.turn_id,
            "actionId": enriched.id,
            "status": enriched.status.id(),
            "streamSeq": stream_seq,
            "operation": "insert",
            "stableKeyPreserved": true,
        }))
    });
    let item = RunStreamItem {
        stream_seq,
        kind: RunStreamItemKind::Action,
        ref_id: enriched.id.clone(),
    };
    event.tool_activities.push(enriched);
    RunEvent {
        stream_items: push_item(event.stream_items.take(), item),
        last_stream_seq: Some(stream_seq),
        active_response_segment_id: Tri::Null,
        ..event
    }
}

/// A status update for a tool already seen; it keeps its original stream position.
fn merge_run_tool_activity(event: RunEvent, index: usize, activity: &RunToolActivity) -> RunEvent {
    let mut event = event;
    let existing = &event.tool_activities[index];
    let merged = RunToolActivity {
        stream_seq: existing.stream_seq,
        ..spread_tool_activity(existing, activity)
    };
    render_debug::trace_event("action", "normalized", || {
        let mut record = fields(serde_json::json!({
            "runId": event.id,
            "turnId": event.turn_id,
            "actionId": merged.id,
            "previousStatus": existing.status.id(),
            "status": merged.status.id(),
        }));
        // A tool that never had a position records none, as an `undefined` field is dropped.
        if let Some(stream_seq) = merged.stream_seq {
            record.insert("streamSeq".into(), Value::from(stream_seq));
        }
        record.insert("operation".into(), Value::from("merge"));
        record.insert("stableKeyPreserved".into(), Value::from(true));
        record
    });
    event.tool_activities[index] = merged;
    event
}

/// Adds a tool activity, or merges an update into the one with the same id.
pub fn upsert_run_tool_activity(event: RunEvent, activity: &RunToolActivity) -> RunEvent {
    match event
        .tool_activities
        .iter()
        .position(|item| item.id == activity.id)
    {
        Some(index) => merge_run_tool_activity(event, index, activity),
        None => insert_run_tool_activity(event, activity),
    }
}

fn finalize_pending_tool_activities(
    tool_activities: Vec<RunToolActivity>,
    final_status: RunStatus,
    clock: &dyn Clock,
) -> Vec<RunToolActivity> {
    let fallback_status = if final_status == RunStatus::Completed {
        ToolStatus::Completed
    } else {
        ToolStatus::Failed
    };
    let fallback_summary = match final_status {
        RunStatus::Completed => "Completed",
        RunStatus::Canceled => "Canceled",
        _ => "Failed",
    };
    tool_activities
        .into_iter()
        .map(|item| {
            if item.status != ToolStatus::Running {
                return item;
            }
            let completed_at = match item.completed_at {
                Tri::Value(at) => at,
                _ => clock.now_ms(),
            };
            let summary = match item.summary {
                Tri::Value(summary) => summary,
                _ => fallback_summary.to_string(),
            };
            RunToolActivity {
                status: fallback_status,
                authorization: if final_status == RunStatus::Canceled {
                    Some(ToolAuthorization::Cancelled)
                } else {
                    item.authorization
                },
                completed_at: Tri::Value(completed_at),
                summary: Tri::Value(summary),
                ..item
            }
        })
        .collect()
}

fn merge_run_activity(
    existing: Vec<RunFileActivity>,
    additions: &[RunFileActivity],
) -> Vec<RunFileActivity> {
    let mut merged = existing;
    for item in additions {
        if let Some(last) = merged.last_mut()
            && last.path == item.path
            && last.operation == item.operation
            && item.operation == RunFileOperation::Modified
        {
            *last = item.clone();
            continue;
        }
        merged.push(item.clone());
    }
    merged
}

/// Records file changes seen during the run. Consecutive modifications of one file collapse
/// into the latest.
pub fn append_run_activity(event: RunEvent, additions: &[RunFileActivity]) -> RunEvent {
    if additions.is_empty() {
        return event;
    }
    let mut event = event;
    let activity = merge_run_activity(std::mem::take(&mut event.activity), additions);
    let touched_file_count = activity
        .iter()
        .map(|item| item.path.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len() as u64;
    let summary = if touched_file_count > 0 {
        format!(
            "{touched_file_count} file{} modified",
            if touched_file_count == 1 { "" } else { "s" }
        )
    } else {
        "working...".into()
    };
    RunEvent {
        activity_summary: summarize_run_activity(&activity),
        activity,
        touched_file_count,
        summary,
        ..event
    }
}

// ─── Assistant response segments ─────────────────────────────────────────────

/// Appends reply text. It extends the active response segment when there is one; otherwise
/// it opens a new segment at the next stream position, which becomes the active one.
///
/// A thinking block or action between deltas ends the active segment, which is what gives
/// response, action, response interleaving.
pub fn append_run_response_chunk(event: RunEvent, chunk: &str, clock: &dyn Clock) -> RunEvent {
    if chunk.is_empty() {
        return event;
    }
    let mut event = event;
    if let Tri::Value(active_id) = &event.active_response_segment_id
        && !active_id.is_empty()
        && let Some(segments) = event.response_segments.as_mut()
        && let Some(segment) = segments.iter_mut().find(|segment| &segment.id == active_id)
    {
        segment.chunks.push(chunk.to_string());
        return event;
    }

    let stream_seq = event.last_stream_seq.unwrap_or(0) + 1;
    let segment_id = format!("response-{}-{stream_seq}", event.id);
    let mut segments = event.response_segments.take().unwrap_or_default();
    segments.push(RunResponseSegment {
        id: segment_id.clone(),
        stream_seq,
        chunks: vec![chunk.to_string()],
        status: StreamStatus::Active,
        started_at: clock.now_ms(),
    });
    RunEvent {
        response_segments: Some(segments),
        stream_items: push_item(
            event.stream_items.take(),
            RunStreamItem {
                stream_seq,
                kind: RunStreamItemKind::Response,
                ref_id: segment_id.clone(),
            },
        ),
        last_stream_seq: Some(stream_seq),
        active_response_segment_id: Tri::Value(segment_id),
        ..event
    }
}

/// Marks every response segment completed. With `final_response`, the last segment's text
/// becomes that authoritative reply; with no segments, a non-empty `final_response` opens a
/// completed one.
pub fn finalize_response_segments(
    event: RunEvent,
    final_response: Option<&str>,
    clock: &dyn Clock,
) -> RunEvent {
    render_debug::trace_event("action", "regroupedForFinalize", || {
        fields(serde_json::json!({
            "runId": event.id,
            "turnId": event.turn_id,
            "toolActivities": event.tool_activities.len(),
            "streamItems": event.stream_items.as_ref().map_or(0, Vec::len),
            "responseSegments": event.response_segments.as_ref().map_or(0, Vec::len),
            "hasFinalResponseOverride": final_response.is_some_and(|text| !text.is_empty()),
        }))
    });
    let mut event = event;
    if event.response_segments.as_ref().is_none_or(Vec::is_empty) {
        let Some(final_response) = final_response.filter(|text| !text.is_empty()) else {
            return event;
        };
        let seq = event.last_stream_seq.unwrap_or(0) + 1;
        let id = format!("response-final-{}-{seq}", event.id);
        return RunEvent {
            response_segments: Some(vec![RunResponseSegment {
                id: id.clone(),
                stream_seq: seq,
                chunks: vec![final_response.to_string()],
                status: StreamStatus::Completed,
                started_at: clock.now_ms(),
            }]),
            stream_items: push_item(
                event.stream_items.take(),
                RunStreamItem {
                    stream_seq: seq,
                    kind: RunStreamItemKind::Response,
                    ref_id: id,
                },
            ),
            last_stream_seq: Some(seq),
            active_response_segment_id: Tri::Null,
            ..event
        };
    }

    let segments = event.response_segments.take().unwrap_or_default();
    let last = segments.len() - 1;
    let next_segments = segments
        .into_iter()
        .enumerate()
        .map(|(index, segment)| match final_response {
            Some(text) if index == last => RunResponseSegment {
                chunks: vec![text.to_string()],
                status: StreamStatus::Completed,
                ..segment
            },
            _ => RunResponseSegment {
                status: StreamStatus::Completed,
                ..segment
            },
        })
        .collect();
    RunEvent {
        response_segments: Some(next_segments),
        active_response_segment_id: Tri::Null,
        ..event
    }
}

// ─── Run lifecycle ────────────────────────────────────────────────────────────

fn finish_run_event(
    event: RunEvent,
    status: RunStatus,
    summary: String,
    error_message: Option<String>,
    duration_ms: Millis,
    clock: &dyn Clock,
) -> RunEvent {
    let mut event = event;
    let tool_activities =
        finalize_pending_tool_activities(std::mem::take(&mut event.tool_activities), status, clock);
    RunEvent {
        status,
        duration_ms: Some(duration_ms),
        activity_summary: summarize_run_activity(&event.activity),
        tool_activities,
        error_message: error_message.map_or(Tri::Null, Tri::Value),
        summary,
        ..event
    }
}

fn touched_file_suffix(event: &RunEvent) -> String {
    if event.touched_file_count > 0 {
        format!(
            " · {} file{} touched",
            event.touched_file_count,
            if event.touched_file_count == 1 {
                ""
            } else {
                "s"
            }
        )
    } else {
        String::new()
    }
}

/// Finishes a run that completed. `duration_ms` defaults to the time since it started.
pub fn complete_run_event(
    event: RunEvent,
    duration_ms: Option<Millis>,
    clock: &dyn Clock,
) -> RunEvent {
    let duration_ms = duration_ms.unwrap_or_else(|| clock.now_ms() - event.started_at);
    let summary = if !event.progress_entries.is_empty() || !event.activity.is_empty() {
        format!("Run completed successfully{}", touched_file_suffix(&event))
    } else {
        "Run completed with no visible output".to_string()
    };
    finish_run_event(
        event,
        RunStatus::Completed,
        summary,
        None,
        duration_ms,
        clock,
    )
}

/// Finishes a run that failed. `summary` defaults to `Run failed`, `error_message` to the
/// summary, and `duration_ms` to the time since it started.
pub fn fail_run_event(
    event: RunEvent,
    summary: Option<&str>,
    error_message: Option<&str>,
    duration_ms: Option<Millis>,
    clock: &dyn Clock,
) -> RunEvent {
    let summary = summary.unwrap_or("Run failed");
    let duration_ms = duration_ms.unwrap_or_else(|| clock.now_ms() - event.started_at);
    let full_summary = format!("{summary}{}", touched_file_suffix(&event));
    let error_message = error_message.unwrap_or(summary).to_string();
    finish_run_event(
        event,
        RunStatus::Failed,
        full_summary,
        Some(error_message),
        duration_ms,
        clock,
    )
}

/// Finishes a run that was canceled. `duration_ms` defaults to the time since it started.
pub fn cancel_run_event(
    event: RunEvent,
    duration_ms: Option<Millis>,
    clock: &dyn Clock,
) -> RunEvent {
    let duration_ms = duration_ms.unwrap_or_else(|| clock.now_ms() - event.started_at);
    let summary = format!("Run canceled{}", touched_file_suffix(&event));
    finish_run_event(
        event,
        RunStatus::Canceled,
        summary,
        None,
        duration_ms,
        clock,
    )
}

// ─── Event routing ───────────────────────────────────────────────────────────

/// Appends events to the static transcript, skipping a notice or error identical (same
/// title and content) to the one right before it.
pub fn append_static_events(
    events: Vec<TimelineEvent>,
    additions: impl IntoIterator<Item = TimelineEvent>,
) -> Vec<TimelineEvent> {
    let mut result = events;
    for addition in additions {
        let duplicate = match (result.last(), &addition) {
            (Some(TimelineEvent::System(last)), TimelineEvent::System(next)) => {
                last.title == next.title && last.content == next.content
            }
            (Some(TimelineEvent::Error(last)), TimelineEvent::Error(next)) => {
                last.title == next.title && last.content == next.content
            }
            _ => false,
        };
        if !duplicate {
            result.push(addition);
        }
    }
    result
}

/// Whether `run_id` is the run currently in flight.
pub fn is_current_run(active_run_id: Option<i64>, run_id: i64) -> bool {
    active_run_id == Some(run_id)
}

#[cfg(test)]
mod tests;
