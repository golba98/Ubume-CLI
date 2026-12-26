//! Ubume's guard in front of every answer: a tool call is handed over whole only after the
//! answer finished well. Reference: `bin/ubume-local-llm-policy.js` `guardLocalStream`.

use std::collections::{HashMap, HashSet};

use ubume_text::js::utf16_len;

use super::partial_json;

use crate::message::{ContentBlock, ToolSchema};
use crate::stream::{FinishReason, LlmFailure, StreamChunk};

const MAX_ARGUMENTS: usize = 4 * 1024 * 1024;

/// Why an answer is not read further.
pub(super) enum Stop {
    /// Something is wrong with it; the message says what.
    Thrown(String),
    /// The finish has been handed over.
    Done,
}

struct Call {
    id: String,
    name: Option<String>,
    raw: String,
    length: usize,
}

pub(super) struct Guard<'a> {
    tools: &'a [ToolSchema],
    sink: &'a mut dyn FnMut(StreamChunk),
    partial: HashMap<usize, Call>,
    held: Vec<StreamChunk>,
    ids: HashSet<String>,
    pub finished: bool,
}

/// Refuses arguments that are not a JSON object, or name a tool that was not offered, before a
/// forgiving parser can turn them into something else.
pub(super) fn validate(raw: &str, name: &str, tools: &[ToolSchema]) -> Result<(), String> {
    // Arguments that cannot be read as they stand are refused, one nested too deeply to hold
    // included: the call would otherwise run with arguments the model did not write.
    let value = partial_json::parse_complete(raw).map_err(|_| {
        format!("Tool {name} has malformed JSON arguments; no operation was executed.")
    })?;
    if !value.is_object() {
        return Err(format!("Tool {name} arguments must be a JSON object."));
    }
    if !tools.iter().any(|tool| tool.name == name) {
        return Err(format!("Tool {name} was not offered in this request."));
    }
    Ok(())
}

impl<'a> Guard<'a> {
    pub fn new(tools: &'a [ToolSchema], sink: &'a mut dyn FnMut(StreamChunk)) -> Guard<'a> {
        Guard {
            tools,
            sink,
            partial: HashMap::new(),
            held: Vec::new(),
            ids: HashSet::new(),
            finished: false,
        }
    }

    pub fn push(&mut self, chunk: StreamChunk) -> Result<(), Stop> {
        let thrown = |message: &str| Stop::Thrown(message.to_string());
        if self.finished {
            return Err(thrown(
                "Local server sent content after its terminal finish.",
            ));
        }
        match &chunk {
            StreamChunk::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                let name = name.as_ref().filter(|name| !name.is_empty());
                let call = self.partial.entry(*index).or_insert_with(|| Call {
                    id: id.clone(),
                    name: name.cloned(),
                    raw: String::new(),
                    length: 0,
                });
                if call.id != *id
                    || call
                        .name
                        .as_ref()
                        .zip(name)
                        .is_some_and(|(before, now)| before != now)
                {
                    return Err(thrown(
                        "Local tool identity changed within a streamed call.",
                    ));
                }
                call.name = call.name.take().or_else(|| name.cloned());
                call.raw.push_str(arguments_delta);
                call.length += utf16_len(arguments_delta);
                if call.length > MAX_ARGUMENTS {
                    return Err(thrown("Local tool arguments exceeded the 4 MiB limit."));
                }
            }
            StreamChunk::BlockEnd {
                index,
                block:
                    ContentBlock::ToolCall {
                        id,
                        name,
                        arguments,
                    },
            } => {
                let raw = self
                    .partial
                    .get(index)
                    .map(|call| call.raw.as_str())
                    .filter(|raw| !raw.is_empty())
                    .unwrap_or(arguments);
                validate(raw, name, self.tools).map_err(Stop::Thrown)?;
                if id.is_empty() || !self.ids.insert(id.clone()) {
                    return Err(thrown(
                        "Local server reused a tool-call identity within the same response.",
                    ));
                }
                self.held.push(chunk);
                return Ok(());
            }
            StreamChunk::Finish { reason, .. } => {
                self.finished = true;
                if !self.held.is_empty()
                    && !matches!(reason, FinishReason::Stop | FinishReason::ToolCalls)
                {
                    self.fail(
                        "INVALID_TOOL_CALL",
                        "Local tool request did not finish successfully; no operation was executed.",
                    );
                    return Err(Stop::Done);
                }
                for held in self.held.drain(..) {
                    (self.sink)(held);
                }
            }
            _ => {}
        }
        (self.sink)(chunk);
        Ok(())
    }

    /// Ends the answer with a failure.
    pub fn fail(&mut self, code: &str, message: &str) {
        self.finish(FinishReason::Error {
            failure: LlmFailure::new(code, message),
        });
    }

    /// Ends the answer past the checks above.
    pub fn finish(&mut self, reason: FinishReason) {
        self.finished = true;
        (self.sink)(StreamChunk::Finish {
            reason,
            replay_state: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_that_cannot_be_held_are_refused() {
        let tools = [ToolSchema {
            name: "bash".into(),
            description: String::new(),
            parameters: ubume_json::Object::new(),
        }];
        let deep = format!("{{\"a\":{}{}}}", "[".repeat(200), "]".repeat(200));
        assert_eq!(
            validate(&deep, "bash", &tools),
            Err("Tool bash has malformed JSON arguments; no operation was executed.".into())
        );
        assert_eq!(validate("{\"n\":1e999}", "bash", &tools), Ok(()));
    }
}
