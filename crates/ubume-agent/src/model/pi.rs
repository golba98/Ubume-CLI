//! What both pi-ai paths share: the answer being written, the exchange with the server and how
//! an answer ends. Reference: `dsh-llm-pi-ai` `toStreamChunks` and the adapter around it.

use std::time::Instant;

use ubume_core::CancelToken;
use ubume_core::http::{HttpError, HttpErrorKind, Request};
use ubume_json::{Object, Value};

use super::client::LocalModel;
use super::failure;
use super::guard::{Guard, Stop};
use super::history::{Block, PROVIDER};
use super::wire::{self, Arrived, Broken, Exchange};
use crate::message::ContentBlock;
use crate::stream::{FinishReason, LlmFailure, StreamChunk, TokenUsage};

#[derive(Default)]
pub(super) struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
}

impl Usage {
    pub fn sum(&mut self) {
        self.total = self.input + self.output + self.cache_read + self.cache_write;
    }
}

/// pi-ai's assistant message as it grows.
pub(super) struct Answer {
    pub api: &'static str,
    pub model: String,
    pub blocks: Vec<Block>,
    pub usage: Usage,
    /// `pending` until the server says how the answer ended.
    pub stop_reason: &'static str,
    pub error: Option<String>,
    pub response_id: Option<Value>,
    pub response_model: Option<String>,
    /// Saved with the answer on the protocol that checks thinking against it.
    pub prefix: Option<String>,
    pub earlier_thinking_left_out: bool,
}

impl Answer {
    pub fn new(api: &'static str, model: &str) -> Answer {
        Answer {
            api,
            model: model.to_string(),
            blocks: Vec::new(),
            usage: Usage::default(),
            stop_reason: "pending",
            error: None,
            response_id: None,
            response_model: None,
            prefix: None,
            earlier_thinking_left_out: false,
        }
    }

    pub fn start(&self, index: usize) -> StreamChunk {
        let block_type = match self.blocks[index] {
            Block::Text { .. } => "text",
            Block::Thinking { .. } => "reasoning",
            Block::ToolCall { .. } => "tool-call",
        };
        StreamChunk::BlockStart {
            index,
            block_type: block_type.into(),
        }
    }

    pub fn end(&self, index: usize) -> StreamChunk {
        let block = match &self.blocks[index] {
            Block::Text { text } => ContentBlock::text(text.clone()),
            Block::Thinking { text, .. } => ContentBlock::Reasoning { text: text.clone() },
            Block::ToolCall {
                id,
                name,
                arguments,
                ..
            } => ContentBlock::ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: ubume_json::stringify(arguments),
            },
        };
        StreamChunk::BlockEnd { index, block }
    }

    /// What is needed to send this answer back as the same model wrote it.
    fn replay_state(&self) -> Value {
        let mut response = Object::new();
        let mut put = |key: &str, value: Value| {
            response.insert(key.into(), value);
        };
        put("kind", "pi-ai".into());
        put("version", 2.into());
        put("api", self.api.into());
        put("provider", PROVIDER.into());
        put("model", self.model.as_str().into());
        if let Some(model) = &self.response_model {
            put("responseModel", model.as_str().into());
        }
        if let Some(id) = &self.response_id {
            put("responseId", id.clone());
        }
        put("stopReason", self.stop_reason.into());
        if let Some(prefix) = &self.prefix {
            put("prefix", prefix.as_str().into());
        }
        if self.earlier_thinking_left_out {
            put("earlierThinkingLeftOut", true.into());
        }
        let blocks: Value = self
            .blocks
            .iter()
            .map(|block| {
                let mut state = Object::new();
                match block {
                    Block::Text { .. } => {
                        state.insert("type".into(), "text".into());
                    }
                    Block::Thinking {
                        signature,
                        redacted,
                        ..
                    } => {
                        state.insert("type".into(), "reasoning".into());
                        if let Some(signature) = signature {
                            state.insert("thinkingSignature".into(), signature.as_str().into());
                        }
                        if *redacted {
                            state.insert("redacted".into(), true.into());
                        }
                    }
                    Block::ToolCall { .. } => {
                        state.insert("type".into(), "tool-call".into());
                    }
                }
                Value::Object(state)
            })
            .collect();
        ubume_json::json!({ "response": response, "blocks": blocks })
    }

    fn finish_reason(&self, window: u64) -> FinishReason {
        let input = self.usage.input + self.usage.cache_read;
        let overflow = match self.stop_reason {
            "error" => self
                .error
                .as_deref()
                .is_some_and(failure::is_context_overflow),
            "stop" => input > window,
            "length" => self.usage.output == 0 && input as f64 >= window as f64 * 0.99,
            _ => false,
        };
        let failed = |code: &str, message: String| FinishReason::Error {
            failure: LlmFailure::new(code, message),
        };
        if overflow {
            let message = self.error.clone().unwrap_or_else(|| {
                format!(
                    "pi-ai detected context overflow for model \"{}\"",
                    self.model
                )
            });
            return failed("CONTEXT_WINDOW_EXCEEDED", message);
        }
        match self.stop_reason {
            "stop" if self.blocks.is_empty() => failed(
                "EMPTY_RESPONSE",
                format!(
                    "model \"{}\" returned a completed response with no content",
                    self.model
                ),
            ),
            "stop" => FinishReason::Stop,
            "length" => FinishReason::MaxTokens,
            "toolUse" => FinishReason::ToolCalls,
            "aborted" => FinishReason::Aborted {
                failure: Some(LlmFailure::new(
                    "ABORTED",
                    self.error.as_deref().unwrap_or("pi-ai stream aborted"),
                )),
            },
            _ => {
                let text = self.error.as_deref().unwrap_or("pi-ai stream error");
                failed(failure::classify(text), text.to_string())
            }
        }
    }

    fn usage_chunk(&self) -> StreamChunk {
        let some = |count: u64| (count > 0).then_some(count);
        StreamChunk::Usage {
            usage: TokenUsage {
                input_tokens: self.usage.input,
                output_tokens: self.usage.output,
                total_tokens: Some(self.usage.total),
                cache_read_tokens: some(self.usage.cache_read),
                cache_write_tokens: some(self.usage.cache_write),
                reasoning_tokens: None,
            },
        }
    }

    /// Ends an answer the server completed.
    pub fn done(&self, window: u64, guard: &mut Guard<'_>) -> Result<(), Stop> {
        guard.push(self.usage_chunk())?;
        guard.push(StreamChunk::Finish {
            reason: self.finish_reason(window),
            replay_state: Some(self.replay_state()),
        })
    }

    /// Ends an answer that went wrong.
    pub fn failed(
        &mut self,
        message: String,
        cancelled: bool,
        window: u64,
        guard: &mut Guard<'_>,
    ) -> Result<(), Stop> {
        self.stop_reason = if cancelled { "aborted" } else { "error" };
        self.error = Some(message);
        guard.push(self.usage_chunk())?;
        guard.push(StreamChunk::Finish {
            reason: self.finish_reason(window),
            replay_state: None,
        })
    }
}

/// Why the body of a streamed answer ended early.
pub(super) enum Cut {
    /// The answer goes wrong with this message.
    Failed(String),
    /// Nothing came within the idle limit.
    Idle,
    Cancelled,
}

/// The idle limit ends the answer with nothing but its own finish.
pub(super) fn idle(model: &LocalModel, guard: &mut Guard<'_>) -> Result<(), Stop> {
    guard.push(StreamChunk::Finish {
        reason: FinishReason::Error {
            failure: LlmFailure::new(
                "TIMEOUT",
                format!(
                    "pi-ai stream idle timeout after {}ms",
                    model.idle_limit.as_millis()
                ),
            ),
        },
        replay_state: None,
    })
}

/// Hands over a chunk and starts the wait for the next one anew.
pub(super) fn emit(
    model: &LocalModel,
    exchange: &mut Exchange,
    guard: &mut Guard<'_>,
    chunk: StreamChunk,
) -> Result<(), Stop> {
    guard.push(chunk)?;
    exchange.deadline = Instant::now() + model.idle_limit;
    Ok(())
}

/// The next bytes of the body, `None` at its end.
pub(super) fn read(exchange: &Exchange) -> Result<Option<Vec<u8>>, Cut> {
    loop {
        return match exchange.next() {
            Ok(Arrived::Bytes(bytes)) => Ok(Some(bytes)),
            Ok(Arrived::End) => Ok(None),
            Ok(Arrived::Head(_)) => continue,
            Err(Broken::Cancelled) => Err(Cut::Cancelled),
            Err(Broken::TimedOut) => Err(Cut::Idle),
            Err(Broken::Http(_)) => Err(Cut::Failed("terminated".into())),
        };
    }
}

/// The message of a request that brought no response.
fn unreachable(error: &HttpError) -> String {
    match error.kind {
        HttpErrorKind::Timeout => "Request timed out.".into(),
        _ => "Connection error.".into(),
    }
}

/// Sends the request and waits for the answer to begin. When the server refuses it, the answer
/// ends here with what `refused` makes of the status and body, and `None` is returned.
pub(super) fn open(
    model: &LocalModel,
    request: Request,
    cancel: &CancelToken,
    answer: &mut Answer,
    refused: fn(u16, &str) -> String,
    guard: &mut Guard<'_>,
) -> Result<Option<Exchange>, Stop> {
    open_or_again(
        model,
        request,
        cancel,
        answer,
        refused,
        &mut |_, _| None,
        guard,
    )
}

/// [`open`], where `again` may answer a refusal with another request to send in its place.
pub(super) fn open_or_again(
    model: &LocalModel,
    mut request: Request,
    cancel: &CancelToken,
    answer: &mut Answer,
    refused: fn(u16, &str) -> String,
    again: &mut dyn FnMut(u16, &str) -> Option<Request>,
    guard: &mut Guard<'_>,
) -> Result<Option<Exchange>, Stop> {
    let window = model.config.context_window;
    let failed = |broken: Broken| match broken {
        Broken::Cancelled => Cut::Cancelled,
        Broken::TimedOut => Cut::Idle,
        Broken::Http(error) => Cut::Failed(unreachable(&error)),
    };
    let message = loop {
        if cancel.is_cancelled() {
            answer.failed("This operation was aborted".into(), true, window, guard)?;
            return Ok(None);
        }
        let sent = Exchange::send(model.http.clone(), request, cancel, model.idle_limit);
        let exchange = match sent {
            Ok(exchange) => exchange,
            Err(error) => {
                answer.failed(unreachable(&error), false, window, guard)?;
                return Ok(None);
            }
        };
        let head = exchange.next().map_err(failed).and_then(|head| match head {
            Arrived::Head(status) => Ok(status),
            _ => Err(Cut::Failed("Connection error.".into())),
        });
        break match head {
            Ok(status) if (200..300).contains(&status) => return Ok(Some(exchange)),
            Ok(status) => {
                let body = match exchange.body() {
                    Ok(body) => Ok(wire::text(&body)),
                    Err(Broken::Http(_)) => Ok("terminated".to_string()),
                    Err(other) => Err(failed(other)),
                };
                match body {
                    Ok(body) => {
                        if let Some(next) = again(status, &body) {
                            request = next;
                            continue;
                        }
                        Ok(refused(status, &body))
                    }
                    Err(cut) => Err(cut),
                }
            }
            Err(cut) => Err(cut),
        };
    };
    match message {
        Ok(message) => answer.failed(message, false, window, guard)?,
        Err(Cut::Failed(message)) => answer.failed(message, false, window, guard)?,
        Err(Cut::Cancelled) => answer.failed("Request aborted".into(), true, window, guard)?,
        Err(Cut::Idle) => idle(model, guard)?,
    }
    Ok(None)
}

/// Whether a JSON value counts as present to JavaScript.
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(found) => *found,
        Value::Number(found) => found.as_f64() != Some(0.0),
        Value::String(found) => !found.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `value[key]` when it counts as present.
pub(super) fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|found| truthy(found))
}

/// A count of tokens; anything but a positive number counts as none.
pub(super) fn count(value: Option<&Value>) -> u64 {
    value
        .and_then(Value::as_f64)
        .map_or(0, |count| count.max(0.0) as u64)
}

/// The SDKs' `APIError.makeMessage`.
pub(super) fn sdk_message(status: Option<u16>, error: Option<&Value>, text: &str) -> String {
    let message = match error.and_then(|error| field(error, "message")) {
        Some(Value::String(message)) => message.clone(),
        Some(other) => ubume_json::stringify(other),
        None => match error.filter(|error| truthy(error)) {
            Some(error) => ubume_json::stringify(error),
            None => text.to_string(),
        },
    };
    match status {
        Some(status) if message.is_empty() => format!("{status} status code (no body)"),
        Some(status) => format!("{status} {message}"),
        None if message.is_empty() => "(no status code or body)".into(),
        None => message,
    }
}
