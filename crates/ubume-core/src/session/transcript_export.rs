//! Copy-the-conversation support: turns the transcript into clipboard text.
//!
//! Pairs each user prompt with its latest assistant reply in submission order and formats them
//! as a readable dialogue. Gives nothing when there is nothing to copy (a fresh or just-cleared
//! session) so the caller can stay quiet instead of showing an error.

use indexmap::IndexMap;
use ubume_text::js;
use ubume_text::strip_attachment_ids;

use crate::clock::Millis;
use crate::session::types::TimelineEvent;
use crate::shared::clipboard::{ClipboardCopyMethod, ClipboardCopyResult};

/// The title of the notice that reports how copying the conversation went.
pub const CLIPBOARD_NOTICE_TITLE: &str = "Clipboard";

/// The conversation as clipboard text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptExport {
    /// The dialogue: `You: ...` and `Ubume: ...` for each turn, separated by blank lines.
    pub transcript: String,
    /// How many turns it holds.
    pub turn_count: usize,
}

/// One prompt and its latest reply.
struct TranscriptTurnPair<'a> {
    created_at: Millis,
    prompt: &'a str,
    response: Option<&'a str>,
}

/// Pairs each first user prompt with its latest following assistant reply, by turn id.
fn collect_transcript_turns(
    static_events: &[TimelineEvent],
) -> IndexMap<i64, TranscriptTurnPair<'_>> {
    let mut turns: IndexMap<i64, TranscriptTurnPair<'_>> = IndexMap::new();
    for event in static_events {
        match event {
            TimelineEvent::User(user) => {
                turns.entry(user.turn_id).or_insert(TranscriptTurnPair {
                    created_at: user.created_at,
                    prompt: &user.prompt,
                    response: None,
                });
            }
            TimelineEvent::Assistant(assistant) => {
                if let Some(turn) = turns.get_mut(&assistant.turn_id) {
                    turn.response = Some(&assistant.content);
                }
            }
            _ => {}
        }
    }
    turns
}

/// The dialogue of `static_events` as text to copy, or `None` when it has no turns.
pub fn build_transcript_export(static_events: &[TimelineEvent]) -> Option<TranscriptExport> {
    let turns = collect_transcript_turns(static_events);
    if turns.is_empty() {
        // After /clear, the conversation is empty and that is expected: no "Copy unavailable"
        // error, so the post-clear state stays clean.
        return None;
    }
    let mut sorted: Vec<&TranscriptTurnPair<'_>> = turns.values().collect();
    sorted.sort_by(|a, b| {
        (a.created_at - b.created_at)
            .partial_cmp(&0.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut lines: Vec<String> = Vec::new();
    for turn in sorted {
        lines.push(format!("You: {}", js::trim(turn.prompt)));
        if let Some(response) = turn.response.map(js::trim).filter(|text| !text.is_empty()) {
            lines.push(String::new());
            lines.push(format!("Ubume: {response}"));
        }
        lines.push(String::new());
    }
    // Chip ids are editor bookkeeping; the copied text keeps only the visible chip label.
    let joined = lines.join("\n");
    let transcript = js::trim_end(&strip_attachment_ids(&joined)).to_string();
    Some(TranscriptExport {
        transcript,
        turn_count: turns.len(),
    })
}

/// The sentence reporting how copying `turn_count` turns went, for a system notice titled
/// [`CLIPBOARD_NOTICE_TITLE`].
pub fn clipboard_notice_content(turn_count: usize, result: &ClipboardCopyResult) -> String {
    let turn_word = if turn_count == 1 {
        "1 turn".to_string()
    } else {
        format!("{turn_count} turns")
    };
    match result {
        ClipboardCopyResult::Copied(ClipboardCopyMethod::Osc52) => format!(
            "Sent full conversation ({turn_word}) to the terminal clipboard (OSC 52). If nothing was copied, enable clipboard writes in your terminal (Kitty: clipboard_control write-clipboard) or install wl-clipboard."
        ),
        ClipboardCopyResult::Copied(method) => {
            format!("Copied full conversation ({turn_word}) to clipboard via {method}.")
        }
        ClipboardCopyResult::Failed(reason) => format!("Clipboard unavailable: {reason}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::types::{AssistantEvent, UserPromptEvent};

    fn user(id: i64, turn_id: i64, created_at: f64, prompt: &str) -> TimelineEvent {
        TimelineEvent::User(UserPromptEvent {
            id,
            created_at,
            prompt: prompt.into(),
            turn_id,
        })
    }

    fn assistant(id: i64, turn_id: i64, content: &str) -> TimelineEvent {
        TimelineEvent::Assistant(AssistantEvent {
            id,
            created_at: 2.0,
            content: content.into(),
            content_chunks: Vec::new(),
            turn_id,
        })
    }

    #[test]
    fn copied_transcripts_drop_invisible_chip_ids_and_keep_every_other_code_point() {
        // A composer chip as saved in the transcript: visible label plus its invisible id.
        let chip = "[Pasted Content 22,704 chars]\u{2063}\u{fe01}\u{fe07}\u{fe09}\u{fe00}\u{2063}";
        let reply = "Résumé 👩🏽‍💻\n  e\u{301} and \u{10eeee}\u{305}\u{305}\n\tdone";
        let events = vec![
            user(1, 1, 1.0, &format!("Build this {chip} please")),
            assistant(2, 1, reply),
        ];
        let exported = build_transcript_export(&events).expect("a turn to copy");
        assert_eq!(
            exported.transcript,
            format!("You: Build this [Pasted Content 22,704 chars] please\n\nUbume: {reply}")
        );
        assert!(
            !exported
                .transcript
                .chars()
                .any(|c| c == '\u{2063}' || ('\u{fe00}'..='\u{fe09}').contains(&c))
        );
        assert_eq!(exported.turn_count, 1);
    }

    #[test]
    fn an_empty_session_has_nothing_to_copy() {
        assert_eq!(build_transcript_export(&[]), None);
        assert_eq!(build_transcript_export(&[assistant(1, 1, "orphan")]), None);
    }

    #[test]
    fn turns_are_ordered_by_time_and_use_the_latest_reply() {
        let events = vec![
            user(1, 1, 20.0, "second"),
            assistant(2, 1, "one"),
            assistant(3, 1, "two"),
            user(4, 2, 10.0, "  first  "),
            user(5, 1, 30.0, "ignored duplicate turn"),
        ];
        let exported = build_transcript_export(&events).expect("turns to copy");
        assert_eq!(
            exported.transcript,
            "You: first\n\nYou: second\n\nUbume: two"
        );
        assert_eq!(exported.turn_count, 2);
    }

    #[test]
    fn each_clipboard_outcome_has_its_sentence() {
        assert_eq!(
            clipboard_notice_content(1, &ClipboardCopyResult::Copied(ClipboardCopyMethod::Pbcopy)),
            "Copied full conversation (1 turn) to clipboard via pbcopy."
        );
        assert_eq!(
            clipboard_notice_content(3, &ClipboardCopyResult::Failed("nope".into())),
            "Clipboard unavailable: nope."
        );
        assert!(
            clipboard_notice_content(2, &ClipboardCopyResult::Copied(ClipboardCopyMethod::Osc52))
                .starts_with(
                    "Sent full conversation (2 turns) to the terminal clipboard (OSC 52)."
                )
        );
    }
}
