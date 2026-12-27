//! The OpenAI completions path. References: pi-ai `api/openai-completions.js` and the streaming
//! of the `openai` SDK 6.40.

use std::collections::HashMap;

use ubume_core::CancelToken;
use ubume_json::{Object, Value, json};
use ubume_text::js::utf16_len;

use super::client::LocalModel;
use super::guard::{Guard, Stop};
use super::history::{self, Assistant, Block, Part, Turn, UserContent};
use super::pi::{self, Answer, Cut, count, field, sdk_message, truthy};
use super::sse::{Dialect, Sse};
use super::{ModelRequest, partial_json};
use crate::stream::{FinishReason, StreamChunk};

const API: &str = "openai-completions";
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];
const MAX_ERROR_BODY: usize = 4000;
const MAX_CACHE_KEY: usize = 64;

/// What pi-ai assumes about a server, from its address.
struct Compat {
    store: bool,
    reasoning_effort: bool,
    strict: bool,
    deepseek: bool,
}

fn compat(base_url: &str) -> Compat {
    let has = |part: &str| base_url.contains(part);
    let zai = has("api.z.ai") || has("open.bigmodel.cn");
    let together = has("api.together.ai") || has("api.together.xyz");
    let moonshot = has("api.moonshot.");
    let workers = has("api.cloudflare.com");
    let gateway = has("gateway.ai.cloudflare.com");
    let nvidia = has("integrate.api.nvidia.com");
    let ant_ling = has("api.ant-ling.com");
    let grok = has("api.x.ai");
    let deepseek = base_url.to_lowercase().contains("deepseek.com");
    let non_standard = nvidia
        || has("cerebras.ai")
        || grok
        || together
        || has("chutes.ai")
        || deepseek
        || zai
        || moonshot
        || has("opencode.ai")
        || workers
        || gateway
        || ant_ling;
    Compat {
        store: !non_standard,
        reasoning_effort: !(grok || zai || moonshot || together || gateway || nvidia || ant_ling),
        strict: !(moonshot || together || gateway || nvidia),
        deepseek,
    }
}

/// pi-ai's short name for a long id.
fn short_hash(text: &str) -> String {
    let (mut first, mut second) = (0xdead_beef_u32, 0x41c6_ce57_u32);
    for unit in text.encode_utf16() {
        first = (first ^ u32::from(unit)).wrapping_mul(2_654_435_761);
        second = (second ^ u32::from(unit)).wrapping_mul(1_597_334_677);
    }
    let mix = |one: u32, other: u32| {
        (one ^ (one >> 16)).wrapping_mul(2_246_822_507)
            ^ (other ^ (other >> 13)).wrapping_mul(3_266_489_909)
    };
    first = mix(first, second);
    second = mix(second, first);
    let base36 = |mut number: u32| {
        let mut digits = Vec::new();
        loop {
            digits.push(char::from_digit(number % 36, 36).unwrap_or('0'));
            number /= 36;
            if number == 0 {
                break digits.iter().rev().collect::<String>();
            }
        }
    };
    base36(second) + &base36(first)
}

/// Ids in the two-part form of another API, made one that this one takes.
fn normalize_id(id: &str) -> String {
    let Some((call, item)) = id.split_once('|') else {
        return id.to_string();
    };
    let (call, item) = (history::safe_id(call), history::safe_id(item));
    let combined = if item.is_empty() {
        call.clone()
    } else {
        format!("{call}_{item}")
    };
    if combined.len() <= 40 {
        return combined;
    }
    let hash: String = short_hash(id).chars().take(8).collect();
    let prefix = &call[..call.len().min((40 - hash.len() - 1).max(1))];
    format!("{prefix}_{hash}")
}

/// A `reasoning_details` entry pi-ai knows.
fn is_detail(detail: &Value) -> bool {
    let Some(detail) = detail.as_object() else {
        return false;
    };
    let text = |key: &str| detail.get(key).is_some_and(Value::is_string);
    let optional = |key: &str, fits: fn(&Value) -> bool| detail.get(key).is_none_or(fits);
    optional("id", |id| id.is_null() || id.is_string())
        && optional("format", Value::is_string)
        && optional("index", Value::is_number)
        && match detail.get("type").and_then(Value::as_str) {
            Some("reasoning.summary") => text("summary"),
            Some("reasoning.encrypted") => text("data"),
            Some("reasoning.text") => {
                text("text") && optional("signature", |found| found.is_null() || found.is_string())
            }
            _ => false,
        }
}

/// The details kept in a thinking block's signature.
fn saved_details(signature: Option<&str>) -> Option<Value> {
    let parsed = ubume_json::parse(signature?).ok()?;
    let list = parsed.as_array()?;
    (!list.is_empty() && list.iter().all(is_detail)).then_some(parsed)
}

/// One encrypted detail kept on a tool call.
fn saved_encrypted(signature: Option<&str>) -> Option<Value> {
    let parsed = ubume_json::parse(signature?).ok()?;
    let filled = |key: &str| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|found| !found.is_empty())
    };
    (is_detail(&parsed)
        && parsed.get("type").and_then(Value::as_str) == Some("reasoning.encrypted")
        && filled("id")
        && filled("data"))
    .then_some(parsed)
}

fn picture(mime: &str, data: &str) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{data}") } })
}

fn assistant_message(assistant: &Assistant, deepseek: bool, reasons: bool) -> Option<Value> {
    let text: String = assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::Text { text } if !ubume_text::js::trim(text).is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let thinking: Vec<(&str, Option<&str>)> = assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::Thinking {
                text, signature, ..
            } => Some((text.as_str(), signature.as_deref())),
            _ => None,
        })
        .collect();
    let mut preserved = thinking
        .iter()
        .find_map(|(_, signature)| saved_details(*signature));
    if preserved.is_none() {
        let encrypted: Vec<Value> = assistant
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall {
                    thought_signature, ..
                } => saved_encrypted(thought_signature.as_deref()),
                _ => None,
            })
            .collect();
        preserved = (!encrypted.is_empty()).then(|| encrypted.into());
    }
    let mut message = Object::new();
    message.insert("role".into(), "assistant".into());
    message.insert(
        "content".into(),
        if text.is_empty() {
            Value::Null
        } else {
            text.as_str().into()
        },
    );
    let written: Vec<(&str, Option<&str>)> = thinking
        .into_iter()
        .filter(|(text, _)| !ubume_text::js::trim(text).is_empty())
        .collect();
    if preserved.is_none()
        && let Some((_, Some(name))) = written.first()
        && REASONING_FIELDS.contains(name)
    {
        let all: Vec<&str> = written.iter().map(|(text, _)| *text).collect();
        message.insert((*name).to_string(), all.join("\n").into());
    }
    let calls: Vec<Value> = assistant
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::ToolCall {
                id,
                name,
                arguments,
                ..
            } => Some(json!({
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": ubume_json::stringify(arguments) },
            })),
            _ => None,
        })
        .collect();
    let called = !calls.is_empty();
    if called {
        message.insert("tool_calls".into(), calls.into());
    }
    if let Some(details) = preserved {
        message.insert("reasoning_details".into(), details);
    }
    if deepseek && reasons && !message.contains_key("reasoning_content") {
        message.insert("reasoning_content".into(), "".into());
    }
    (called || !text.is_empty()).then_some(Value::Object(message))
}

fn messages(system: Option<&str>, turns: Vec<Turn>, deepseek: bool, reasons: bool) -> Vec<Value> {
    let mut messages = Vec::new();
    if let Some(system) = system.filter(|system| !system.is_empty()) {
        messages.push(json!({ "role": "system", "content": system }));
    }
    let mut turns = turns.into_iter().peekable();
    while let Some(turn) = turns.next() {
        match turn {
            Turn::User(UserContent::Text(text)) => {
                messages.push(json!({ "role": "user", "content": text }));
            }
            Turn::User(UserContent::Parts(parts)) => {
                let content: Vec<Value> = parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({ "type": "text", "text": text }),
                        Part::Image { mime, data } => picture(mime, data),
                    })
                    .collect();
                if !content.is_empty() {
                    messages.push(json!({ "role": "user", "content": content }));
                }
            }
            Turn::Assistant(assistant) => {
                messages.extend(assistant_message(&assistant, deepseek, reasons));
            }
            Turn::ToolResult { id, content, .. } => {
                // Pictures of neighbouring results follow them all in one user message.
                let mut pictures = Vec::new();
                let mut next = Some((id, content));
                while let Some((id, content)) = next {
                    let texts: Vec<&str> = content
                        .iter()
                        .filter_map(|part| match part {
                            Part::Text(text) => Some(text.as_str()),
                            Part::Image { .. } => None,
                        })
                        .collect();
                    let mut text = texts.join("\n");
                    let before = pictures.len();
                    pictures.extend(content.iter().filter_map(|part| match part {
                        Part::Image { mime, data } => Some(picture(mime, data)),
                        Part::Text(_) => None,
                    }));
                    if text.is_empty() {
                        text = if pictures.len() > before {
                            "(see attached image)".into()
                        } else {
                            "(no tool output)".into()
                        };
                    }
                    messages.push(json!({ "role": "tool", "content": text, "tool_call_id": id }));
                    next = match turns.next_if(|turn| matches!(turn, Turn::ToolResult { .. })) {
                        Some(Turn::ToolResult { id, content, .. }) => Some((id, content)),
                        _ => None,
                    };
                }
                if !pictures.is_empty() {
                    pictures.insert(
                        0,
                        json!({ "type": "text", "text": "Attached image(s) from tool result:" }),
                    );
                    messages.push(json!({ "role": "user", "content": pictures }));
                }
            }
        }
    }
    messages
}

fn body(model: &LocalModel, request: &ModelRequest, turns: Vec<Turn>) -> Value {
    let config = &model.config;
    let compat = compat(&config.base_url);
    let system = request.system.as_deref();
    let estimate = history::estimate(system, &turns, &request.tools);
    let max_tokens = history::clamp(
        request.max_tokens.unwrap_or(config.max_tokens),
        config.context_window,
        estimate,
    );
    let tool_history = history::has_tool_history(&turns);
    let turns = history::transform(turns, API, &request.model, &normalize_id);
    let reasons = config.reasoning_effort.is_some();
    let mut body = Object::new();
    let mut put = |key: &str, value: Value| {
        body.insert(key.into(), value);
    };
    put("model", request.model.as_str().into());
    put(
        "messages",
        messages(system, turns, compat.deepseek, reasons).into(),
    );
    put("stream", true.into());
    if config.base_url.contains("api.openai.com")
        && let Some(session) = &request.session
    {
        let key: String = session.chars().take(MAX_CACHE_KEY).collect();
        put("prompt_cache_key", key.into());
    }
    put("stream_options", json!({ "include_usage": true }));
    if compat.store {
        put("store", false.into());
    }
    if max_tokens > 0 {
        put("max_tokens", max_tokens.into());
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut function = Object::new();
                function.insert("name".into(), tool.name.as_str().into());
                function.insert("description".into(), tool.description.as_str().into());
                function.insert("parameters".into(), tool.parameters.clone().into());
                if compat.strict {
                    function.insert("strict".into(), false.into());
                }
                json!({ "type": "function", "function": function })
            })
            .collect();
        put("tools", tools.into());
    } else if tool_history {
        // Proxies to other APIs want the field whenever the history holds calls.
        put("tools", json!([]));
    }
    if let Some(effort) = config
        .reasoning_effort
        .as_deref()
        .filter(|_| compat.reasoning_effort)
    {
        put("reasoning_effort", effort.into());
    }
    Value::Object(body)
}

/// The message of a refused request: the SDK's, or the status and body when the SDK's leaves
/// the body out.
fn refused(status: u16, text: &str) -> String {
    let parsed = ubume_json::parse(text).ok().filter(truthy);
    let error = parsed.as_ref().and_then(|body| body.get("error"));
    let fallback = if parsed.is_some() { "" } else { text };
    let mut message = sdk_message(Some(status), error, fallback);
    let body = error
        .filter(|error| error.as_object().is_some_and(|object| !object.is_empty()))
        .map(|error| {
            let body = ubume_json::stringify(error);
            let length = utf16_len(&body);
            if length <= MAX_ERROR_BODY {
                body
            } else {
                format!(
                    "{}... [truncated {} chars]",
                    ubume_text::js::slice(&body, 0, MAX_ERROR_BODY as i64),
                    length - MAX_ERROR_BODY
                )
            }
        });
    if let Some(body) = body.filter(|body| !message.contains(body.as_str())) {
        message = format!("{status}: {body}");
    }
    with_raw(message, error)
}

/// Some gateways put the server's own words in `error.metadata.raw`.
fn with_raw(mut message: String, error: Option<&Value>) -> String {
    let raw = error
        .and_then(|error| error.get("metadata"))
        .and_then(|metadata| field(metadata, "raw"));
    if let Some(raw) = raw {
        let raw = match raw {
            Value::String(raw) => raw.clone(),
            Value::Object(_) => "[object Object]".into(),
            other => ubume_json::stringify(other),
        };
        if !message.contains(&raw) {
            message.push('\n');
            message.push_str(&raw);
        }
    }
    message
}

/// A piece of the answer that is ready to be handed over.
enum Piece {
    Start(usize),
    Text(usize, String),
    Reasoning(usize, String),
    Arguments(usize, String),
}

/// The entries of `reasoning_details`; a field is `None` while no entry has given it.
type Detail = Vec<(String, Option<Value>)>;

#[derive(Default)]
struct Parser {
    text: Option<usize>,
    thinking: Option<usize>,
    by_index: HashMap<u64, usize>,
    by_id: HashMap<String, usize>,
    /// The argument text of each call, and whether it has a stream index yet.
    arguments: HashMap<usize, String>,
    indexed: Vec<usize>,
    details: Vec<Detail>,
    finished: bool,
}

fn get<'a>(detail: &'a Detail, key: &str) -> Option<&'a Value> {
    detail
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_ref())
}

fn set(detail: &mut Detail, key: &str, value: Option<Value>) {
    match detail.iter_mut().find(|(name, _)| name == key) {
        Some(entry) => entry.1 = value,
        None => detail.push((key.to_string(), value)),
    }
}

impl Parser {
    /// Merges text and summary entries that follow one another; encrypted ones stay apart.
    fn detail(&mut self, found: &Value) {
        let found: Detail = found
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), Some(value.clone())))
            .collect();
        let kind = get(&found, "type").and_then(Value::as_str);
        let merged = match kind {
            Some("reasoning.text") => Some("text"),
            Some("reasoning.summary") => Some("summary"),
            _ => None,
        };
        let last = self
            .details
            .last_mut()
            .filter(|last| get(last, "type").and_then(Value::as_str) == kind);
        let (Some(key), Some(last)) = (merged, last) else {
            self.details.push(found);
            return;
        };
        let text = |detail: &Detail| {
            get(detail, key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        set(last, key, Some((text(last) + &text(&found)).into()));
        if key == "text" && !get(last, "signature").is_some_and(truthy) {
            let signature = get(&found, "signature").cloned();
            set(last, "signature", signature);
        }
        if get(last, "id").is_none_or(Value::is_null) {
            set(last, "id", get(&found, "id").cloned());
        }
        if !get(last, "format").is_some_and(truthy) {
            set(last, "format", get(&found, "format").cloned());
        }
        if get(last, "index").is_none_or(Value::is_null) {
            set(last, "index", get(&found, "index").cloned());
        }
    }

    fn call(&mut self, entry: &Value, answer: &mut Answer, pieces: &mut Vec<Piece>) {
        let stream_index = entry.get("index").and_then(Value::as_f64).map(f64::to_bits);
        let function = entry.get("function");
        let name = function
            .and_then(|function| function.get("name"))
            .or_else(|| entry.get("custom")?.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let found = stream_index
            .and_then(|index| self.by_index.get(&index))
            .or_else(|| id.and_then(|id| self.by_id.get(id)))
            .copied();
        let at = found.unwrap_or_else(|| {
            answer.blocks.push(Block::ToolCall {
                id: id.unwrap_or_default().to_string(),
                name: name.to_string(),
                arguments: Value::Object(Object::new()),
                thought_signature: None,
            });
            let at = answer.blocks.len() - 1;
            pieces.push(Piece::Start(at));
            at
        });
        if let Some(index) = stream_index
            && (found.is_none() || !self.indexed.contains(&at))
        {
            self.by_index.insert(index, at);
            self.indexed.push(at);
        }
        if let Some(id) = id {
            self.by_id.insert(id.to_string(), at);
        }
        let raw = self.arguments.entry(at).or_default();
        let delta = match function.and_then(|function| field(function, "arguments")) {
            Some(Value::String(delta)) => delta.clone(),
            Some(Value::Object(_)) => "[object Object]".into(),
            Some(other) => ubume_json::stringify(other),
            None => String::new(),
        };
        raw.push_str(&delta);
        if let Block::ToolCall {
            id: known_id,
            name: known_name,
            ..
        } = &mut answer.blocks[at]
        {
            if known_id.is_empty() {
                *known_id = id.unwrap_or_default().to_string();
            }
            if known_name.is_empty() {
                *known_name = name.to_string();
            }
        }
        pieces.push(Piece::Arguments(at, delta));
    }

    /// Takes one chunk of the stream.
    fn chunk(&mut self, chunk: &Value, model: &str, answer: &mut Answer) -> Vec<Piece> {
        let mut pieces = Vec::new();
        if answer.response_id.is_none() {
            answer.response_id = field(chunk, "id").cloned();
        }
        if answer.response_model.is_none() {
            answer.response_model = chunk
                .get("model")
                .and_then(Value::as_str)
                .filter(|served| !served.is_empty() && *served != model)
                .map(str::to_string);
        }
        let usage = field(chunk, "usage");
        if let Some(usage) = usage {
            read_usage(usage, answer);
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .filter(|choice| truthy(choice))
        else {
            return pieces;
        };
        if usage.is_none()
            && let Some(usage) = field(choice, "usage")
        {
            read_usage(usage, answer);
        }
        if let Some(reason) = field(choice, "finish_reason") {
            let reason = match reason.as_str() {
                Some(reason) => reason.to_string(),
                None => ubume_json::stringify(reason),
            };
            answer.stop_reason = match reason.as_str() {
                "stop" | "end" => "stop",
                "length" => "length",
                "function_call" | "tool_calls" => "toolUse",
                _ => {
                    answer.error = Some(format!("Provider finish_reason: {reason}"));
                    "error"
                }
            };
            self.finished = true;
        }
        let Some(delta) = field(choice, "delta") else {
            return pieces;
        };
        let written = |key: &str| {
            delta
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        if let Some(found) = written("content") {
            let at = *self.text.get_or_insert_with(|| {
                answer.blocks.push(Block::Text {
                    text: String::new(),
                });
                pieces.push(Piece::Start(answer.blocks.len() - 1));
                answer.blocks.len() - 1
            });
            if let Block::Text { text } = &mut answer.blocks[at] {
                text.push_str(found);
            }
            pieces.push(Piece::Text(at, found.to_string()));
        }
        if let Some((name, found)) = REASONING_FIELDS
            .iter()
            .find_map(|name| Some((*name, written(name)?)))
        {
            let at = self.think(name, answer, &mut pieces);
            if let Block::Thinking { text, .. } = &mut answer.blocks[at] {
                text.push_str(found);
            }
            pieces.push(Piece::Reasoning(at, found.to_string()));
        }
        for entry in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.call(entry, answer, &mut pieces);
        }
        for detail in delta
            .get("reasoning_details")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if is_detail(detail) {
                self.think("", answer, &mut pieces);
                self.detail(detail);
            }
        }
        pieces
    }

    fn think(&mut self, signature: &str, answer: &mut Answer, pieces: &mut Vec<Piece>) -> usize {
        *self.thinking.get_or_insert_with(|| {
            answer.blocks.push(Block::Thinking {
                text: String::new(),
                signature: Some(signature.to_string()),
                redacted: false,
            });
            pieces.push(Piece::Start(answer.blocks.len() - 1));
            answer.blocks.len() - 1
        })
    }

    /// Closes every block, in order.
    fn close(
        &mut self,
        model: &LocalModel,
        exchange: &mut super::wire::Exchange,
        answer: &mut Answer,
        guard: &mut Guard<'_>,
    ) -> Result<(), Stop> {
        if !self.details.is_empty()
            && let Some(at) = self.thinking
            && let Block::Thinking { signature, .. } = &mut answer.blocks[at]
        {
            let details: Value = self
                .details
                .drain(..)
                .map(|detail| {
                    Value::Object(
                        detail
                            .into_iter()
                            .filter_map(|(key, value)| Some((key, value?)))
                            .collect(),
                    )
                })
                .collect();
            *signature = Some(ubume_json::stringify(&details));
        }
        for at in 0..answer.blocks.len() {
            if let Block::ToolCall { arguments, .. } = &mut answer.blocks[at] {
                let raw = self.arguments.get(&at).map_or("", String::as_str);
                *arguments = partial_json::parse_streaming(raw);
            }
            pi::emit(model, exchange, guard, answer.end(at))?;
        }
        Ok(())
    }
}

fn read_usage(usage: &Value, answer: &mut Answer) {
    let prompt = count(usage.get("prompt_tokens"));
    let details = usage.get("prompt_tokens_details");
    let detail = |key: &str| details.and_then(|details| details.get(key));
    let given = |value: Option<&Value>| value.filter(|value| !value.is_null()).cloned();
    let cached = given(detail("cached_tokens"))
        .or_else(|| given(usage.get("prompt_cache_hit_tokens")))
        .or_else(|| given(usage.get("cached_tokens")));
    answer.usage.cache_read = count(cached.as_ref());
    answer.usage.cache_write = count(detail("cache_write_tokens"));
    answer.usage.input = prompt.saturating_sub(answer.usage.cache_read + answer.usage.cache_write);
    answer.usage.output = count(usage.get("completion_tokens"));
    answer.usage.sum();
}

/// The data of one event as the SDK reads it; `None` for one it passes over.
fn event(data: &str) -> Result<Option<Value>, String> {
    let chunk = ubume_json::parse(data)?;
    if let Some(error) = field(&chunk, "error") {
        return Err(with_raw(sdk_message(None, Some(error), ""), Some(error)));
    }
    Ok(Some(chunk).filter(|chunk| chunk.is_object() || chunk.is_array()))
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
    let body = body(model, request, turns);
    let base = config
        .base_url
        .strip_suffix('/')
        .unwrap_or(&config.base_url);
    let authorization = format!("Bearer {}", config.api_key);
    let post = model.post(
        &format!("{base}/chat/completions"),
        &[
            ("accept", "application/json"),
            ("authorization", &authorization),
        ],
        ubume_json::stringify(&body),
    );
    let mut answer = Answer::new(API, &request.model);
    let Some(mut exchange) = pi::open(model, post, cancel, &mut answer, refused, guard)? else {
        return Ok(());
    };
    let window = config.context_window;
    let mut parser = Parser::default();
    let mut sse = Sse::new(Dialect::Openai);
    let mut done = false;
    // The harness takes the identity a call had when its block started.
    let mut identities: HashMap<usize, (String, Option<String>)> = HashMap::new();
    let mut cancelled = false;
    let mut ended = false;
    while !ended {
        let events = match pi::read(&exchange) {
            Ok(Some(bytes)) => sse.push(&bytes),
            Ok(None) => {
                ended = true;
                sse.finish()
            }
            // The SDK ends a cancelled stream quietly, so the blocks are still closed.
            Err(Cut::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(Cut::Idle) => return pi::idle(model, guard),
            Err(Cut::Failed(message)) => return answer.failed(message, false, window, guard),
        };
        for found in events {
            if done {
                continue;
            }
            if found.data.starts_with("[DONE]") {
                done = true;
                continue;
            }
            let chunk = match event(&found.data) {
                Ok(Some(chunk)) => chunk,
                Ok(None) => continue,
                Err(message) => {
                    return answer.failed(message, cancel.is_cancelled(), window, guard);
                }
            };
            for piece in parser.chunk(&chunk, &request.model, &mut answer) {
                let chunk = match piece {
                    Piece::Start(at) => {
                        if let Block::ToolCall { id, name, .. } = &answer.blocks[at] {
                            let name = Some(name.clone()).filter(|name| !name.is_empty());
                            identities.insert(at, (id.clone(), name));
                        }
                        answer.start(at)
                    }
                    Piece::Text(index, text) => StreamChunk::TextDelta { index, text },
                    Piece::Reasoning(index, text) => StreamChunk::ReasoningDelta { index, text },
                    Piece::Arguments(index, arguments_delta) => {
                        let (id, name) = identities.get(&index).cloned().unwrap_or_default();
                        StreamChunk::ToolCallDelta {
                            index,
                            id,
                            name,
                            arguments_delta,
                        }
                    }
                };
                pi::emit(model, &mut exchange, guard, chunk)?;
            }
        }
    }
    parser.close(model, &mut exchange, &mut answer, guard)?;
    let failed = if cancelled || cancel.is_cancelled() || answer.stop_reason == "aborted" {
        Some("Request was aborted".to_string())
    } else if answer.stop_reason == "error" {
        Some(
            answer
                .error
                .clone()
                .unwrap_or_else(|| "Provider returned an error stop reason".into()),
        )
    } else if !parser.finished {
        Some("Stream ended without finish_reason".into())
    } else {
        None
    };
    match failed {
        Some(message) => answer.failed(message, cancel.is_cancelled(), window, guard),
        None => answer.done(window, guard),
    }
}
