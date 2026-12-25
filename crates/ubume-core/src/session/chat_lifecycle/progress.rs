//! Thinking text: how a provider's progress updates become readable blocks.
//!
//! A progress entry holds the latest full text for one upstream item. Its text is cut into
//! blocks at blank lines and at readable boundaries (a sentence followed by a transition
//! phrase such as "I'll" or "Next,", or the start of a list), so a long stream of reasoning
//! reads as short paragraphs. Visible blocks of reasoning, todo and transcript entries get a
//! turn-global stream position when they first show text.

use ubume_text::js;

use crate::clock::{Clock, Millis};
use crate::config::settings::MAX_CHAT_LINES;
use crate::providers::types::BackendProgressUpdate;
use crate::session::types::{
    RunEvent, RunProgressBlock, RunProgressEntry, RunProgressSource, RunStreamItem,
    RunStreamItemKind, StreamStatus,
};

use super::fields;

/// The shortest trimmed text, in UTF-16 units, a block must keep on each side of a split.
const MIN_PROGRESS_BLOCK_CHARS: usize = 36;

/// `\r\n` and lone `\r` become `\n`, and spaces or tabs before a line break are dropped.
fn trim_progress_text(text: &str) -> String {
    let normalized = ubume_text::normalize_line_breaks(text);
    let mut out = String::with_capacity(normalized.len());
    let mut pending = String::new();
    for scalar in normalized.chars() {
        match scalar {
            ' ' | '\t' => pending.push(scalar),
            '\n' => {
                pending.clear();
                out.push('\n');
            }
            other => {
                out.push_str(&pending);
                pending.clear();
                out.push(other);
            }
        }
    }
    out.push_str(&pending);
    out
}

fn create_progress_block(entry_id: &str, sequence: u64, created_at: Millis) -> RunProgressBlock {
    RunProgressBlock {
        id: format!("{entry_id}-block-{sequence}"),
        text: String::new(),
        sequence,
        created_at,
        updated_at: created_at,
        status: StreamStatus::Active,
        stream_seq: None,
    }
}

fn has_committed_block_text(blocks: &[RunProgressBlock]) -> bool {
    blocks.iter().any(|block| !block.text.is_empty())
}

fn has_meaningful_block_text(text: &str) -> bool {
    js::utf16_len(js::trim(text)) >= MIN_PROGRESS_BLOCK_CHARS
}

/// A word character for a regular expression's `\b` without the `u` flag.
fn is_word(scalar: char) -> bool {
    scalar.is_ascii_alphanumeric() || scalar == '_'
}

/// One step of a transition phrase.
#[derive(Clone, Copy)]
enum Step {
    /// An ASCII character, compared without regard to ASCII case.
    Letter(char),
    /// `'` or `’`.
    Apostrophe,
    /// `,` or any whitespace.
    CommaOrSpace,
}

/// The phrases that open a new thought, in the reference's alternation order.
const TRANSITION_PHRASES: &[&str] = &[
    "I~m going to",
    "I~ll",
    "I found",
    "I~m checking",
    "I'm checking",
    "I am checking",
    "Next^",
    "The highest-value improvements",
    "The highest value improvements",
];

fn phrase_steps(phrase: &str) -> impl Iterator<Item = Step> + '_ {
    phrase.chars().map(|scalar| match scalar {
        '~' => Step::Apostrophe,
        '^' => Step::CommaOrSpace,
        other => Step::Letter(other),
    })
}

/// Whether a transition phrase followed by a word boundary starts at byte `at` of `text`.
fn transition_phrase_at(text: &str, at: usize) -> bool {
    let rest = &text[at..];
    TRANSITION_PHRASES.iter().any(|phrase| {
        let mut chars = rest.chars();
        let mut last = None;
        for step in phrase_steps(phrase) {
            let Some(scalar) = chars.next() else {
                return false;
            };
            let matched = match step {
                Step::Letter(letter) => scalar.is_ascii() && scalar.eq_ignore_ascii_case(&letter),
                Step::Apostrophe => scalar == '\'' || scalar == '\u{2019}',
                Step::CommaOrSpace => scalar == ',' || js::is_whitespace(scalar),
            };
            if !matched {
                return false;
            }
            last = Some(scalar);
        }
        let before = last.is_some_and(is_word);
        let after = chars.next().is_some_and(is_word);
        before != after
    })
}

/// `[.!?]\s+(?=PHRASE\b)`: the end of the first match, where the next thought starts.
fn inline_transition(text: &str) -> Option<usize> {
    for (index, scalar) in text.char_indices() {
        if !matches!(scalar, '.' | '!' | '?') {
            continue;
        }
        let after = index + 1;
        let run = text[after..]
            .char_indices()
            .find(|(_, next)| !js::is_whitespace(*next))
            .map_or(text.len(), |(offset, _)| after + offset);
        if run > after && transition_phrase_at(text, run) {
            return Some(run);
        }
    }
    None
}

/// `\n(?=PHRASE\b)`: the index of the first matching line break.
fn newline_transition(text: &str) -> Option<usize> {
    text.match_indices('\n')
        .map(|(index, _)| index)
        .find(|index| transition_phrase_at(text, index + 1))
}

/// `\s*(?:[-*+]\s+|\d+[.)]\s+)` anchored at the start of `text`.
fn list_marker_at_start(text: &str) -> bool {
    let rest = js::trim_start(text);
    let mut chars = rest.chars().peekable();
    match chars.next() {
        Some('-' | '*' | '+') => {}
        Some(digit) if digit.is_ascii_digit() => {
            while chars.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
            }
            if !matches!(chars.next(), Some('.' | ')')) {
                return false;
            }
        }
        _ => return false,
    }
    chars.next().is_some_and(js::is_whitespace)
}

/// `\n(?=\s*(?:[-*+]\s+|\d+[.)]\s+))`: the index of the first line break before a list item.
fn newline_list_marker(text: &str) -> Option<usize> {
    text.match_indices('\n')
        .map(|(index, _)| index)
        .find(|index| list_marker_at_start(&text[index + 1..]))
}

/// Where the active block should be cut, and whether the line break there is dropped.
struct Boundary {
    split_at: usize,
    trim_left: bool,
}

fn find_readable_boundary(text: &str) -> Option<Boundary> {
    if !has_meaningful_block_text(text) {
        return None;
    }

    if let Some(split_at) = inline_transition(text)
        && split_at < text.len()
        && has_meaningful_block_text(&text[..split_at])
    {
        return Some(Boundary {
            split_at,
            trim_left: false,
        });
    }

    if let Some(index) = newline_transition(text)
        && index > 0
        && has_meaningful_block_text(&text[..index])
    {
        return Some(Boundary {
            split_at: index,
            trim_left: true,
        });
    }

    if let Some(index) = newline_list_marker(text)
        && index > 0
    {
        let before = &text[..index];
        let after = &text[index + 1..];
        let last_line = before
            .split('\n')
            .rev()
            .find(|line| !js::trim(line).is_empty())
            .unwrap_or("");
        if has_meaningful_block_text(before)
            && !list_marker_at_start(last_line)
            && list_marker_at_start(after)
        {
            return Some(Boundary {
                split_at: index,
                trim_left: true,
            });
        }
    }

    None
}

/// Appends `delta` to an entry's blocks one character at a time, cutting blocks at blank
/// lines and readable boundaries. Returns the new blocks and pending line-break count.
fn append_delta_to_progress_entry(
    entry_id: &str,
    entry_blocks: &[RunProgressBlock],
    entry_pending: u64,
    delta: &str,
    updated_at: Millis,
) -> (Vec<RunProgressBlock>, u64) {
    let mut blocks = entry_blocks.to_vec();
    let mut pending_newline_count = entry_pending;

    fn ensure_active_block(
        blocks: &mut Vec<RunProgressBlock>,
        entry_id: &str,
        updated_at: Millis,
    ) -> usize {
        if blocks
            .last()
            .is_some_and(|last| last.status == StreamStatus::Active)
        {
            return blocks.len() - 1;
        }
        let next_sequence = blocks.last().map_or(0, |last| last.sequence);
        blocks.push(create_progress_block(
            entry_id,
            next_sequence + 1,
            updated_at,
        ));
        blocks.len() - 1
    }

    fn complete_last_active(blocks: &mut [RunProgressBlock], updated_at: Millis) {
        if let Some(last) = blocks.last_mut()
            && last.status == StreamStatus::Active
        {
            last.status = StreamStatus::Completed;
            last.updated_at = updated_at;
        }
    }

    let split_active_block = |blocks: &mut Vec<RunProgressBlock>| {
        let Some(active_index) = blocks
            .iter()
            .rposition(|block| block.status == StreamStatus::Active)
        else {
            return;
        };
        let block = &blocks[active_index];
        let Some(boundary) = find_readable_boundary(&block.text) else {
            return;
        };
        let completed_text = js::trim_end(&block.text[..boundary.split_at]).to_string();
        let skip = usize::from(boundary.trim_left);
        let active_text = js::trim_start(&block.text[boundary.split_at + skip..]).to_string();
        if completed_text.is_empty() || active_text.is_empty() {
            return;
        }
        let sequence = block.sequence;
        let completed = RunProgressBlock {
            text: completed_text,
            status: StreamStatus::Completed,
            updated_at,
            ..block.clone()
        };
        blocks[active_index] = completed;
        let mut fresh = create_progress_block(entry_id, sequence + 1, updated_at);
        fresh.text = active_text;
        blocks.insert(active_index + 1, fresh);
        for (index, candidate) in blocks.iter_mut().enumerate() {
            candidate.sequence = index as u64 + 1;
            candidate.id = format!("{entry_id}-block-{}", index + 1);
        }
    };

    for scalar in delta.chars() {
        if scalar == '\n' {
            pending_newline_count += 1;
            continue;
        }

        if pending_newline_count >= 2 {
            complete_last_active(&mut blocks, updated_at);
        } else if pending_newline_count == 1 && has_committed_block_text(&blocks) {
            let active = ensure_active_block(&mut blocks, entry_id, updated_at);
            blocks[active].text.push('\n');
            blocks[active].updated_at = updated_at;
        }

        pending_newline_count = 0;
        let active = ensure_active_block(&mut blocks, entry_id, updated_at);
        blocks[active].text.push(scalar);
        blocks[active].updated_at = updated_at;
        split_active_block(&mut blocks);
    }

    if pending_newline_count >= 2 {
        complete_last_active(&mut blocks, updated_at);
    }

    (blocks, pending_newline_count)
}

/// The entry with its text replaced by `next_text`, its blocks updated to match.
fn materialize_progress_entry(
    entry: &RunProgressEntry,
    next_text: &str,
    updated_at: Millis,
    source: RunProgressSource,
) -> RunProgressEntry {
    if next_text == entry.text {
        return RunProgressEntry {
            source,
            updated_at,
            ..entry.clone()
        };
    }

    if let Some(delta) = next_text.strip_prefix(entry.text.as_str()) {
        let (blocks, pending_newline_count) = append_delta_to_progress_entry(
            &entry.id,
            &entry.blocks,
            entry.pending_newline_count,
            delta,
            updated_at,
        );
        return RunProgressEntry {
            source,
            text: next_text.to_string(),
            updated_at,
            blocks,
            pending_newline_count,
            ..entry.clone()
        };
    }

    // The upstream text was rewritten rather than appended. Rebuild the blocks from the new
    // text, keeping each original block wherever it still matches so it is not redrawn.
    let (rebuilt, pending_newline_count) =
        append_delta_to_progress_entry(&entry.id, &[], 0, next_text, updated_at);
    let blocks = rebuilt
        .into_iter()
        .enumerate()
        .map(|(index, block)| {
            let existing = entry.blocks.get(index);
            match existing {
                Some(existing)
                    if existing.sequence == block.sequence
                        && existing.text == block.text
                        && existing.status == block.status =>
                {
                    existing.clone()
                }
                Some(existing) => RunProgressBlock {
                    id: existing.id.clone(),
                    created_at: existing.created_at,
                    ..block
                },
                None => block,
            }
        })
        .collect();

    RunProgressEntry {
        source,
        text: next_text.to_string(),
        updated_at,
        blocks,
        pending_newline_count,
        ..entry.clone()
    }
}

/// Sources that surface as thinking the user sees.
fn is_thinking_source(source: RunProgressSource) -> bool {
    matches!(
        source,
        RunProgressSource::Reasoning | RunProgressSource::Todo | RunProgressSource::Transcript
    )
}

/// Applies a batch of progress updates to a run.
///
/// Each update replaces the full text of the entry with its id (or opens a new entry), the
/// entry's blocks follow the text, and blocks of reasoning, todo and transcript entries that
/// first show text take the next stream positions. A newly visible block ends the active
/// response segment, so later reply text opens a new one below it. Only the newest
/// [`MAX_CHAT_LINES`] entries are kept.
pub fn append_run_thinking(
    event: RunEvent,
    updates: &[BackendProgressUpdate],
    clock: &dyn Clock,
) -> RunEvent {
    if updates.is_empty() {
        return event;
    }
    crate::perf::render_debug::trace_event("transcript", "progressBatchNormalize", || {
        fields(serde_json::json!({
            "runId": event.id,
            "turnId": event.turn_id,
            "updateCount": updates.len(),
            "previousProgressEntries": event.progress_entries.len(),
        }))
    });

    let mut event = event;
    let mut next_sequence = event
        .progress_entries
        .last()
        .map_or(0, |entry| entry.sequence);
    let mut progress_entries = std::mem::take(&mut event.progress_entries);
    let mut truncated_output = event.truncated_output;

    for update in updates {
        let text = trim_progress_text(&update.text);
        if js::trim(&text).is_empty() {
            continue;
        }
        let updated_at = clock.now_ms();

        if let Some(existing) = progress_entries
            .iter_mut()
            .find(|entry| entry.id == update.id)
        {
            *existing = materialize_progress_entry(existing, &text, updated_at, update.source);
            continue;
        }

        next_sequence += 1;
        let seed = RunProgressEntry {
            id: update.id.clone(),
            source: update.source,
            text: String::new(),
            sequence: next_sequence,
            created_at: updated_at,
            updated_at,
            blocks: Vec::new(),
            pending_newline_count: 0,
        };
        progress_entries.push(materialize_progress_entry(
            &seed,
            &text,
            updated_at,
            update.source,
        ));
    }

    let mut stream_items = event.stream_items.take().unwrap_or_default();
    let mut last_stream_seq = event.last_stream_seq.unwrap_or(0);
    let mut any_visible_new_block = false;

    for entry in &mut progress_entries {
        if !is_thinking_source(entry.source) {
            continue;
        }
        for block in &mut entry.blocks {
            if block.stream_seq.is_some() || js::trim(&block.text).is_empty() {
                continue;
            }
            any_visible_new_block = true;
            last_stream_seq += 1;
            block.stream_seq = Some(last_stream_seq);
            stream_items.push(RunStreamItem {
                stream_seq: last_stream_seq,
                kind: RunStreamItemKind::Thinking,
                ref_id: block.id.clone(),
            });
        }
    }

    let active_response_segment_id = if any_visible_new_block {
        ubume_json::Tri::Null
    } else {
        match std::mem::take(&mut event.active_response_segment_id) {
            ubume_json::Tri::Value(id) => ubume_json::Tri::Value(id),
            _ => ubume_json::Tri::Null,
        }
    };

    if progress_entries.len() > MAX_CHAT_LINES {
        progress_entries.drain(..progress_entries.len() - MAX_CHAT_LINES);
        truncated_output = true;
    }

    RunEvent {
        progress_entries,
        truncated_output,
        stream_items: Some(stream_items),
        last_stream_seq: Some(last_stream_seq),
        active_response_segment_id,
        summary: "processing...".into(),
        ..event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_before_a_line_break_are_dropped() {
        assert_eq!(trim_progress_text("a \t\r\nb  \rc  "), "a\nb\nc  ");
    }

    #[test]
    fn transition_phrases_need_a_word_boundary() {
        assert!(transition_phrase_at("I'll go", 0));
        assert!(transition_phrase_at("i’LL go", 0));
        assert!(!transition_phrase_at("I'llx", 0));
        assert!(!transition_phrase_at("Next, do", 0));
        assert!(transition_phrase_at("Next,do", 0));
        assert!(transition_phrase_at("next\ndo", 0));
        assert!(!transition_phrase_at("Nextly", 0));
        assert!(!transition_phrase_at("\u{131}'ll", 0));
    }

    #[test]
    fn list_markers_follow_the_reference_pattern() {
        assert!(list_marker_at_start("  - item"));
        assert!(list_marker_at_start("\n12) item"));
        assert!(!list_marker_at_start("12 item"));
        assert!(!list_marker_at_start("-item"));
        assert!(!list_marker_at_start("\u{0663}. item"));
    }
}
