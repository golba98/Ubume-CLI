//! The pieces a model's answer arrives in, and how they become a message. Reference: `dsh-llm`
//! `types.ts` and `assembler.ts`.

use serde::{Deserialize, Serialize};
use ubume_json::{Object, Value};

use crate::message::{ContentBlock, Message, MessageSource, Role};

/// Why a request to a model failed. `code` decides whether it is tried again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmFailure {
    pub message: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl LlmFailure {
    pub fn new(code: &str, message: impl Into<String>) -> LlmFailure {
        LlmFailure {
            message: message.into(),
            code: code.to_string(),
            status: None,
        }
    }
}

/// How an answer ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    MaxTokens,
    Aborted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<LlmFailure>,
    },
    Error {
        failure: LlmFailure,
    },
}

/// What an answer cost.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}

/// One piece of an answer. `index` numbers the parts of the message being written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum StreamChunk {
    BlockStart {
        index: usize,
        block_type: String,
    },
    TextDelta {
        index: usize,
        text: String,
    },
    ReasoningDelta {
        index: usize,
        text: String,
    },
    ToolCallDelta {
        index: usize,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        arguments_delta: String,
    },
    BlockEnd {
        index: usize,
        block: ContentBlock,
    },
    Usage {
        usage: TokenUsage,
    },
    Finish {
        reason: FinishReason,
        /// What the client needs to send this answer back in the same form.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay_state: Option<Value>,
    },
}

/// A part being written.
#[derive(Debug, Default)]
struct Partial {
    index: usize,
    block_type: String,
    text: String,
    call_id: Option<String>,
    call_name: Option<String>,
    arguments: String,
    /// The finished part. Pieces that arrive after it are ignored.
    block: Option<ContentBlock>,
}

impl Partial {
    fn assemble(&self) -> Result<ContentBlock, String> {
        if let Some(block) = &self.block {
            return Ok(block.clone());
        }
        match self.block_type.as_str() {
            "text" => Ok(ContentBlock::text(self.text.clone())),
            "reasoning" => Ok(ContentBlock::Reasoning {
                text: self.text.clone(),
            }),
            "tool-call" => Ok(ContentBlock::ToolCall {
                id: self
                    .call_id
                    .clone()
                    .unwrap_or_else(|| format!("call-{}", self.index)),
                name: self.call_name.clone().unwrap_or_default(),
                arguments: self.arguments.clone(),
            }),
            other => Err(format!(
                "cannot assemble incomplete block of type \"{other}\""
            )),
        }
    }
}

/// Puts the pieces of one answer together. Accepts streams that never open or close their
/// parts, and ignores pieces for a part that has been closed.
#[derive(Debug, Default)]
pub struct BlockAssembler {
    /// In order of first appearance.
    parts: Vec<Partial>,
    usage: Option<TokenUsage>,
    finish: Option<FinishReason>,
    replay_state: Option<Value>,
}

impl BlockAssembler {
    pub fn new() -> BlockAssembler {
        BlockAssembler::default()
    }

    /// Takes the next piece.
    pub fn push(&mut self, chunk: &StreamChunk) {
        match chunk {
            StreamChunk::BlockStart { index, block_type } => {
                self.part(*index, block_type);
            }
            StreamChunk::TextDelta { index, text } => {
                let part = self.part(*index, "text");
                if part.block.is_none() {
                    part.text.push_str(text);
                }
            }
            StreamChunk::ReasoningDelta { index, text } => {
                let part = self.part(*index, "reasoning");
                if part.block.is_none() {
                    part.text.push_str(text);
                }
            }
            StreamChunk::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                let part = self.part(*index, "tool-call");
                if part.block.is_none() {
                    part.call_id = Some(id.clone());
                    if let Some(name) = name.as_ref().filter(|name| !name.is_empty()) {
                        part.call_name = Some(name.clone());
                    }
                    part.arguments.push_str(arguments_delta);
                }
            }
            StreamChunk::BlockEnd { index, block } => {
                let part = self.part(*index, block.kind());
                if part.block.is_none() {
                    part.block = Some(block.clone());
                }
            }
            StreamChunk::Usage { usage } => self.usage = Some(usage.clone()),
            StreamChunk::Finish {
                reason,
                replay_state,
            } => {
                self.finish = Some(reason.clone());
                self.replay_state.clone_from(replay_state);
            }
        }
    }

    fn part(&mut self, index: usize, block_type: &str) -> &mut Partial {
        let position = self
            .parts
            .iter()
            .position(|part| part.index == index)
            .unwrap_or_else(|| {
                self.parts.push(Partial {
                    index,
                    block_type: block_type.to_string(),
                    ..Partial::default()
                });
                self.parts.len() - 1
            });
        &mut self.parts[position]
    }

    /// The finished parts, and the replay state that matches them. An answer cut off at its
    /// token limit loses its tool calls: they may be incomplete.
    fn assembled(&self) -> Result<(Vec<ContentBlock>, Option<Value>), String> {
        let all = self
            .parts
            .iter()
            .map(Partial::assemble)
            .collect::<Result<Vec<_>, _>>()?;
        let cut = self.finish() == FinishReason::MaxTokens;
        let kept: Vec<bool> = all
            .iter()
            .map(|block| !(cut && matches!(block, ContentBlock::ToolCall { .. })))
            .collect();
        let total = all.len();
        let blocks: Vec<ContentBlock> = all
            .into_iter()
            .zip(&kept)
            .filter_map(|(block, kept)| kept.then_some(block))
            .collect();
        let replay = self.replay_state.as_ref().and_then(|envelope| {
            let Some(states) = envelope.get("blocks").and_then(Value::as_array) else {
                return Some(envelope.clone());
            };
            if states.len() != total {
                return None;
            }
            if blocks.len() == total {
                return Some(envelope.clone());
            }
            let mut record = Object::new();
            if let Some(response) = envelope.get("response") {
                record.insert("response".into(), response.clone());
            }
            let states = states.iter().zip(&kept);
            record.insert(
                "blocks".into(),
                states
                    .filter(|(_, kept)| **kept)
                    .map(|(state, _)| state.clone())
                    .collect(),
            );
            Some(Value::Object(record))
        });
        Ok((blocks, replay))
    }

    /// The parts of the answer.
    pub fn blocks(&self) -> Result<Vec<ContentBlock>, String> {
        Ok(self.assembled()?.0)
    }

    /// The text and reasoning of an answer that was interrupted, without empty parts.
    pub fn interrupted_blocks(&self) -> Vec<ContentBlock> {
        self.parts
            .iter()
            .filter_map(|part| part.assemble().ok())
            .filter(|block| match block {
                ContentBlock::Text { text } | ContentBlock::Reasoning { text } => {
                    !ubume_text::js::trim(text).is_empty()
                }
                _ => false,
            })
            .collect()
    }

    /// The last usage reported.
    pub fn usage(&self) -> Option<&TokenUsage> {
        self.usage.as_ref()
    }

    /// How the answer ended; a stream that never said so has stopped.
    pub fn finish(&self) -> FinishReason {
        self.finish.clone().unwrap_or(FinishReason::Stop)
    }

    /// The whole answer as a message from `model`.
    pub fn message(&self, provider: &str, model: &str) -> Result<Message, String> {
        let (content, replay_state) = self.assembled()?;
        Ok(Message::new(
            Role::Assistant,
            content,
            MessageSource::Model {
                provider: provider.to_string(),
                model: model.to_string(),
                replay_state,
            },
        ))
    }
}
