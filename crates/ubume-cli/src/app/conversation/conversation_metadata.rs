//! Port of `src/app/conversation/conversationMetadata.ts`: the transformations of saved
//! conversations used when saving, finishing a run and resuming. Nothing here reads files or
//! calls a provider.

use ubume_core::provider_runtime::types::ProviderRoute;
use ubume_core::providers::types::GenerationMetadata;
use ubume_core::session::persisted_response::{
    PersistedFileActivity, PersistedRunOutput, PersistedRunStatus,
    build_persisted_assistant_message,
};
use ubume_core::session::types::{RunStatus, TimelineEvent};
use ubume_core::workspace::checkpoints::{FileBoundary, FileCheckpoint};
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationMetadata,
};
use ubume_text::js;

use super::use_active_conversation::RunResponse;
use crate::app::state::app_state::RunCapture;

/// How many submitted prompts a resumed chat restores into composer history.
const RESTORED_HISTORY_LIMIT: usize = 50;

/// Records the route a conversation is running on in its metadata. The local server and the
/// reasoning level are recorded only when the route has them.
pub fn with_route_metadata(
    metadata: &ConversationMetadata,
    route: &ProviderRoute,
) -> ConversationMetadata {
    let mut next = metadata.clone();
    next.provider_id = Some(route.provider_id.id().to_string());
    next.model_id = route.model_id.clone();
    next.backend_kind = Some(route.backend_kind.id().to_string());
    if route.local_backend.is_some() {
        next.local_backend = route.local_backend;
    }
    if let Some(reasoning) = route.reasoning.as_ref().filter(|level| !level.is_empty()) {
        next.reasoning = Some(reasoning.clone());
    }
    next
}

/// The approximate size of a conversation, in UTF-16 units, used for context-window estimates.
pub fn conversation_char_count(messages: &[ConversationMessage]) -> u64 {
    messages
        .iter()
        .map(|message| js::utf16_len(&message.content) as u64)
        .sum()
}

/// When a chat was saved mid-run (its last message is the user's prompt and its last run event
/// was still running), returns an assistant message with the partial streamed text, marked as
/// interrupted. Otherwise `None`.
pub fn interrupted_run_message(
    saved_events: &[TimelineEvent],
    messages: &[ConversationMessage],
) -> Option<ConversationMessage> {
    if messages.last()?.role != ConversationMessageRole::User {
        return None;
    }
    let partial = saved_events.iter().rev().find_map(|event| match event {
        TimelineEvent::Assistant(reply) => Some(reply),
        _ => None,
    });
    let last_run = saved_events.iter().rev().find_map(|event| match event {
        TimelineEvent::Run(run) => Some(run),
        _ => None,
    });
    let (partial, last_run) = (partial?, last_run?);
    if last_run.status != RunStatus::Running || partial.turn_id != last_run.turn_id {
        return None;
    }
    let joined = partial.content_chunks.concat();
    let text = if joined.is_empty() {
        partial.content.as_str()
    } else {
        joined.as_str()
    };
    Some(ConversationMessage {
        generation_metadata: None,
        role: ConversationMessageRole::Assistant,
        content: format!("{text}\n\n[Run interrupted before session closed]"),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    })
}

/// Composer history for a resumed chat without a saved session: newest prompts first, at most
/// fifty.
pub fn prompt_history_from_messages(messages: &[ConversationMessage]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.role == ConversationMessageRole::User)
        .map(|message| message.content.clone())
        .rev()
        .take(RESTORED_HISTORY_LIMIT)
        .collect()
}

/// Builds the assistant message to save for a finished run from what the run streamed and
/// the final response.
///
/// Codexa can produce a run with no displayable text but with raw generation output; that
/// output is saved so the conversation keeps the model's reply. Returns `None` when there is
/// nothing to save.
pub fn build_run_assistant_message(
    capture: Option<&RunCapture>,
    status: PersistedRunStatus,
    response: &RunResponse,
) -> Option<ConversationMessage> {
    let tools: Vec<String> = capture
        .map(|capture| {
            capture
                .tools
                .iter()
                .map(|(_, summary)| summary.clone())
                .collect()
        })
        .unwrap_or_default();
    let files: Vec<PersistedFileActivity> = capture
        .map(|capture| capture.files.iter().map(|(_, file)| file.clone()).collect())
        .unwrap_or_default();
    let message = build_persisted_assistant_message(&PersistedRunOutput {
        status,
        rendered_response: response.rendered.as_deref(),
        complete_response: response.complete.as_deref(),
        streamed_text: capture.map_or("", |capture| capture.text.as_str()),
        error_message: response.error.as_deref(),
        tool_commands: &tools,
        file_activity: &files,
    });
    let generation: Option<&GenerationMetadata> =
        capture.and_then(|capture| capture.generation_metadata.as_ref());
    if let Some(message) = message {
        return Some(match generation {
            Some(metadata) => ConversationMessage {
                generation_metadata: Some(metadata.clone()),
                ..message
            },
            None => message,
        });
    }
    let metadata = generation.filter(|metadata| metadata.provider_id == "codexa-native")?;
    Some(ConversationMessage {
        generation_metadata: Some(metadata.clone()),
        role: ConversationMessageRole::Assistant,
        content: metadata.raw_output.clone(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    })
}

/// The checkpoints the rewind view offers. Conversations saved before file checkpoints
/// existed have none, so every user prompt becomes a conversation-only checkpoint (no files
/// to restore).
pub fn rewind_checkpoints(
    checkpoints: &[FileCheckpoint],
    messages: &[ConversationMessage],
) -> Vec<FileCheckpoint> {
    if !checkpoints.is_empty() {
        return checkpoints.to_vec();
    }
    messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == ConversationMessageRole::User)
        .map(|(index, message)| FileCheckpoint {
            id: format!("legacy-{index}"),
            turn_id: message.turn_id.unwrap_or(index as i64),
            message_count: index as u64,
            prompt: message
                .submitted_content
                .clone()
                .unwrap_or_else(|| message.content.clone()),
            before: FileBoundary {
                files: Default::default(),
                complete: false,
                skipped: Vec::new(),
            },
            after: None,
            recovery_invalidated: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::Platform;
    use ubume_core::clock::ManualClock;
    use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
    use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId};
    use ubume_core::provider_runtime::types::ProviderBackendKind;
    use ubume_core::providers::types::GenerationMetadata;
    use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
    use ubume_core::session::types::{AssistantEvent, UserPromptEvent};

    fn user(content: &str) -> ConversationMessage {
        message(ConversationMessageRole::User, content)
    }

    fn assistant(content: &str) -> ConversationMessage {
        message(ConversationMessageRole::Assistant, content)
    }

    fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
        ConversationMessage {
            generation_metadata: None,
            role,
            content: content.to_string(),
            activity_summary: None,
            submitted_content: None,
            turn_id: None,
            created_at: None,
        }
    }

    fn metadata() -> ConversationMetadata {
        ConversationMetadata {
            version: 1,
            id: "c1".to_string(),
            title: "t".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            provider_id: None,
            model_id: String::new(),
            backend_kind: None,
            reasoning: None,
            local_backend: None,
            local_context_checkpoint: None,
            local_harness_session: None,
            message_count: 0,
            parent_conversation_id: None,
            parent_checkpoint_id: None,
            imported_from: None,
            workspace_root: None,
            original_workspace_root: None,
            relocated_from: None,
            last_activity_at: None,
            native_sessions: None,
        }
    }

    fn run(turn_id: i64, status: RunStatus) -> TimelineEvent {
        let runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
        let mut event = create_run_event(
            RunEventParams {
                id: 1,
                backend_id: "b".to_string(),
                backend_label: "B".to_string(),
                runtime,
                prompt: "p".to_string(),
                turn_id,
                started_at_ms: None,
                approved_plan: None,
                response_presentation: None,
            },
            &ManualClock::new(0.0),
        );
        event.status = status;
        TimelineEvent::Run(Box::new(event))
    }

    fn reply(turn_id: i64, content: &str, chunks: &[&str]) -> TimelineEvent {
        TimelineEvent::Assistant(AssistantEvent {
            id: 2,
            created_at: 0.0,
            content: content.to_string(),
            content_chunks: chunks.iter().map(|chunk| chunk.to_string()).collect(),
            turn_id,
        })
    }

    #[test]
    fn route_metadata_records_optional_fields_only_when_the_route_has_them() {
        let route = ProviderRoute {
            provider_id: ProviderId::Google,
            model_id: "gemini".to_string(),
            backend_kind: ProviderBackendKind::AntigravityCliAuth,
            reasoning: None,
            local_backend: None,
        };
        let recorded = with_route_metadata(&metadata(), &route);
        assert_eq!(recorded.model_id, "gemini");
        assert_eq!(recorded.local_backend, None);
        assert_eq!(recorded.reasoning, None);
        let local = with_route_metadata(
            &metadata(),
            &ProviderRoute {
                provider_id: ProviderId::Local,
                local_backend: Some(LocalBackendId::Unsloth),
                reasoning: Some("high".to_string()),
                ..route
            },
        );
        assert_eq!(local.local_backend, Some(LocalBackendId::Unsloth));
        assert_eq!(local.reasoning.as_deref(), Some("high"));
        // A route without them leaves what the conversation had.
        let kept = with_route_metadata(
            &local,
            &ProviderRoute {
                reasoning: Some(String::new()),
                local_backend: None,
                ..ProviderRoute {
                    provider_id: ProviderId::Local,
                    model_id: "m".to_string(),
                    backend_kind: ProviderBackendKind::AntigravityCliAuth,
                    reasoning: None,
                    local_backend: None,
                }
            },
        );
        assert_eq!(kept.local_backend, Some(LocalBackendId::Unsloth));
        assert_eq!(kept.reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn composer_history_restores_the_newest_50_prompts_first() {
        let mut messages: Vec<_> = (0..60).map(|index| user(&format!("p{index}"))).collect();
        messages.insert(1, assistant("reply"));
        let history = prompt_history_from_messages(&messages);
        assert_eq!(history.len(), 50);
        assert_eq!(history[0], "p59");
        assert_eq!(conversation_char_count(&[user("ab"), assistant("cde")]), 5);
        // Characters are UTF-16 units, as the reference counts them.
        assert_eq!(conversation_char_count(&[user("a\u{1f600}")]), 3);
    }

    #[test]
    fn a_chat_saved_mid_run_gets_its_partial_reply_marked_as_interrupted() {
        let events = [
            TimelineEvent::User(UserPromptEvent {
                id: 0,
                created_at: 0.0,
                prompt: "hi".to_string(),
                turn_id: 1,
            }),
            run(1, RunStatus::Running),
            reply(1, "", &["Hel", "lo"]),
        ];
        let interrupted = interrupted_run_message(&events, &[user("hi")]).expect("interrupted");
        assert_eq!(interrupted.role, ConversationMessageRole::Assistant);
        assert_eq!(
            interrupted.content,
            "Hello\n\n[Run interrupted before session closed]"
        );
        // Nothing streamed yet, but text that was committed: that is the partial reply.
        let committed = [run(1, RunStatus::Running), reply(1, "kept", &[])];
        assert_eq!(
            interrupted_run_message(&committed, &[user("hi")])
                .expect("interrupted")
                .content,
            "kept\n\n[Run interrupted before session closed]"
        );
        let empty_chunks = [run(1, RunStatus::Running), reply(1, "kept", &[""])];
        assert_eq!(
            interrupted_run_message(&empty_chunks, &[user("hi")])
                .expect("interrupted")
                .content,
            "kept\n\n[Run interrupted before session closed]"
        );
    }

    #[test]
    fn finished_or_answered_runs_are_not_marked_as_interrupted() {
        let finished = [run(1, RunStatus::Completed), reply(1, "done", &[])];
        assert_eq!(interrupted_run_message(&finished, &[user("hi")]), None);
        let running = [run(2, RunStatus::Running), reply(1, "old", &[])];
        assert_eq!(
            interrupted_run_message(&running, &[user("hi")]),
            None,
            "the partial reply is from another turn"
        );
        assert_eq!(
            interrupted_run_message(&running, &[user("hi"), assistant("x")]),
            None
        );
        assert_eq!(interrupted_run_message(&running, &[]), None);
        assert_eq!(interrupted_run_message(&[], &[user("hi")]), None);
    }

    fn generation(provider: &str, raw: &str) -> GenerationMetadata {
        GenerationMetadata {
            provider_id: provider.to_string(),
            model_id: String::new(),
            checkpoint_sha256: String::new(),
            preset: String::new(),
            finish_reason: String::new(),
            termination_cause: String::new(),
            generated_tokens: 0,
            elapsed_seconds: 0.0,
            first_token_seconds: None,
            tokens_per_second: 0.0,
            raw_output: raw.to_string(),
            generation: Default::default(),
            loading_seconds: None,
            gpu_peak_allocated_bytes: None,
            gpu_peak_reserved_bytes: None,
            host_peak_bytes: None,
        }
    }

    fn rendered(text: &str) -> RunResponse {
        RunResponse {
            rendered: Some(text.to_string()),
            ..RunResponse::default()
        }
    }

    #[test]
    fn run_messages_carry_generation_metadata_and_codexa_keeps_raw_output_when_nothing_rendered() {
        let metadata = generation("codexa-native", "raw reply");
        let capture = RunCapture {
            run_id: 1,
            generation_metadata: Some(metadata.clone()),
            ..RunCapture::default()
        };
        let status = PersistedRunStatus::Completed;
        let raw = build_run_assistant_message(Some(&capture), status, &rendered("")).expect("raw");
        assert_eq!(raw.content, "raw reply");
        assert_eq!(raw.generation_metadata, Some(metadata.clone()));
        assert_eq!(raw.role, ConversationMessageRole::Assistant);
        let shown =
            build_run_assistant_message(Some(&capture), status, &rendered("Hi")).expect("shown");
        assert_eq!(shown.content, "Hi");
        assert_eq!(shown.generation_metadata, Some(metadata));
        assert_eq!(
            build_run_assistant_message(None, status, &RunResponse::default()),
            None
        );
        // Another provider's metadata is carried, but is no reply by itself.
        let other = RunCapture {
            generation_metadata: Some(generation("local", "raw")),
            ..RunCapture::default()
        };
        assert_eq!(
            build_run_assistant_message(Some(&other), status, &rendered("")),
            None
        );
    }

    #[test]
    fn rewind_offers_saved_checkpoints_or_conversation_only_ones_for_older_chats() {
        let saved = rewind_checkpoints(&[], &[]);
        assert!(saved.is_empty());
        let mut second = user("second");
        second.submitted_content = Some("second (expanded)".to_string());
        let legacy = rewind_checkpoints(&[], &[user("first"), assistant("ok"), second]);
        let shown: Vec<_> = legacy
            .iter()
            .map(|point| {
                (
                    point.id.as_str(),
                    point.message_count,
                    point.prompt.as_str(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("legacy-0", 0, "first"),
                ("legacy-2", 2, "second (expanded)")
            ]
        );
        assert!(!legacy[0].before.complete);
        let kept = rewind_checkpoints(&legacy[..1], &[user("other")]);
        assert_eq!(kept, legacy[..1].to_vec());
    }
}
