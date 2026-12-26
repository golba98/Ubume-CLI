//! The refusals of a prompt: each gate stops the run before anything is created, whatever the
//! gates before it let through.

mod app_support;
mod gaps_run;

use std::sync::{Arc, Mutex};

use app_support::{app_with_provider, prepared, run_app};
use gaps_run::{Scripted, after, notices, project};
use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::PromptRunLifecycle;
use ubume_cli::app::run::use_prompt_run::start_prompt_run;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ImageMediaType, ProviderImageAttachment};
use ubume_core::session::prompt_queue::queued_prompt;
use ubume_core::session::types::TimelineEvent;

/// Runs `prompt` through the gates with `setup` applied first, and returns whether it started.
fn attempt(
    prompt: &'static str,
    lifecycle: PromptRunLifecycle,
    setup: impl FnOnce(&mut App) + 'static,
) -> (App, bool, Arc<Scripted>) {
    let (_sandbox, host) = prepared();
    project(&host);
    let provider = Scripted::answering("never");
    let mut app = app_with_provider(&host, Some(provider.clone()));
    let started = Arc::new(Mutex::new(true));
    let sink = Arc::clone(&started);
    run_app(&mut app, move |_, cx| {
        // What the gates read of the drawn state is set a frame before the prompt.
        after(100, cx, move |app, cx| {
            setup(app);
            after(300, cx, move |app, cx| {
                let value = start_prompt_run(app, cx, prompt, prompt, lifecycle);
                *sink.lock().expect("sink") = value;
            });
        });
    });
    let started = *started.lock().expect("started");
    std::mem::forget(_sandbox);
    (app, started, provider)
}

/// Asserts that nothing of a run exists, and that the one notice is `title`.
fn assert_refused(app: &App, started: bool, provider: &Scripted, title: &str, message: &str) {
    assert!(!started);
    assert_eq!(
        notices(app),
        [(format!("error: {title}"), message.to_string())]
    );
    assert!(provider.prompts().is_empty(), "the provider was called");
    assert_eq!(app.state.active_run_id, None);
    assert_eq!(app.state.active_turn_id, None);
    assert!(app.state.active_run_capture.is_none());
    assert!(
        app.state.active_conversation.is_none(),
        "a conversation was made"
    );
    assert!(app.state.workspace_lease.is_none(), "a lease was taken");
    assert!(app.state.checkpoints.is_empty());
    let session = app.session.latest();
    assert!(
        !session
            .static_events
            .iter()
            .chain(&session.active_events)
            .any(|event| matches!(event, TimelineEvent::User(_) | TimelineEvent::Run(_))),
        "a turn was shown"
    );
    assert_eq!(*app.state.conversation_chars.latest(), 0);
}

#[test]
fn a_route_that_must_be_chosen_first_refuses_and_keeps_the_queued_prompt() {
    let queued = queued_prompt("later", "later", &[], &app_support::start_time());
    let id = queued.id.clone();
    let lifecycle = PromptRunLifecycle {
        queued_prompt_ids: vec![id.clone()],
        ..PromptRunLifecycle::default()
    };
    let (app, started, provider) = attempt("hi", lifecycle, move |app| {
        app.state.prompt_queue.push(queued);
        app.state.route_choice_required = Some("Pick the route of this chat.".to_string());
    });
    assert_refused(
        &app,
        started,
        &provider,
        "Select a route first",
        "Pick the route of this chat.",
    );
    // The prompt left the queue only when a run started.
    assert_eq!(app.state.prompt_queue.items.len(), 1);
    assert_eq!(app.state.prompt_queue.items[0].id, id);
}

#[test]
fn a_provider_chosen_without_a_model_refuses() {
    let (app, started, provider) = attempt("hi", PromptRunLifecycle::default(), |app| {
        app.state
            .pending_route_provider_id
            .set(Some(ProviderId::Google));
    });
    assert_refused(
        &app,
        started,
        &provider,
        "Choose a model",
        "Choose a model for google with /model, or change provider with /providers.",
    );
}

#[test]
fn a_prompt_of_control_characters_only_refuses() {
    let (app, started, provider) = attempt(
        "\u{1b}[31m\u{7}\u{1b}[0m",
        PromptRunLifecycle::default(),
        |_| {},
    );
    assert_refused(
        &app,
        started,
        &provider,
        "Prompt blocked",
        "The prompt only contained non-printable/control characters after sanitization.",
    );
}

#[test]
fn a_prompt_that_writes_outside_the_workspace_refuses() {
    let (app, started, provider) = attempt(
        "write the notes to /etc/ubume-notes.txt",
        PromptRunLifecycle::default(),
        |_| {},
    );
    assert!(!started);
    let found = notices(&app);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "error: Workspace boundary");
    assert!(
        found[0].1.contains("/etc/ubume-notes.txt"),
        "{}",
        found[0].1
    );
    assert!(provider.prompts().is_empty());
    assert!(app.state.active_conversation.is_none());
    assert!(app.state.workspace_lease.is_none());
}

#[test]
fn images_on_a_route_without_image_transport_refuse() {
    let lifecycle = PromptRunLifecycle {
        image_attachments: vec![ProviderImageAttachment {
            path: "/tmp/x.png".to_string(),
            name: "x.png".to_string(),
            media_type: ImageMediaType::Png,
            bytes: 1,
        }],
        ..PromptRunLifecycle::default()
    };
    let (app, started, provider) = attempt("look", lifecycle, |_| {});
    assert_refused(
        &app,
        started,
        &provider,
        "Image not supported",
        "Anthropic does not have verified image transport in Ubume yet. Switch to Ubume/OpenAI or a vision-enabled Local model.",
    );
}

#[test]
fn a_second_prompt_while_a_run_is_active_is_ignored_silently() {
    let (app, started, provider) = attempt("hi", PromptRunLifecycle::default(), |app| {
        app.state.active_run_id = Some(9);
    });
    assert!(!started);
    assert!(notices(&app).is_empty());
    assert!(provider.prompts().is_empty());
    assert_eq!(app.state.active_run_id, Some(9));
}

#[test]
fn a_prompt_during_a_recovery_is_ignored_silently() {
    let (app, started, provider) = attempt("hi", PromptRunLifecycle::default(), |app| {
        app.state.recovery = true;
    });
    assert!(!started);
    assert!(notices(&app).is_empty());
    assert!(provider.prompts().is_empty());
}
