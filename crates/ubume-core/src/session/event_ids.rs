//! Timeline identity counters and the static events seeded at startup.
//!
//! Event and turn ids come from monotonic counters so timeline entries stay unique and stable
//! for the whole session. [`EventIds::advance_ids_past`] must run whenever restored events are
//! introduced, so the next live turn can never collide with a restored one (the timeline groups
//! events by turn id). The counters belong to the application: it creates one [`EventIds`] and
//! hands the same one to everything that makes events.
//!
//! This module also owns [`create_initial_auth_status`], the seed for the app's auth state
//! probe, and re-exports prompt-run timing for compatibility with existing import paths.

use std::sync::atomic::{AtomicI64, Ordering};

use ubume_text::sanitize::sanitize_terminal_output;

use crate::clock::Clock;
use crate::codex::codex_auth::{CodexAuthProbeResult, CodexAuthState};
use crate::provider_launcher::provider_identity::LEGACY_GOOGLE_MESSAGE;
use crate::provider_launcher::types::{
    ProviderId, ProviderWorkspaceConfig, ProviderWorkspaceMigrationNotice,
};
use crate::provider_runtime::registry::format_runtime_provider_label;
use crate::session::types::{SystemEvent, TimelineEvent};

pub use super::prompt_run_timing::{PromptRunTiming, create_prompt_run_timing};

/// The event and turn counters of one session. Ids are unique for as long as the same value is
/// used; sharing it between threads is safe.
#[derive(Debug, Default)]
pub struct EventIds {
    next_event: AtomicI64,
    next_turn: AtomicI64,
}

impl EventIds {
    /// Counters for a new session: the first event id and the first turn id are both 0.
    pub fn new() -> EventIds {
        EventIds::default()
    }

    /// Counters whose next ids are `next_event` and `next_turn`.
    pub fn starting_at(next_event: i64, next_turn: i64) -> EventIds {
        EventIds {
            next_event: AtomicI64::new(next_event),
            next_turn: AtomicI64::new(next_turn),
        }
    }

    /// The next timeline event id.
    pub fn create_event_id(&self) -> i64 {
        self.next_event.fetch_add(1, Ordering::Relaxed)
    }

    /// The next turn id; one turn spans a user prompt, its run and reply.
    pub fn create_turn_id(&self) -> i64 {
        self.next_turn.fetch_add(1, Ordering::Relaxed)
    }

    /// Moves both counters past every id used by `events`.
    ///
    /// Restored conversations keep their original event ids, so without this the next live
    /// turn could reuse a restored turn id and the timeline would fold the new prompt into the
    /// old turn.
    pub fn advance_ids_past(&self, events: &[TimelineEvent]) {
        for event in events {
            self.next_event
                .fetch_max(event.id().saturating_add(1), Ordering::Relaxed);
            if let Some(turn_id) = event.turn_id() {
                self.next_turn
                    .fetch_max(turn_id.saturating_add(1), Ordering::Relaxed);
            }
        }
    }
}

/// The system event shown when the workspace config migrated off a removed provider. `None`
/// when there is no notice to show. `provider_label` names the provider that was reverted to;
/// without it the label of the notice's reverted provider is used.
pub fn create_provider_migration_notice_event(
    notice: Option<&ProviderWorkspaceMigrationNotice>,
    provider_label: Option<&str>,
    ids: &EventIds,
    clock: &dyn Clock,
) -> Option<TimelineEvent> {
    let notice = notice?;
    let resolved_label = provider_label
        .unwrap_or_else(|| format_runtime_provider_label(notice.reverted_provider_id));
    // A deprecated provider this version does not know is labelled like OpenAI, as any
    // provider without a label of its own is.
    let deprecated =
        ProviderId::from_id(&notice.deprecated_provider_id).unwrap_or(ProviderId::Openai);
    Some(TimelineEvent::System(SystemEvent {
        id: ids.create_event_id(),
        created_at: clock.now_ms(),
        title: sanitize_terminal_output("Provider migrated"),
        content: sanitize_terminal_output(&format!(
            "{} provider is no longer supported. Reverted to {resolved_label}.",
            format_runtime_provider_label(deprecated)
        )),
    }))
}

/// The static events seeded into the first frame (or re-seeded after `/clear`): a Google
/// migration warning, or the workspace's provider migration notice.
pub fn create_startup_static_events(
    provider_workspace_config: &ProviderWorkspaceConfig,
    ids: &EventIds,
    clock: &dyn Clock,
) -> Vec<TimelineEvent> {
    if provider_workspace_config.google_migration_required == Some(true) {
        return vec![TimelineEvent::System(SystemEvent {
            id: ids.create_event_id(),
            created_at: clock.now_ms(),
            title: "Google migration required".to_string(),
            content: LEGACY_GOOGLE_MESSAGE.to_string(),
        })];
    }
    create_provider_migration_notice_event(
        provider_workspace_config.migration_notice.as_ref(),
        None,
        ids,
        clock,
    )
    .into_iter()
    .collect()
}

/// The auth status before the first probe completes: "checking" with guidance for how to check
/// manually. The app displays this immediately on startup.
pub fn create_initial_auth_status() -> CodexAuthProbeResult {
    CodexAuthProbeResult {
        state: CodexAuthState::Checking,
        checked_at: 0.0,
        raw_summary: "Auth check pending.".to_string(),
        recommended_action: "Run /auth status to check sign-in state.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::session::types::UserPromptEvent;

    fn user(id: i64, turn_id: i64) -> TimelineEvent {
        TimelineEvent::User(UserPromptEvent {
            id,
            created_at: 1.0,
            prompt: "p".into(),
            turn_id,
        })
    }

    #[test]
    fn counters_count_from_zero_and_never_go_back() {
        let ids = EventIds::new();
        assert_eq!((ids.create_event_id(), ids.create_event_id()), (0, 1));
        assert_eq!((ids.create_turn_id(), ids.create_turn_id()), (0, 1));
        ids.advance_ids_past(&[user(10, 7)]);
        assert_eq!((ids.create_event_id(), ids.create_turn_id()), (11, 8));
        ids.advance_ids_past(&[user(3, 2)]);
        assert_eq!((ids.create_event_id(), ids.create_turn_id()), (12, 9));
    }

    #[test]
    fn notices_do_not_move_the_turn_counter() {
        let ids = EventIds::starting_at(0, 5);
        let notice = TimelineEvent::System(SystemEvent {
            id: 40,
            created_at: 0.0,
            title: String::new(),
            content: String::new(),
        });
        ids.advance_ids_past(&[notice]);
        assert_eq!((ids.create_event_id(), ids.create_turn_id()), (41, 5));
    }

    #[test]
    fn a_migration_notice_names_both_providers() {
        let ids = EventIds::new();
        let clock = ManualClock::new(5.0);
        let notice = ProviderWorkspaceMigrationNotice {
            deprecated_provider_id: "gemini".into(),
            reverted_provider_id: ProviderId::Anthropic,
        };
        let Some(TimelineEvent::System(event)) =
            create_provider_migration_notice_event(Some(&notice), None, &ids, &clock)
        else {
            panic!("a notice gives a system event");
        };
        assert_eq!(event.title, "Provider migrated");
        assert_eq!(
            event.content,
            "OpenAI provider is no longer supported. Reverted to Anthropic."
        );
        assert!(create_provider_migration_notice_event(None, None, &ids, &clock).is_none());
    }

    #[test]
    fn the_initial_auth_status_is_checking() {
        let status = create_initial_auth_status();
        assert_eq!(status.state, CodexAuthState::Checking);
        assert_eq!(status.checked_at, 0.0);
    }
}
