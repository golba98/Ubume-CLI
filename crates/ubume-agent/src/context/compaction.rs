//! Compaction. References: `dsh-compaction-basic` and `dsh-compaction`. The settings are the
//! defaults: the profile gives none.
//!
//! The loop calls [`before_step`] between steps and [`after_overflow`] when the server says a
//! request was too long. Both need an open turn and write what they do into the log.

use ubume_core::CancelToken;
use ubume_json::{Object, Value, json};
use ubume_text::js;

use super::prune::prune;
use super::tokens::{Measured, measure, message_tokens};
use crate::event::{Event, NewEvent, SurfaceOp};
use crate::message::{ContentBlock, Message, MessageSource, Role, ToolSchema};
use crate::model::{ModelRequest, Purpose};
use crate::session::{LiveSession, SessionError, SessionLog};
use crate::stream::{BlockAssembler, FinishReason};

/// Compaction starts at this share of the context window…
const THRESHOLD_RATIO: f64 = 0.8;
/// …and keeps at least this share of it as it is.
const RETAIN_RATIO: f64 = 0.16;
const SUMMARY_MAX_TOKENS: u64 = 8192;
/// How often a step tries again when the conversation is still too long.
const RETRIES: u32 = 1;
/// How often one request is sent again after the server refused its length.
const MAX_OVERFLOW_RETRIES: u32 = 1;

const INSTRUCTION: &str = "You are now acting as a compaction engine for this AI coding assistant. Condense the conversation ABOVE into a structured checkpoint that lets another model resume the work with no loss of essential context.

Output EXACTLY the Markdown structure below: keep every section, in order. Use terse bullets, not prose paragraphs. Write \"(none)\" for an empty section — never drop a section.

## Primary Request and Intent
- [the user's original and evolving goals; quote verbatim where the exact wording matters]

## Key Technical Concepts
- [technologies, frameworks, patterns, and conventions in play]

## Files and Code
- [exact path: why it matters, key changes or snippets]

## Errors and Fixes
- [error: how it was resolved, plus any related user feedback]

## Pending Jobs
- [explicitly requested work not yet completed]

## Current Work
- [precisely what was in progress at this checkpoint]

## Next Step
- [the single next action, directly in line with the most recent request, or \"(none)\"]

## Critical Context
- [decisions and their rationale, constraints, user preferences, open questions, data needed to continue]

Rules:
- Write concise English engineering prose. Preserve exact file paths, commands, error strings, identifiers, numeric values, function signatures, and syntax fragments.
- Capture user feedback and explicit instructions faithfully, especially corrections.
- Do NOT mention this summarization request or that the context was compacted.
- Output only the checkpoint text: do not call any tool or take any other action.
- If the conversation already contains a <compacted-summary> block, it is a PRIOR checkpoint. Do not copy it forward verbatim: preserve still-true facts, drop stale ones, and merge newer information into a single consolidated summary under the same structure.";

const PREAMBLE: &str = "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. Treat the captured context as established background and build on it without restating it. Continue the task directly from the messages that follow, without acknowledging this checkpoint.";

/// The request for a summary. Its purpose is compaction.
pub type SummaryRequest = ModelRequest;

/// Makes the summary: the loop gives a function that sends one request and returns the answer.
pub trait Summarizer {
    /// Sends `request` and puts the whole answer together. A failure of the model, and a
    /// cancellation, are the answer's finish reason; `Err` is for a request that could not be
    /// made.
    fn summarize(&mut self, request: SummaryRequest) -> Result<BlockAssembler, String>;
}

/// The step compaction is asked about.
#[derive(Debug, Clone, Copy)]
pub struct At<'a> {
    /// Of the model the last request went to.
    pub context_window: u64,
    pub cancel: &'a CancelToken,
    /// How often this request has been sent again since the last answer. The loop counts the
    /// `true`s of [`after_overflow`] and starts over after an `assistant/message` and when the
    /// agent goes idle.
    pub overflow_retries: u32,
}

/// What [`before_step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No summary was made. Old tool results may have been shortened.
    Nothing,
    Compacted,
    /// The turn goes on; the harness only logs `step compaction failed: …`.
    Failed(String),
}

enum Stop {
    Session(SessionError),
    Failed(String),
}

impl From<SessionError> for Stop {
    fn from(error: SessionError) -> Stop {
        Stop::Session(error)
    }
}

impl From<String> for Stop {
    fn from(message: String) -> Stop {
        Stop::Failed(message)
    }
}

/// The header of the last request, which the summary request repeats.
struct Route {
    provider: String,
    model: String,
    system: Option<String>,
    tools: Vec<ToolSchema>,
}

fn route(log: &SessionLog) -> Option<Route> {
    let header = &log
        .events()
        .iter()
        .rev()
        .find(|event| event.kind == "request/header")?
        .data["header"];
    let text = |key: &str| {
        header["config"][key]
            .as_str()
            .filter(|text| !text.is_empty())
    };
    Some(Route {
        provider: text("provider")?.to_string(),
        model: text("model")?.to_string(),
        system: header["system"]
            .as_str()
            .filter(|system| !system.is_empty())
            .map(str::to_string),
        tools: serde_json::from_value(header["tools"].clone()).unwrap_or_default(),
    })
}

/// Refuses while the log holds a compaction that never ended, unless a later session began.
fn ensure_inactive(log: &SessionLog, stage: &str) -> Result<(), String> {
    let mut seeded = false;
    for event in log.events().iter().rev() {
        match event.kind.as_str() {
            "session/end-seed" => seeded = true,
            "compaction/start" if !seeded => {
                return Err(format!(
                    "{stage}: compaction already in progress; the session compaction lock is \
                     already active"
                ));
            }
            "compaction/start" | "compaction/end" => break,
            _ => {}
        }
    }
    Ok(())
}

fn open_turn(log: &SessionLog) -> Option<Value> {
    let last = log
        .events()
        .iter()
        .rev()
        .find(|event| matches!(event.kind.as_str(), "turn/start" | "turn/end"))?;
    (last.kind == "turn/start").then(|| last.data["turn"].clone())
}

/// For every position of the conversation, whether no tool call is waiting for its result
/// there: a cut anywhere else would separate a call from its result.
fn balanced_cuts(log: &SessionLog) -> Result<Vec<bool>, String> {
    let mut open: i64 = 0;
    let mut cuts = vec![true];
    for &seq in log.nodes() {
        let event: Option<&Event> = usize::try_from(seq)
            .ok()
            .and_then(|index| log.events().get(index));
        open += match event.map(|event| (event.kind.as_str(), &event.data)) {
            Some(("assistant/message", data)) => {
                data["message"]["content"].as_array().map_or(0, |content| {
                    content
                        .iter()
                        .filter(|block| block["type"] == "tool-call")
                        .count() as i64
                })
            }
            Some(("tool/result", _)) => -1,
            _ => 0,
        };
        if open < 0 {
            return Err(format!(
                "tool-pairing balance: tool/result at surface seq {seq} has no matching \
                 tool-call (corrupt surface)"
            ));
        }
        cuts.push(open == 0);
    }
    Ok(cuts)
}

/// How many entries at the head of the conversation to summarize, keeping a tail of at least
/// `retain` tokens. 0 when there is nothing to take.
fn select(log: &SessionLog, nodes: &[(u64, u64)], retain: u64) -> Result<usize, String> {
    let mut kept = 0;
    let mut from = nodes.len();
    for (index, (_, tokens)) in nodes.iter().enumerate().rev() {
        kept += tokens;
        from = index;
        if kept >= retain {
            break;
        }
    }
    if from == 0 || nodes.is_empty() {
        return Ok(0);
    }
    let cuts = balanced_cuts(log)?;
    while from > 0 && cuts.get(from) != Some(&true) {
        from -= 1;
    }
    Ok(from)
}

fn measured(session: &LiveSession) -> Measured {
    session.with_log(|log| measure(log, None))
}

fn summary_request(log: &SessionLog, route: Route, shadowed: &[(u64, u64)]) -> SummaryRequest {
    let mut messages: Vec<Message> = shadowed
        .iter()
        .filter_map(|(seq, _)| log.surface().iter().find(|message| message.seq == *seq))
        .map(|message| message.message.clone())
        .collect();
    let mut rest = Object::new();
    rest.insert("kind".into(), "plugin".into());
    rest.insert("plugin".into(), "dsh-compaction-basic".into());
    messages.push(Message::new(
        Role::User,
        vec![ContentBlock::text(INSTRUCTION)],
        MessageSource::Other(rest),
    ));
    ModelRequest {
        provider: route.provider,
        model: route.model,
        system: route.system,
        messages,
        tools: route.tools,
        max_tokens: Some(SUMMARY_MAX_TOKENS),
        purpose: Some(Purpose::Compaction),
        session: Some(log.header().id.clone()),
    }
}

/// The blocks the model wrote and the text among them, or why they are no summary.
fn summary_of(answer: &BlockAssembler) -> Result<(Vec<ContentBlock>, Vec<ContentBlock>), String> {
    match answer.finish() {
        FinishReason::Error { failure } => return Err(failure.message),
        FinishReason::Aborted { failure } => {
            return Err(failure.map_or_else(String::new, |failure| failure.message));
        }
        FinishReason::MaxTokens => {
            return Err(
                "summarization truncated at the token cap (incomplete checkpoint)".to_string(),
            );
        }
        FinishReason::Stop | FinishReason::ToolCalls => {}
    }
    let raw = answer.blocks()?;
    if raw
        .iter()
        .any(|block| matches!(block, ContentBlock::Image { .. }))
    {
        return Err("compaction summary cannot contain image output".to_string());
    }
    let summary: Vec<ContentBlock> = raw
        .iter()
        .filter(|block| matches!(block, ContentBlock::Text { .. }))
        .cloned()
        .collect();
    let written = summary
        .iter()
        .any(|block| matches!(block, ContentBlock::Text { text } if !js::trim(text).is_empty()));
    if !written {
        return Err("summarization produced no text summary content".to_string());
    }
    Ok((raw, summary))
}

/// Replaces the first `count` entries of the conversation by a summary of them, between a
/// `compaction/start` and a `compaction/end` that says why when it did not work.
fn compact(
    session: &LiveSession,
    count: usize,
    summarizer: &mut dyn Summarizer,
) -> Result<(), Stop> {
    let turn = session.with_log(|log| {
        ensure_inactive(log, "compaction")?;
        open_turn(log).ok_or_else(|| {
            "compactRegion: no open turn — automatic compaction events must be enclosed in a turn"
                .to_string()
        })
    })?;
    let id = uuid::Uuid::new_v4().to_string();
    let lifecycle = json!({ "compactionId": id, "turn": turn });
    let start = session.append(NewEvent::new("compaction/start", lifecycle.clone()))?;
    let outcome = replace(session, count, &id, start.seq, summarizer);
    let mut end = lifecycle;
    let failure = match &outcome {
        Ok(()) => None,
        Err(Stop::Failed(message)) => Some(message.clone()),
        // The log refused an entry of the summary; the bracket is still closed if it can be.
        Err(Stop::Session(error)) => Some(error.to_string()),
    };
    if let Some(message) = failure {
        // `errorChain` names an error without a message by its class.
        let message = if message.is_empty() {
            "Error".to_string()
        } else {
            message
        };
        end["error"] = message.into();
    }
    session.append(NewEvent::new("compaction/end", end))?;
    outcome
}

fn replace(
    session: &LiveSession,
    count: usize,
    id: &str,
    start: u64,
    summarizer: &mut dyn Summarizer,
) -> Result<(), Stop> {
    let before = measured(session).nodes;
    let shadowed = before.get(..count).unwrap_or(&before);
    let request = session
        .with_log(|log| route(log).map(|route| summary_request(log, route, shadowed)))
        .ok_or_else(|| "no provider/model available for summarization".to_string())?;
    let (provider, model) = (request.provider.clone(), request.model.clone());
    let answer = summarizer.summarize(request)?;
    let (raw, summary) = summary_of(&answer)?;

    let mut content = vec![ContentBlock::text(format!(
        "{PREAMBLE}\n\n<compacted-summary>"
    ))];
    content.extend(summary.iter().cloned());
    content.push(ContentBlock::text("</compacted-summary>"));
    let mut source = Object::new();
    source.insert("compactionId".into(), id.into());
    let checkpoint = Message::new(
        Role::User,
        content,
        MessageSource::plugin("compact", None, source),
    );
    let framed = message_tokens(&checkpoint);
    let replaced: u64 = shadowed.iter().map(|(_, tokens)| tokens).sum();
    if framed >= replaced {
        return Err(Stop::Failed(format!(
            "summary is not smaller than the shadowed content ({framed} estimated framed tokens \
             >= {replaced})"
        )));
    }
    if measured(session).nodes != before {
        return Err(Stop::Failed(
            "compaction: session surface changed during summarization".to_string(),
        ));
    }

    let seqs: Vec<u64> = shadowed.iter().map(|(seq, _)| *seq).collect();
    let (Some(&first), Some(&last)) = (seqs.first(), seqs.last()) else {
        return Err(Stop::Failed("compaction: nothing was selected".to_string()));
    };
    let blocks = |blocks: &[ContentBlock]| ubume_json::to_value(&blocks);
    let mut data = json!({
        "compactionId": id,
        "summary": blocks(&summary)?,
        "rawOutput": blocks(&raw)?,
        "llmStreamCall": true,
        "shadowedRange": { "start": first, "end": last },
        "shadowedSeqs": seqs,
        "shadowedTokenCount": replaced,
        "provider": provider,
        "model": model,
        "maxTokens": SUMMARY_MAX_TOKENS,
    });
    if let Some(usage) = answer.usage() {
        data["usage"] = ubume_json::to_value(usage)?;
    }
    let summary = session.append(NewEvent::new("compaction/summary", data))?;
    let mut sources = vec![start, summary.seq];
    sources.extend(seqs);
    session.append(NewEvent {
        kind: "user/message",
        data: checkpoint.to_value(),
        source_event_seqs: Some(sources),
        surface_op: Some(SurfaceOp::Replace {
            start: first,
            end: last,
        }),
    })?;
    Ok(())
}

fn threshold(window: u64, ratio: f64) -> u64 {
    (window as f64 * ratio).floor() as u64
}

fn pressure(
    session: &LiveSession,
    at: At<'_>,
    summarizer: &mut dyn Summarizer,
) -> Result<Outcome, Stop> {
    if session.with_log(route).is_none() {
        return Ok(Outcome::Nothing);
    }
    let mut current = measured(session);
    session.with_log(|log| ensure_inactive(log, "automatic pressure compaction"))?;
    let limit = threshold(at.context_window, THRESHOLD_RATIO);
    let retain = threshold(at.context_window, RETAIN_RATIO);
    if current.total_tokens < limit {
        return Ok(Outcome::Nothing);
    }
    prune(session, 0, 0)?;
    current = measured(session);
    if current.total_tokens < limit {
        return Ok(Outcome::Nothing);
    }
    let mut compacted = false;
    for _ in 0..=RETRIES {
        let count = session.with_log(|log| select(log, &current.nodes, retain))?;
        if count == 0 {
            if !compacted {
                return Ok(Outcome::Nothing);
            }
            break;
        }
        compact(session, count, summarizer)?;
        compacted = true;
        current = measured(session);
        if current.total_tokens < limit {
            return Ok(Outcome::Compacted);
        }
    }
    Err(Stop::Failed(format!(
        "compaction still above threshold after {} compaction attempts ({} estimated tokens >= \
         threshold {limit})",
        RETRIES + 1,
        current.total_tokens
    )))
}

/// Compacts when the conversation has reached its share of the window. The loop calls this
/// before a step, after it has asked for the runtime context and before the step's messages are
/// added.
pub fn before_step(
    session: &LiveSession,
    at: At<'_>,
    summarizer: &mut dyn Summarizer,
) -> Result<Outcome, SessionError> {
    if at.cancel.is_cancelled() {
        return Ok(Outcome::Nothing);
    }
    match pressure(session, at, summarizer) {
        Ok(outcome) => Ok(outcome),
        Err(Stop::Failed(message)) => Ok(Outcome::Failed(message)),
        // The harness catches this too: the turn goes on.
        Err(Stop::Session(error)) => Ok(Outcome::Failed(error.to_string())),
    }
}

fn overflow(session: &LiveSession, summarizer: &mut dyn Summarizer) -> Result<(), Stop> {
    prune(session, 0, 0)?;
    let current = measured(session);
    let count = session.with_log(|log| select(log, &current.nodes, 0))?;
    if count > 0 {
        compact(session, count, summarizer)?;
    }
    Ok(())
}

/// Shortens the conversation as far as it can after the server refused a request as too long
/// (`CONTEXT_WINDOW_EXCEEDED`). True: send the request again.
pub fn after_overflow(
    session: &LiveSession,
    at: At<'_>,
    summarizer: &mut dyn Summarizer,
) -> Result<bool, SessionError> {
    if at.cancel.is_cancelled()
        || at.overflow_retries >= MAX_OVERFLOW_RETRIES
        || session.with_log(route).is_none()
    {
        return Ok(false);
    }
    let start = session.with_log(|log| log.events().len());
    // Why it failed does not matter: an attempt that changed the conversation on the way, such
    // as by shortening a result, is worth another try.
    let _ = overflow(session, summarizer);
    let changed = session.with_log(|log| {
        log.events()[start..]
            .iter()
            .any(|event| matches!(event.surface_op, Some(SurfaceOp::Replace { .. })))
    });
    Ok(changed && !at.cancel.is_cancelled())
}
