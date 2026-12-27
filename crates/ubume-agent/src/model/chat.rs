//! The client of Ubume's own, for models without tools or without streaming. Reference:
//! `bin/ubume-local-llm-policy.js`.

use ubume_core::CancelToken;
use ubume_json::{Object, Value, json};
use ubume_text::js::utf16_len;

use super::client::LocalModel;
use super::guard::{Guard, Stop, validate};
use super::wire::{self, Arrived, Broken, Exchange};
use super::{ModelRequest, Purpose};
use crate::message::{ContentBlock, Message, MessageSource, Role, ToolSchema};
use crate::stream::{FinishReason, StreamChunk, TokenUsage};

const MAX_FRAME: usize = 4 * 1024 * 1024;
const BYTE_ORDER_MARK: [u8; 3] = [0xef, 0xbb, 0xbf];
const TIMED_OUT: &str = "Local JSON completion timed out.";

fn thrown(message: impl Into<String>) -> Stop {
    Stop::Thrown(message.into())
}

fn broken(broken: Broken, before_the_head: bool) -> Stop {
    thrown(match broken {
        Broken::TimedOut => TIMED_OUT,
        // The message is not used: the caller sees the cancellation.
        Broken::Cancelled => "This operation was aborted",
        Broken::Http(_) if before_the_head => "fetch failed",
        Broken::Http(_) => "terminated",
    })
}

/// Joins neighbouring messages of one role that hold only text, for servers that want the
/// roles to alternate.
fn coalesce(messages: &[Message]) -> Vec<Message> {
    let plain = |message: &Message| {
        message
            .content
            .iter()
            .all(|block| matches!(block, ContentBlock::Text { .. }))
    };
    let mut result: Vec<Message> = Vec::new();
    for message in messages {
        match result.last_mut() {
            Some(before) if before.role == message.role && plain(before) && plain(message) => {
                before.content.push(ContentBlock::text("\n\n"));
                before.content.extend(message.content.iter().cloned());
            }
            _ => result.push(message.clone()),
        }
    }
    result
}

fn text<'a>(blocks: impl IntoIterator<Item = &'a ContentBlock>) -> Result<String, String> {
    let mut all = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: found } => all.push_str(found),
            ContentBlock::Reasoning { .. } => {}
            ContentBlock::Image { .. } => {
                return Err("Nonstreamed Local image input is unavailable; select a streaming vision model. No attachment was discarded.".into());
            }
            ContentBlock::ToolResult { content, .. } => all.push_str(&text(content)?),
            ContentBlock::ToolCall { .. } => {
                return Err(format!("Unsupported Local content block: {}", block.kind()));
            }
        }
    }
    Ok(all)
}

fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect::<Object>(),
    )
}

/// The request's messages. Reasoning of this same model is history it needs; anyone else's is
/// left out.
fn messages(request: &ModelRequest) -> Result<Vec<Value>, String> {
    let mut messages = Vec::new();
    if let Some(system) = request.system.as_ref().filter(|system| !system.is_empty()) {
        messages.push(json!({ "role": "system", "content": system }));
    }
    for message in coalesce(&request.messages) {
        let role = Value::from(message.role.id());
        let (results, rest): (Vec<_>, Vec<_>) = message
            .content
            .iter()
            .partition(|block| matches!(block, ContentBlock::ToolResult { .. }));
        if !results.is_empty() {
            for result in results {
                if let ContentBlock::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } = result
                {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": text(content)?,
                    }));
                }
            }
            if !rest.is_empty() {
                messages.push(object([("role", role), ("content", text(rest)?.into())]));
            }
            continue;
        }
        let content = text(
            message
                .content
                .iter()
                .filter(|block| !matches!(block, ContentBlock::ToolCall { .. })),
        )?;
        let own = message.role == Role::Assistant
            && matches!(&message.source, MessageSource::Model { provider, model, .. }
                if *provider == request.provider && *model == request.model);
        let reasoning: Vec<&str> = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Reasoning { text } if own => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let reasoning = reasoning.join("\n");
        let calls: Vec<Value> = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => Some(json!({
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments },
                })),
                _ => None,
            })
            .collect();
        let content = if content.is_empty() {
            Value::Null
        } else {
            content.into()
        };
        let mut fields = vec![("role", role), ("content", content)];
        if !reasoning.is_empty() {
            fields.push(("reasoning_content", reasoning.into()));
        }
        if !calls.is_empty() {
            fields.push(("tool_calls", calls.into()));
        }
        messages.push(object(fields));
    }
    Ok(messages)
}

fn tool(tool: &ToolSchema) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.parameters,
        },
    })
}

/// The request body, refused when the estimate leaves too little room for an answer.
fn body(model: &LocalModel, request: &ModelRequest) -> Result<Value, String> {
    let config = &model.config;
    let messages = messages(request)?;
    let tools: Vec<Value> = request.tools.iter().map(tool).collect();
    let mut measured = Object::new();
    measured.insert("messages".into(), messages.clone().into());
    if !tools.is_empty() {
        measured.insert("tools".into(), tools.clone().into());
    }
    let window = config.context_window;
    let estimate = utf16_len(&ubume_json::stringify(&Value::Object(measured))).div_ceil(3) as u64;
    let reserve = 256.max((window as f64 * 0.05).ceil() as u64);
    let remaining = window as i64 - estimate as i64 - reserve as i64;
    if remaining < 256 {
        return Err(format!(
            "Local context limit: estimated input {estimate} plus reserve {reserve} leaves insufficient output in the loaded {window}-token window. Compact the conversation or load a larger context."
        ));
    }
    let max_tokens = request
        .max_tokens
        .unwrap_or(config.max_tokens)
        .min(remaining as u64);
    let mut fields = vec![
        ("model", Value::from(request.model.as_str())),
        ("messages", messages.into()),
        ("stream", config.streaming.into()),
        ("max_tokens", max_tokens.into()),
    ];
    if config.tools && !tools.is_empty() {
        fields.push(("tools", tools.into()));
    }
    // The harness gives a summary request no reasoning effort.
    if let Some(effort) = config
        .reasoning_effort
        .as_deref()
        .filter(|_| request.purpose != Some(Purpose::Compaction))
    {
        fields.push(("reasoning_effort", effort.into()));
    }
    if config.streaming {
        fields.push(("stream_options", json!({ "include_usage": true })));
    }
    Ok(object(fields))
}

pub(super) fn answer(
    model: &LocalModel,
    request: &ModelRequest,
    cancel: &CancelToken,
    guard: &mut Guard<'_>,
) -> Result<(), Stop> {
    let body = body(model, request).map_err(Stop::Thrown)?;
    if cancel.is_cancelled() {
        return Err(thrown("This operation was aborted"));
    }
    let config = &model.config;
    let base = config
        .base_url
        .strip_suffix('/')
        .unwrap_or(&config.base_url);
    let authorization = format!("Bearer {}", config.api_key);
    let post = model
        .post(
            &format!("{base}/chat/completions"),
            &[("authorization", &authorization)],
            ubume_json::stringify(&body),
        )
        .manual_redirect();
    let exchange = Exchange::send(model.http.clone(), post, cancel, model.request_limit)
        .map_err(|_| thrown("fetch failed"))?;
    let status = match exchange.next().map_err(|error| broken(error, true))? {
        Arrived::Head(status) => status,
        _ => return Err(thrown("fetch failed")),
    };
    if !(200..300).contains(&status) {
        let body = wire::text(&exchange.body().map_err(|error| broken(error, false))?);
        return Err(thrown(format!(
            "Local JSON completion returned HTTP {status}: {}",
            ubume_text::js::slice(&body, 0, 1000)
        )));
    }
    if config.streaming {
        stream(&exchange, guard)
    } else {
        whole(&exchange, &request.tools, guard)
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(found)) => *found,
        Some(Value::Number(found)) => found.as_f64() != Some(0.0),
        Some(Value::String(found)) => !found.is_empty(),
        Some(_) => true,
    }
}

fn usage(value: Option<&Value>) -> Option<StreamChunk> {
    let count = |key: &str| value?.get(key)?.as_f64().map(|count| count.max(0.0) as u64);
    Some(StreamChunk::Usage {
        usage: TokenUsage {
            input_tokens: count("prompt_tokens")?,
            output_tokens: count("completion_tokens")?,
            ..TokenUsage::default()
        },
    })
}

/// Where the first blank line of `buffer` is: its start and the start of what follows.
fn boundary(buffer: &[u8]) -> Option<(usize, usize)> {
    (0..buffer.len()).find_map(|at| {
        let first = if buffer[at..].starts_with(b"\r\n") {
            2
        } else if buffer[at] == b'\n' {
            1
        } else {
            return None;
        };
        let rest = &buffer[at + first..];
        if rest.starts_with(b"\r\n") {
            Some((at, at + first + 2))
        } else if rest.starts_with(b"\n") {
            Some((at, at + first + 1))
        } else {
            None
        }
    })
}

#[derive(Default)]
struct Chat {
    content: String,
    reason: Option<Value>,
    started: bool,
}

impl Chat {
    /// Takes one frame; true once the server says it is done.
    fn frame(&mut self, frame: &str, guard: &mut Guard<'_>) -> Result<bool, Stop> {
        let data: Vec<&str> = frame
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .filter_map(|line| line.strip_prefix("data:"))
            .map(ubume_text::js::trim_start)
            .collect();
        let data = data.join("\n");
        if data.is_empty() {
            return Ok(false);
        }
        if ubume_text::js::trim(&data) == "[DONE]" {
            return Ok(true);
        }
        let event = ubume_json::parse(&data).map_err(Stop::Thrown)?;
        if truthy(event.get("error")) {
            let message = event
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str);
            return Err(thrown(message.unwrap_or("Local streaming request failed.")));
        }
        let choice = event.get("choices").and_then(|choices| choices.get(0));
        let delta = choice.and_then(|choice| choice.get("delta"));
        let calls = delta.and_then(|delta| delta.get("tool_calls"));
        let called = match calls {
            Some(Value::Array(calls)) => !calls.is_empty(),
            Some(Value::String(calls)) => !calls.is_empty(),
            _ => false,
        };
        if called {
            return Err(thrown(
                "Chat-only model returned an unoffered tool call; no operation was executed.",
            ));
        }
        let content = delta
            .and_then(|delta| delta.get("content"))
            .and_then(Value::as_str);
        if let Some(text) = content.filter(|text| !text.is_empty()) {
            if !self.started {
                self.started = true;
                guard.push(StreamChunk::BlockStart {
                    index: 0,
                    block_type: "text".into(),
                })?;
            }
            self.content.push_str(text);
            guard.push(StreamChunk::TextDelta {
                index: 0,
                text: text.to_string(),
            })?;
        }
        let reason = choice.and_then(|choice| choice.get("finish_reason"));
        if truthy(reason) {
            self.reason = reason.cloned();
        }
        if let Some(chunk) = usage(event.get("usage")) {
            guard.push(chunk)?;
        }
        Ok(false)
    }
}

fn stream(exchange: &Exchange, guard: &mut Guard<'_>) -> Result<(), Stop> {
    let mut chat = Chat::default();
    let mut buffer: Vec<u8> = Vec::new();
    let mut begun = false;
    let mut done = false;
    while !done {
        match exchange.next().map_err(|error| broken(error, false))? {
            Arrived::Bytes(bytes) => buffer.extend(bytes),
            Arrived::Head(_) => continue,
            Arrived::End => break,
        }
        // A byte order mark is dropped, as every decoder of the web drops it.
        if !begun && buffer.len() >= BYTE_ORDER_MARK.len() {
            begun = true;
            if buffer.starts_with(&BYTE_ORDER_MARK) {
                buffer.drain(..BYTE_ORDER_MARK.len());
            }
        }
        // The limit counts UTF-16 units, which are never more than the bytes.
        if buffer.len() > MAX_FRAME && utf16_len(&String::from_utf8_lossy(&buffer)) > MAX_FRAME {
            return Err(thrown("Local SSE frame exceeded 4 MiB."));
        }
        while !done && let Some((end, next)) = boundary(&buffer) {
            let frame = String::from_utf8_lossy(&buffer[..end]).into_owned();
            buffer.drain(..next);
            done = chat.frame(&frame, guard)?;
        }
    }
    let reason = chat.reason.as_ref().and_then(Value::as_str);
    let reason = match reason {
        Some("stop") => FinishReason::Stop,
        Some("length") => FinishReason::MaxTokens,
        _ => {
            return Err(thrown(
                "Local chat stream ended without a successful terminal finish.",
            ));
        }
    };
    if chat.started {
        guard.push(StreamChunk::BlockEnd {
            index: 0,
            block: ContentBlock::text(chat.content),
        })?;
    }
    guard.push(StreamChunk::Finish {
        reason,
        replay_state: None,
    })
}

/// The chunks of an answer that arrived whole.
fn chunks(body: &Value, tools: &[ToolSchema]) -> Result<Vec<StreamChunk>, String> {
    let choice = body
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first())
        .filter(|choice| choice.is_object())
        .ok_or("Local server returned no completion choice.")?;
    let message = choice
        .get("message")
        .filter(|message| message.is_object())
        .ok_or("Local server returned no assistant message.")?;
    let mut chunks = Vec::new();
    let mut index = 0;
    for (field, reasoning) in [("reasoning_content", true), ("content", false)] {
        let Some(text) = message.get(field).and_then(Value::as_str) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let text = text.to_string();
        let (block_type, delta, block) = if reasoning {
            (
                "reasoning",
                StreamChunk::ReasoningDelta {
                    index,
                    text: text.clone(),
                },
                ContentBlock::Reasoning { text },
            )
        } else {
            (
                "text",
                StreamChunk::TextDelta {
                    index,
                    text: text.clone(),
                },
                ContentBlock::Text { text },
            )
        };
        chunks.push(StreamChunk::BlockStart {
            index,
            block_type: block_type.into(),
        });
        chunks.push(delta);
        chunks.push(StreamChunk::BlockEnd { index, block });
        index += 1;
    }
    let calls = match message.get("tool_calls") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(calls)) => calls,
        Some(_) => return Err("Local tool_calls must be an array.".into()),
    };
    let mut ids = Vec::new();
    for call in calls {
        let function = call.get("function");
        let field = |key: &str| function.and_then(|function| function.get(key)?.as_str());
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && !ids.contains(id));
        let (Some(id), Some(name), Some(arguments)) = (id, field("name"), field("arguments"))
        else {
            return Err("Local server returned an invalid or duplicate tool-call identity.".into());
        };
        ids.push(id);
        validate(arguments, name, tools)?;
        chunks.push(StreamChunk::BlockStart {
            index,
            block_type: "tool-call".into(),
        });
        chunks.push(StreamChunk::ToolCallDelta {
            index,
            id: id.to_string(),
            name: Some(name.to_string()),
            arguments_delta: arguments.to_string(),
        });
        chunks.push(StreamChunk::BlockEnd {
            index,
            block: ContentBlock::ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: arguments.to_string(),
            },
        });
        index += 1;
    }
    let finish = choice.get("finish_reason");
    let reason = match finish.and_then(Value::as_str) {
        Some("length") if !calls.is_empty() => {
            return Err("Local server truncated a tool request; no operation was executed.".into());
        }
        Some("length") => FinishReason::MaxTokens,
        Some("stop" | "tool_calls") if !calls.is_empty() => FinishReason::ToolCalls,
        Some("stop" | "tool_calls") => FinishReason::Stop,
        other => {
            let named = match (other, finish) {
                (Some(text), _) => text.to_string(),
                (None, Some(value)) => ubume_json::stringify(value),
                (None, None) => "undefined".into(),
            };
            return Err(format!(
                "Local response ended with unsupported finish reason {named}."
            ));
        }
    };
    chunks.extend(usage(body.get("usage")));
    chunks.push(StreamChunk::Finish {
        reason,
        replay_state: None,
    });
    Ok(chunks)
}

fn whole(exchange: &Exchange, tools: &[ToolSchema], guard: &mut Guard<'_>) -> Result<(), Stop> {
    let body = wire::text(&exchange.body().map_err(|error| broken(error, false))?);
    if body.is_empty() {
        return Err(thrown("Unexpected end of JSON input"));
    }
    let body = ubume_json::parse(&body).map_err(Stop::Thrown)?;
    for chunk in chunks(&body, tools).map_err(Stop::Thrown)? {
        guard.push(chunk)?;
    }
    Ok(())
}
