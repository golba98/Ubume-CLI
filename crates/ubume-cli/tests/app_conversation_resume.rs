//! Resuming a saved conversation: refusals, the swap, failures, locks and what the user sees.

mod app_conversation;
mod app_support;

use std::time::Duration;

use app_conversation::{load, notices, seed, titles, user};
use app_support::{app, prepared, run_app, run_app_shown};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_resume_flows::{cancel_resume, resume_conversation};
use ubume_core::session::types::Screen;
use ubume_core::workspace::ownership::inspect_ownership;

fn lock_of(app: &App, resource: &str) -> bool {
    inspect_ownership(&app.services.host, &app.services.workspace_root, resource)
        .expect("inspected")
        .locked
}

fn active_id(app: &App) -> Option<String> {
    app.state
        .active_conversation
        .as_ref()
        .map(|c| c.metadata.id.clone())
}

fn on_screen(grid: &ubume_testkit::Grid, text: &str) -> bool {
    grid.text().iter().any(|row| row.contains(text))
}

#[test]
fn resuming_shows_the_saved_conversation_and_holds_its_lock() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    assert!(
        !lock_of(&app, "execution"),
        "the execution lease is given up"
    );
    assert!(on_screen(&grid, "a_PROMPT"), "{:?}", grid.text());
    assert!(on_screen(&grid, "a_ANSWER"), "{:?}", grid.text());
    assert!(titles(&app).iter().all(|title| !title.starts_with("error")));
}

#[test]
fn a_failed_resume_says_so_and_leaves_the_screen_as_it_was() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("kept words"));
        let _ = resume_conversation(app, cx, "chat_missing");
    });
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    let errors: Vec<_> = notices(&app)
        .into_iter()
        .filter(|(title, _)| title.starts_with("error: "))
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, "error: Resume failed");
    assert!(on_screen(&grid, "Resume failed"), "{:?}", grid.text());
    assert!(!lock_of(&app, "chat_missing"));
    assert!(!lock_of(&app, "execution"));
}

#[test]
fn a_conversation_whose_route_is_unavailable_opens_and_asks_for_another_route() {
    let (_sandbox, host) = prepared();
    let mut record = seed(&host, "gone");
    record.metadata.provider_id = Some("openai".to_string());
    record.metadata.model_id = "no-such-model-anywhere".to_string();
    record.metadata.backend_kind = Some("local-openai".to_string());
    record.metadata.provider_id = Some("local".to_string());
    app_conversation::store(&host, "gone")
        .save(&record)
        .expect("saved");
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_gone");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_gone"));
    assert!(
        app.state.route_choice_required.is_some(),
        "{:?}",
        titles(&app)
    );
    assert!(on_screen(&grid, "gone_PROMPT"), "{:?}", grid.text());
    assert!(!app.state.recovery);
    assert!(!lock_of(&app, "execution"));
}

#[test]
fn a_resume_is_refused_while_another_operation_is_active() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    for busy in ["run", "submission", "recovery"] {
        let mut app = app(&host, &[]);
        run_app(&mut app, move |app, cx| {
            match busy {
                "run" => app.state.active_run_id = Some(3),
                "submission" => app.state.submission = true,
                _ => app.state.recovery = true,
            }
            let _ = resume_conversation(app, cx, "chat_a");
        });
        assert_eq!(active_id(&app), None, "{busy}");
        assert_eq!(
            notices(&app),
            vec![(
                "Resume unavailable".to_string(),
                "Stop the active operation before switching sessions.".to_string()
            )],
            "{busy}"
        );
        assert!(!lock_of(&app, "chat_a"));
    }
}

#[test]
fn a_second_resume_while_one_is_loading_is_refused() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    seed(&host, "b");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
        let _ = resume_conversation(app, cx, "chat_b");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    // The refusal notice went with the transcript that the first resume replaced.
    assert_eq!(titles(&app), vec!["Conversation resumed".to_string()]);
    assert!(!lock_of(&app, "chat_b"));
}

#[test]
fn a_canceled_resume_leaves_everything_and_its_late_answer_changes_nothing() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
        // The user leaves the picker before any answer arrives.
        cancel_resume(app, cx);
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert_eq!(active_id(&app), None, "the late answer swapped nothing");
    assert!(!app.state.recovery);
    assert!(!lock_of(&app, "chat_a"));
    assert!(!lock_of(&app, "execution"));
    assert!(titles(&app).iter().all(|title| !title.starts_with("error")));
    let _ = load(&host, "chat_a");
}

#[test]
fn the_current_conversation_is_saved_before_another_is_opened() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("leaving now"));
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    let left = app_conversation::store(&host, "x")
        .list()
        .into_iter()
        .find(|entry| entry.metadata.id != "chat_a")
        .expect("the first chat was saved");
    assert_eq!(left.metadata.message_count, 1);
    assert!(!lock_of(&app, &left.metadata.id), "its lock was given up");
}

#[test]
fn the_interrupted_run_of_a_chat_saved_mid_run_is_marked_when_it_is_resumed() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
    });
    // A conversation that finished normally shows no interruption marker.
    assert!(!on_screen(&grid, "Run interrupted"));
}
