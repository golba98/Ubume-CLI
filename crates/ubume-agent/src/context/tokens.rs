//! Token estimates. Reference: `dsh-token-meter`. Lengths are UTF-16 units, four to a token.

use ubume_json::Value;
use ubume_text::js::utf16_len;

use crate::message::{ContentBlock, Message, ToolSchema};
use crate::session::SessionLog;
use crate::stream::{BlockAssembler, StreamChunk};

/// What framing costs, for each block and for each message.
const OVERHEAD: u64 = 4;

fn text_tokens(text: &str) -> u64 {
    (utf16_len(text) as u64).div_ceil(4)
}

fn content_tokens(content: &[ContentBlock]) -> u64 {
    content
        .iter()
        .map(|block| {
            let cost = match block {
                ContentBlock::Text { text } | ContentBlock::Reasoning { text } => text_tokens(text),
                ContentBlock::ToolCall {
                    name, arguments, ..
                } => text_tokens(name) + text_tokens(arguments),
                ContentBlock::ToolResult { content, .. } => content_tokens(content),
                ContentBlock::Image { .. } => {
                    text_tokens(&ubume_json::to_string(block).unwrap_or_default())
                }
            };
            cost + OVERHEAD
        })
        .sum()
}

/// The estimate for one message.
pub fn message_tokens(message: &Message) -> u64 {
    content_tokens(&message.content) + OVERHEAD
}

/// What goes with a request besides the conversation: the data of a `request/header` entry.
#[derive(Debug, Clone, Copy)]
pub struct RequestHead<'a> {
    /// Provider, model and the settings of the call.
    pub config: &'a Value,
    /// Which of the settings the client chose itself.
    pub adapter_defaults: Option<&'a Value>,
    /// Empty when there is none.
    pub system: &'a str,
    pub tools: &'a [ToolSchema],
}

#[derive(Debug, Clone, Default)]
struct Head {
    config: Value,
    adapter_defaults: Option<Value>,
    system: String,
    /// Each tool as JSON text.
    tools: Vec<String>,
}

impl Head {
    fn new(config: &Value, defaults: Option<&Value>, system: &str, tools: Vec<String>) -> Head {
        let defaults = defaults.filter(|defaults| {
            defaults["reasoningEffort"] == true || defaults["maxTokens"] == true
        });
        Head {
            config: config.clone(),
            adapter_defaults: defaults.cloned(),
            system: system.to_string(),
            tools,
        }
    }

    fn logged(header: &Value) -> Head {
        let tools = header["tools"].as_array();
        Head::new(
            &header["config"],
            header.get("adapterDefaults"),
            header["system"].as_str().unwrap_or_default(),
            tools.map_or_else(Vec::new, |tools| {
                tools.iter().map(ubume_json::stringify).collect()
            }),
        )
    }

    /// `headerEquals`.
    fn same(&self, other: &Head) -> bool {
        const CONFIG: [&str; 6] = [
            "provider",
            "model",
            "reasoningEffort",
            "temperature",
            "maxTokens",
            "stop",
        ];
        let default = |head: &Head, key: &str| {
            head.adapter_defaults
                .as_ref()
                .and_then(|defaults| defaults.get(key).cloned())
        };
        CONFIG
            .iter()
            .all(|key| self.config.get(key) == other.config.get(key))
            && ["reasoningEffort", "maxTokens"]
                .iter()
                .all(|key| default(self, key) == default(other, key))
            && self.system == other.system
            && self.tools == other.tools
    }

    fn tokens(&self) -> u64 {
        let system = if self.system.is_empty() {
            0
        } else {
            text_tokens(&self.system) + OVERHEAD
        };
        let tools = if self.tools.is_empty() {
            0
        } else {
            text_tokens(&format!("[{}]", self.tools.join(","))) + OVERHEAD
        };
        system + tools
    }
}

/// How full the context window is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    pub total_tokens: u64,
    /// The estimate of the conversation alone.
    pub surface_tokens: u64,
    pub baseline_tokens: u64,
    /// What the conversation has grown or shrunk since the baseline was taken.
    pub surface_delta_tokens: i64,
    /// Whether the baseline is what the server counted for the last call.
    pub from_usage: bool,
    /// Every entry of the conversation and its estimate, in order.
    pub nodes: Vec<(u64, u64)>,
}

/// What the last answered call saw and cost.
struct Anchor {
    head: Option<Head>,
    /// The conversation it was sent, plus its answer.
    tokens: u64,
    usage: Option<f64>,
}

fn entry_tokens(data: &Value, kind: &str) -> u64 {
    let message = if kind == "user/message" {
        data
    } else {
        &data["message"]
    };
    let empty = message["content"].as_array().is_some_and(Vec::is_empty);
    if empty && kind == "assistant/message" {
        return 0;
    }
    Message::from_value(message).map_or(0, |message| message_tokens(&message))
}

/// The estimate of the answer as it was streamed, which is what the server counted.
fn streamed_tokens(log: &SessionLog, sources: &[u64]) -> u64 {
    let mut assembler = BlockAssembler::new();
    for &seq in sources {
        let chunk = usize::try_from(seq)
            .ok()
            .and_then(|index| log.events().get(index))
            .and_then(|event| event.data.get("chunk"))
            .and_then(|chunk| serde_json::from_value::<StreamChunk>(chunk.clone()).ok());
        if let Some(chunk) = chunk {
            assembler.push(&chunk);
        }
    }
    match assembler.blocks() {
        Ok(blocks) if !blocks.is_empty() => content_tokens(&blocks) + OVERHEAD,
        _ => 0,
    }
}

/// The sum as JavaScript makes it, which cannot overflow: absurd counts stay absurdly large,
/// and a missing one that the harness does not default makes the sum useless (NaN).
fn usage_total(usage: &Value) -> f64 {
    let count = |key: &str| usage[key].as_f64().unwrap_or(f64::NAN);
    let cached = |key: &str| usage[key].as_f64().unwrap_or(0.0);
    count("inputTokens")
        + cached("cacheReadTokens")
        + cached("cacheWriteTokens")
        + count("outputTokens")
}

/// Measures the conversation as it is now. The server's count of the last call is the base when
/// that call had the same header as `head` (the last logged one without it) and counted no less
/// than the estimate of it; otherwise everything is estimated.
pub fn measure(log: &SessionLog, head: Option<&RequestHead<'_>>) -> Measured {
    let mut logged: Option<Head> = None;
    let mut nodes: Vec<(u64, u64)> = Vec::new();
    let mut step_start = 0;
    let mut anchor: Option<Anchor> = None;
    let total = |nodes: &[(u64, u64)]| nodes.iter().map(|(_, tokens)| tokens).sum::<u64>();
    for event in log.events() {
        match event.kind.as_str() {
            "request/header" => logged = Some(Head::logged(&event.data["header"])),
            "step/start" => step_start = total(&nodes),
            _ => {}
        }
        let Some(op) = &event.surface_op else {
            continue;
        };
        let tokens = entry_tokens(&event.data, &event.kind);
        if event.kind == "assistant/message" {
            let usage = event.data.get("usage");
            let answer = match (&event.source_event_seqs, usage, &logged) {
                (Some(sources), Some(_), Some(_)) => streamed_tokens(log, sources),
                _ => tokens,
            };
            anchor = Some(Anchor {
                head: logged.clone(),
                tokens: step_start + answer,
                usage: usage.filter(|_| logged.is_some()).map(usage_total),
            });
        }
        match *op {
            crate::event::SurfaceOp::Append => nodes.push((event.seq, tokens)),
            crate::event::SurfaceOp::Replace { start, end } => {
                let at = |seq| nodes.iter().position(|node| node.0 == seq);
                if let (Some(from), Some(to)) = (at(start), at(end)) {
                    nodes.splice(from..=to, [(event.seq, tokens)]);
                }
            }
        }
    }
    let head = head
        .map(|head| {
            let tools = head
                .tools
                .iter()
                .map(|tool| ubume_json::to_string(tool).unwrap_or_default())
                .collect();
            Head::new(head.config, head.adapter_defaults, head.system, tools)
        })
        .or(logged);
    let surface = total(&nodes);
    let header_tokens = head.as_ref().map_or(0, Head::tokens);
    let same = |anchor: &&Anchor| match (&anchor.head, &head) {
        (Some(left), Some(right)) => left.same(right),
        (left, right) => left.is_none() && right.is_none(),
    };
    let (baseline, delta, from_usage) = match anchor.as_ref().filter(same) {
        Some(anchor) => {
            let estimate = header_tokens + anchor.tokens;
            let counted = anchor.usage.filter(|&usage| usage >= estimate as f64);
            // Casting saturates at the largest count.
            let counted = counted.map(|usage| usage as u64);
            let delta = surface as i64 - anchor.tokens as i64;
            (counted.unwrap_or(estimate), delta, counted.is_some())
        }
        None => (header_tokens + surface, 0, false),
    };
    Measured {
        total_tokens: baseline.saturating_add_signed(delta),
        surface_tokens: surface,
        baseline_tokens: baseline,
        surface_delta_tokens: delta,
        from_usage,
        nodes,
    }
}
