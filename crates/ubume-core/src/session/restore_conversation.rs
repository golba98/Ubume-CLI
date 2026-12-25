//! Rebuilds a saved conversation's timeline for `/resume`.

use crate::clock::Clock;
use crate::session::conversation::conversation_messages_to_timeline;
use crate::session::event_ids::EventIds;
use crate::session::types::{AssistantEvent, TimelineEvent};
use crate::session::workbench::restored_events;
use crate::workspace::conversation_store::{ConversationMessageRole, ConversationRecord};

/// Notices a resume itself adds to the timeline; they are dropped from a saved snapshot so
/// resuming twice does not stack them.
const RESUME_NOTICE_TITLES: [&str; 3] = [
    "Conversation resumed",
    "Opening saved workspace",
    "Continuing in Ubume",
];

/// The events of a saved conversation, ready to show. Hydration is data-only: no provider,
/// shell, approval or file-operation callbacks.
///
/// A snapshot with no prompt in it is rebuilt from the saved messages. Otherwise the saved
/// events are made fit to show and `ids` is moved past them. A snapshot saved by an older
/// renderer that restored only the prompts is repaired: when its prompts match the saved
/// user messages one for one, each prompt that has no reply gets the saved replies, placed
/// before the next prompt.
pub fn hydrate_conversation_events(
    record: &ConversationRecord,
    ids: &EventIds,
    clock: &dyn Clock,
) -> Vec<TimelineEvent> {
    let saved = record.session.as_ref().map(|session| &session.events);
    let Some(saved) = saved.filter(|events| {
        events
            .iter()
            .any(|event| matches!(event, TimelineEvent::User(_)))
    }) else {
        return conversation_messages_to_timeline(
            &record.messages,
            &mut || ids.create_event_id(),
            Some(&mut || ids.create_turn_id()),
            clock,
        );
    };
    let kept: Vec<TimelineEvent> = saved
        .iter()
        .filter(|event| match event {
            TimelineEvent::System(notice) => !RESUME_NOTICE_TITLES.contains(&notice.title.as_str()),
            _ => true,
        })
        .cloned()
        .collect();
    let mut events = restored_events(&kept);
    ids.advance_ids_past(&events);
    // Where each prompt stands in `events`, kept up to date as replies are inserted.
    let mut positions: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, TimelineEvent::User(_)))
        .map(|(index, _)| index)
        .collect();
    let user_messages = record
        .messages
        .iter()
        .filter(|message| message.role == ConversationMessageRole::User)
        .count();
    if positions.len() != user_messages {
        return events;
    }
    let mut user_index: Option<usize> = None;
    for message in &record.messages {
        if message.role == ConversationMessageRole::User {
            user_index = Some(user_index.map_or(0, |index| index + 1));
            continue;
        }
        let Some(current) = user_index else {
            continue;
        };
        let Some(&user_position) = positions.get(current) else {
            continue;
        };
        let (user_created_at, user_turn_id) = match &events[user_position] {
            TimelineEvent::User(user) => (user.created_at, user.turn_id),
            _ => continue,
        };
        let has_reply = events.iter().any(|event| {
            matches!(event, TimelineEvent::Assistant(reply) if reply.turn_id == user_turn_id)
        });
        if has_reply {
            continue;
        }
        let insertion = positions.get(current + 1).copied().unwrap_or(events.len());
        events.insert(
            insertion,
            TimelineEvent::Assistant(AssistantEvent {
                id: ids.create_event_id(),
                turn_id: user_turn_id,
                created_at: message.created_at.unwrap_or(user_created_at),
                content: message.content.clone(),
                content_chunks: Vec::new(),
            }),
        );
        for position in positions.iter_mut().skip(current + 1) {
            *position += 1;
        }
    }
    events
}
