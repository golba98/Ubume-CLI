//! The Anthropic messages path. References: pi-ai `api/anthropic-messages.js` and
//! `api/simple-options.js`.

use sha2::{Digest, Sha256};
use ubume_core::CancelToken;
use ubume_core::provider_runtime::local_harness::config::HarnessThinking;
use ubume_json::{Object, Value, json};

use super::client::LocalModel;
use super::guard::{Guard, Stop};
use super::history::{self, Block, Part, Turn, UserContent};
use super::pi::{self, Answer, Cut, count, field, sdk_message, truthy};
use super::sse::{Dialect, Sse, SseEvent};
use super::wire::Exchange;
use super::{ModelRequest, Purpose, partial_json};
use crate::stream::{FinishReason, StreamChunk};

const API: &str = "anthropic-messages";
const BETA: &str = "interleaved-thinking-2025-05-14";
/// The API's words for thinking that no longer fits what stands before it.
const UNBOUND: &str = "The block is bound to a different conversation";

fn normalize_id(id: &str) -> String {
    history::safe_id(id).chars().take(64).collect()
}

fn image(mime: &str, data: &str) -> Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "media_type": mime, "data": data },
    })
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn blank(text: &str) -> bool {
    ubume_text::js::trim(text).is_empty()
}

fn assistant_content(blocks: &[Block]) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text { text: found } => (!blank(found)).then(|| text(found)),
            Block::Thinking {
                text: thinking,
                signature,
                redacted,
            } => {
                if *redacted {
                    let mut block = Object::new();
                    block.insert("type".into(), "redacted_thinking".into());
                    if let Some(signature) = signature {
                        block.insert("data".into(), signature.as_str().into());
                    }
                    return Some(Value::Object(block));
                }
                match signature.as_ref().filter(|signature| !blank(signature)) {
                    Some(signature) => Some(json!({
                        "type": "thinking",
                        "thinking": thinking,
                        "signature": signature,
                    })),
                    None => (!blank(thinking)).then(|| text(thinking)),
                }
            }
            Block::ToolCall {
                id,
                name,
                arguments,
                ..
            } => Some(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": arguments,
            })),
        })
        .collect()
}

fn result_content(content: &[Part]) -> Value {
    if content.iter().all(|part| matches!(part, Part::Text(_))) {
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|part| match part {
                Part::Text(found) => Some(found.as_str()),
                Part::Image { .. } => None,
            })
            .collect();
        return texts.join("\n").into();
    }
    let mut blocks: Vec<Value> = content
        .iter()
        .map(|part| match part {
            Part::Text(found) => text(found),
            Part::Image { mime, data } => image(mime, data),
        })
        .collect();
    if !content.iter().any(|part| matches!(part, Part::Text(_))) {
        blocks.insert(0, text("(see attached image)"));
    }
    blocks.into()
}

fn ephemeral() -> Value {
    json!({ "type": "ephemeral" })
}

/// What the API checks returned thinking against: the system prompt, the tools and every
/// message before it, as sent, without the cache marks and without the thinking itself.
#[derive(Default)]
struct Prefix(Sha256);

impl Prefix {
    fn add(&mut self, value: &Value) {
        let written = ubume_json::stringify(value);
        self.0.update(written.len().to_le_bytes());
        self.0.update(written);
    }

    fn value(&self) -> String {
        let digest = self.0.clone().finalize();
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

fn is_thinking(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking")
    )
}

/// Takes the thinking out of a message. False when nothing is left of it.
fn without_thinking(message: &mut Value) -> bool {
    let Some(Value::Array(blocks)) = message.get_mut("content") else {
        return true;
    };
    blocks.retain(|block| !is_thinking(block));
    !blocks.is_empty()
}

fn add_message(messages: &mut Vec<Value>, prefix: &mut Prefix, message: Value) {
    prefix.add(&message);
    messages.push(message);
}

/// The conversation as sent. With `checked`, an answer keeps its thinking only when `prefix`
/// still is what it was when the answer was made: a change anywhere before an answer (a result
/// shortened, a summary, another system prompt) makes the API refuse its thinking. What is
/// left out stays out of later fingerprints' way, since thinking is never part of them.
fn messages(mut turns: Vec<Turn>, prefix: &mut Prefix, checked: bool) -> Vec<Value> {
    // Thinking the API refused stays out, with all that came before it.
    let refused = turns.iter().rposition(
        |turn| matches!(turn, Turn::Assistant(found) if found.earlier_thinking_left_out),
    );
    for turn in &mut turns[..refused.unwrap_or(0)] {
        if let Turn::Assistant(assistant) = turn {
            assistant.prefix = None;
        }
    }
    let mut messages = Vec::new();
    let mut turns = turns.into_iter().peekable();
    while let Some(turn) = turns.next() {
        match turn {
            Turn::User(UserContent::Text(found)) => {
                if !blank(&found) {
                    let message = json!({ "role": "user", "content": found });
                    add_message(&mut messages, prefix, message);
                }
            }
            Turn::User(UserContent::Parts(parts)) => {
                let content: Vec<Value> = parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text(found) => (!blank(found)).then(|| text(found)),
                        Part::Image { mime, data } => Some(image(mime, data)),
                    })
                    .collect();
                if !content.is_empty() {
                    let message = json!({ "role": "user", "content": content });
                    add_message(&mut messages, prefix, message);
                }
            }
            Turn::Assistant(assistant) => {
                let content = assistant_content(&assistant.blocks);
                let fits = !checked || assistant.prefix.as_deref() == Some(&prefix.value());
                let mut message = json!({ "role": "assistant", "content": content });
                let mut bare = message.clone();
                let kept = without_thinking(&mut bare);
                let sent = if fits {
                    !content.is_empty()
                } else {
                    message = bare.clone();
                    kept
                };
                if kept {
                    prefix.add(&bare);
                }
                if sent {
                    messages.push(message);
                }
            }
            Turn::ToolResult {
                id,
                content,
                is_error,
            } => {
                // Neighbouring results go in one user message.
                let mut results = Vec::new();
                let mut next = Some((id, content, is_error));
                while let Some((id, content, is_error)) = next {
                    results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": result_content(&content),
                        "is_error": is_error,
                    }));
                    next = match turns.next_if(|turn| matches!(turn, Turn::ToolResult { .. })) {
                        Some(Turn::ToolResult {
                            id,
                            content,
                            is_error,
                        }) => Some((id, content, is_error)),
                        _ => None,
                    };
                }
                let message = json!({ "role": "user", "content": results });
                add_message(&mut messages, prefix, message);
            }
        }
    }
    cache_last(&mut messages);
    messages
}

/// Marks the last user message, so that the server keeps the history it has read.
fn cache_last(messages: &mut [Value]) {
    let Some(last) = messages.last_mut() else {
        return;
    };
    if last.get("role").and_then(Value::as_str) != Some("user") {
        return;
    }
    let Some(content) = last.get_mut("content") else {
        return;
    };
    match content {
        Value::String(found) => {
            *content = json!([{ "type": "text", "text": found, "cache_control": ephemeral() }]);
        }
        Value::Array(blocks) => {
            if let Some(Value::Object(block)) = blocks.last_mut() {
                block.insert("cache_control".into(), ephemeral());
            }
        }
        _ => {}
    }
}

fn budget(effort: &str) -> u64 {
    match effort {
        "low" => 2048,
        "medium" => 8192,
        _ => 16_384,
    }
}

/// The body of the request, and the fingerprint of what its answer will rest on.
fn body(model: &LocalModel, request: &ModelRequest, turns: Vec<Turn>) -> (Value, String) {
    let config = &model.config;
    let system = request
        .system
        .as_deref()
        .filter(|system| !system.is_empty());
    let estimate = history::estimate(system, &turns, &request.tools);
    let clamp = |max| history::clamp(max, config.context_window, estimate);
    let mut max_tokens = clamp(request.max_tokens.unwrap_or(config.max_tokens));
    let effort = config.reasoning_effort.as_deref();
    // A summary has a limit of its own, which thinking, asked for or not, could use up.
    if config.thinking != HarnessThinking::Unsupported
        && request.purpose == Some(Purpose::Compaction)
    {
        max_tokens = clamp(config.max_tokens.max(max_tokens));
    }
    let budgeted = effort.filter(|_| config.thinking == HarnessThinking::Budget);
    // Room to think is added to the answer's, out of the model's own limit.
    let budget_tokens = budgeted.map(|effort| {
        let mut budget = budget(effort);
        let total = (max_tokens + budget).min(config.max_tokens);
        if total <= budget {
            budget = budget.min(total.saturating_sub(1024));
        }
        max_tokens = clamp(total);
        budget.min(max_tokens.saturating_sub(1024))
    });
    // A model that cannot stop thinking is asked for it at Default too: it changes nothing but
    // that the thinking comes back readable.
    let adaptive = match config.thinking {
        HarnessThinking::AlwaysOn => true,
        HarnessThinking::Adaptive => effort.is_some(),
        HarnessThinking::Budget | HarnessThinking::Unsupported => false,
    };
    let turns = history::transform(turns, API, &request.model, &normalize_id);
    let mut tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            let given = |key: &str| tool.parameters.get(key).filter(|value| !value.is_null());
            json!({
                "name": tool.name,
                "description": tool.description,
                "eager_input_streaming": true,
                "input_schema": {
                    "type": "object",
                    "properties": given("properties").cloned().unwrap_or_else(|| json!({})),
                    "required": given("required").cloned().unwrap_or_else(|| json!([])),
                },
            })
        })
        .collect();
    let mut prefix = Prefix::default();
    prefix.add(&system.into());
    prefix.add(&tools.clone().into());
    if let Some(Value::Object(last)) = tools.last_mut() {
        last.insert("cache_control".into(), ephemeral());
    }
    // A model on token budgets runs no such check, and must get the thinking of the tool loop
    // it is in.
    let checked = config.thinking != HarnessThinking::Budget;
    let messages = messages(turns, &mut prefix, checked);
    let mut body = Object::new();
    let mut put = |key: &str, value: Value| {
        body.insert(key.into(), value);
    };
    put("model", request.model.as_str().into());
    put("messages", messages.into());
    put("max_tokens", max_tokens.into());
    put("stream", true.into());
    if let Some(system) = system {
        put(
            "system",
            json!([{ "type": "text", "text": system, "cache_control": ephemeral() }]),
        );
    }
    if !tools.is_empty() {
        put("tools", tools.into());
    }
    if let Some(tokens) = budget_tokens {
        let tokens = if tokens == 0 { 1024 } else { tokens };
        put(
            "thinking",
            json!({ "type": "enabled", "budget_tokens": tokens, "display": "summarized" }),
        );
    }
    if adaptive {
        put(
            "thinking",
            json!({ "type": "adaptive", "display": "summarized" }),
        );
    }
    if let Some(effort) = effort {
        put("output_config", json!({ "effort": effort }));
    }
    (Value::Object(body), prefix.value())
}

/// The body without any thinking, when it holds some.
fn all_thinking_left_out(body: &Value) -> Option<Value> {
    let mut bare = body.clone();
    if let Some(Value::Array(messages)) = bare.get_mut("messages") {
        messages.retain_mut(without_thinking);
    }
    (bare != *body).then_some(bare)
}

fn refused(status: u16, body: &str) -> String {
    let parsed = ubume_json::parse(body).ok().filter(truthy);
    let fallback = if parsed.is_some() { "" } else { body };
    sdk_message(Some(status), parsed.as_ref(), fallback)
}

fn string(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

/// The argument text of a call that is still open.
#[derive(Default)]
struct Open {
    /// The server's number for the block; `None` once it has stopped.
    index: Option<u64>,
    arguments: String,
}

#[derive(Default)]
struct Parser {
    open: Vec<Open>,
    started: bool,
    stopped: bool,
}

impl Parser {
    fn find(&self, event: &Value) -> Option<usize> {
        let index = event.get("index").and_then(Value::as_f64)?.to_bits();
        self.open.iter().position(|open| open.index == Some(index))
    }

    fn begin(&mut self, event: &Value, answer: &mut Answer) -> Option<StreamChunk> {
        let found = event.get("content_block")?;
        let block = match found.get("type").and_then(Value::as_str)? {
            "text" => Block::Text {
                text: string(found.get("text")).to_string(),
            },
            "thinking" => Block::Thinking {
                text: string(found.get("thinking")).to_string(),
                signature: Some(string(found.get("signature")).to_string()),
                redacted: false,
            },
            "redacted_thinking" => Block::Thinking {
                text: "[Reasoning redacted]".into(),
                signature: found
                    .get("data")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                redacted: true,
            },
            "tool_use" => Block::ToolCall {
                id: string(found.get("id")).to_string(),
                name: string(found.get("name")).to_string(),
                arguments: found
                    .get("input")
                    .filter(|input| !input.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                thought_signature: None,
            },
            _ => return None,
        };
        answer.blocks.push(block);
        self.open.push(Open {
            index: event.get("index").and_then(Value::as_f64).map(f64::to_bits),
            arguments: String::new(),
        });
        Some(answer.start(answer.blocks.len() - 1))
    }

    fn delta(&mut self, event: &Value, answer: &mut Answer) -> Option<StreamChunk> {
        let delta = event.get("delta")?;
        let index = self.find(event)?;
        let kind = delta.get("type").and_then(Value::as_str)?;
        match (kind, &mut answer.blocks[index]) {
            ("text_delta", Block::Text { text }) => {
                let found = string(delta.get("text"));
                text.push_str(found);
                Some(StreamChunk::TextDelta {
                    index,
                    text: found.to_string(),
                })
            }
            ("thinking_delta", Block::Thinking { text, .. }) => {
                let found = string(delta.get("thinking"));
                text.push_str(found);
                Some(StreamChunk::ReasoningDelta {
                    index,
                    text: found.to_string(),
                })
            }
            ("input_json_delta", Block::ToolCall { id, name, .. }) => {
                let found = string(delta.get("partial_json"));
                self.open[index].arguments.push_str(found);
                Some(StreamChunk::ToolCallDelta {
                    index,
                    id: id.clone(),
                    name: Some(name.clone()).filter(|name| !name.is_empty()),
                    arguments_delta: found.to_string(),
                })
            }
            ("signature_delta", Block::Thinking { signature, .. }) => {
                signature
                    .get_or_insert_default()
                    .push_str(string(delta.get("signature")));
                None
            }
            _ => None,
        }
    }

    fn end(&mut self, event: &Value, answer: &mut Answer) -> Option<StreamChunk> {
        let index = self.find(event)?;
        self.open[index].index = None;
        if let Block::ToolCall { arguments, .. } = &mut answer.blocks[index] {
            *arguments = partial_json::parse_streaming(&self.open[index].arguments);
        }
        Some(answer.end(index))
    }

    fn message(&mut self, event: &Value, answer: &mut Answer) {
        let message = event.get("message");
        answer.response_id = message.and_then(|message| message.get("id")).cloned();
        if let Some(model) = message
            .and_then(|message| message.get("model"))
            .and_then(Value::as_str)
        {
            answer.model = model.to_string();
        }
        let usage = message.and_then(|message| message.get("usage"));
        let read = |key: &str| count(usage.and_then(|usage| usage.get(key)));
        answer.usage.input = read("input_tokens");
        answer.usage.output = read("output_tokens");
        answer.usage.cache_read = read("cache_read_input_tokens");
        answer.usage.cache_write = read("cache_creation_input_tokens");
        answer.usage.sum();
    }

    /// How the answer ended, and the counts that go with it.
    fn ending(&mut self, event: &Value, answer: &mut Answer) -> Result<(), String> {
        let delta = event.get("delta");
        if let Some(reason) = delta.and_then(|delta| field(delta, "stop_reason")) {
            let reason = match reason.as_str() {
                Some(reason) => reason.to_string(),
                None => ubume_json::stringify(reason),
            };
            answer.stop_reason = match reason.as_str() {
                "end_turn" | "pause_turn" | "stop_sequence" => "stop",
                "max_tokens" => "length",
                "tool_use" => "toolUse",
                "refusal" => {
                    let explanation = delta
                        .and_then(|delta| delta.get("stop_details"))
                        .and_then(|details| field(details, "explanation"))
                        .and_then(Value::as_str);
                    answer.error = Some(
                        explanation
                            .unwrap_or("The model refused to complete the request")
                            .to_string(),
                    );
                    "error"
                }
                "sensitive" => {
                    answer.error = Some("Provider stopped with: sensitive".into());
                    "error"
                }
                other => return Err(format!("Unhandled stop reason: {other}")),
            };
        }
        if let Some(usage) = event.get("usage") {
            let given = |key: &str| usage.get(key).filter(|value| !value.is_null());
            for (key, slot) in [
                ("input_tokens", &mut answer.usage.input),
                ("output_tokens", &mut answer.usage.output),
                ("cache_read_input_tokens", &mut answer.usage.cache_read),
                ("cache_creation_input_tokens", &mut answer.usage.cache_write),
            ] {
                if let Some(value) = given(key) {
                    *slot = count(Some(value));
                }
            }
        }
        answer.usage.sum();
        Ok(())
    }

    /// Takes one event. `Err` ends the answer with that message.
    fn event(
        &mut self,
        found: &SseEvent,
        answer: &mut Answer,
    ) -> Result<Option<StreamChunk>, String> {
        let name = found.name.as_deref().unwrap_or_default();
        if name == "error" {
            return Err(found.data.clone());
        }
        if !matches!(
            name,
            "message_start"
                | "message_delta"
                | "message_stop"
                | "content_block_start"
                | "content_block_delta"
                | "content_block_stop"
        ) {
            return Ok(None);
        }
        let event = partial_json::parse_with_repair(&found.data).map_err(|error| {
            format!(
                "Could not parse Anthropic SSE event {name}: {error}; data={}; raw={}",
                found.data,
                found.raw.join("\\n")
            )
        })?;
        Ok(match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.started = true;
                self.message(&event, answer);
                None
            }
            Some("message_stop") => {
                self.stopped = true;
                None
            }
            Some("content_block_start") => self.begin(&event, answer),
            Some("content_block_delta") => self.delta(&event, answer),
            Some("content_block_stop") => self.end(&event, answer),
            Some("message_delta") => {
                self.ending(&event, answer)?;
                None
            }
            _ => None,
        })
    }

    /// What is wrong with an answer whose stream has ended, if anything.
    fn wrong(&self, cancel: &CancelToken, answer: &Answer) -> Option<String> {
        if self.started && !self.stopped {
            Some("Anthropic stream ended before message_stop".into())
        } else if cancel.is_cancelled() {
            Some("Request was aborted".into())
        } else if answer.stop_reason == "pending" {
            Some("Anthropic stream ended without a stop reason".into())
        } else if answer.stop_reason == "error" {
            Some(
                answer
                    .error
                    .clone()
                    .unwrap_or_else(|| "An unknown error occurred".into()),
            )
        } else {
            None
        }
    }
}

fn read(
    model: &LocalModel,
    cancel: &CancelToken,
    exchange: &mut Exchange,
    answer: &mut Answer,
    guard: &mut Guard<'_>,
) -> Result<(), Stop> {
    let window = model.config.context_window;
    let mut parser = Parser::default();
    let mut sse = Sse::new(Dialect::Anthropic);
    let mut ended = false;
    while !ended {
        let events = match pi::read(exchange) {
            Ok(Some(bytes)) => sse.push(&bytes),
            Ok(None) => {
                ended = true;
                sse.finish()
            }
            Err(Cut::Cancelled) => {
                return answer.failed("This operation was aborted".into(), true, window, guard);
            }
            Err(Cut::Idle) => return pi::idle(model, guard),
            Err(Cut::Failed(message)) => return answer.failed(message, false, window, guard),
        };
        for found in events {
            match parser.event(&found, answer) {
                Ok(Some(chunk)) => pi::emit(model, exchange, guard, chunk)?,
                Ok(None) => {}
                Err(message) => {
                    return answer.failed(message, cancel.is_cancelled(), window, guard);
                }
            }
        }
    }
    match parser.wrong(cancel, answer) {
        Some(message) => answer.failed(message, cancel.is_cancelled(), window, guard),
        None => answer.done(window, guard),
    }
}

pub(super) fn answer(
    model: &LocalModel,
    request: &ModelRequest,
    cancel: &CancelToken,
    guard: &mut Guard<'_>,
) -> Result<(), Stop> {
    let config = &model.config;
    let turns = match history::convert(&request.messages, config.vision, model.images.as_ref()) {
        Ok(turns) => turns,
        Err(failure) => {
            return guard.push(StreamChunk::Finish {
                reason: FinishReason::Error { failure },
                replay_state: None,
            });
        }
    };
    let (body, prefix) = body(model, request, turns);
    let base = config
        .base_url
        .strip_suffix('/')
        .unwrap_or(&config.base_url);
    let post = |body: &Value| {
        model.post(
            &format!("{base}/v1/messages"),
            &[
                ("accept", "application/json"),
                ("x-api-key", &config.api_key),
                ("anthropic-version", "2023-06-01"),
                ("anthropic-beta", BETA),
                ("anthropic-dangerous-direct-browser-access", "true"),
            ],
            ubume_json::stringify(body),
        )
    };
    let mut answer = Answer::new(API, &request.model);
    answer.prefix = Some(prefix);
    // Should the API refuse thinking all the same, the request goes once more without any.
    let mut left_out = false;
    let mut again = |status: u16, refusal: &str| {
        if left_out || status != 400 || !refusal.contains(UNBOUND) {
            return None;
        }
        let bare = all_thinking_left_out(&body)?;
        left_out = true;
        Some(post(&bare))
    };
    let opened = pi::open_or_again(
        model,
        post(&body),
        cancel,
        &mut answer,
        refused,
        &mut again,
        guard,
    )?;
    let Some(mut exchange) = opened else {
        return Ok(());
    };
    answer.earlier_thinking_left_out = left_out;
    read(model, cancel, &mut exchange, &mut answer, guard)
}
