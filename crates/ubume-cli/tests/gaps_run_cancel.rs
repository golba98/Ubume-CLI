//! Runs that fail or are canceled, from the composer to what is left on disk, and a cancel at
//! each step of a run's preparation.

mod app_conversation;
mod app_support;
mod gaps_run;

use std::sync::{Arc, Mutex};

use app_support::{app_with_provider, run_app};
use gaps_run::{
    Scripted, after, big_file, lease_on_disk, notices, prepared_openai, replies, submit, until,
    wait_for_cancel, watch,
};
use ubume_cli::app::App;
use ubume_cli::app::run::use_run_lifecycle::{cancel_active_run, handle_cancel};
use ubume_core::providers::types::ProviderEvent;
use ubume_core::session::types::{RunStatus, TimelineEvent, UiState};
use ubume_core::workspace::conversation_store::ConversationMessageRole;

fn run_statuses(app: &App) -> Vec<RunStatus> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::Run(run) => Some(run.status),
            _ => None,
        })
        .collect()
}

fn has_turn(app: &App) -> bool {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .any(|event| matches!(event, TimelineEvent::User(_) | TimelineEvent::Run(_)))
}

fn saved_roles(app: &App) -> Vec<(ConversationMessageRole, String)> {
    app.state
        .active_conversation
        .as_ref()
        .map(|record| {
            record
                .messages
                .iter()
                .map(|message| (message.role, message.content.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_failed_run_is_shown_saved_and_pauses_the_queue_and_gives_everything_back() {
    let (_sandbox, host) = prepared_openai();
    let provider = Scripted::new(|_, _, handlers, _| {
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        handlers.event(ProviderEvent::error("boom"));
        // Whatever a failed run keeps saying is ignored.
        handlers.event(ProviderEvent::AssistantDelta("late".to_string()));
        handlers.event(ProviderEvent::Response("late".to_string()));
    });
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| submit(app, cx, "do it"));
    });
    assert_eq!(run_statuses(&app), [RunStatus::Failed]);
    assert_eq!(replies(&app), ["partial"]);
    assert!(matches!(
        &app.session.latest().ui_state,
        UiState::Error { message, .. } if message == "boom"
    ));
    assert!(app.state.prompt_queue.paused);
    assert_eq!(
        saved_roles(&app),
        [
            (ConversationMessageRole::User, "do it".to_string()),
            (
                ConversationMessageRole::Assistant,
                "partial\n\n[Run failed: boom]".to_string()
            )
        ]
    );
    assert_eq!(
        *provider.cancels.lock().expect("cancels"),
        1,
        "the provider is stopped"
    );
    assert_eq!(app.state.active_run_id, None);
    assert!(app.state.workspace_lease.is_none());
    assert!(!lease_on_disk(&app), "the workspace is given back");
    // What is on disk is the same.
    let id = app
        .state
        .active_conversation
        .as_ref()
        .expect("saved")
        .metadata
        .id
        .clone();
    let on_disk = app_conversation::load(&host, &id).expect("loads");
    assert_eq!(on_disk.messages.len(), 2);
    assert_eq!(on_disk.messages[1].content, "partial\n\n[Run failed: boom]");
}

/// A provider that streams "partial", waits to be stopped and then goes on talking.
fn talkative() -> Arc<Scripted> {
    Scripted::new(|_, _, handlers, token| {
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        wait_for_cancel(token);
        handlers.event(ProviderEvent::AssistantDelta("late".to_string()));
        handlers.event(ProviderEvent::Response("late".to_string()));
    })
}

fn streaming(app: &App) -> bool {
    app.state
        .active_run_capture
        .as_ref()
        .is_some_and(|capture| capture.text == "partial")
}

#[test]
fn escape_while_streaming_keeps_the_turn_and_ignores_what_comes_after() {
    let (_sandbox, host) = prepared_openai();
    let provider = talkative();
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            until(cx, streaming, handle_cancel);
        });
    });
    assert_eq!(run_statuses(&app), [RunStatus::Canceled]);
    assert_eq!(replies(&app), ["partial"]);
    assert!(notices(&app).is_empty());
    assert!(app.state.prompt_queue.paused);
    assert_eq!(*provider.cancels.lock().expect("cancels"), 1);
    assert_eq!(
        saved_roles(&app),
        [
            (ConversationMessageRole::User, "do it".to_string()),
            (
                ConversationMessageRole::Assistant,
                "partial\n\n[Run canceled before finishing]".to_string()
            )
        ]
    );
    assert_eq!(app.session.latest().ui_state, UiState::Idle);
    assert_eq!(app.state.active_run_id, None);
    assert!(!lease_on_disk(&app));
}

#[test]
fn a_cancel_that_drops_the_turn_removes_it_and_records_it_as_canceled() {
    let (_sandbox, host) = prepared_openai();
    let provider = talkative();
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            until(cx, streaming, |app, cx| {
                assert!(cancel_active_run(app, cx, false));
            });
        });
    });
    assert!(!has_turn(&app), "the turn is gone from the transcript");
    assert_eq!(replies(&app), Vec::<String>::new());
    assert_eq!(app.session.latest().ui_state, UiState::Idle);
    assert_eq!(*provider.cancels.lock().expect("cancels"), 1);
    // The conversation still records that the turn was canceled.
    assert_eq!(
        saved_roles(&app).last().expect("a message").0,
        ConversationMessageRole::Assistant
    );
    // The reference gives the workspace back only through the capture that finishes a run, which
    // this path (nothing in the application asks for it) never reaches: the lease stays held.
    assert!(app.state.workspace_lease.is_some());
}

/// What a cancel at one step of the preparation leaves.
fn assert_canceled_before_the_provider(app: &App, provider: &Scripted) {
    assert!(provider.prompts().is_empty(), "the provider was started");
    assert_eq!(app.state.active_run_id, None);
    assert_eq!(app.session.latest().ui_state, UiState::Idle);
    assert!(app.state.workspace_lease.is_none(), "the lease is kept");
    assert!(!lease_on_disk(app), "the lease is on disk");
    assert!(app.state.prompt_queue.paused);
    assert_eq!(run_statuses(app), [RunStatus::Canceled]);
    assert_eq!(
        saved_roles(app).first().map(|message| message.0),
        Some(ConversationMessageRole::User)
    );
    assert!(notices(app).is_empty(), "{:?}", notices(app));
}

#[test]
fn a_cancel_before_the_scheduled_start_never_starts_the_provider() {
    let (_sandbox, host) = prepared_openai();
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            watch(cx, |app| app.state.active_run_id.is_some(), handle_cancel);
        });
    });
    assert_canceled_before_the_provider(&app, &provider);
}

#[test]
fn a_cancel_during_the_recovery_check_releases_the_lease() {
    let (_sandbox, host) = prepared_openai();
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    let seen = Arc::new(Mutex::new(false));
    let sink = Arc::clone(&seen);
    run_app(&mut app, move |_, cx| {
        after(100, cx, move |app, cx| {
            submit(app, cx, "do it");
            watch(
                cx,
                |app| app.state.workspace_lease.is_some() && app.state.active_checkpoint.is_none(),
                move |app, cx| {
                    *sink.lock().expect("seen") = lease_on_disk(app);
                    handle_cancel(app, cx);
                },
            );
        });
    });
    assert!(
        *seen.lock().expect("seen"),
        "the lease was held when canceled"
    );
    assert_canceled_before_the_provider(&app, &provider);
}

#[test]
fn a_cancel_during_the_checkpoint_capture_does_not_start_the_provider() {
    let (_sandbox, host) = prepared_openai();
    big_file(&host, 24);
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            watch(
                cx,
                |app| app.state.active_checkpoint.is_some(),
                handle_cancel,
            );
        });
    });
    assert_canceled_before_the_provider(&app, &provider);
    // The checkpoint of the canceled turn is kept, as the reference keeps it.
    assert_eq!(app.state.checkpoints.len(), 1);
}

#[test]
fn a_cancel_during_the_baseline_does_not_start_the_provider() {
    let (_sandbox, host) = prepared_openai();
    big_file(&host, 24);
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            watch(
                cx,
                |app| {
                    app.state
                        .active_checkpoint
                        .as_ref()
                        .is_some_and(|active| active.checkpoint.before.complete)
                },
                handle_cancel,
            );
        });
    });
    assert_canceled_before_the_provider(&app, &provider);
}

// ─── The Anthropic route waits for the model list before the run ─────────────────────────

fn progress_texts(app: &App) -> Vec<String> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::Run(run) => Some(
                run.progress_entries
                    .iter()
                    .map(|entry| entry.text.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect()
}

#[test]
fn the_anthropic_route_says_it_checks_the_models_and_then_runs() {
    let (_sandbox, host) = app_support::prepared();
    gaps_run::project(&host);
    let provider = Scripted::answering("Hi");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| submit(app, cx, "hello"));
    });
    assert_eq!(provider.prompts(), ["hello"]);
    assert_eq!(replies(&app), ["Hi"]);
    assert_eq!(
        progress_texts(&app),
        ["Checking Claude model capabilities."]
    );
}

#[cfg(unix)]
#[test]
fn a_cancel_while_the_models_are_checked_never_starts_the_provider() {
    let (_sandbox, mut host) = app_support::prepared();
    gaps_run::project(&host);
    // A Claude that does not answer while the file `hold` exists. The check of its models, which
    // begins with the application, then cannot end before the cancel does.
    let claude = std::path::PathBuf::from(format!("{}/claude", host.home));
    let hold = claude.with_extension("hold");
    let script = format!(
        "#!/bin/sh\nwhile [ -e '{}' ]; do /bin/sleep 0.01; done\nexit 1\n",
        hold.display()
    );
    std::fs::write(&hold, "").expect("written");
    std::fs::write(&claude, script).expect("written");
    ubume_testkit::make_executable(&claude);
    host.env
        .set("CLAUDE_EXECUTABLE", &claude.display().to_string());
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        cx.next_turn(move |app, cx| {
            submit(app, cx, "hello");
            // Look once the run has been waiting for a while.
            let began = std::time::Instant::now();
            watch(
                cx,
                move |app| {
                    app.state.active_run_id.is_some()
                        && began.elapsed() > std::time::Duration::from_millis(150)
                },
                move |app, cx| {
                    handle_cancel(app, cx);
                    // The cancel ends the wait by itself: Claude has still not answered.
                    watch(
                        cx,
                        |app| app.state.process_stopped.value().is_some(),
                        move |_, _| std::fs::remove_file(&hold).expect("removed"),
                    );
                },
            );
        });
    });
    assert!(provider.prompts().is_empty());
    assert_eq!(run_statuses(&app), [RunStatus::Canceled]);
    assert_eq!(app.state.active_run_id, None);
    assert!(!lease_on_disk(&app));
    assert_eq!(app.session.latest().ui_state, UiState::Idle);
}
