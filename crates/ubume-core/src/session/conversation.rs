//! Conversions between saved conversation messages and the timeline.
//!
//! Saved conversations store plain [`ConversationMessage`] records; the timeline shows richer
//! [`TimelineEvent`]s. This module turns one into the other for `/resume`, builds the plain
//! role-and-content history providers are given, and rebuilds the provider route a saved
//! conversation continues on.

use ubume_text::js;

use crate::clock::Clock;
use crate::provider_launcher::types::{LocalBackendId, ProviderId};
use crate::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use crate::session::types::{AssistantEvent, TimelineEvent, UserPromptEvent};
use crate::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationMetadata,
};

/// The parts of a conversation's metadata that decide the route it resumes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeRouteMetadata<'a> {
    /// The model the conversation last used.
    pub model_id: &'a str,
    /// How the provider was reached, as saved; `None` when nothing was saved.
    pub backend_kind: Option<&'a str>,
    /// The reasoning level the conversation last used.
    pub reasoning: Option<&'a str>,
    /// The local server the conversation last used.
    pub local_backend: Option<LocalBackendId>,
}

impl<'a> From<&'a ConversationMetadata> for ResumeRouteMetadata<'a> {
    fn from(metadata: &'a ConversationMetadata) -> ResumeRouteMetadata<'a> {
        ResumeRouteMetadata {
            model_id: &metadata.model_id,
            backend_kind: metadata.backend_kind.as_deref(),
            reasoning: metadata.reasoning.as_deref(),
            local_backend: metadata.local_backend,
        }
    }
}

/// The route `/resume` restores. A local conversation keeps its saved server: without it the
/// route would fall back to LM Studio's default address, and a model served by Unsloth would
/// fail to connect.
///
/// The saved way of reaching the provider is used unless the provider is `google`, nothing
/// was saved, or it was `unavailable`; then `fallback_backend_kind` is used. A saved value
/// this version does not know is treated as nothing saved.
pub fn build_resumed_provider_route(
    metadata: ResumeRouteMetadata<'_>,
    provider_id: ProviderId,
    fallback_backend_kind: ProviderBackendKind,
) -> ProviderRoute {
    let saved_kind = metadata
        .backend_kind
        .filter(|kind| *kind != "unavailable")
        .and_then(ProviderBackendKind::from_id);
    let backend_kind = match saved_kind {
        Some(kind) if provider_id != ProviderId::Google => kind,
        _ => fallback_backend_kind,
    };
    ProviderRoute {
        provider_id,
        model_id: metadata.model_id.to_string(),
        backend_kind,
        reasoning: metadata
            .reasoning
            .filter(|reasoning| !reasoning.is_empty())
            .map(str::to_string),
        local_backend: if provider_id == ProviderId::Local {
            metadata.local_backend
        } else {
            None
        },
    }
}

/// Turns saved messages into timeline events for `/resume`.
///
/// Each user message starts a turn; assistant messages join the turn before them, and
/// consecutive assistant messages merge into one reply. A reply's saved activity summary is
/// shown under it. Turn ids come from `create_turn_id` when given, so restored turns never
/// share an id with the next live turn; otherwise they count from 1. A user event is stamped
/// with the current time; a reply keeps its saved time when it has one.
pub fn conversation_messages_to_timeline(
    messages: &[ConversationMessage],
    create_event_id: &mut dyn FnMut() -> i64,
    create_turn_id: Option<&mut dyn FnMut() -> i64>,
    clock: &dyn Clock,
) -> Vec<TimelineEvent> {
    let mut events: Vec<TimelineEvent> = Vec::new();
    let mut local_turn_id = 0;
    let mut local_next = || {
        local_turn_id += 1;
        local_turn_id
    };
    let next_turn_id: &mut dyn FnMut() -> i64 = match create_turn_id {
        Some(create) => create,
        None => &mut local_next,
    };
    let mut turn_id = 0;
    for message in messages {
        if message.role == ConversationMessageRole::User {
            turn_id = next_turn_id();
            events.push(TimelineEvent::User(UserPromptEvent {
                id: create_event_id(),
                created_at: clock.now_ms(),
                prompt: message.content.clone(),
                turn_id,
            }));
            continue;
        }
        if turn_id == 0 {
            turn_id = next_turn_id();
        }
        let content = match message.activity_summary.as_deref() {
            Some(summary) if !summary.is_empty() => {
                format!("{}\n\n---\n{summary}", message.content)
            }
            _ => message.content.clone(),
        };
        if let Some(TimelineEvent::Assistant(previous)) = events.last_mut() {
            previous.content.push_str("\n\n");
            previous.content.push_str(&content);
            continue;
        }
        events.push(TimelineEvent::Assistant(AssistantEvent {
            id: create_event_id(),
            created_at: message.created_at.unwrap_or_else(|| clock.now_ms()),
            content,
            content_chunks: Vec::new(),
            turn_id,
        }));
    }
    events
}

/// The plain role-and-content history a provider request is given. Each message carries the
/// text that was handed to the provider rather than what the transcript shows.
///
/// Local harness session reuse hashes this list, so activity summaries are added to replies
/// only when `include_activity_summaries` is set (for providers that start again from the
/// visible history); such a message also records the bare text as `submitted_content`.
pub fn to_provider_conversation_history(
    messages: &[ConversationMessage],
    include_activity_summaries: bool,
) -> Vec<ConversationMessage> {
    messages
        .iter()
        .map(|message| {
            let submitted = message
                .submitted_content
                .as_deref()
                .unwrap_or(&message.content);
            let summary = message
                .activity_summary
                .as_deref()
                .filter(|summary| include_activity_summaries && !summary.is_empty());
            ConversationMessage {
                generation_metadata: None,
                role: message.role,
                content: match summary {
                    Some(summary) => format!("{submitted}\n\n{summary}"),
                    None => submitted.to_string(),
                },
                activity_summary: None,
                submitted_content: summary.map(|_| submitted.to_string()),
                turn_id: None,
                created_at: None,
            }
        })
        .collect()
}

/// Earlier turns as plain text for providers that take the conversation inside the prompt:
/// `User:` or `Assistant:` above each message, with a blank line between messages.
pub fn format_conversation_history(messages: &[ConversationMessage]) -> String {
    messages
        .iter()
        .map(|message| {
            let label = if message.role == ConversationMessageRole::User {
                "User"
            } else {
                "Assistant"
            };
            format!("{label}:\n{}", message.content)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The most recent messages whose content fits in `max_characters` UTF-16 units, oldest
/// first. The newest message is always included, even when it alone is too long. With no
/// limit (absent, zero, negative or not a number) every message is returned.
pub fn select_conversation_context(
    messages: &[ConversationMessage],
    max_characters: Option<f64>,
) -> Vec<ConversationMessage> {
    let Some(max) = max_characters.filter(|max| *max > 0.0) else {
        return messages.to_vec();
    };
    let mut selected: Vec<ConversationMessage> = Vec::new();
    let mut total = 0.0;
    for message in messages.iter().rev() {
        let cost = js::utf16_len(&message.content) as f64;
        if !selected.is_empty() && total + cost > max {
            break;
        }
        selected.push(message.clone());
        total += cost;
    }
    selected.reverse();
    selected
}
