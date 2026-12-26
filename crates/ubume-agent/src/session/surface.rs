//! The conversation as the model sees it: which entries are in it, in which order. Reference:
//! `dsh-session` `surface`.

use ubume_json::Value;

use crate::event::{Event, SurfaceOp};

/// Whether entries of this kind carry a message.
pub(super) fn is_eligible(kind: &str) -> bool {
    matches!(kind, "user/message" | "assistant/message" | "tool/result")
}

/// The numbers of the entries in the conversation, in order.
#[derive(Debug, Default)]
pub(super) struct Surface {
    pub nodes: Vec<u64>,
}

impl Surface {
    /// Takes `event`, which follows `earlier`. Nothing changes when it is refused. Returns
    /// the entries it replaced.
    pub fn apply(&mut self, event: &Event, earlier: &[Event]) -> Result<Vec<u64>, String> {
        let Some(op) = &event.surface_op else {
            return Ok(Vec::new());
        };
        let range = match *op {
            SurfaceOp::Append => None,
            SurfaceOp::Replace { start, end } => {
                let find = |seq: u64, which: &str| {
                    self.nodes
                        .iter()
                        .position(|&node| node == seq)
                        .ok_or_else(|| {
                            format!("surface replace: {which} seq {seq} not found in surface")
                        })
                };
                let (from, to) = (find(start, "start")?, find(end, "end")?);
                if from > to {
                    return Err(format!(
                        "surface replace: start seq {start} (index {from}) is after end seq {end} (index {to})"
                    ));
                }
                Some(from..=to)
            }
        };
        let shadowed = range
            .clone()
            .map_or_else(Vec::new, |range| self.nodes[range].to_vec());
        check_sources(event, &shadowed)?;
        match range {
            None => self.nodes.push(event.seq),
            Some(range) => {
                check_rewrite(event, &shadowed, earlier)?;
                self.nodes.splice(range, [event.seq]);
            }
        }
        Ok(shadowed)
    }
}

/// The entries an entry names must be earlier ones, each once, with every replaced one.
fn check_sources(event: &Event, shadowed: &[u64]) -> Result<(), String> {
    let mut sources = std::collections::HashSet::new();
    if let Some(raw) = &event.source_event_seqs {
        if raw.is_empty() && event.kind != "assistant/message" {
            return Err("sourceEventSeqs must not be empty except on assistant/message".into());
        }
        sources.extend(raw.iter().copied());
        if sources.len() != raw.len() {
            return Err("sourceEventSeqs must not contain duplicates".into());
        }
        if let Some(later) = raw.iter().find(|&&source| source >= event.seq) {
            return Err(format!(
                "sourceEventSeqs must reference earlier events: {later} >= current seq {}",
                event.seq
            ));
        }
    }
    let missing: Vec<String> = shadowed
        .iter()
        .filter(|seq| !sources.contains(seq))
        .map(u64::to_string)
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "surface replace: sourceEventSeqs must include every shadowed surface node; missing {}",
        missing.join(", ")
    ))
}

/// A tool result may only be rewritten one at a time, and only its content.
fn check_rewrite(event: &Event, shadowed: &[u64], earlier: &[Event]) -> Result<(), String> {
    if event.kind != "tool/result" {
        return Ok(());
    }
    let [original] = shadowed else {
        return Err("tool/result surface replacement must rewrite exactly one current node".into());
    };
    let original = usize::try_from(*original)
        .ok()
        .and_then(|index| earlier.get(index))
        .filter(|original| original.kind == "tool/result")
        .ok_or("tool/result surface replacement must target a current tool/result")?;
    let without_content = |data: &Value| {
        let mut data = data.clone();
        if let Some(content) = data.pointer_mut("/message/content")
            && let Some(mut result) = content.get(0).cloned()
        {
            if let Some(result) = result.as_object_mut() {
                result.insert("content".into(), Value::Null);
            }
            *content = Value::Array(vec![result]);
        }
        data
    };
    if without_content(&original.data) != without_content(&event.data) {
        return Err("tool/result surface replacement may change only content".into());
    }
    Ok(())
}
