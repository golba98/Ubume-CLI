//! One step's request to the model, and what follows from its answer. References:
//! `dsh-agent-loop` (`step`, `buildRequest`), `dsh-llm-retry` and `dsh-compaction-basic`.

use ubume_core::{CancelToken, Latch};
use ubume_json::{Object, Value};

use super::calls::Call;
use super::companion::TurnEnd;
use super::turn::{Stop, Turn};
use crate::context::compaction::{self, Summarizer, SummaryRequest};
use crate::context::prompt;
use crate::event::{NewEvent, SurfaceOp, step_data};
use crate::message::{ContentBlock, Message, MessageSource, Role};
use crate::model::retry::{MAX_RETRIES, policy_key, retry_delay};
use crate::model::{ModelClient, ModelRequest};
use crate::session::{LiveSession, SessionLog};
use crate::stream::{BlockAssembler, FinishReason, LlmFailure, StreamChunk};

/// What a server answers when the conversation does not fit its model.
const TOO_LONG: &str = "CONTEXT_WINDOW_EXCEEDED";

/// The tries of one step.
#[derive(Default)]
struct Tries {
    count: u32,
    /// The same for all tries of a step.
    id: Option<String>,
}

/// Sends a request for a summary, outside of any step.
pub(super) struct Summaries<'a> {
    session: &'a LiveSession,
    model: &'a dyn ModelClient,
    cancel: CancelToken,
}

impl Summarizer for Summaries<'_> {
    fn summarize(&mut self, request: SummaryRequest) -> Result<BlockAssembler, String> {
        self.session.flush().map_err(|error| error.to_string())?;
        let mut answer = BlockAssembler::new();
        self.model
            .stream(&request, &self.cancel, &mut |chunk| answer.push(&chunk));
        Ok(answer)
    }
}

/// How often the conversation was rewritten: an entry took the place of others.
fn rewrites(log: &SessionLog) -> usize {
    let replaces = |op: &Option<SurfaceOp>| matches!(op, Some(SurfaceOp::Replace { .. }));
    let events = log.events().iter();
    events.filter(|event| replaces(&event.surface_op)).count()
}

/// The data of the last entry of `kind`.
fn last<'a>(log: &'a SessionLog, kind: &str) -> Option<&'a Value> {
    let mut events = log.events().iter().rev();
    Some(&events.find(|event| event.kind == kind)?.data)
}

/// A number from 0 up to 1.
fn random() -> f64 {
    let bits = uuid::Uuid::new_v4().as_u128() >> 75;
    bits as f64 / (1u64 << 53) as f64
}

impl<'a> Turn<'a> {
    pub fn summarizer(&self) -> Summaries<'a> {
        Summaries {
            session: &self.agent.session,
            model: self.agent.model.as_ref(),
            cancel: self.cancel.clone(),
        }
    }

    /// Asks the model until it has answered or cannot, and runs the tools it calls. Some: the
    /// turn ends with this step.
    pub fn ask(&mut self, starts_series: bool) -> Result<Option<TurnEnd>, Stop> {
        let mut starts_series = starts_series;
        let mut tries = Tries::default();
        loop {
            let request = self.request(std::mem::take(&mut starts_series))?;
            self.agent.session.flush()?;
            let (answer, chunks) = self.listen(&request)?;
            let finish = answer.finish();
            if let FinishReason::Error { failure } = finish {
                self.recover(failure, &mut tries)?;
                continue;
            }
            if let FinishReason::Aborted { failure } = finish {
                let unnamed = || LlmFailure::new("ABORTED", "the request was aborted");
                self.recover(failure.unwrap_or_else(unnamed), &mut tries)?;
                continue;
            }
            let message = answer.message(&request.provider, &request.model)?;
            let calls: Vec<Call> = message.content.iter().filter_map(Call::of).collect();
            self.log_answer(&message, &answer, chunks, false)?;
            self.work.overflow_retries = 0;
            if finish == FinishReason::MaxTokens {
                return Ok(Some(TurnEnd::MaxTokens));
            }
            if calls.is_empty() {
                return Ok(Some(TurnEnd::Completed));
            }
            let concluded = self.run_calls(&calls)?;
            return Ok(concluded.then_some(TurnEnd::Completed));
        }
    }

    /// Puts the request together and logs what is new about it.
    fn request(&mut self, starts_series: bool) -> Result<ModelRequest, Stop> {
        let agent = self.agent;
        let route = &agent.route;
        let system = prompt::system_prompt(agent.sections.clone(), self.variables())?;
        let tools = agent.tools.schemas();
        let mut config = Object::new();
        config.insert("provider".into(), route.provider.as_str().into());
        config.insert("model".into(), route.model.as_str().into());
        if let Some(limit) = route.max_tokens {
            config.insert("maxTokens".into(), limit.into());
        }
        let mut header = Object::new();
        let effort = route.reasoning_effort.as_deref();
        if let Some(effort) = effort {
            config.insert("reasoningEffort".into(), effort.into());
        }
        header.insert("config".into(), Value::Object(config));
        if effort.is_some() {
            header.insert(
                "adapterDefaults".into(),
                ubume_json::json!({ "reasoningEffort": true }),
            );
        }
        if !system.is_empty() {
            header.insert("system".into(), system.as_str().into());
        }
        if !tools.is_empty() {
            let tools = ubume_json::to_value(&tools).map_err(|error| error.to_string())?;
            header.insert("tools".into(), tools);
        }
        let header = Value::Object(header);
        let (messages, rewritten, known, told) = agent.session.with_log(|log| {
            let messages: Vec<Message> = log
                .surface()
                .iter()
                .map(|entry| entry.message.clone())
                .collect();
            let known = last(log, "request/header").map(|data| data["header"] == header);
            let told = last(log, "request/context").cloned();
            (messages, rewrites(log), known, told)
        });
        let series = starts_series || self.work.head != Some(rewritten);
        let reason = match (self.work.head, known) {
            (None, None) => Some("initial"),
            (None, Some(_)) => Some("resume"),
            (Some(_), None | Some(false)) => Some("change"),
            (Some(_), Some(true)) => series.then_some("series"),
        };
        if let Some(reason) = reason {
            let mut data = Object::new();
            data.insert("header".into(), header);
            data.insert("reason".into(), reason.into());
            if reason == "change" && series {
                data.insert("startsSeries".into(), true.into());
            }
            let entry = NewEvent::new("request/header", Value::Object(data));
            agent.session.append(entry)?;
        }
        self.work.head = Some(rewritten);
        let context = ubume_json::json!({
            "provider": route.provider,
            "model": route.model,
            "contextWindow": route.context_window,
        });
        if told.as_ref() != Some(&context) {
            agent
                .session
                .append(NewEvent::new("request/context", context))?;
        }
        self.check()?;
        Ok(ModelRequest {
            provider: route.provider.clone(),
            model: route.model.clone(),
            system: (!system.is_empty()).then_some(system),
            messages,
            tools,
            max_tokens: route.max_tokens,
            purpose: None,
            session: Some(agent.id().to_string()),
        })
    }

    /// Receives an answer and logs its pieces. What had arrived before a cancellation is kept
    /// in the conversation.
    fn listen(&self, request: &ModelRequest) -> Result<(BlockAssembler, Vec<u64>), Stop> {
        let mut answer = BlockAssembler::new();
        let mut seqs = Vec::new();
        let mut broken = None;
        let mut take = |chunk: StreamChunk| {
            if broken.is_some() || self.cancel.is_cancelled() {
                return;
            }
            let mut rest = Object::new();
            let value = ubume_json::to_value(&chunk).unwrap_or_default();
            rest.insert("chunk".into(), value);
            match self.log("assistant/chunk", rest) {
                Ok(event) => {
                    seqs.push(event.seq);
                    answer.push(&chunk);
                }
                Err(error) => broken = Some(error),
            }
        };
        self.agent.model.stream(request, &self.cancel, &mut take);
        if self.cancel.is_cancelled() {
            let content = answer.interrupted_blocks();
            if !content.is_empty() {
                let source = MessageSource::Model {
                    provider: request.provider.clone(),
                    model: request.model.clone(),
                    replay_state: None,
                };
                let message = Message::new(Role::Assistant, content, source);
                self.log_answer(&message, &answer, seqs, true)?;
            }
            return Err(Stop::Cancelled);
        }
        match broken {
            Some(error) => Err(error.into()),
            None => Ok((answer, seqs)),
        }
    }

    fn log_answer(
        &self,
        message: &Message,
        answer: &BlockAssembler,
        chunks: Vec<u64>,
        interrupted: bool,
    ) -> Result<(), Stop> {
        let mut rest = Object::new();
        rest.insert("message".into(), message.to_value());
        if interrupted {
            rest.insert("interrupted".into(), true.into());
        }
        if let Some(usage) = answer.usage() {
            let usage = ubume_json::to_value(usage).unwrap_or_default();
            rest.insert("usage".into(), usage);
        }
        let data = step_data(self.turn, self.step, rest);
        let entry = NewEvent::append("assistant/message", data).from_events(chunks);
        self.agent.session.append(entry)?;
        Ok(())
    }

    /// Does what makes another try worthwhile: waits, or shortens the conversation. Fails when
    /// nothing does.
    fn recover(&mut self, failure: LlmFailure, tries: &mut Tries) -> Result<(), Stop> {
        self.check()?;
        let retry = tries.count + 1;
        if let Some(delay) = retry_delay(&failure.code, retry, random()) {
            tries.count = retry;
            let id = tries
                .id
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
            let id = Value::from(id.as_str());
            let failure = ubume_json::to_value(&failure).unwrap_or_default();
            let mut data = Object::new();
            data.insert("retryId".into(), id.clone());
            data.insert("turn".into(), self.turn.into());
            data.insert("step".into(), self.step.into());
            data.insert("provider".into(), self.agent.route.provider.as_str().into());
            data.insert("mode".into(), "normal".into());
            data.insert("policyKey".into(), policy_key().into());
            data.insert("retry".into(), retry.into());
            data.insert("maxRetries".into(), MAX_RETRIES.into());
            data.insert("delayMs".into(), (delay.as_secs_f64() * 1000.0).into());
            data.insert("failure".into(), failure);
            let entry = NewEvent::new("llm/retry", Value::Object(data));
            self.agent.session.append(entry)?;
            let ended = Latch::new();
            let end = ended.clone();
            let callback = self.cancel.on_cancel(move || end.set());
            ended.wait_timeout(delay);
            self.cancel.remove(callback);
            self.check()?;
            let mut data = Object::new();
            data.insert("retryId".into(), id);
            data.insert("turn".into(), self.turn.into());
            data.insert("step".into(), self.step.into());
            data.insert("retry".into(), retry.into());
            let entry = NewEvent::new("llm/retry-started", Value::Object(data));
            self.agent.session.append(entry)?;
            return Ok(());
        }
        if failure.code == TOO_LONG {
            let session = &self.agent.session;
            let shorter =
                compaction::after_overflow(session, self.position(), &mut self.summarizer())?;
            self.check()?;
            if shorter {
                self.work.overflow_retries += 1;
                return Ok(());
            }
        }
        Err(Stop::Failed(failure))
    }
}

impl Call {
    /// The call a part of an answer makes, if it is one.
    fn of(block: &ContentBlock) -> Option<Call> {
        match block {
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
            } => Some(Call::new(id, name, arguments)),
            _ => None,
        }
    }
}
