//! Shortening old tool results. Reference: `dsh-compaction-tool-result-pruner`. Lengths are code
//! points.

use ubume_json::{Value, json};

use super::tokens::message_tokens;
use crate::event::{NewEvent, SurfaceOp};
use crate::message::Message;
use crate::session::{LiveSession, SessionError};

const THRESHOLD_CHARS: usize = 8192;
const HEAD_CHARS: usize = 4096;
const TAIL_CHARS: usize = 1024;
const MARKER: &str = "\n\n[... tool result middle pruned ...]\n\n";

fn text_of(block: &Value) -> Option<&str> {
    block["text"].as_str().filter(|_| block["type"] == "text")
}

/// The content with the middle of its text taken out, or `None` when it is short enough. Other
/// blocks keep their place.
fn prune_content(blocks: &[Value]) -> Option<Vec<Value>> {
    let total: usize = blocks
        .iter()
        .filter_map(text_of)
        .map(|text| text.chars().count())
        .sum();
    if total <= THRESHOLD_CHARS {
        return None;
    }
    let (removed_start, removed_end) = (HEAD_CHARS, total - TAIL_CHARS);
    let mut pruned = Vec::new();
    let mut consumed = 0;
    let mut marked = false;
    for block in blocks {
        let Some(text) = text_of(block) else {
            pruned.push(block.clone());
            continue;
        };
        let points: Vec<char> = text.chars().collect();
        let (start, end) = (consumed, consumed + points.len());
        let head = points.len().min(removed_start.saturating_sub(start));
        let tail = points.len().min(removed_end.saturating_sub(start));
        let mut kept: String = points[..head].iter().collect();
        if !marked && start < removed_end && end > removed_start {
            kept.push_str(MARKER);
            marked = true;
        }
        kept.extend(&points[tail..]);
        if !kept.is_empty() {
            let mut block = block.clone();
            block["text"] = kept.into();
            pruned.push(block);
        }
        consumed = end;
    }
    Some(pruned)
}

/// Shortens every long tool result of the conversation: a `compaction/prune` entry with what the
/// result cost, then the shorter result in its place. Returns whether anything changed. The
/// entries keep the turn and step of the result, so the current ones are not needed.
pub fn prune(session: &LiveSession, _turn: u64, _step: u64) -> Result<bool, SessionError> {
    let results: Vec<(u64, Value)> = session.with_log(|log| {
        log.nodes()
            .iter()
            .filter_map(|&seq| log.events().get(usize::try_from(seq).ok()?))
            .filter(|event| event.kind == "tool/result")
            .map(|event| (event.seq, event.data.clone()))
            .collect()
    });
    let mut changed = false;
    for (seq, mut data) in results {
        let Some(content) = data["message"]["content"][0]["content"]
            .as_array()
            .and_then(|blocks| prune_content(blocks))
        else {
            continue;
        };
        let original = Message::from_value(&data["message"]).map_err(SessionError::Failed)?;
        session.append(NewEvent::new(
            "compaction/prune",
            json!({
                "shadowedRange": { "start": seq, "end": seq },
                "shadowedSeqs": [seq],
                "shadowedTokenCount": message_tokens(&original),
            }),
        ))?;
        data["message"]["content"][0]["content"] = content.into();
        session.append(NewEvent {
            kind: "tool/result",
            data,
            source_event_seqs: Some(vec![seq]),
            surface_op: Some(SurfaceOp::Replace {
                start: seq,
                end: seq,
            }),
        })?;
        changed = true;
    }
    Ok(changed)
}
