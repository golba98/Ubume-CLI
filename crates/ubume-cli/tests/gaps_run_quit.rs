//! Quitting while idle, during a run and while a file recovery is under way, and what is left
//! on disk afterwards.

mod app_conversation;
mod app_support;
mod gaps_run;

use app_support::{app_with_provider, prepared, run_app};
use gaps_run::{Scripted, after, lease_on_disk, project, submit, until, wait_for_cancel};
use ubume_cli::app::App;
use ubume_cli::app::run::use_run_lifecycle::handle_quit;
use ubume_core::providers::types::ProviderEvent;

fn streaming(app: &App) -> bool {
    app.state
        .active_run_capture
        .as_ref()
        .is_some_and(|capture| capture.text == "partial")
}

#[test]
fn quitting_while_idle_ends_the_application_and_pauses_the_queue() {
    let (_sandbox, host) = prepared();
    project(&host);
    let mut app = app_with_provider(&host, Some(Scripted::answering("x")));
    run_app(&mut app, |_, cx| after(100, cx, handle_quit));
    assert!(app.state.prompt_queue.paused);
    assert!(app.state.active_run_id.is_none());
    assert!(!lease_on_disk(&app));
}

#[test]
fn quitting_during_a_run_stops_the_provider_saves_what_was_said_and_gives_the_workspace_back() {
    let (_sandbox, host) = prepared();
    project(&host);
    let provider = Scripted::new(|_, _, handlers, token| {
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        wait_for_cancel(token);
    });
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "do it");
            until(cx, streaming, handle_quit);
        });
    });
    assert_eq!(*provider.cancels.lock().expect("cancels"), 1);
    assert!(!lease_on_disk(&app));
    let id = app
        .state
        .active_conversation
        .as_ref()
        .expect("saved")
        .metadata
        .id
        .clone();
    let saved = app_conversation::load(&host, &id).expect("on disk");
    assert_eq!(
        saved
            .messages
            .last()
            .map(|message| message.content.as_str()),
        Some("partial\n\n[Run canceled before finishing]")
    );
}

#[test]
fn a_quit_during_a_recovery_waits_until_it_is_over() {
    let (_sandbox, host) = prepared();
    project(&host);
    let mut app = app_with_provider(&host, Some(Scripted::answering("x")));
    run_app(&mut app, |app, cx| {
        app.state.recovery = true;
        handle_quit(app, cx);
        // Still here: the quit is held back.
        after(500, cx, |app, cx| {
            assert!(app.state.pending_quit.is_some());
            assert!(!app.state.prompt_queue.paused);
            app.state.recovery = false;
            let quit = app.state.pending_quit.take().expect("held");
            quit(app, cx);
        });
    });
    assert!(app.state.prompt_queue.paused);
}
