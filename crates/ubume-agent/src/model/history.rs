//! A conversation as pi-ai sees it: what `dsh-llm-pi-ai` makes of the harness's messages,
//! `transform-messages.js` and the token estimate that limits the answer.

use std::collections::{HashMap, HashSet};

use ubume_json::{Object, Value};
use ubume_text::js::utf16_len;

use super::ImageSource;
use super::images::{self, Loaded};
use super::partial_json;
use crate::message::{ContentBlock, Message, MessageSource, Role, ToolSchema};
use crate::stream::LlmFailure;

/// The provider route the harness profile declares.
pub(super) const PROVIDER: &str = "ubume-local";

pub(super) enum Part {
    Text(String),
    Image { mime: String, data: String },
}

pub(super) enum UserContent {
    Text(String),
    Parts(Vec<Part>),
}

#[derive(Clone)]
pub(super) enum Block {
    Text {
        text: String,
    },
    Thinking {
        text: String,
        signature: Option<String>,
        redacted: bool,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        thought_signature: Option<String>,
    },
}

#[derive(Clone)]
pub(super) struct Assistant {
    pub blocks: Vec<Block>,
    api: String,
    provider: String,
    model: String,
    stop_reason: String,
    /// The fingerprint of what the answer rested on, when it was saved with one.
    pub prefix: Option<String>,
    /// The API would not take the thinking before this answer, which was made without it.
    pub earlier_thinking_left_out: bool,
}

pub(super) enum Turn {
    User(UserContent),
    Assistant(Assistant),
    ToolResult {
        id: String,
        content: Vec<Part>,
        is_error: bool,
    },
}

/// The arguments of a call as an object; `{}` when the model wrote anything else.
fn arguments(raw: &str) -> Value {
    match partial_json::parse_complete(raw) {
        Ok(value @ Value::Object(_)) => value,
        _ => Value::Object(Object::new()),
    }
}

/// What a saved answer says about itself, checked before it is trusted. `None` sends the
/// message as one from elsewhere.
fn replayed(message: &Message, provider: &str, model: &str, state: &Value) -> Option<Assistant> {
    let response = state.get("response")?.as_object()?;
    let text = |key: &str| {
        response
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    if text("kind") != Some("pi-ai") || response.get("version")?.as_f64() != Some(2.0) {
        return None;
    }
    let (api, from_provider, from_model) = (text("api")?, text("provider")?, text("model")?);
    let stop_reason = text("stopReason")?;
    if !["stop", "length", "toolUse", "error", "aborted"].contains(&stop_reason)
        || ["responseModel", "responseId"]
            .iter()
            .any(|key| response.get(*key).is_some_and(|value| !value.is_string()))
    {
        return None;
    }
    let states = state.get("blocks")?.as_array()?;
    let signatures = ["textSignature", "thinkingSignature", "thoughtSignature"];
    let valid = |block: &Value| {
        block.as_object().is_some_and(|block| {
            matches!(
                block.get("type").and_then(Value::as_str),
                Some("text" | "reasoning" | "tool-call")
            ) && signatures
                .iter()
                .all(|key| block.get(*key).is_none_or(Value::is_string))
                && block.get("redacted").is_none_or(Value::is_boolean)
        })
    };
    if !states.iter().all(valid)
        || from_provider != provider
        || from_model != model
        || states.len() != message.content.len()
    {
        return None;
    }
    let blocks = message
        .content
        .iter()
        .zip(states)
        .map(|(block, state)| {
            if state.get("type").and_then(Value::as_str) != Some(block.kind()) {
                return None;
            }
            let signature = |key: &str| state.get(key).and_then(Value::as_str).map(str::to_string);
            Some(match block {
                ContentBlock::Text { text } => Block::Text { text: text.clone() },
                ContentBlock::Reasoning { text } => Block::Thinking {
                    text: text.clone(),
                    signature: signature("thinkingSignature"),
                    redacted: state.get("redacted").and_then(Value::as_bool) == Some(true),
                },
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments: raw,
                } => Block::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments(raw),
                    thought_signature: signature("thoughtSignature"),
                },
                _ => return None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Assistant {
        blocks,
        api: api.to_string(),
        provider: from_provider.to_string(),
        model: from_model.to_string(),
        stop_reason: stop_reason.to_string(),
        prefix: text("prefix").map(str::to_string),
        earlier_thinking_left_out: response
            .get("earlierThinkingLeftOut")
            .and_then(Value::as_bool)
            == Some(true),
    })
}

fn assistant(message: &Message) -> Assistant {
    let mut origin = None;
    if let MessageSource::Model {
        provider,
        model,
        replay_state,
    } = &message.source
    {
        if let Some(state) = replay_state
            && let Some(found) = replayed(message, provider, model, state)
        {
            return found;
        }
        origin = Some((provider.clone(), model.clone()));
    }
    let blocks: Vec<Block> = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(Block::Text { text: text.clone() }),
            ContentBlock::Reasoning { text } => Some(Block::Thinking {
                text: text.clone(),
                signature: None,
                redacted: false,
            }),
            ContentBlock::ToolCall {
                id,
                name,
                arguments: raw,
            } => Some(Block::ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: arguments(raw),
                thought_signature: None,
            }),
            _ => None,
        })
        .collect();
    let (provider, model) = origin.unwrap_or_else(|| ("dsh-foreign".into(), "dsh-foreign".into()));
    let called = blocks
        .iter()
        .any(|block| matches!(block, Block::ToolCall { .. }));
    Assistant {
        blocks,
        api: "dsh-foreign".into(),
        provider,
        model,
        stop_reason: if called { "toolUse" } else { "stop" }.into(),
        prefix: None,
        earlier_thinking_left_out: false,
    }
}

/// The text of a message's text parts, and of those inside its tool results when `nested`.
fn flat_text(content: &[ContentBlock], nested: bool) -> String {
    content
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::ToolResult { content, .. } if nested => flat_text(content, true),
            _ => String::new(),
        })
        .collect()
}

/// Text and pictures, as one string when there is no picture.
fn user_parts(content: &[&ContentBlock], loaded: &HashMap<String, Loaded>) -> Vec<Part> {
    let mut parts = Vec::new();
    for block in content {
        match block {
            ContentBlock::Text { text } if !text.is_empty() => {
                parts.push(Part::Text(text.clone()));
            }
            ContentBlock::Image { attachment } => {
                if let Some(image) = images::find(loaded, attachment) {
                    parts.push(Part::Text(images::handle(attachment, image)));
                    parts.push(Part::Image {
                        mime: image.media_type.clone(),
                        data: image.data.clone(),
                    });
                }
            }
            ContentBlock::ToolResult { content, .. } => {
                let nested = user_parts(&content.iter().collect::<Vec<_>>(), loaded);
                match joined(nested) {
                    UserContent::Text(text) if text.is_empty() => {}
                    UserContent::Text(text) => parts.push(Part::Text(text)),
                    UserContent::Parts(nested) => parts.extend(nested),
                }
            }
            _ => {}
        }
    }
    parts
}

fn joined(parts: Vec<Part>) -> UserContent {
    if parts.iter().all(|part| matches!(part, Part::Text(_))) {
        UserContent::Text(
            parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(text) => Some(text.as_str()),
                    Part::Image { .. } => None,
                })
                .collect(),
        )
    } else {
        UserContent::Parts(parts)
    }
}

/// The harness's messages as pi-ai's.
pub(super) fn convert(
    messages: &[Message],
    vision: bool,
    source: &dyn ImageSource,
) -> Result<Vec<Turn>, LlmFailure> {
    let mut messages = messages.to_vec();
    let mut loaded = HashMap::new();
    if messages
        .iter()
        .any(|message| images::has_image(&message.content))
    {
        if !vision {
            messages = images::replace_all(&messages, images::text_only);
        } else {
            if let Some(other) = messages
                .iter()
                .find(|message| message.role != Role::User && images::has_image(&message.content))
            {
                return Err(LlmFailure::new(
                    "UNSUPPORTED_CONTENT",
                    format!(
                        "pi-ai cannot represent an image in an in-history {} message",
                        other.role.id()
                    ),
                ));
            }
            loaded = images::prepare(&mut messages, source)
                .map_err(|error| LlmFailure::new("UNKNOWN", error))?;
        }
    }
    let mut turns = Vec::new();
    for message in &messages {
        match message.role {
            Role::System => turns.push(Turn::User(UserContent::Text(flat_text(
                &message.content,
                false,
            )))),
            Role::Assistant => turns.push(Turn::Assistant(assistant(message))),
            Role::User => {
                let (results, rest): (Vec<_>, Vec<_>) = message
                    .content
                    .iter()
                    .partition(|block| matches!(block, ContentBlock::ToolResult { .. }));
                let content = joined(user_parts(&rest, &loaded));
                let empty = matches!(&content, UserContent::Text(text) if text.is_empty());
                if !empty || results.is_empty() {
                    turns.push(Turn::User(content));
                }
                for result in results {
                    let ContentBlock::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                    } = result
                    else {
                        continue;
                    };
                    let parts = user_parts(&content.iter().collect::<Vec<_>>(), &loaded);
                    let content = match joined(parts) {
                        UserContent::Text(text) if text.is_empty() => {
                            vec![Part::Text("(no output)".into())]
                        }
                        UserContent::Text(text) => vec![Part::Text(text)],
                        UserContent::Parts(parts) => parts,
                    };
                    turns.push(Turn::ToolResult {
                        id: tool_call_id.clone(),
                        content,
                        is_error: is_error.unwrap_or(false),
                    });
                }
            }
        }
    }
    Ok(turns)
}

/// The tools as pi-ai holds them.
pub(super) fn tool_context(tools: &[ToolSchema]) -> Value {
    tools
        .iter()
        .map(|tool| {
            ubume_json::json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            })
        })
        .collect()
}

/// Four UTF-16 units to a token, a picture as 4800.
pub(super) fn estimate(system: Option<&str>, turns: &[Turn], tools: &[ToolSchema]) -> u64 {
    let part = |part: &Part| match part {
        Part::Text(text) => utf16_len(text),
        Part::Image { .. } => 4800,
    };
    let chars = |turn: &Turn| match turn {
        Turn::User(UserContent::Text(text)) => utf16_len(text),
        Turn::User(UserContent::Parts(parts)) | Turn::ToolResult { content: parts, .. } => {
            parts.iter().map(part).sum()
        }
        Turn::Assistant(assistant) => assistant
            .blocks
            .iter()
            .map(|block| match block {
                Block::Text { text } | Block::Thinking { text, .. } => utf16_len(text),
                Block::ToolCall {
                    name, arguments, ..
                } => utf16_len(name) + utf16_len(&ubume_json::stringify(arguments)),
            })
            .sum(),
    };
    let tokens = |chars: usize| chars.div_ceil(4) as u64;
    let tools = if tools.is_empty() {
        0
    } else {
        tokens(utf16_len(&ubume_json::stringify(&tool_context(tools))))
    };
    turns.iter().map(|turn| tokens(chars(turn))).sum::<u64>()
        + system.map_or(0, |system| tokens(utf16_len(system)))
        + tools
}

/// Keeps the answer inside what the window has left, with 4096 tokens to spare.
pub(super) fn clamp(max_tokens: u64, context_window: u64, estimate: u64) -> u64 {
    let available = context_window.saturating_sub(estimate + 4096);
    max_tokens.min(available.max(1))
}

/// Whether a call or a result is left in the conversation.
pub(super) fn has_tool_history(turns: &[Turn]) -> bool {
    turns.iter().any(|turn| match turn {
        Turn::ToolResult { .. } => true,
        Turn::Assistant(assistant) => assistant
            .blocks
            .iter()
            .any(|block| matches!(block, Block::ToolCall { .. })),
        Turn::User(_) => false,
    })
}

/// Call ids a server accepts: every other UTF-16 unit becomes `_`.
pub(super) fn safe_id(id: &str) -> String {
    id.encode_utf16()
        .map(|unit| match char::from_u32(u32::from(unit)) {
            Some(found) if found.is_ascii_alphanumeric() || found == '_' || found == '-' => found,
            _ => '_',
        })
        .collect()
}

/// pi-ai `transformMessages`: what may be sent back to the model that is asked now. Thinking
/// from another model becomes text, unfinished answers are left out and a call nothing
/// answered gets a result.
pub(super) fn transform(
    turns: Vec<Turn>,
    api: &str,
    model: &str,
    normalize: &dyn Fn(&str) -> String,
) -> Vec<Turn> {
    let mut renamed: HashMap<String, String> = HashMap::new();
    let mut result = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let orphans =
        |result: &mut Vec<Turn>, pending: &mut Vec<String>, answered: &mut HashSet<String>| {
            if pending.is_empty() {
                return;
            }
            for id in pending.drain(..) {
                if !answered.contains(&id) {
                    result.push(Turn::ToolResult {
                        id,
                        content: vec![Part::Text("No result provided".into())],
                        is_error: true,
                    });
                }
            }
            answered.clear();
        };
    for turn in turns {
        match turn {
            Turn::User(content) => {
                orphans(&mut result, &mut pending, &mut answered);
                result.push(Turn::User(content));
            }
            Turn::ToolResult {
                id,
                content,
                is_error,
            } => {
                let id = renamed.get(&id).cloned().unwrap_or(id);
                answered.insert(id.clone());
                result.push(Turn::ToolResult {
                    id,
                    content,
                    is_error,
                });
            }
            Turn::Assistant(mut assistant) => {
                let same = assistant.provider == PROVIDER
                    && assistant.api == api
                    && assistant.model == model;
                assistant.blocks = assistant
                    .blocks
                    .into_iter()
                    .filter_map(|block| match block {
                        Block::Thinking {
                            ref text,
                            ref signature,
                            redacted,
                        } => {
                            if redacted {
                                return same.then_some(block);
                            }
                            if same && signature.as_ref().is_some_and(|found| !found.is_empty()) {
                                return Some(block);
                            }
                            if ubume_text::js::trim(text).is_empty() {
                                return None;
                            }
                            if same {
                                return Some(block);
                            }
                            Some(Block::Text { text: text.clone() })
                        }
                        Block::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature,
                        } if !same => {
                            let normalized = normalize(&id);
                            if normalized != id {
                                renamed.insert(id, normalized.clone());
                            }
                            drop(thought_signature);
                            Some(Block::ToolCall {
                                id: normalized,
                                name,
                                arguments,
                                thought_signature: None,
                            })
                        }
                        other => Some(other),
                    })
                    .collect();
                orphans(&mut result, &mut pending, &mut answered);
                if assistant.stop_reason == "error" || assistant.stop_reason == "aborted" {
                    continue;
                }
                let calls: Vec<String> = assistant
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::ToolCall { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                if !calls.is_empty() {
                    pending = calls;
                    answered.clear();
                }
                result.push(Turn::Assistant(assistant));
            }
        }
    }
    orphans(&mut result, &mut pending, &mut answered);
    result
}
